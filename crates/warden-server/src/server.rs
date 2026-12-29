use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message};
use tokio_tungstenite::WebSocketStream;
use warden_core::code_engine::{CodeEngine, CodeEvent, CodeMode};
use warden_core::orchestrator::Orchestrator;
use warden_core::project::ProjectStore;
use warden_core::skill::SkillStore;
use warden_core::tool::{RiskHints, ToolSpec};
use warden_core::spend::SpendContext;
use warden_bootstrap::auto_sync::SyncRunner;
use warden_bootstrap::tasks::TaskStore;
use warden_bootstrap::code_turn::{code_project, CodeTurn};
use warden_bootstrap::{build_model_for, load_config_from_path, scope_to_agent, AgentExtras, TurnAgent};

use crate::activity::HubActivity;
use crate::approval::WsApprover;
use crate::attempt_limit::{AttemptLimit, AttemptLimiter};
use crate::bot_admin::{handle_list_bot_pairings, handle_resolve_bot_pairing};
use crate::provider_admin::handle_test_provider;
use crate::chat_input::{handle_transcribe, title_seed, validate_attachments, Transcriber};
use crate::code_turns::CodeTurns;
use crate::conversations::{handle_conversation_request_in, handle_history_request, resolve_conversation_id, ConversationDirs};
use crate::truthid_login::{self, TruthIdLogins};
use crate::device_registry::{AuthRejection, PairingProof, PairingStatus, PairingStore};
use crate::pairing_key::PairingKey;
use crate::people::{member_orchestrator, member_refusal, member_settings_view, migrate_device_conversations, mount_member_spaces, password_gate, tools_for, user_info, MemberSpace, MemberVaults, Person, SpaceVaults};
use crate::user_admin::{
    handle_redeem_invite, handle_accept_recovery_policy, handle_ack_recovery_notices, handle_set_learning, handle_change_password, handle_list_spaces, handle_list_users, handle_regenerate_recovery_code, handle_set_recovery_policy,
    handle_space_change, handle_user_change, open_member_data_at_sign_in, DataDirs, SpaceChange, UserChange,
};
use crate::devices::{handle_cancel_device_invite, handle_create_device_invite, handle_list_device_invites, handle_list_devices, handle_rotate_pairing_key, handle_set_device_status};
use crate::projects::handle_project_request;
use crate::skills::handle_skill_request_with;
use crate::usage::{handle_extend_limit, handle_member_usage_request, handle_usage_request, member_limit_message, spend_limit_id};
use crate::vault::handle_vault_request;
use crate::remote_tool::{RemoteTool, RemoteToolChannel, DEFAULT_TIMEOUT as REMOTE_TOOL_TIMEOUT};
use crate::node_tools::NodeToolFactory;
use crate::nodes::{handle_list_nodes, handle_set_node_access, ConnectedNode, HubNodeModelRouter, ModelChannel, NodeRegistry};
use crate::scheduler::{scheduler_loop, TaskRunner, DEFAULT_TICK as DEFAULT_TASK_TICK};
use crate::arca_sweep::{arca_sweep_loop, DEFAULT_SWEEP as DEFAULT_ARCA_SWEEP};
use crate::worktree_sweep::{worktree_sweep_loop, DEFAULT_SWEEP as DEFAULT_WORKTREE_SWEEP};
use crate::task_admin::{handle_list_tasks, handle_task_change, TaskAccess, TaskChange};
use crate::sync::{handle_sync_action, handle_sync_status, SyncAccess};
use crate::settings::{handle_edit_agent_org, handle_list_agent_org, handle_member_edit_agent_org, handle_request_settings, handle_save_settings, is_secure, SettingsAccess, SettingsHost, SharedOrchestrator};
use crate::tls::HubTls;
use crate::api_key_admin::{handle_api_key_change, handle_list_api_keys, ApiKeyChange};
use crate::api_keys::ApiKeyStore;
use crate::openai_api::{self, ApiContext};
use crate::webhook_admin::{handle_list_webhooks, handle_webhook_change, WebhookAccess, WebhookChange};
use crate::webhooks::{self, WebhookContext, WebhookRunner};
use crate::web_ui::{self, Rewind, WebAssets};
use warden_server_protocol::protocol::{ChatEventDto, LiveFeed};
use warden_server_protocol::tls::DISCOVER_PATH;
use warden_server_protocol::{ClientMessage, ServerMessage};

/// A connection's transport — plain TCP, or TCP under TLS (P36) — past the point where it matters.
trait Transport: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Transport for S {}

type WsSink<S> = SplitSink<WebSocketStream<S>, Message>;

/// First byte of every TLS connection (a handshake record carrying the ClientHello); a plain
/// WebSocket upgrade starts with the `G` of `GET`. Lets one port serve both (P36).
const TLS_HANDSHAKE_RECORD: u8 = 0x16;

/// How long a new connection gets to send its first byte and finish the TLS handshake.
const TLS_ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);

/// Every currently-connected device's `RemoteToolChannel`, keyed by `device_id` — populated on a
/// successful `Hello` (Phase 9.3), regardless of whether that device advertised any `Hello.tools`
/// (a device is a valid routing *target* just by being connected; advertising tools only matters
/// for Phase 7.4's "the model chatting with this same device can invoke them"). Consulted by
/// `ClientMessage::CallDeviceTool` (Phase 9.4) to reach a specific *other* connection. Known
/// limitation, not handled here: a device that reconnects while its previous connection's cleanup
/// is still unwinding could have the new registration clobbered by the old one's removal — no
/// reconnect scenario exists yet to make that a real problem.
type DeviceRegistry = Arc<Mutex<HashMap<String, RemoteToolChannel>>>;

/// The server side of the Phase 9 client↔server WebSocket protocol.
///
/// As of Phase 7.3, hosts a real `Orchestrator` and answers `Chat` messages with it. As of Phase
/// 9.3/9.4, also keeps a registry of every connected device and routes `CallDeviceTool` from one
/// connection to a specific other one (no client uses it today — see `lib.rs`).
pub struct Server {
    listener: TcpListener,
    auth_key: PairingKey,
    server_name: Arc<str>,
    orchestrator: SharedOrchestrator,
    conversations_dir: Arc<PathBuf>,
    devices: DeviceRegistry,
    devices_path: Arc<PathBuf>,
    revocation_check_interval: Duration,
    tls: Option<HubTls>,
    web_ui: Option<Arc<dyn WebAssets>>,
    transcriber: Option<Arc<dyn Transcriber>>,
    settings: Option<Arc<dyn SettingsHost>>,
    sync: Option<Arc<SyncRunner>>,
    /// Whether this server runs `sync`'s rounds on its own loop (the standalone hub), or only
    /// answers for a runner someone else loops (the desktop's embedded hub).
    sync_loop: Option<Duration>,
    /// Where the Warden API's keys live (P12). `None`: no API on this hub.
    api_keys: Option<Arc<PathBuf>>,
    /// Where the incoming webhooks' tokens live (P105). `None`: no webhooks on this hub.
    webhook_tokens: Option<Arc<PathBuf>>,
    /// Where the arca objects live and what they may cost (`arca_api.rs`). `None`: no arca routes on this hub.
    arca: Option<crate::arca_api::ArcaConfig>,
    /// Scheduled tasks (P92): their conversations, which every device lists, and whether this hub
    /// also runs them on schedule (`--run-tasks`).
    tasks: Option<TaskRunner>,
    /// Where the log of tasks agents delegated to each other lives (P123), for `ListAgentTasks`. `None`: this hub shows none.
    agent_tasks: Option<Arc<PathBuf>>,
    /// The log of the calls the SSH tools made (P47), for `ListSshAudit`. `None`: this hub shows none.
    ssh_audit: Option<Arc<PathBuf>>,
    /// The "always" each device gave (P122): in a file per device, or in memory per connection when the policy is off.
    grants: Arc<crate::grant_registry::GrantRegistry>,
    task_tick: Duration,
    /// How often the empty worktrees tasks left are tidied (P124); only a hub with a code engine does it.
    worktree_sweep: Duration,
    /// Conversations changed outside any one connection (a task ran): every connection hears it.
    changes: broadcast::Sender<String>,
    /// The owner changed what a member may do with the organization of the agents (P120): the member's id and the new level. Only that
    /// member's connections forward it.
    org_access_changes: broadcast::Sender<(String, String)>,
    /// Who is connected as a node (P93), for the node tools and the screens.
    nodes: NodeRegistry,
    /// Where node calls are logged; `None` in tests that don't care.
    node_audit: Option<PathBuf>,
    /// Where members keep their own vaults (P84). `None`: nobody but the root can sign in.
    users_dir: Option<PathBuf>,
    /// Whether a settings save may change what reaches this machine (P119): the shell, MCP servers,
    /// SSH hosts, folders and the embedded hub. Off unless the hub was started to allow it.
    allow_machine_settings: bool,
    /// How the hub fetches what a curator publishes (P160): by default only public addresses. See `with_private_curators`.
    curator_fetcher: warden_bootstrap::curator::HttpsFetcher,
    /// How long a vault's search model may sit unused before it is let go (P146 c). `None`: never.
    embedding_idle: Option<std::time::Duration>,
    /// The engine that drives a code project's conversations (P103 b). `None`: this hub has none, and those
    /// conversations say so instead of running the ordinary turn with a shell.
    code_engine: Option<Arc<dyn CodeEngine>>,
    code_turns: CodeTurns,
    /// What the hub is doing now, for `GET /status` (K.6 item 5): the orchestrator recycles an instance only when it is idle.
    activity: HubActivity,
    /// The sign-in attempts per address (P142).
    attempts: AttemptLimiter,
}

/// How often an open connection re-reads the pairing registry to notice it was revoked (P36).
pub const DEFAULT_REVOCATION_CHECK_INTERVAL: Duration = Duration::from_secs(5);

impl Server {
    pub async fn bind(
        addr: SocketAddr,
        auth_key: impl Into<Arc<str>>,
        server_name: impl Into<Arc<str>>,
        orchestrator: impl Into<SharedOrchestrator>,
        conversations_dir: PathBuf,
        devices_path: PathBuf,
    ) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        Ok(Self {
            listener,
            auth_key: PairingKey::new(auth_key),
            server_name: server_name.into(),
            orchestrator: orchestrator.into(),
            conversations_dir: Arc::new(conversations_dir),
            devices: Arc::new(Mutex::new(HashMap::new())),
            devices_path: Arc::new(devices_path),
            revocation_check_interval: DEFAULT_REVOCATION_CHECK_INTERVAL,
            tls: None,
            web_ui: None,
            transcriber: None,
            settings: None,
            sync: None,
            sync_loop: None,
            api_keys: None,
            webhook_tokens: None,
            arca: None,
            tasks: None,
            agent_tasks: None,
            ssh_audit: warden_bootstrap::default_ssh_audit_log_path().map(Arc::new),
            grants: Arc::default(),
            task_tick: DEFAULT_TASK_TICK,
            worktree_sweep: DEFAULT_WORKTREE_SWEEP,
            changes: broadcast::channel(64).0,
            org_access_changes: broadcast::channel(16).0,
            nodes: NodeRegistry::default(),
            node_audit: warden_bootstrap::default_node_audit_log_path(),
            users_dir: None,
            allow_machine_settings: false,
            curator_fetcher: warden_bootstrap::curator::HttpsFetcher::default(),
            embedding_idle: None,
            code_engine: None,
            code_turns: CodeTurns::default(),
            activity: HubActivity::default(),
            attempts: AttemptLimiter::default(),
        })
    }

    /// Gives the hub the engine that drives the conversations of code projects (P103 b).
    pub fn with_code_engine(mut self, engine: Arc<dyn CodeEngine>) -> Self {
        self.code_engine = Some(engine);
        self
    }

    /// Gives the hub a map of running code turns that someone else holds a copy of (`CodeTurns` is shared by `clone`): the desktop's
    /// embedded hub does, to know a phone's turn is running in a conversation before it moves that conversation.
    pub fn with_code_turns(mut self, turns: CodeTurns) -> Self {
        self.code_turns = turns;
        self
    }

    /// Lets a settings save change what reaches this machine (P119): the shell, MCP servers, SSH hosts,
    /// folders and the embedded hub. Still only over an encrypted or local connection, and with the
    /// pairing key. Off by default: a hub that was already running doesn't start accepting commands to
    /// run over the network because the code learned how.
    pub fn with_machine_settings(mut self, allow: bool) -> Self {
        self.allow_machine_settings = allow;
        self
    }

    /// Lets the hub fetch a curator's index and packages (P160) from a private address: another computer on the owner's network, or
    /// this one, and over plain `http://`. Off by default, because a curator's address is typed by whoever holds the pairing key and
    /// must not be a way to make the hub ask for things only it can reach.
    pub fn with_private_curators(mut self, allow: bool) -> Self {
        self.curator_fetcher = warden_bootstrap::curator::HttpsFetcher::new(allow);
        self
    }

    /// Lets go of a vault's search model after `idle` without a search (P146 c), for the owner's vault, every member's
    /// (P147) and every shared folder's: an idle hub then weighs far less, and the next search loads the model again.
    /// Never, unless asked for.
    pub fn with_embedding_idle(mut self, idle: std::time::Duration) -> Self {
        self.embedding_idle = Some(idle);
        self
    }

    /// Lets the members in `[[users]]` (P84) sign in with their password, each with their own vault
    /// under `dir` (`warden_bootstrap::users::default_users_dir`). Needs `with_settings` too, since
    /// that's where the members are read from.
    pub fn with_users_dir(mut self, dir: PathBuf) -> Self {
        self.users_dir = Some(dir);
        self
    }

    /// The nodes connected to this hub (P93) — the desktop's Workspace screen reads its embedded hub's.
    pub fn node_registry(&self) -> NodeRegistry {
        self.nodes.clone()
    }

    /// Logs node calls to `path` instead of the default file — tests keep it in their temp dir.
    pub fn with_node_audit(mut self, path: Option<PathBuf>) -> Self {
        self.node_audit = path;
        self
    }

    /// Scheduled tasks (P92): every device lists their conversations from `store`, and with `run`
    /// this hub also runs them — re-reading `[[tasks]]` from the settings file, so it needs
    /// `with_settings` too. Off by default: the config syncs, and only one hub should run them.
    pub fn with_tasks(mut self, store: TaskStore, run: bool) -> Self {
        self.tasks = Some(TaskRunner::new(store, self.changes.clone(), run).with_activity(self.activity.clone()));
        self
    }

    /// Shows the tasks agents delegated to each other (P123) from the log at `path`, to a device that asks (`ListAgentTasks`);
    /// `None` shows none. The log is written by the orchestrator's `FileTaskRecorder`; this only reads it.
    pub fn with_agent_tasks(mut self, path: Option<PathBuf>) -> Self {
        self.agent_tasks = path.map(Arc::new);
        self
    }

    /// Shows the calls of the SSH tools (P47) from the log at `path` instead of the default file, to the owner who asks (`ListSshAudit`);
    /// `None` shows none. Tests keep it in their temp dir.
    pub fn with_ssh_audit(mut self, path: Option<PathBuf>) -> Self {
        self.ssh_audit = path.map(Arc::new);
        self
    }

    /// Keeps the "always" a device gave (P122) in a file of its own under `policy.dir`, each lapsing after `policy.ttl` unused. `None`
    /// (the default) keeps them only until the connection closes.
    pub fn with_grants(mut self, policy: Option<warden_bootstrap::GrantPolicy>) -> Self {
        self.grants = Arc::new(crate::grant_registry::GrantRegistry::new(policy));
        self
    }

    /// The hub's "always" (P122), for a settings save made outside a connection (the desktop's own screen) to tell how they are kept now.
    pub fn grant_registry(&self) -> Arc<crate::grant_registry::GrantRegistry> {
        self.grants.clone()
    }

    /// The runner `with_tasks` set up, for a "run now" from outside a connection (the desktop's
    /// Tasks screen) that must not overlap a scheduled run of the same task.
    pub fn task_runner(&self) -> Option<TaskRunner> {
        self.tasks.clone()
    }

    /// Where this hub announces a conversation that changed outside any connection — a task's run.
    /// The desktop sends one after a "run now" of its own, so the embedded hub's devices hear it.
    pub fn conversation_changes(&self) -> broadcast::Sender<String> {
        self.changes.clone()
    }

    /// Overrides how often the scheduler looks for due tasks — tests use a short one.
    pub fn with_task_tick(mut self, tick: Duration) -> Self {
        self.task_tick = tick;
        self
    }

    /// Overrides how often the empty worktrees of tasks are tidied — tests use a short one.
    pub fn with_worktree_sweep(mut self, every: Duration) -> Self {
        self.worktree_sweep = every;
        self
    }

    /// Serves the Warden API (P12) on this same port: `/v1/models` and `/v1/chat/completions`,
    /// OpenAI-compatible, for anyone holding a key from `api_keys_path` (see `api_keys.rs`).
    pub fn with_api(mut self, api_keys_path: PathBuf) -> Self {
        self.api_keys = Some(Arc::new(api_keys_path));
        self
    }

    /// Lets the pairing key change while the hub runs (P36 c): the file at `path` wins over the key `bind` was given whenever it holds a
    /// usable one, and is read again each time the key is needed (`Hello`, and every request of an open connection), so
    /// `warden-server devices rotate-key` holds from the next use with no restart. Devices that already hold a token are not affected.
    pub fn with_pairing_key_file(mut self, path: PathBuf) -> Self {
        self.auth_key = self.auth_key.with_file(path);
        self
    }

    /// For test hubs only (`#[doc(hidden)]`): the pairing key keeps pairing every new device instead of just the first one. Tests
    /// of the rule itself don't call this.
    #[doc(hidden)]
    pub fn with_open_key_pairing(mut self) -> Self {
        self.auth_key = self.auth_key.with_open_pairing();
        self
    }

    /// Serves incoming webhooks (P105) on this same port:`POST /hooks/<id>` with a token from `tokens_path` (see
    /// `webhook_tokens.rs`) runs the `[[webhooks]]` entry of that id, read from the settings file on every call, so it
    /// needs `with_settings` and `with_tasks` too (the conversations go next to the tasks' ones). Without them the route
    /// answers 404.
    pub fn with_webhooks(mut self, tokens_path: PathBuf) -> Self {
        self.webhook_tokens = Some(Arc::new(tokens_path));
        self
    }

    /// Serves the arca storage routes (`/arca/v1/`, see `arca_api.rs`) on this same port, keeping the objects under `dir`
    /// (one folder per owner) with the default limits. Without this the routes answer 404.
    pub fn with_arca(self, dir: PathBuf) -> Self {
        self.with_arca_limits(dir, crate::arca_api::ArcaLimits::default())
    }

    /// `with_arca` with chosen limits (the tests use small ones).
    pub fn with_arca_limits(mut self, dir: PathBuf, limits: crate::arca_api::ArcaLimits) -> Self {
        self.arca = Some(crate::arca_api::ArcaConfig { dir, limits });
        self
    }

    /// Makes this hub TLS-only (P36): `Hello` and everything after it only over `wss://`. The same
    /// port still answers a plain `ws://` upgrade on `DISCOVER_PATH`, and only with `DiscoverAck`
    /// (pointing at the `wss://` URL) — any other plain upgrade gets `426 Upgrade Required` before
    /// the client can send a `Hello`, so a misconfigured client never puts its key on the wire.
    pub fn with_tls(mut self, tls: HubTls) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Also serves a web interface (P78) on this same port: a plain HTTP request (anything without
    /// `Upgrade: websocket`) gets a file from `assets`. Without this, the hub stays WebSocket-only.
    pub fn with_web_ui(mut self, assets: Arc<dyn WebAssets>) -> Self {
        self.web_ui = Some(assets);
        self
    }

    /// Answers `Transcribe` (voice input, P78) with `transcriber`. Without it, every `Transcribe`
    /// gets a `TranscriptionError`.
    pub fn with_transcriber(mut self, transcriber: Arc<dyn Transcriber>) -> Self {
        self.transcriber = Some(transcriber);
        self
    }

    /// Answers `RequestSettings`/`SaveSettings` (P78) through `host`, reloading this hub's
    /// orchestrator on a save. Without it, both get a `SettingsError`.
    pub fn with_settings(mut self, host: Arc<dyn SettingsHost>) -> Self {
        self.settings = Some(host);
        self
    }

    /// Answers `RequestSyncStatus`/`SyncAction` (P61) with `runner`. With `loop_every`, this server
    /// also runs a round every so often for as long as it serves, and reloads its orchestrator when
    /// one brings a new `config.toml` — the standalone hub. The desktop's embedded hub passes `None`:
    /// the desktop already loops the same runner.
    pub fn with_sync(mut self, runner: Arc<SyncRunner>, loop_every: Option<Duration>) -> Self {
        self.sync = Some(runner);
        self.sync_loop = loop_every;
        self
    }

    /// Overrides `DEFAULT_REVOCATION_CHECK_INTERVAL` — tests use a short one so a revocation shows
    /// up without waiting seconds.
    pub fn with_revocation_check_interval(mut self, interval: Duration) -> Self {
        self.revocation_check_interval = interval;
        self
    }

    /// Overrides the default cap on sign-in attempts per address (P142) — tests use a small one.
    pub fn with_attempt_limit(mut self, limit: AttemptLimit) -> Self {
        self.attempts = AttemptLimiter::new(limit);
        self
    }

    /// Actual bound address — useful when `bind` was called with port 0 (OS-assigned), e.g. in tests.
    pub fn local_addr(&self) -> anyhow::Result<SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    /// Accepts connections forever, one task per connection. Only returns on a listener-level
    /// error (a single connection's failure never brings the server down) — the standalone
    /// `warden-server` binary's normal mode, never asked to stop gracefully.
    pub async fn serve(self) -> anyhow::Result<()> {
        self.serve_until(std::future::pending()).await
    }

    /// Same accept loop as `serve`, but also races a `shutdown` future — resolving it stops the
    /// loop and drops the listener (freeing the port) instead of running forever. Used by the
    /// desktop's embedded server (Phase 9.1 follow-up, "virar o hub") so switching the toggle off
    /// actually releases the port instead of leaking a task that accepts forever.
    pub async fn serve_until(self, shutdown: impl std::future::Future<Output = ()>) -> anyhow::Result<()> {
        let listener = self.listener;
        let secure_url = match &self.tls {
            Some(tls) => tls.secure_url(listener.local_addr()?.port()).map(Arc::from),
            None => None,
        };
        // One runner for the whole hub, so two calls to one webhook never overlap on different connections.
        let webhooks = self.webhook_tokens.map(|tokens_path| WebhookContext {
            orchestrator: self.orchestrator.clone(),
            settings: self.settings.clone(),
            tokens_path,
            runner: self.tasks.as_ref().map(|tasks| WebhookRunner::new(tasks.store().conversations_dir(), self.changes.clone()).with_activity(self.activity.clone())),
        });
        let arca_dir = self.arca.as_ref().map(|config| config.dir.clone());
        let arca = self.arca.map(|config| crate::arca_api::ArcaContext::new(config, self.devices_path.clone()));
        let space_vaults = SpaceVaults::default();
        let member_vaults = MemberVaults::default();
        if let Some(idle) = self.embedding_idle {
            unload_idle_embedders_periodically(idle);
        }
        let mut ctx = ConnectionContext {
            auth_key: self.auth_key,
            server_name: self.server_name,
            orchestrator: self.orchestrator,
            conversations_dir: self.conversations_dir,
            devices: self.devices,
            devices_path: self.devices_path,
            revocation_check_interval: self.revocation_check_interval,
            secure_url,
            transcriber: self.transcriber,
            settings: self.settings,
            settings_lock: Arc::new(tokio::sync::Mutex::new(())),
            mcp_logins: Arc::new(crate::mcp_login::McpLogins::new()),
            sync: self.sync,
            api_keys: self.api_keys,
            webhooks,
            arca,
            tasks: self.tasks,
            agent_tasks: self.agent_tasks,
            ssh_audit: self.ssh_audit,
            grant_registry: self.grants,
            changes: self.changes.clone(),
            org_access_changes: self.org_access_changes.clone(),
            nodes: self.nodes.clone(),
            node_tools: None,
            users_dir: self.users_dir.map(Arc::new),
            space_vaults,
            member_vaults,
            truthid_logins: Arc::new(TruthIdLogins::default()),
            allow_machine_settings: self.allow_machine_settings,
            curator_fetcher: self.curator_fetcher,
            code_engine: self.code_engine,
            code_turns: self.code_turns,
            activity: self.activity,
            attempts: self.attempts,
        };
        // P84: conversations are a person's, not a device's — every device's move to the root's,
        // once, before any connection can read them.
        match migrate_device_conversations(&ctx.conversations_dir) {
            Ok(0) => {}
            Ok(moved) => tracing::info!(moved, "moved conversation(s) from each device's folder into the owner's"),
            Err(err) => tracing::error!("failed to move the devices' conversations into the owner's: {err:#}"),
        }
        // P93: the node tools join the hub's orchestrator — chat, the Warden API and scheduled tasks
        // all get them. They read `[[nodes]]` from the settings file, so a hub without one has none.
        if let Some(settings) = &ctx.settings {
            let factory = NodeToolFactory::new(self.nodes.clone(), settings.config_path(), ctx.devices_path.as_ref().clone(), self.node_audit.clone());
            ctx.orchestrator.set_extra_tools(factory.fixed_tools());
            ctx.orchestrator.set_dynamic_tools(factory.mcp_tools());
            ctx.node_tools = Some(factory);
            // Fatia 3: a `kind = "node"` provider in this process answers through this hub.
            warden_bootstrap::node_model::set_node_model_router(Some(Arc::new(HubNodeModelRouter {
                registry: self.nodes.clone(),
                config_path: settings.config_path(),
                devices_path: ctx.devices_path.as_ref().clone(),
            })));
        }
        let runs_tasks = ctx.tasks.as_ref().is_some_and(TaskRunner::runs_here);
        let _scheduler = match (&ctx.tasks, runs_tasks, &ctx.settings) {
            (Some(runner), true, Some(settings)) => {
                Some(AbortOnDrop(tokio::spawn(scheduler_loop(runner.clone(), settings.clone(), ctx.orchestrator.clone(), self.task_tick))))
            }
            (Some(_), true, None) => {
                tracing::warn!("scheduled tasks need a config file to read them from — not running any");
                None
            }
            _ => None,
        };
        // P124: only where tasks can run (a code engine) is there a task that may be working in a worktree, and its lock is this process's.
        let _worktree_sweep = ctx.code_engine.is_some().then(|| AbortOnDrop(tokio::spawn(worktree_sweep_loop(ctx.orchestrator.clone(), self.worktree_sweep))));
        // P-25 (arca): where the hub keeps arca stores, the temporaries of interrupted uploads are swept at start-up and once a day.
        let _arca_sweep = arca_dir.map(|dir| AbortOnDrop(tokio::spawn(arca_sweep_loop(dir, DEFAULT_ARCA_SWEEP))));
        let _sync_loop = match (&ctx.sync, self.sync_loop) {
            (Some(runner), Some(every)) => Some(AbortOnDrop(tokio::spawn(sync_loop(runner.clone(), every, ctx.settings.clone(), ctx.orchestrator.clone())))),
            _ => None,
        };
        let tls = self.tls;
        let web_ui = self.web_ui;
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, peer) = accepted?;
                    let ctx = ctx.clone();
                    let tls = tls.clone();
                    let web_ui = web_ui.clone();
                    tokio::spawn(async move {
                        if let Err(err) = route_connection(stream, peer, tls, web_ui, ctx).await {
                            tracing::warn!(%peer, "connection ended with error: {err:#}");
                        }
                    });
                }
                _ = &mut shutdown => return Ok(()),
            }
        }
    }
}

/// Everything a connection handler needs that isn't specific to one connection — grouped so
/// `handle_connection` takes one argument instead of cloning/threading each field by hand.
#[derive(Clone)]
struct ConnectionContext {
    auth_key: PairingKey,
    server_name: Arc<str>,
    orchestrator: SharedOrchestrator,
    conversations_dir: Arc<PathBuf>,
    devices: DeviceRegistry,
    devices_path: Arc<PathBuf>,
    revocation_check_interval: Duration,
    /// `DiscoverAck.secure_url` — set only on a TLS hub that knows its public name.
    secure_url: Option<Arc<str>>,
    transcriber: Option<Arc<dyn Transcriber>>,
    settings: Option<Arc<dyn SettingsHost>>,
    /// One settings save at a time on this hub.
    settings_lock: Arc<tokio::sync::Mutex<()>>,
    /// The OAuth MCP sign-ins in progress (P131).
    mcp_logins: Arc<crate::mcp_login::McpLogins>,
    sync: Option<Arc<SyncRunner>>,
    api_keys: Option<Arc<PathBuf>>,
    /// Incoming webhooks (P105); `None`: this hub offers none, and `/hooks/` answers 404.
    webhooks: Option<WebhookContext>,
    /// The arca storage routes; `None`: this hub offers none, and `/arca/v1/` answers 404.
    arca: Option<crate::arca_api::ArcaContext>,
    /// Scheduled tasks (P92): their conversations are listed next to every device's own.
    tasks: Option<TaskRunner>,
    /// The log of tasks agents delegated to each other (P123).
    agent_tasks: Option<Arc<PathBuf>>,
    /// The log of the SSH tools' calls (P47).
    ssh_audit: Option<Arc<PathBuf>>,
    /// Where each device's "always" live (P122).
    grant_registry: Arc<crate::grant_registry::GrantRegistry>,
    changes: broadcast::Sender<String>,
    /// A member's access to the organization changed (P120): who, and the new level.
    org_access_changes: broadcast::Sender<(String, String)>,
    nodes: NodeRegistry,
    /// Rebuilds the nodes' MCP tools when one joins or leaves (slice 2). `None` without a settings file.
    node_tools: Option<NodeToolFactory>,
    /// Where members' own vaults live (P84); `None` when members can't sign in here.
    users_dir: Option<Arc<PathBuf>>,
    /// The owner's shared folders' vaults (P84 slice 3), shared by every connection and the API.
    space_vaults: SpaceVaults,
    /// The members' own vaults (P147), shared by every connection and the API so a member's search model loads once.
    member_vaults: MemberVaults,
    /// The TruthID logins waiting for a phone (P84 slice 5, P113).
    truthid_logins: Arc<TruthIdLogins>,
    /// See `Server::with_machine_settings`.
    allow_machine_settings: bool,
    /// See `Server::with_private_curators`.
    curator_fetcher: warden_bootstrap::curator::HttpsFetcher,
    code_engine: Option<Arc<dyn CodeEngine>>,
    /// The code tasks running, shared by every connection so a stop can come from another device.
    code_turns: CodeTurns,
    activity: HubActivity,
    attempts: AttemptLimiter,
}

impl ConnectionContext {
    fn api(&self) -> ApiContext {
        ApiContext {
            activity: self.activity.clone(),
            orchestrator: self.orchestrator.clone(),
            settings: self.settings.clone(),
            keys_path: self.api_keys.clone(),
            users_dir: self.users_dir.clone(),
            conversations_root: self.conversations_dir.clone(),
            space_vaults: self.space_vaults.clone(),
            member_vaults: self.member_vaults.clone(),
        }
    }
}

/// The folders of this machine the owner allowed `member` to work in (P102), or `None` for the owner, who may work
/// in any. A member the config no longer has has none.
fn workdir_roots(member: Option<&MemberSpace>, settings: Option<&dyn SettingsHost>) -> Option<Vec<String>> {
    let member = member?;
    let config = settings.and_then(|host| load_config_from_path(&host.config_path(), false).ok()).unwrap_or_default();
    Some(config.users.iter().find(|u| u.id == member.id).map(|u| u.workdirs.clone()).unwrap_or_default())
}

/// The folders on nodes the owner named for `member` (P102 slice 2), or `None` for the owner, who may use any a node
/// lends.
fn node_workdirs(member: Option<&MemberSpace>, settings: Option<&dyn SettingsHost>) -> Option<Vec<warden_bootstrap::users::NodeFolder>> {
    let member = member?;
    let config = settings.and_then(|host| load_config_from_path(&host.config_path(), false).ok()).unwrap_or_default();
    Some(config.users.iter().find(|u| u.id == member.id).map(|u| u.node_workdirs.clone()).unwrap_or_default())
}

/// The vault a person's requests read and write: the owner's, or the member's with the spaces
/// shared with them right now (P84 slice 3).
fn person_vault(member: Option<&MemberSpace>, settings: Option<&dyn SettingsHost>, owner: &Orchestrator, space_vaults: &SpaceVaults) -> Arc<warden_core::memory::Vault> {
    let Some(member) = member else { return owner.vault().clone() };
    let config = settings.and_then(|host| load_config_from_path(&host.config_path(), false).ok()).unwrap_or_default();
    mount_member_spaces(member, &config, owner.vault().root(), space_vaults);
    member.vault.clone()
}

/// Off the reader loop: a wrong key waits a second under the settings lock.
#[allow(clippy::too_many_arguments)]
fn spawn_api_key_change(
    api_keys: &Option<Arc<PathBuf>>,
    settings: &Option<Arc<dyn SettingsHost>>,
    lock: &Arc<tokio::sync::Mutex<()>>,
    auth_key: &Arc<str>,
    member: Option<String>,
    tx: &mpsc::UnboundedSender<ServerMessage>,
    request_id: u64,
    pairing_key: String,
    change: ApiKeyChange,
) {
    let store = api_keys.as_deref().map(|path| ApiKeyStore::new(path.clone()));
    let (settings, lock, auth_key, reply_tx) = (settings.clone(), lock.clone(), auth_key.clone(), tx.clone());
    tokio::spawn(async move {
        let reply = handle_api_key_change(store.as_ref(), settings.as_deref(), &lock, &auth_key, member.as_deref(), request_id, &pairing_key, change).await;
        let _ = reply_tx.send(reply);
    });
}

/// Puts the connected nodes' MCP tools on the hub's orchestrator — after a node joined or left.
fn refresh_node_mcp_tools(shared: &SharedOrchestrator, factory: Option<&NodeToolFactory>) {
    if let Some(factory) = factory {
        shared.set_dynamic_tools(factory.mcp_tools());
    }
}

fn describe_offer(offer: &warden_server_protocol::protocol::NodeOfferDto) -> String {
    let mut parts = Vec::new();
    if offer.shell {
        parts.push("shell");
    }
    if offer.files {
        parts.push("files");
    }
    if !offer.mcp_tools.is_empty() {
        parts.push("MCP tools");
    }
    if !offer.models.is_empty() {
        parts.push("models");
    }
    if parts.is_empty() {
        "nothing".to_string()
    } else {
        parts.join(" and ")
    }
}

/// A member's `SaveOwnAgent`/`DeleteOwnAgent` (P84 slice 2), answered with their settings view.
/// The owner edits agents on the Settings screen instead.
async fn handle_own_agent(
    settings: Option<&dyn SettingsHost>,
    shared: &SharedOrchestrator,
    lock: &tokio::sync::Mutex<()>,
    auth_key: &Arc<str>,
    secure: bool,
    member: Option<&MemberSpace>,
    message: ClientMessage,
) -> ServerMessage {
    let request_id = match &message {
        ClientMessage::SaveOwnAgent { request_id, .. } | ClientMessage::DeleteOwnAgent { request_id, .. } => *request_id,
        _ => 0,
    };
    let error = |message: String| ServerMessage::SettingsError { request_id, message, conflict: false, auth_rejected: false };
    let Some(member) = member else {
        return error("the owner edits agents on the Settings screen".to_string());
    };
    let Some(host) = settings else {
        return error("this hub has no settings file, so it has no agents".to_string());
    };
    let _serialized = lock.lock().await;
    let path = host.config_path();
    let available: Vec<String> = shared.current().tools().iter().map(|t| t.spec().name).collect();
    let stale = load_config_from_path(&path, false).unwrap_or_default();
    let result = warden_bootstrap::update_config(&path, |config| {
        *config = stale;
        match message {
            ClientMessage::SaveOwnAgent { original_id, agent, .. } => {
                let agent = warden_bootstrap::AgentConfig {
                    id: agent.id,
                    persona: agent.persona,
                    provider_id: Some(agent.provider_id).filter(|p| !p.trim().is_empty()),
                    can_delegate_to_agents: false,
                    can_manage_agents: false,
                    can_message_agents: false,
                    can_manage_tasks: false,
                    allowed_tools: agent.allowed_tools,
                    // Never chosen by a member (`save_member_agent` sets it).
                    autonomy: warden_bootstrap::default_autonomy(),
                    approval_required: Vec::new(),
                    // A member's agent is outside the organization.
                    role: None,
                    reports_to: None,
                    owner: None,
                    shared_with: Vec::new(),
                    delegation_models: Vec::new(),
                    can_start_tasks: true,
                    can_create_workers: true,
                    can_message_user: true,
                    can_choose_models: true,
                };
                warden_bootstrap::users::save_member_agent(config, &member.id, original_id.as_deref(), agent, &available)?;
            }
            ClientMessage::DeleteOwnAgent { id, .. } => warden_bootstrap::users::delete_member_agent(config, &member.id, &id)?,
            _ => {}
        }
        Ok(())
    });
    if let Err(err) = result {
        return error(format!("{err:#}"));
    }
    drop(_serialized);
    // A member's view clears the machine slice anyway, so the gate's answer isn't theirs to see.
    let access = SettingsAccess { host: Some(host), shared, lock, auth_key, secure, allow_machine: false, peer: None };
    let reply = handle_request_settings(&access, request_id);
    let config = load_config_from_path(&path, false).unwrap_or_default();
    let tools = tools_for(&shared.current(), &config, &member.id);
    member_settings_view(reply, &config, &member.id, tools)
}

/// Runs a people change (P84) off the reader loop: a wrong key waits a second under the settings lock.
#[allow(clippy::too_many_arguments)]
fn spawn_user_change(
    settings: &Option<Arc<dyn SettingsHost>>,
    devices_path: &Arc<PathBuf>,
    api_keys: &Option<Arc<PathBuf>>,
    lock: &Arc<tokio::sync::Mutex<()>>,
    auth_key: &Arc<str>,
    data_dirs: &Option<(PathBuf, PathBuf)>,
    tx: &mpsc::UnboundedSender<ServerMessage>,
    request_id: u64,
    pairing_key: String,
    change: UserChange,
) {
    let (settings, lock, auth_key, reply_tx, data_dirs) = (settings.clone(), lock.clone(), auth_key.clone(), tx.clone(), data_dirs.clone());
    let pairing = PairingStore::new(devices_path.as_ref().clone());
    let keys = api_keys.as_deref().map(|path| ApiKeyStore::new(path.clone()));
    tokio::spawn(async move {
        let dirs = data_dirs.as_ref().map(|(users_dir, conversations_root)| DataDirs { users_dir, conversations_root });
        let reply = handle_user_change(settings.as_deref(), &pairing, keys.as_ref(), &lock, &auth_key, request_id, &pairing_key, dirs, change).await;
        let _ = reply_tx.send(reply);
    });
}

/// Off the reader loop, like the API keys: a wrong key waits a second under the settings lock.
#[allow(clippy::too_many_arguments)]
fn spawn_task_change(
    tasks: &Option<TaskRunner>,
    settings: &Option<Arc<dyn SettingsHost>>,
    shared: &SharedOrchestrator,
    lock: &Arc<tokio::sync::Mutex<()>>,
    auth_key: &Arc<str>,
    tx: &mpsc::UnboundedSender<ServerMessage>,
    request_id: u64,
    pairing_key: String,
    change: TaskChange,
) {
    let (tasks, settings, shared, lock, auth_key, reply_tx) = (tasks.clone(), settings.clone(), shared.clone(), lock.clone(), auth_key.clone(), tx.clone());
    tokio::spawn(async move {
        let access = TaskAccess { runner: tasks.as_ref(), settings: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key };
        let _ = reply_tx.send(handle_task_change(&access, request_id, &pairing_key, change).await);
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_webhook_change(
    webhooks: &Option<WebhookContext>,
    settings: &Option<Arc<dyn SettingsHost>>,
    lock: &Arc<tokio::sync::Mutex<()>>,
    auth_key: &Arc<str>,
    tx: &mpsc::UnboundedSender<ServerMessage>,
    request_id: u64,
    pairing_key: String,
    change: WebhookChange,
) {
    let (webhooks, settings, lock, auth_key, reply_tx) = (webhooks.clone(), settings.clone(), lock.clone(), auth_key.clone(), tx.clone());
    tokio::spawn(async move {
        let access = WebhookAccess { webhooks: webhooks.as_ref(), settings: settings.as_deref(), lock: &lock, auth_key: &auth_key };
        let _ = reply_tx.send(handle_webhook_change(&access, request_id, &pairing_key, change).await);
    });
}

/// Stops a task when the server that spawned it stops serving.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The standalone hub's sync loop (P61): `SyncRunner::run_loop`, plus a reload when a round
/// brings another device's `config.toml`.
async fn sync_loop(runner: Arc<SyncRunner>, every: Duration, settings: Option<Arc<dyn SettingsHost>>, shared: SharedOrchestrator) {
    runner
        .run_loop(every, |report| {
            let reload = report.needs_reload();
            let (settings, shared) = (settings.clone(), shared.clone());
            async move {
                if reload {
                    crate::sync::reload_orchestrator(settings.as_deref(), &shared).await;
                }
            }
        })
        .await
}

/// Picks the transport for a fresh TCP connection. Without TLS, everything is plain `ws://` as
/// before. With TLS, the first byte decides (see `TLS_HANDSHAKE_RECORD`): a TLS handshake goes on
/// to the full protocol, a plain upgrade only gets `serve_plain_discover`. With a web UI (P78), a
/// request that isn't a WebSocket upgrade gets a page instead (see `serve_web_or_ws`).
async fn route_connection(stream: TcpStream, peer: SocketAddr, tls: Option<HubTls>, web_ui: Option<Arc<dyn WebAssets>>, ctx: ConnectionContext) -> anyhow::Result<()> {
    let Some(tls) = tls else {
        let secure = is_secure(false, peer.ip());
        return serve_web_or_ws(stream, peer, secure, web_ui, ctx).await;
    };

    let mut first = [0u8; 1];
    let read = tokio::time::timeout(TLS_ACCEPT_TIMEOUT, stream.peek(&mut first)).await??;
    if read == 1 && first[0] == TLS_HANDSHAKE_RECORD {
        let stream = tokio::time::timeout(TLS_ACCEPT_TIMEOUT, tls.acceptor.accept(stream)).await??;
        return serve_web_or_ws(stream, peer, true, web_ui, ctx).await;
    }
    // Plain bytes to a TLS hub: a browser typing `http://` (or an API client, P12) gets sent to
    // `https://`, while a discovery probe (a WebSocket upgrade) still goes where it always did.
    let mut stream = stream;
    let Some(head) = tokio::time::timeout(web_ui::HEAD_TIMEOUT, web_ui::read_request_head(&mut stream)).await?? else {
        return Ok(());
    };
    if head.is_websocket_upgrade {
        serve_plain_discover(Rewind::new(head.raw, stream), ctx).await
    } else {
        web_ui::redirect_to_https(&mut stream, &head, ctx.secure_url.as_deref()).await?;
        Ok(())
    }
}

/// The full protocol over `stream` — preceded, when this hub has a web UI, by a look at the request
/// head: a WebSocket upgrade continues as before (its bytes handed back via `Rewind`), anything else
/// is answered as a page request and the connection ends there.
/// `secure` is whether this connection may carry a new API key (see `settings::is_secure`).
async fn serve_web_or_ws<S: Transport>(mut stream: S, peer: SocketAddr, secure: bool, web_ui: Option<Arc<dyn WebAssets>>, ctx: ConnectionContext) -> anyhow::Result<()> {
    let Some(head) = tokio::time::timeout(web_ui::HEAD_TIMEOUT, web_ui::read_request_head(&mut stream)).await?? else {
        return Ok(());
    };
    if head.is_websocket_upgrade {
        let ws = tokio_tungstenite::accept_async(Rewind::new(head.raw, stream)).await?;
        return handle_connection(ws, peer, secure, ctx).await;
    }
    if head.path.split('?').next() == Some(web_ui::HEALTH_PATH) {
        web_ui::health(&mut stream, &head).await?;
        return Ok(());
    }
    if head.path.split('?').next() == Some(warden_server_protocol::status::STATUS_PATH) {
        let Some(attempt) = ctx.attempts.reserve(peer.ip()) else {
            return too_many_attempts(&mut stream, &ctx.attempts, &head).await;
        };
        if !crate::status::serve(&mut stream, &head, &ctx.auth_key, &ctx.activity, &attempt).await? {
            attempt.release();
        }
        return Ok(());
    }
    if head.path.split('?').next() == Some(truthid_login::CALLBACK_PATH) {
        truthid_login::handle_callback(&mut stream, &head, &ctx.truthid_logins, ctx.settings.as_deref()).await?;
        return Ok(());
    }
    if head.path.starts_with(openai_api::API_PREFIX) {
        let Some(attempt) = ctx.attempts.reserve(peer.ip()) else {
            return too_many_attempts(&mut stream, &ctx.attempts, &head).await;
        };
        if !openai_api::serve(&mut stream, &head, &ctx.api(), &attempt).await? {
            attempt.release();
        }
        return Ok(());
    }
    if head.path.starts_with(crate::arca_api::ARCA_PREFIX) {
        // Not left to the web page either: its fallback would answer a caller's PUT with a 200.
        match &ctx.arca {
            Some(arca) => {
                let Some(attempt) = ctx.attempts.reserve(peer.ip()) else {
                    return too_many_attempts(&mut stream, &ctx.attempts, &head).await;
                };
                if !crate::arca_api::serve(&mut stream, &head, arca, &attempt).await? {
                    attempt.release();
                }
            }
            None => web_ui::not_found(&mut stream, head.method == "HEAD").await?,
        }
        return Ok(());
    }
    if head.path.starts_with(webhooks::HOOKS_PREFIX) {
        // Not left to the web page: its fallback would answer a caller's POST with a 200.
        match &ctx.webhooks {
            Some(webhooks) => {
                let Some(attempt) = ctx.attempts.reserve(peer.ip()) else {
                    return too_many_attempts(&mut stream, &ctx.attempts, &head).await;
                };
                if !webhooks::serve(&mut stream, &head, webhooks, &attempt).await? {
                    attempt.release();
                }
            }
            None => web_ui::not_found(&mut stream, head.method == "HEAD").await?,
        }
        return Ok(());
    }
    match web_ui {
        Some(assets) => web_ui::serve(&mut stream, &head, assets.as_ref()).await?,
        None => web_ui::not_found(&mut stream, head.method == "HEAD").await?,
    }
    Ok(())
}

/// The answer to a request that carries a key from an address that used its attempts up (P142): given before anything is
/// checked and without the wait of a wrong key, since the lockout is the cost.
async fn too_many_attempts<S: Transport>(stream: &mut S, attempts: &AttemptLimiter, head: &web_ui::RequestHead) -> anyhow::Result<()> {
    let retry_after = attempts.lockout().as_secs().max(1).to_string();
    web_ui::write_response(stream, "429 Too Many Requests", &[("Retry-After", &retry_after)], "text/plain; charset=utf-8", b"too many attempts, try again later", head.method == "HEAD").await?;
    Ok(())
}

/// Counts the pairing key an administration message carries as an attempt of `ip` (P142). A right key gives the attempt
/// back; a wrong one stays counted and the handler goes on to wait and refuse it. `Some(reply)` when the address has used
/// its attempts up: the message is answered with that and goes no further, whatever key it carries.
fn spend_admin_attempt(attempts: &AttemptLimiter, ip: std::net::IpAddr, auth_key: &str, message: &ClientMessage) -> Option<ServerMessage> {
    let proof = crate::people::admin_proof(message)?;
    let Some(attempt) = attempts.reserve(ip) else {
        return crate::people::too_many_attempts_reply(message);
    };
    if crate::settings::keys_match(&proof, auth_key) {
        attempt.release();
    }
    None
}

/// A plain `ws://` connection to a TLS-only hub: upgraded only on `DISCOVER_PATH` (refused with
/// `426 Upgrade Required` anywhere else, so no `Hello` can follow), and answers a single
/// `Discover` with where to connect instead.
async fn serve_plain_discover<S: Transport>(stream: S, ctx: ConnectionContext) -> anyhow::Result<()> {
    // The error type is tungstenite's `Callback` signature, not ours to shrink.
    #[allow(clippy::result_large_err)]
    let only_discover = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
        if request.uri().path() == DISCOVER_PATH {
            return Ok(response);
        }
        let mut refusal = ErrorResponse::new(Some("this hub only accepts encrypted connections (wss://)".to_string()));
        *refusal.status_mut() = StatusCode::UPGRADE_REQUIRED;
        Err(refusal)
    };
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, only_discover).await else {
        return Ok(());
    };
    let (mut sink, mut stream) = ws.split();
    if let Some(Ok(Message::Text(text))) = stream.next().await {
        if let Ok(ClientMessage::Discover) = serde_json::from_str::<ClientMessage>(&text) {
            send(&mut sink, &discover_ack(&ctx)).await?;
        }
    }
    sink.send(Message::Close(None)).await?;
    Ok(())
}

/// Every so often, lets go of the vault search model and the history's if each sat unused for `idle` (P146 c, P153, P156). The
/// vault's is one model for the whole process, shared by the owner's vault, every shared folder's and every member's. The check
/// runs on a blocking thread because it waits for a search in progress before it can take the model.
fn unload_idle_embedders_periodically(idle: std::time::Duration) {
    // A quarter of the idle time, so a model never outlives it by much; at most a minute, at least a second.
    let every = (idle / 4).clamp(std::time::Duration::from_secs(1), std::time::Duration::from_secs(60));
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let unloaded = tokio::task::spawn_blocking(move || warden_core::memory::embed::unload_idle_vault_model(idle)).await.unwrap_or(false);
            if unloaded {
                tracing::info!(idle_secs = idle.as_secs(), "vault search model was idle and was unloaded; the next search loads it again");
            }
            let unloaded = tokio::task::spawn_blocking(move || warden_core::memory::embed::unload_idle_history_model(idle)).await.unwrap_or(false);
            if unloaded {
                tracing::info!(idle_secs = idle.as_secs(), "history search model was idle and was unloaded; the next search loads it again");
            }
        }
    });
}

fn discover_ack(ctx: &ConnectionContext) -> ServerMessage {
    ServerMessage::DiscoverAck { server_name: ctx.server_name.to_string(), secure_url: ctx.secure_url.as_deref().map(str::to_string) }
}

async fn handle_connection<S: Transport>(ws: WebSocketStream<S>, peer: SocketAddr, secure: bool, ctx: ConnectionContext) -> anyhow::Result<()> {
    let discover_reply = discover_ack(&ctx);
    let ConnectionContext {
        auth_key: pairing_key,
        server_name,
        orchestrator: shared_orchestrator,
        conversations_dir,
        devices,
        devices_path,
        revocation_check_interval,
        secure_url: _,
        transcriber,
        settings,
        settings_lock,
        mcp_logins,
        sync,
        api_keys,
        webhooks,
        // The arca routes are plain HTTP, served before a connection gets here; a WebSocket session has no use for them.
        arca: _,
        tasks,
        agent_tasks,
        ssh_audit,
        grant_registry,
        changes,
        org_access_changes,
        nodes,
        node_tools,
        users_dir,
        space_vaults,
        member_vaults,
        truthid_logins,
        allow_machine_settings,
        curator_fetcher,
        code_engine,
        code_turns,
        activity,
        attempts,
    } = ctx;
    // Counted from the first frame to the last, so `/status` knows how many devices are connected.
    let _connected = activity.connection();
    let tasks_dir = tasks.as_ref().map(|runner| Arc::new(runner.store().conversations_dir()));
    let (mut sink, mut stream) = ws.split();

    let Some(first) = stream.next().await else {
        return Ok(());
    };
    let first = first?;
    let Message::Text(text) = first else {
        tracing::warn!(%peer, "sent a non-text first frame, closing");
        return Ok(());
    };
    let hello = match serde_json::from_str::<ClientMessage>(&text) {
        Ok(ClientMessage::Hello {
            device_id,
            device_name,
            auth_key: provided,
            device_token,
            tools,
            tool_hints,
            node,
            username,
            password,
            recovery_codes,
            truthid_login,
        }) => (device_id, device_name, provided, device_token, (tools, tool_hints), node, username.zip(password), recovery_codes, truthid_login),
        // Phase 9.1 (redefined): an unauthenticated presence probe from a LAN-discovery sweep —
        // answered and closed right here, before any of the Hello/auth-key/device-registry
        // machinery below runs. Never becomes a "connected device".
        Ok(ClientMessage::Discover) => {
            send(&mut sink, &discover_reply).await?;
            sink.send(Message::Close(None)).await?;
            return Ok(());
        }
        Ok(_) => {
            tracing::warn!(%peer, "didn't send Hello first, closing");
            return Ok(());
        }
        Err(err) => {
            tracing::warn!(%peer, "sent an unparseable first frame: {err}");
            return Ok(());
        }
    };
    let (device_id, device_name, provided_key, device_token, (tools, tool_hints), node_offer, credentials, can_show_recovery_code, truthid_login) = hello;

    // P142: counted before anything is checked, so parallel guesses can't all get past; a sign-in that works gives it back
    // below. An address past its cap is turned away without looking at what it sent, and without the wait — the lockout is
    // the cost.
    if !attempts.try_attempt(peer.ip()) {
        tracing::warn!(%device_id, %peer, "too many sign-in attempts from this address");
        return reject(&mut sink, "too many attempts, try again later").await;
    }

    // P36: the shared key only pairs; a paired device authenticates with its own token. The
    // pairing status itself (Pending/Approved) stays silent here — a `Pending` device still gets a
    // normal `HelloAck` and can chat; only `CallDeviceTool` checks for `Approved` (Phase 9.3).
    let auth_key = pairing_key.current();
    let pairing_key_ok = crate::settings::keys_match(&provided_key, auth_key.as_ref());
    // P84: the members, read fresh — a member added or removed a moment ago counts.
    let mut members = match settings.as_deref() {
        Some(host) => load_config_from_path(&host.config_path(), false).map(|c| c.users).unwrap_or_default(),
        None => Vec::new(),
    };
    // P113: a Hello that brings nothing but a TruthID to sign in with — no key, no password, no token to
    // come back with — waits here for the member's phone to approve.
    let truthid_member = if truthid_login && credentials.is_none() && !pairing_key_ok && device_token.is_none() {
        if users_dir.is_none() {
            return reject(&mut sink, "this hub doesn't host other people — sign in with the pairing key").await;
        }
        match wait_for_truthid(&mut sink, &mut stream, settings.as_deref(), &truthid_logins).await {
            Ok(id) => Some(id),
            Err(TruthIdWait::Refused(reason)) => return reject(&mut sink, &reason).await,
            Err(TruthIdWait::Gone) => return Ok(()),
        }
    } else {
        None
    };
    let proof = if let Some(id) = truthid_member {
        PairingProof::Member(id)
    } else {
        match &credentials {
        Some((username, password)) => match warden_bootstrap::users::authenticate_user(&members, username, password) {
            Some(user) if users_dir.is_some() => PairingProof::Member(user.id.clone()),
            Some(_) => return reject(&mut sink, "this hub doesn't host other people — sign in with the pairing key").await,
            // A device coming back with its token may still send what it paired with; the token decides.
            None if device_token.is_some() => PairingProof::Nothing,
            None => {
                tracing::warn!(%device_id, %peer, "wrong username or password");
                tokio::time::sleep(crate::settings::WRONG_KEY_DELAY).await;
                return reject(&mut sink, "wrong username or password").await;
            }
        },
        None if pairing_key_ok => PairingProof::PairingKey,
        // P36: not the pairing key, so maybe an invite's code; the registry decides, and a wrong one is turned away
        // there like any wrong key.
        None if !provided_key.is_empty() => PairingProof::Invite(provided_key.clone()),
        None => PairingProof::Nothing,
        }
    };
    // Only a sign-in with the password (not a token that came with a stale one) can open a
    // member's data key below.
    let signed_in_member = match &proof {
        PairingProof::Member(id) => Some(id.clone()),
        _ => None,
    };
    let store = PairingStore::new(devices_path.as_ref().clone()).with_open_key_pairing(pairing_key.open_pairing());
    let (issued_token, owner) = match store.authenticate_as(&device_id, &device_name, device_token.as_deref(), proof) {
        Ok(Ok(outcome)) => {
            attempts.forgive(peer.ip());
            (outcome.issued_token, outcome.user)
        }
        Ok(Err(rejection)) => {
            tracing::warn!(%device_id, %peer, "rejected Hello: {rejection}");
            // P142: a wrong pairing key, invite or token waits like every other wrong key, so guessing one is slow. A revoked
            // device isn't a guess, so it hears back at once.
            if rejection == crate::device_registry::AuthRejection::InvalidCredentials {
                tokio::time::sleep(crate::settings::WRONG_KEY_DELAY).await;
            }
            return reject(&mut sink, &rejection.to_string()).await;
        }
        Err(err) => {
            tracing::error!(%device_id, "failed to read the pairing registry: {err:#}");
            return reject(&mut sink, "server could not check this device's pairing").await;
        }
    };
    // P84 slice 4: signing in with the password is the one moment the hub can open the member's
    // data key, so it happens here, before their connection gets a vault. A member from before
    // gets a key now (and their recovery code, sent below).
    let mut recovery_code_to_show = None;
    if let (Some(id), Some(users_dir), Some((_, password))) = (&signed_in_member, users_dir.as_deref(), &credentials) {
        let dirs = DataDirs { users_dir, conversations_root: &conversations_dir };
        match open_member_data_at_sign_in(settings.as_deref(), &settings_lock, dirs, id, password, can_show_recovery_code).await {
            Ok(code) => recovery_code_to_show = code,
            Err(err) => tracing::error!(member = %id, "couldn't open the member's data at sign-in: {err:#}"),
        }
        // A key may have just been created: show them the file as it is now.
        if let Some(host) = settings.as_deref() {
            if let Ok(config) = load_config_from_path(&host.config_path(), false) {
                members = config.users;
            }
        }
    }
    // Whether the workspace has the assistant learning from conversations (P104), for the member's own switch.
    let workspace_learning = settings
        .as_deref()
        .and_then(|host| load_config_from_path(&host.config_path(), false).ok())
        .is_some_and(|config| config.learning.enabled);
    // The workspace's recovery policy (parte B), for the member to read as they sign in.
    let workspace_recovery = settings
        .as_deref()
        .and_then(|host| load_config_from_path(&host.config_path(), false).ok())
        .map(|config| warden_bootstrap::users::workspace_policy(&config))
        .unwrap_or_default();
    // Who this connection speaks for. A member's device whose member is gone is turned away.
    let (person, mut must_change_password, user) = match (&owner, users_dir.as_deref()) {
        (None, _) => (Person::Root, false, None),
        (Some(id), Some(users_dir)) => match members.iter().find(|u| &u.id == id) {
            Some(member) => {
                let space = MemberSpace::new(member, users_dir, &conversations_dir, &member_vaults);
                // Encrypted, and the hub doesn't hold the key (it restarted): they have to sign in.
                let locked = matches!(warden_bootstrap::member_crypto::dir_state(&users_dir.join(&member.id)), warden_bootstrap::member_crypto::DirState::Locked);
                (Person::Member(space), member.must_change_password, Some(warden_server_protocol::protocol::UserInfoDto { locked, recovery_policy: workspace_recovery.as_str().to_string(), learning_enabled: workspace_learning, ..user_info(member, &[], workspace_recovery) }))
            }
            None => return reject(&mut sink, "this person is no longer part of the workspace").await,
        },
        (Some(_), None) => return reject(&mut sink, "this hub doesn't host other people any more").await,
    };

    match &person {
        Person::Root => tracing::info!(%device_name, %device_id, %peer, "device connected"),
        Person::Member(member) => tracing::info!(%device_name, %device_id, %peer, member = %member.id, "device connected"),
    }

    // Every person's conversations, for `RequestUsage`'s hub-wide totals.
    let conversations_root = conversations_dir.clone();
    // P84: a person's conversations, shared by all their devices; the scheduled tasks' (P92) only
    // for the root, who owns them.
    let conversation_dirs = Arc::new(match &person {
        Person::Root => ConversationDirs {
            device: warden_bootstrap::users::root_conversations_dir(&conversations_root),
            tasks: tasks_dir.as_deref().cloned(),
        },
        Person::Member(member) => ConversationDirs { device: member.conversations.clone(), tasks: None },
    });
    let conversations_dir = Arc::new(conversation_dirs.device.clone());
    let mut member = match &person {
        Person::Member(member) => Some(member.clone()),
        Person::Root => None,
    };
    // Where this hub keeps people's data, to open a member's after they change their password.
    let data_dirs: Option<(PathBuf, PathBuf)> = users_dir.as_deref().map(|dir| (dir.clone(), conversations_root.as_ref().clone()));

    send(&mut sink, &ServerMessage::HelloAck {
        server_name: server_name.to_string(),
        device_token: issued_token,
        user,
    })
    .await?;
    // P84 slice 4: this sign-in turned encryption on for a member from before — the code is shown
    // once, and the client has to make them write it down.
    if let Some(code) = recovery_code_to_show {
        send(&mut sink, &ServerMessage::RecoveryCode { request_id: 0, code }).await?;
    }

    // From here on, outgoing messages go through a channel to a dedicated writer task instead of
    // straight to `sink` — a `Chat` message can take a long time (real model latency, 10s-70s+
    // observed with Gemini), and this reader loop must keep servicing `Ping` frames the whole
    // time or the client's heartbeat wrongly concludes the connection is dead (it treats an
    // unanswered ping past the next ~30s interval as a drop). Handling `Chat` in its own spawned
    // task, writing back through this channel, keeps the reader loop free to answer `Ping`
    // immediately regardless of how long any in-flight `Chat` call takes.
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMessage>();
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if send(&mut sink, &msg).await.is_err() {
                break;
            }
            // P36: an `AuthError` after the handshake only ever means "revoked" — close right
            // behind it instead of leaving the socket open until every sender is gone.
            if let ServerMessage::AuthError { reason } = msg {
                let _ = sink.send(Message::Close(Some(CloseFrame { code: CloseCode::Policy, reason: reason.into() }))).await;
                break;
            }
        }
    });

    // P92: a task that ran changed a conversation every device lists. Through a weak sender, so this
    // forwarder never keeps the writer alive; aborted when the connection ends.
    let mut hub_changes = changes.subscribe();
    // P84: those are the root's tasks; a member never hears about them.
    let hears_task_changes = member.is_none();
    let weak_tx = tx.downgrade();
    let _forward_changes = AbortOnDrop(tokio::spawn(async move {
        loop {
            match hub_changes.recv().await {
                Ok(_) if !hears_task_changes => continue,
                Ok(conversation_id) => {
                    let Some(tx) = weak_tx.upgrade() else { break };
                    let _ = tx.send(ServerMessage::ConversationsChanged { conversation_id });
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }));

    // P120: the owner changed this member's access to the organization: they hear it at once, on every device of theirs. A member who
    // is not the one named, and the owner, hear nothing.
    let mut org_access = org_access_changes.subscribe();
    let org_member = member.as_ref().map(|m| m.id.clone());
    let weak_tx = tx.downgrade();
    let _forward_org_access = AbortOnDrop(tokio::spawn(async move {
        loop {
            match org_access.recv().await {
                Ok((who, access)) => {
                    if org_member.as_deref() != Some(who.as_str()) {
                        continue;
                    }
                    let Some(tx) = weak_tx.upgrade() else { break };
                    let _ = tx.send(ServerMessage::OrgAccessChanged { access });
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }));

    // Phase 9.3: every connected device is a valid routing target for `CallDeviceTool`, whether or
    // not it advertised any `Hello.tools` — registered before the loop starts so a routed call
    // arriving right after this device's own Hello can never race the registration.
    let tool_channel = RemoteToolChannel::new(tx.clone());
    // The ordinary turns this connection is running, by conversation, for the Stop button. Per connection, so a person can only stop their own.
    let plain_stops: Arc<Mutex<HashMap<String, tokio_util::sync::CancellationToken>>> = Arc::default();
    devices.lock().unwrap().insert(device_id.clone(), tool_channel.clone());
    // P93: a node lends its shell, files, MCP tools and models to the hub's agents over this connection.
    let node_models = node_offer.as_ref().map(|_| ModelChannel::new(&tx));
    if let (Some(offer), Some(models)) = (node_offer, &node_models) {
        tracing::info!(%device_name, %device_id, "device is a node offering {}", describe_offer(&offer));
        nodes.connect(&device_id, ConnectedNode { name: device_name.clone(), offer, channel: tool_channel.clone(), models: models.clone() });
        refresh_node_mcp_tools(&shared_orchestrator, node_tools.as_ref());
    }

    // Phase 7.4: a client that advertised tools in Hello gets its own Orchestrator (cheap clone —
    // Orchestrator is Arc-backed) with a RemoteTool proxy per advertised spec, so the model can
    // invoke a capability that only exists on *this* device (mobile's file access, to start). A
    // client with nothing to advertise (tools empty) just reuses the shared, server-wide instance.
    // Name collisions are handled in `ConnectionOrchestrator::with_device_tools` (P42).
    //
    // P78: the hub's orchestrator can be swapped by a settings save, so this is rebuilt whenever the
    // shared one changes (see `ConnectionOrchestrator`).
    let mut orchestrator = ConnectionOrchestrator::new(shared_orchestrator.clone(), tools, tool_hints, tool_channel.clone(), device_id.clone());
    // P46: approvals for this device's turns come back on this connection.
    let approver = WsApprover::new(tx.clone());
    // P122: what the person said "always" to, per conversation and agent. Kept in this device's file when the config lets it (and then
    // a reconnect finds it); otherwise only for as long as this connection lasts.
    let grants = grant_registry.book_for(&device_id);

    // P36: `revoke` must also end a connection that's already open — it happens in another
    // process (`warden-server devices revoke`, the desktop's Workspace screen), so the only signal
    // is the registry file itself, re-checked on a timer.
    let mut revocation_check = tokio::time::interval(revocation_check_interval);
    revocation_check.tick().await;
    loop {
        let frame = tokio::select! {
            frame = stream.next() => frame,
            _ = revocation_check.tick() => {
                if matches!(store.status(&device_id), Ok(Some(PairingStatus::Revoked))) {
                    tracing::warn!(%device_id, "device was revoked, closing its connection");
                    let _ = tx.send(ServerMessage::AuthError { reason: AuthRejection::Revoked.to_string() });
                    break;
                }
                continue;
            }
        };
        let Some(frame) = frame else { break };
        // The pairing key can be changed while this connection is open (P36 c): each message is held to the key of the moment, so an
        // old one stops opening the administration the very next time it is sent.
        let auth_key = pairing_key.current();
        // A read error (the peer vanished without closing, e.g. a node that lost power) ends the
        // connection like a close does: the cleanup after the loop must still run, or calls waiting
        // on this device would sit out their whole timeout.
        let frame = match frame {
            Ok(frame) => frame,
            Err(err) => {
                tracing::warn!(%device_id, "connection broke: {err}");
                break;
            }
        };
        match frame {
            // Anything a device says means the hub is in use.
            Message::Text(text) => match {
                activity.touch();
                let parsed = serde_json::from_str::<ClientMessage>(&text);
                // P142: the owner's administration asks for the pairing key on every message, which makes each one a chance
                // to guess it. Counted here, before any handler waits, so a burst of guesses can't all get through.
                if let (Ok(message), None) = (&parsed, &member) {
                    if let Some(reply) = spend_admin_attempt(&attempts, peer.ip(), &auth_key, message) {
                        let _ = tx.send(reply);
                        continue;
                    }
                }
                parsed
            } {
                // P84: a member on a provisional password may only change it; a member never
                // reaches the hub's administration.
                Ok(message) if must_change_password && password_gate(&message).is_some() => {
                    if let Some(reply) = password_gate(&message) {
                        let _ = tx.send(reply);
                    }
                }
                Ok(message) if member.is_some() && member_refusal(&message).is_some() => {
                    if let Some(reply) = member_refusal(&message) {
                        let _ = tx.send(reply);
                    }
                }
                Ok(ClientMessage::ChangePassword { request_id, old_password, new_password, recovery_code }) => {
                    match &member {
                        None => {
                            let _ = tx.send(ServerMessage::UserError { request_id, message: "the workspace's owner signs in with the pairing key, which has no password to change".into(), auth_rejected: false });
                        }
                        Some(current) => {
                            let dirs = data_dirs.as_ref().map(|(users_dir, conversations_root)| DataDirs { users_dir, conversations_root });
                            let reply = handle_change_password(settings.as_deref(), &settings_lock, dirs, &current.id, request_id, &old_password, &new_password, recovery_code.as_deref(), can_show_recovery_code).await;
                            if matches!(reply, ServerMessage::PasswordChanged { .. }) {
                                must_change_password = false;
                                // Their data key may have just been created or opened: from now on the
                                // connection's vault is the encrypted one, not the plain one it began with.
                                if let Some((users_dir, conversations_root)) = &data_dirs {
                                    member = Some(current.reopened(users_dir, conversations_root, &member_vaults));
                                }
                            }
                            let _ = tx.send(reply);
                        }
                    }
                }
                Ok(ClientMessage::RegenerateRecoveryCode { request_id, password }) => match &member {
                    None => {
                        let _ = tx.send(ServerMessage::UserError { request_id, message: "only a member has a recovery code — the owner's data isn't encrypted this way".into(), auth_rejected: false });
                    }
                    Some(member) => {
                        let _ = tx.send(handle_regenerate_recovery_code(settings.as_deref(), &settings_lock, &member.id, request_id, &password).await);
                    }
                },
                Ok(ClientMessage::AcceptRecoveryPolicy { request_id, password }) => match &member {
                    None => {
                        let _ = tx.send(ServerMessage::UserError { request_id, message: "the owner's data has no recovery policy to accept".into(), auth_rejected: false });
                    }
                    Some(current) => {
                        let reply = handle_accept_recovery_policy(settings.as_deref(), &settings_lock, &current.id, request_id, &password, can_show_recovery_code).await;
                        let _ = tx.send(reply);
                    }
                },
                Ok(ClientMessage::AckRecoveryNotices { request_id }) => match &member {
                    None => {
                        let _ = tx.send(ServerMessage::RecoveryNoticesAcked { request_id });
                    }
                    Some(current) => {
                        let _ = tx.send(handle_ack_recovery_notices(settings.as_deref(), &settings_lock, &current.id, request_id).await);
                    }
                },
                Ok(ClientMessage::SetLearning { request_id, enabled }) => match &member {
                    None => {
                        let _ = tx.send(ServerMessage::UserError { request_id, message: "the owner turns learning on or off in the workspace's [learning] settings".to_string(), auth_rejected: false });
                    }
                    Some(current) => {
                        let _ = tx.send(handle_set_learning(settings.as_deref(), &settings_lock, &current.id, request_id, enabled).await);
                    }
                },
                Ok(ClientMessage::SetRecoveryPolicy { request_id, pairing_key, policy, new_key }) => {
                    let (settings, lock, auth_key, reply_tx) = (settings.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    tokio::spawn(async move {
                        let reply = handle_set_recovery_policy(settings.as_deref(), &lock, &auth_key, request_id, &pairing_key, &policy, new_key).await;
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::RecoverMember { request_id, pairing_key, id, recovery_key, code }) => {
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::Recover { id, recovery_key, code });
                }
                Ok(ClientMessage::RestoreUser { request_id, pairing_key, id }) => {
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::Restore { id });
                }
                Ok(ClientMessage::CreateInvite { request_id, pairing_key, id }) => {
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::Invite { id });
                }
                Ok(ClientMessage::UnlinkTruthId { request_id, pairing_key, id }) => {
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::UnlinkTruthId { id });
                }
                Ok(ClientMessage::RedeemInvite { request_id, code, username }) => match &member {
                    None => {
                        let _ = tx.send(ServerMessage::UserError { request_id, message: "the owner has no invite to use".into(), auth_rejected: false });
                    }
                    Some(current) => {
                        let (settings, lock, reply_tx, id) = (settings.clone(), settings_lock.clone(), tx.clone(), current.id.clone());
                        tokio::spawn(async move {
                            let _ = reply_tx.send(handle_redeem_invite(settings.as_deref(), &lock, &id, request_id, &code, &username).await);
                        });
                    }
                },
                Ok(ClientMessage::ListUsers { request_id }) => {
                    let _ = tx.send(handle_list_users(settings.as_deref(), request_id));
                }
                Ok(ClientMessage::SaveUser { request_id, pairing_key, id, name, is_new }) => {
                    let change = if is_new { UserChange::Create { id, name } } else { UserChange::Rename { id, name } };
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, change);
                }
                Ok(ClientMessage::ResetPassword { request_id, pairing_key, id }) => {
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::ResetPassword { id });
                }
                Ok(ClientMessage::RemoveUser { request_id, pairing_key, id }) => {
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::Remove { id });
                }
                Ok(ClientMessage::ListBotPairings { request_id }) => {
                    let _ = tx.send(handle_list_bot_pairings(settings.as_deref(), request_id));
                }
                Ok(ClientMessage::ResolveBotPairing { request_id, pairing_key, code, approve, member: as_member }) => {
                    let (settings, lock, auth_key, reply_tx) = (settings.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    tokio::spawn(async move {
                        let reply = handle_resolve_bot_pairing(settings.as_deref(), &lock, &auth_key, request_id, &pairing_key, &code, approve, as_member.as_deref()).await;
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::TestProvider { request_id, pairing_key, provider }) => {
                    // A call to the provider can take seconds: off the reader loop, and not under the settings lock.
                    let (settings, lock, auth_key, reply_tx) = (settings.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    tokio::spawn(async move {
                        let reply = handle_test_provider(settings.as_deref(), &lock, &auth_key, secure, request_id, &pairing_key, provider).await;
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::ListSpaces { request_id }) => {
                    let _ = tx.send(handle_list_spaces(settings.as_deref(), member.as_ref().map(|m| m.id.as_str()), request_id));
                }
                Ok(message @ (ClientMessage::SaveSpace { .. } | ClientMessage::DeleteSpace { .. })) => {
                    let (settings, lock, auth_key, reply_tx) = (settings.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    tokio::spawn(async move {
                        let (request_id, pairing_key, change) = match message {
                            ClientMessage::SaveSpace { request_id, pairing_key, original_id, space } => (request_id, pairing_key, SpaceChange::Save { original_id, space }),
                            ClientMessage::DeleteSpace { request_id, pairing_key, id } => (request_id, pairing_key, SpaceChange::Delete { id }),
                            _ => return,
                        };
                        let reply = handle_space_change(settings.as_deref(), &lock, &auth_key, request_id, &pairing_key, change).await;
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::SetUserTools { request_id, pairing_key, id, tools }) => {
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::SetTools { id, tools });
                }
                Ok(ClientMessage::SetUserOrgAccess { request_id, pairing_key, id, access }) => {
                    // The member hears the new level on every open connection of theirs, once it is saved (P120).
                    let (settings, lock, auth_key, reply_tx, data_dirs, announce) = (settings.clone(), settings_lock.clone(), auth_key.clone(), tx.clone(), data_dirs.clone(), org_access_changes.clone());
                    let pairing = PairingStore::new(devices_path.as_ref().clone());
                    let keys = api_keys.as_deref().map(|path| ApiKeyStore::new(path.clone()));
                    tokio::spawn(async move {
                        let dirs = data_dirs.as_ref().map(|(users_dir, conversations_root)| DataDirs { users_dir, conversations_root });
                        let level = warden_bootstrap::users::OrgAccess::parse(&access);
                        let change = UserChange::SetOrgAccess { id: id.clone(), access };
                        let reply = handle_user_change(settings.as_deref(), &pairing, keys.as_ref(), &lock, &auth_key, request_id, &pairing_key, dirs, change).await;
                        if let (Some(level), false) = (level, matches!(reply, ServerMessage::UserError { .. })) {
                            let _ = announce.send((id, level.as_str().to_string()));
                        }
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::SetUserWorkdirs { request_id, pairing_key, id, workdirs, node_workdirs }) => {
                    let node_workdirs = node_workdirs.into_iter().map(|f| warden_bootstrap::users::NodeFolder { node: f.node, path: f.path }).collect();
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::SetWorkdirs { id, workdirs, node_workdirs });
                }
                Ok(ClientMessage::SetUserModels { request_id, pairing_key, id, models }) => {
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::SetModels { id, models });
                }
                Ok(ClientMessage::SetUserLearningProvider { request_id, pairing_key, id, provider }) => {
                    spawn_user_change(&settings, &devices_path, &api_keys, &settings_lock, &auth_key, &data_dirs, &tx, request_id, pairing_key, UserChange::SetLearningProvider { id, provider });
                }
                Ok(message @ (ClientMessage::SaveOwnAgent { .. } | ClientMessage::DeleteOwnAgent { .. })) => {
                    let (settings, shared, lock, auth_key, reply_tx, member) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), tx.clone(), member.clone());
                    tokio::spawn(async move {
                        let reply = handle_own_agent(settings.as_deref(), &shared, &lock, &auth_key, secure, member.as_ref(), message).await;
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::Ping { nonce }) => {
                    let _ = tx.send(ServerMessage::Pong { nonce });
                }
                Ok(ClientMessage::Chat { message, conversation_id, attachments, agent_id, project_id, workdir, thread_of, replace_from }) => {
                    // P125: the message this is a thread of. Its conversation id becomes a file name, so it follows the same rules as
                    // any other id before anything reads it.
                    let thread_check = thread_of.as_ref().map_or(Ok(()), |link| {
                        resolve_conversation_id(Some(link.conversation_id.clone())).and_then(|_| if link.message_id.trim().is_empty() { Err("a thread needs the id of a message".to_string()) } else { Ok(()) })
                    });
                    // A new thread works in the project and the folder of the conversation it came from, so what the checks below look at is
                    // that conversation's, whatever the request says. A thread that already exists keeps its own.
                    let (project_id, workdir) = match (&thread_of, &thread_check) {
                        (Some(link), Ok(())) => {
                            let own_exists = resolve_conversation_id(conversation_id.clone()).ok().is_some_and(|id| warden_bootstrap::load_conversation(conversation_dirs.dir_for(&id), &id).ok().flatten().is_some());
                            let parent = (!own_exists).then(|| warden_bootstrap::load_conversation(conversation_dirs.dir_for(&link.conversation_id), &link.conversation_id).ok().flatten()).flatten();
                            match parent {
                                Some(parent) => (parent.project_id, parent.workdir),
                                None => (project_id, workdir),
                            }
                        }
                        _ => (project_id, workdir),
                    };
                    // The folder this turn runs in, when there is one: set while it is checked just below.
                    let mut effective_workdir: Option<String> = None;
                    let checked = thread_check
                        .and_then(|()| resolve_conversation_id(conversation_id.clone()))
                        .and_then(|id| validate_attachments(&attachments).map(|()| id))
                        .and_then(|id| project_id.as_deref().map_or(Ok(()), |p| warden_core::project::validate_id(p).map_err(|e| format!("{e:#}"))).map(|()| id))
                        .and_then(|id| {
                            // P102: the folder this turn will run in is the saved one of a conversation that exists, or
                            // the one named for a new one — and a project has its own instead. Checked on every turn,
                            // so a folder the owner took away from a member stops working in their old conversations.
                            let saved = warden_bootstrap::load_conversation(conversation_dirs.dir_for(&id), &id).ok().flatten();
                            let effective = match &saved {
                                Some(conversation) => conversation.workdir.clone().filter(|_| conversation.project_id.is_none()),
                                None => workdir.clone().filter(|_| project_id.is_none()),
                            };
                            effective_workdir = effective.clone();
                            match effective {
                                // A folder on a node is asked of the node, just below (it takes the network).
                                Some(folder) if warden_bootstrap::node_folder(&folder).is_some() => Ok(id),
                                Some(folder) => crate::folders::check_workdir(workdir_roots(member.as_ref(), settings.as_deref()).as_deref(), &folder).map(|()| id),
                                None => Ok(id),
                            }
                        });
                    let checked = match (checked, effective_workdir.as_deref().and_then(warden_bootstrap::node_folder)) {
                        (Ok(id), Some((node, path))) => {
                            let entries = node_workdirs(member.as_ref(), settings.as_deref());
                            crate::folders::check_node_folder(node_tools.as_ref(), entries.as_deref(), node, path).await.map(|()| id)
                        }
                        (checked, _) => checked,
                    };
                    let conversation_id = match checked {
                        Ok(id) => id,
                        Err(message) => {
                            let _ = tx.send(ServerMessage::ChatError { message, conversation_id, spend_limit_id: None, top_up: false });
                            continue;
                        }
                    };
                    // Spending limits (P4) are counted per connected device.
                    let base = orchestrator.current().with_spend_context(SpendContext::new("server").with_user(device_id.clone()));
                    let viewer = member.as_ref().map(|m| m.id.clone());
                    let (orchestrator, persona) = match &agent_id {
                        None => (base, None),
                        Some(id) => match scope_chat_agent(&base, settings.as_deref(), id, viewer.as_deref(), &conversations_dir, &tx) {
                            Ok((scoped, persona)) => (scoped, Some(persona)),
                            Err(message) => {
                                let _ = tx.send(ServerMessage::ChatError { message, conversation_id: Some(conversation_id), spend_limit_id: None, top_up: false });
                                continue;
                            }
                        },
                    };
                    // P84: a member's turn runs in their own space, with the tools the owner allows them —
                    // read fresh, so a change the owner just made counts. It gets no approver: a
                    // member can't say yes to going past the limit the owner set for them, nor to a
                    // tool that waits for the owner's yes, so both simply stop.
                    let orchestrator = match &member {
                        Some(member) => {
                            let config = settings.as_deref().and_then(|host| load_config_from_path(&host.config_path(), false).ok()).unwrap_or_default();
                            let tools = tools_for(&orchestrator, &config, &member.id);
                            mount_member_spaces(member, &config, orchestrator.vault().root(), &space_vaults);
                            member_orchestrator(&orchestrator, member, &tools, "server", &format!("user-{}", member.id))
                        }
                        // `manage_agents`, SSH hosts and spending limits that need a yes ask this device.
                        // P104: `search_history` reads the owner's conversations, the ones this hub keeps for them.
                        None => orchestrator.with_conversations_dir(&conversation_dirs.device).with_approver(Arc::new(warden_core::autonomy::RememberingApprover::new(Arc::new(approver.clone()), grants.of(&conversation_id, agent_id.as_deref())))),
                    };
                    // P102 slice 2: a conversation that works in a folder on a node reads, writes and runs there. Set up
                    // here because the node tools are the hub's; a member has nobody to ask, so for them a command that
                    // needs a yes is refused.
                    let orchestrator = match (effective_workdir.as_deref().and_then(warden_bootstrap::node_folder), &node_tools) {
                        (Some((node, path)), Some(factory)) => {
                            let asks: Option<Arc<dyn warden_core::tool::Approver>> = member.is_none().then(|| Arc::new(approver.clone()) as Arc<dyn warden_core::tool::Approver>);
                            factory.scope_folder(&orchestrator, node, path, agent_id.as_deref(), asks)
                        }
                        _ => orchestrator,
                    };
                    // A task's conversation (P92) lives with the tasks; the person can go on talking in it.
                    let conversations_dir = conversation_dirs.dir_for(&conversation_id).to_path_buf();
                    // P103 b: a code project's conversation is a task for the code engine, not a turn of the Warden's own.
                    // Only the owner has them: a member's project folder would be a path on the owner's machine.
                    let projects = ProjectStore::new(orchestrator.vault().clone());
                    let code = match (&member, code_project(&projects, &conversations_dir, &conversation_id, project_id.as_deref())) {
                        (None, Ok(Some(project))) => Some(project),
                        _ => None,
                    };
                    if code.is_some() && thread_of.is_some() {
                        // The context of a code project's conversation is the engine's session, not its messages: a thread has nothing to take it from.
                        let message = "threads aren't available in a code project's conversations".to_string();
                        let _ = tx.send(ServerMessage::ChatError { message, conversation_id: Some(conversation_id), spend_limit_id: None, top_up: false });
                        continue;
                    }
                    if code.is_some() && replace_from.is_some() {
                        // The same reason: the engine's session can't be rewound to an earlier message.
                        let message = "a code project's conversation can't be redone from a message".to_string();
                        let _ = tx.send(ServerMessage::ChatError { message, conversation_id: Some(conversation_id), spend_limit_id: None, top_up: false });
                        continue;
                    }
                    if let Some(project) = code {
                        let Some(engine) = code_engine.clone() else {
                            let message = "this hub has no code engine, so this project's conversations can't run here".to_string();
                            let _ = tx.send(ServerMessage::ChatError { message, conversation_id: Some(conversation_id), spend_limit_id: None, top_up: false });
                            continue;
                        };
                        let (reply_tx, turns, approver) = (tx.clone(), code_turns.clone(), Arc::new(approver.clone()));
                        // Taken before the spawn, so there is no moment when the turn exists and `/status` says nothing runs.
                        let busy = activity.begin();
                        tokio::spawn(async move {
                            let _busy = busy;
                            let running = turns.hold(&conversation_id, project.workdir.as_deref().unwrap_or_default());
                            let (events_tx, events_turns, events_id) = (reply_tx.clone(), turns.clone(), conversation_id.clone());
                            let mut on_event = move |event: CodeEvent| match event {
                                CodeEvent::Session(session) => events_turns.set_session(&events_id, session),
                                other => {
                                    if let Some(event) = ChatEventDto::from_code(other) {
                                        let _ = events_tx.send(ServerMessage::ChatEvent { conversation_id: events_id.clone(), event });
                                    }
                                }
                            };
                            let seed = title_seed(&message, &attachments);
                            let mode = turns.modes().subscribe(&conversation_id);
                            let turn = CodeTurn { engine: engine.as_ref(), project: &project, conversations_dir: &conversations_dir, conversation_id: &conversation_id, title_seed: &seed, user_input: &message, attachments, mode };
                            let result = turn.run(Some(approver), &mut on_event).await;
                            drop(running);
                            let reply = match result {
                                Ok(outcome) => ServerMessage::ChatResponse { content: outcome.content, usage: None, attachments: Vec::new(), conversation_id: Some(conversation_id), fallbacks: Vec::new() },
                                Err(err) => ServerMessage::ChatError { message: format!("{err:#}"), conversation_id: Some(conversation_id), spend_limit_id: None, top_up: false },
                            };
                            let _ = reply_tx.send(reply);
                        });
                        continue;
                    }
                    let reply_tx = tx.clone();
                    let is_member = member.is_some();
                    let learning_settings = settings.clone();
                    let learn_member = member.as_ref().map(|m| m.id.clone());
                    let thread = thread_of.map(|link| warden_bootstrap::ThreadParent { conversation_id: link.conversation_id, message_id: link.message_id });
                    let busy = activity.begin();
                    let stop = tokio_util::sync::CancellationToken::new();
                    plain_stops.lock().unwrap_or_else(|e| e.into_inner()).insert(conversation_id.clone(), stop.clone());
                    let (orchestrator, stops) = (orchestrator.with_stop(stop), plain_stops.clone());
                    tokio::spawn(async move {
                        let _busy = busy;
                        let learn_id = conversation_id.clone();
                        let agent = agent_id.as_deref().zip(persona.as_deref()).map(|(id, persona)| TurnAgent { id, persona });
                        // P124: what a tool says about its work while it runs (a `code_task` editing and running commands) is shown live,
                        // and so are the model's own words as it writes them (P157). The answer that ends the turn has the whole text.
                        let (events_tx, events_id) = (reply_tx.clone(), conversation_id.clone());
                        let mut feed = LiveFeed::new();
                        let on_event = move |event: &warden_core::model::StreamEvent| {
                            for event in feed.on_event(event) {
                                let _ = events_tx.send(ServerMessage::ChatEvent { conversation_id: events_id.clone(), event });
                            }
                        };
                        let result = warden_bootstrap::handle_agent_turn_in_with(
                            &orchestrator,
                            &conversations_dir,
                            &conversation_id,
                            &title_seed(&message, &attachments),
                            &message,
                            attachments,
                            agent,
                            project_id.as_deref(),
                            workdir.as_deref(),
                            thread.as_ref(),
                            replace_from.as_deref(),
                            on_event,
                        )
                        .await;
                        stops.lock().unwrap_or_else(|e| e.into_inner()).remove(&learn_id);
                        let mut stopped = false;
                        let reply = match result {
                            Ok(outcome) => {
                                stopped = outcome.stopped;
                                ServerMessage::ChatResponse {
                                    content: outcome.content,
                                    usage: outcome.usage,
                                    attachments: outcome.attachments,
                                    conversation_id: Some(conversation_id),
                                    fallbacks: outcome.fallbacks.into_iter().map(Into::into).collect(),
                                }
                            }
                            // A member can't allow more, so the pause tells them to ask, with nothing to extend.
                            Err(err) => match is_member.then(|| member_limit_message(&err)).flatten() {
                                Some(message) => ServerMessage::ChatError { message, conversation_id: Some(conversation_id), spend_limit_id: None, top_up: false },
                                // The hosted gateway has no credit left: a plain "top up" instead of the provider's raw 402 text.
                                None => {
                                    let out_of_credits = warden_core::model::out_of_credits_message(&err);
                                    ServerMessage::ChatError {
                                        message: out_of_credits.map_or_else(|| format!("{err:#}"), str::to_string),
                                        conversation_id: Some(conversation_id),
                                        spend_limit_id: spend_limit_id(&err),
                                        top_up: out_of_credits.is_some(),
                                    }
                                }
                            },
                        };
                        let answered = matches!(reply, ServerMessage::ChatResponse { .. });
                        let _ = reply_tx.send(reply);
                        // P104: once the person has their answer, the assistant may look for something to learn from it. Not from one
                        // they cut short.
                        if answered && !stopped {
                            learn_after_turn(&orchestrator, learning_settings.as_deref(), &conversations_dir, &learn_id, agent_id.as_deref(), learn_member.as_deref()).await;
                        }
                    });
                }
                Ok(ClientMessage::ResolveApproval { approval_id, approved, always }) => {
                    approver.resolve_always(approval_id, approved, always);
                }
                // P103 b: stops a code task, or an ordinary turn (P157). A code task is never a member's to stop: the tasks are the owner's,
                // and a conversation id is all it takes to name one.
                Ok(ClientMessage::CancelTurn { conversation_id }) => {
                    if let (None, Some(engine), Some((workdir, session))) = (&member, code_engine.clone(), code_turns.session_of(&conversation_id)) {
                        tokio::spawn(async move {
                            let _ = engine.abort(&workdir, &session).await;
                        });
                    }
                    // An ordinary turn of this connection ends where it is, with what the model had written (P157). Anyone can stop theirs:
                    // the map is this connection's, so a conversation id names only their own.
                    if let Some(stop) = plain_stops.lock().unwrap_or_else(|e| e.into_inner()).get(&conversation_id) {
                        stop.cancel();
                    }
                }
                // P103 b: how much a code conversation asks, changeable while its task runs. Also the owner's alone.
                Ok(ClientMessage::SetCodeMode { conversation_id, mode }) => {
                    if member.is_none() {
                        code_turns.modes().set(&conversation_id, CodeMode::parse(&mode));
                    }
                }
                Ok(ClientMessage::ToolCallResult { call_id, result }) => {
                    tool_channel.resolve(call_id, Ok(result));
                }
                Ok(ClientMessage::ToolCallError { call_id, message }) => {
                    tool_channel.resolve(call_id, Err(message));
                }
                Ok(ClientMessage::CallDeviceTool { call_id, target_device_id, tool, arguments }) => {
                    let target_channel = devices.lock().unwrap().get(&target_device_id).cloned();
                    let reply_tx = tx.clone();
                    let caller_id = device_id.clone();
                    let devices_path = devices_path.clone();
                    tokio::spawn(async move {
                        let store = PairingStore::new(devices_path.as_ref().clone());
                        let reply = match check_caller_approved(&store, &caller_id) {
                            Err(message) => ServerMessage::DeviceToolError { call_id, message },
                            Ok(()) => match target_channel {
                                // "not connected" wins over "not approved" here on purpose: a
                                // device that never Hello'd can never be approved either (`approve`
                                // requires a prior `record_seen`), so leading with "not approved"
                                // for that case would send the operator chasing something they
                                // structurally cannot do anything about.
                                None => ServerMessage::DeviceToolError {
                                    call_id,
                                    message: format!("device '{target_device_id}' is not connected"),
                                },
                                Some(channel) => match check_target_approved(&store, &target_device_id) {
                                    Err(message) => ServerMessage::DeviceToolError { call_id, message },
                                    Ok(()) => match channel.call(tool, arguments, REMOTE_TOOL_TIMEOUT).await {
                                        Ok(result) => ServerMessage::DeviceToolResult { call_id, result },
                                        Err(err) => ServerMessage::DeviceToolError { call_id, message: format!("{err:#}") },
                                    },
                                },
                            },
                        };
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::FetchSkillPackage { request_id, address }) => {
                    // P160 — a small download from the Arweave gateway: spawned, so the connection is not held up by the network.
                    let reply_tx = tx.clone();
                    tokio::spawn(async move {
                        let reply = match warden_bootstrap::skill_package::fetch_skill_package(&address).await {
                            Ok(content) => ServerMessage::SkillPackageFile { request_id, content, attachments_skipped: false },
                            Err(message) => ServerMessage::SkillError { request_id, message },
                        };
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::ListCurators { request_id }) => {
                    let _ = tx.send(crate::curators::handle_list(settings.as_deref(), request_id));
                }
                Ok(ClientMessage::FetchCuratorIndex { request_id, curator }) => {
                    // A small download of the curator's index: spawned, so the connection is not held up by the network.
                    // The store is of the person asking (the same vault an install writes to), to mark the entries that update a skill they have.
                    let store = SkillStore::new(person_vault(member.as_ref(), settings.as_deref(), &orchestrator.current(), &space_vaults));
                    let (settings, reply_tx) = (settings.clone(), tx.clone());
                    tokio::spawn(async move {
                        let _ = reply_tx.send(crate::curators::handle_fetch_index(settings.as_deref(), &curator_fetcher, request_id, &curator, &store).await);
                    });
                }
                Ok(ClientMessage::FetchCuratorPackage { request_id, curator, hash }) => {
                    let (settings, reply_tx) = (settings.clone(), tx.clone());
                    tokio::spawn(async move {
                        let _ = reply_tx.send(crate::curators::handle_fetch_package(settings.as_deref(), &curator_fetcher, request_id, &curator, &hash).await);
                    });
                }
                Ok(ClientMessage::SaveCurators { request_id, pairing_key, curators }) => {
                    // Off the reader loop: a wrong key waits a second under the settings lock.
                    let (settings, shared, lock, auth_key, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(crate::settings::handle_save_curators(&access, request_id, member_id.as_deref(), &pairing_key, &curators).await);
                    });
                }
                Ok(ClientMessage::DraftSkill { request_id, description }) => {
                    // P72 — a model call (it can take a minute), so spawned like the folder reads; it spends per device, the
                    // way a `Chat` turn does, so the person's and the device's limits cover it.
                    let base = orchestrator.current().with_spend_context(SpendContext::new("server").with_user(device_id.clone()));
                    let reply_tx = tx.clone();
                    tokio::spawn(async move {
                        let _ = reply_tx.send(crate::skills::draft_skill(&base, request_id, &description).await);
                    });
                }
                Ok(
                    message @ (ClientMessage::ListSkills { .. }
                    | ClientMessage::SaveSkill { .. }
                    | ClientMessage::DeleteSkill { .. }
                    | ClientMessage::ReadSkillFile { .. }
                    | ClientMessage::SaveSkillFile { .. }
                    | ClientMessage::DeleteSkillFile { .. }
                    | ClientMessage::ListSkillCatalog { .. }
                    | ClientMessage::InstallCatalogSkill { .. }
                    | ClientMessage::ExportSkill { .. }
                    | ClientMessage::PreviewSkillPackage { .. }
                    | ClientMessage::InstallSkillPackage { .. }),
                ) => {
                    // Short local file I/O, answered inline (no spawn) — P72.
                    let vault = person_vault(member.as_ref(), settings.as_deref(), &orchestrator.current(), &space_vaults);
                    let store = SkillStore::new(vault);
                    // The keys the hub's owner trusts only matter to a package preview (P160), so the config is read just for that.
                    let trusted = match &message {
                        ClientMessage::PreviewSkillPackage { .. } => settings
                            .as_deref()
                            .and_then(|host| load_config_from_path(&host.config_path(), false).ok())
                            .map(|config| config.trusted_publishers)
                            .unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    if let Some(reply) = handle_skill_request_with(&store, &trusted, message) {
                        let _ = tx.send(reply);
                    }
                }
                Ok(message @ (ClientMessage::ListProjects { .. } | ClientMessage::SaveProject { .. } | ClientMessage::DeleteProject { .. })) => {
                    // P103 — a few small files of the person's own vault, answered inline like the skills.
                    let vault = person_vault(member.as_ref(), settings.as_deref(), &orchestrator.current(), &space_vaults);
                    let store = ProjectStore::new(vault);
                    if let Some(reply) = handle_project_request(&store, message) {
                        let _ = tx.send(reply);
                    }
                }
                Ok(ClientMessage::ListDirs { request_id, path }) => {
                    // P102 — a directory read of this machine or of a node. A member only sees what the owner allowed them.
                    // Spawned: a node answers over the network, and the reader must not wait for it.
                    let roots = workdir_roots(member.as_ref(), settings.as_deref());
                    let node_roots = node_workdirs(member.as_ref(), settings.as_deref());
                    let (reply_tx, nodes) = (tx.clone(), node_tools.clone());
                    tokio::spawn(async move {
                        let reply = crate::folders::answer_list_dirs(request_id, path.as_deref(), roots.as_deref(), node_roots.as_deref(), nodes.as_ref()).await;
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::RequestHistory { request_id, limit, conversation_id }) => {
                    // P40 — one small file read, answered inline like the skills requests. Inline
                    // also means a `Chat` sent right after this request can never land in the
                    // reply: that turn is only saved once its (spawned) model call finishes.
                    let _ = tx.send(handle_history_request(&conversation_dirs, request_id, limit, conversation_id));
                }
                Ok(ClientMessage::Transcribe { request_id, audio }) => {
                    // P78 — a Whisper call takes seconds, so it runs off the reader loop like `Chat`.
                    let transcriber = transcriber.clone();
                    let reply_tx = tx.clone();
                    tokio::spawn(async move {
                        let _ = reply_tx.send(handle_transcribe(transcriber.as_deref(), request_id, audio).await);
                    });
                }
                Ok(
                    message @ (ClientMessage::ListVaultFiles { .. }
                    | ClientMessage::ReadVaultNote { .. }
                    | ClientMessage::SaveVaultNote { .. }
                    | ClientMessage::DeleteVaultNote { .. }
                    | ClientMessage::SearchVault { .. }),
                ) => {
                    // P78 — listing and searching walk the whole vault, so this runs on the
                    // blocking pool instead of holding up this connection's reader loop.
                    let vault = person_vault(member.as_ref(), settings.as_deref(), &orchestrator.current(), &space_vaults);
                    let reply_tx = tx.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Some(reply) = handle_vault_request(&vault, message) {
                            let _ = reply_tx.send(reply);
                        }
                    });
                }
                Ok(ClientMessage::RequestUsage { request_id, tz_offset_minutes }) => {
                    // P99: a member's report holds their own folder, their own calls in the ledger and their own limits.
                    if let Some(member) = &member {
                        let (folder, person) = (member.conversations.clone(), member.id.clone());
                        let guard = orchestrator.current().spend_guard().cloned();
                        let reply_tx = tx.clone();
                        tokio::task::spawn_blocking(move || {
                            let _ = reply_tx.send(handle_member_usage_request(&folder, guard.as_deref(), &person, request_id, tz_offset_minutes));
                        });
                        continue;
                    }
                    // P78 — reads every device's conversations, so off the reader loop.
                    let root = conversations_root.clone();
                    let tasks_dir = tasks_dir.clone();
                    let pairing = PairingStore::new(devices_path.as_ref().clone());
                    let guard = orchestrator.current().spend_guard().cloned();
                    let reply_tx = tx.clone();
                    // The hosted credit (a `cloud` provider's gateway) is asked for at the same time as the folders are read, so a slow
                    // gateway holds up only its own card, never the report: a gateway that doesn't answer in 3 s just means no balance.
                    let config = settings.as_deref().and_then(|host| load_config_from_path(&host.config_path(), false).ok());
                    tokio::spawn(async move {
                        let topup_url = config.as_ref().and_then(warden_bootstrap::topup_url);
                        let credit = async {
                            match &config {
                                Some(config) => warden_bootstrap::hosted_credit(config).await,
                                None => None,
                            }
                        };
                        let report = tokio::task::spawn_blocking(move || {
                            handle_usage_request(&root, tasks_dir.as_deref().map(PathBuf::as_path), &pairing, guard.as_deref(), request_id, tz_offset_minutes)
                        });
                        let (credit, report) = tokio::join!(credit, report);
                        let reply = report.unwrap_or_else(|_| ServerMessage::UsageError { request_id, message: "the usage report failed".into() });
                        let _ = reply_tx.send(crate::usage::with_credit(reply, credit, topup_url));
                    });
                }
                Ok(ClientMessage::ExtendLimit { request_id, limit_id }) => {
                    let guard = orchestrator.current().spend_guard().cloned();
                    let reply_tx = tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = reply_tx.send(handle_extend_limit(guard.as_deref(), request_id, &limit_id));
                    });
                }
                Ok(ClientMessage::RequestSettings { request_id }) => {
                    let access = SettingsAccess { host: settings.as_deref(), shared: &shared_orchestrator, lock: &settings_lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                    let reply = handle_request_settings(&access, request_id);
                    // P84: a member only sees the agents they can pick, and their own tools.
                    let _ = tx.send(match &member {
                        Some(member) => {
                            let config = settings.as_deref().and_then(|host| load_config_from_path(&host.config_path(), false).ok()).unwrap_or_default();
                            let tools = tools_for(&orchestrator.current(), &config, &member.id);
                            member_settings_view(reply, &config, &member.id, tools)
                        }
                        None => reply,
                    });
                }
                Ok(ClientMessage::SaveSettings { request_id, pairing_key, base_version, update }) => {
                    // P78 — rebuilding the orchestrator starts MCP servers and can take seconds.
                    let settings = settings.clone();
                    let shared = shared_orchestrator.clone();
                    let lock = settings_lock.clone();
                    let auth_key = auth_key.clone();
                    let reply_tx = tx.clone();
                    let grant_registry = grant_registry.clone();
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(handle_save_settings(&access, Some(&grant_registry), request_id, &pairing_key, &base_version, *update).await);
                    });
                }
                Ok(ClientMessage::EditAgentOrg { request_id, pairing_key, edit }) => {
                    // Starts the orchestrator again, like a save: off the reader loop. A member's session is the authorization (P120): the
                    // handler reads the access the owner gave them from the config, and never takes a pairing key from them.
                    let (settings, shared, lock, auth_key, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let reply = match member_id {
                            Some(id) => handle_member_edit_agent_org(&access, request_id, &id, &edit).await,
                            None => handle_edit_agent_org(&access, request_id, &pairing_key, &edit).await,
                        };
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::ListAgentOrg { request_id }) => {
                    let (settings, shared, lock, auth_key, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(handle_list_agent_org(&access, request_id, member_id.as_deref()).await);
                    });
                }
                Ok(ClientMessage::ListTrustedPublishers { request_id }) => {
                    let (settings, shared, lock, auth_key, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(crate::settings::handle_list_trusted_publishers(&access, request_id, member_id.as_deref()).await);
                    });
                }
                Ok(ClientMessage::SaveTrustedPublishers { request_id, pairing_key, publishers }) => {
                    // Off the reader loop: a wrong key waits a second under the settings lock.
                    let (settings, shared, lock, auth_key, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(crate::settings::handle_save_trusted_publishers(&access, request_id, member_id.as_deref(), &pairing_key, &publishers).await);
                    });
                }
                Ok(ClientMessage::ListMcpLogins { request_id }) => {
                    let (settings, shared, lock, auth_key, logins, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), mcp_logins.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(crate::mcp_login::handle_list(&access, &logins, request_id, member_id.as_deref()).await);
                    });
                }
                Ok(ClientMessage::BeginMcpOauth { request_id, pairing_key, name, redirect_port }) => {
                    // Off the reader loop: a wrong key waits a second under the settings lock, and discovery goes over the network.
                    let (settings, shared, lock, auth_key, logins, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), mcp_logins.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(crate::mcp_login::handle_begin(&access, &logins, request_id, member_id.as_deref(), &pairing_key, &name, redirect_port).await);
                    });
                }
                Ok(ClientMessage::CompleteMcpOauth { request_id, flow_id, callback_url }) => {
                    let (settings, shared, lock, auth_key, logins, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), mcp_logins.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(crate::mcp_login::handle_complete(&access, &logins, request_id, member_id.as_deref(), &flow_id, &callback_url).await);
                    });
                }
                Ok(ClientMessage::ForgetMcpOauth { request_id, pairing_key, name }) => {
                    let (settings, shared, lock, auth_key, logins, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), mcp_logins.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(crate::mcp_login::handle_forget(&access, &logins, request_id, member_id.as_deref(), &pairing_key, &name).await);
                    });
                }
                Ok(ClientMessage::ListAgentCatalog { request_id }) => {
                    let (settings, shared, lock, auth_key, reply_tx) = (settings.clone(), shared_orchestrator.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    let member_id = member.as_ref().map(|m| m.id.clone());
                    tokio::spawn(async move {
                        let access = SettingsAccess { host: settings.as_deref(), shared: &shared, lock: &lock, auth_key: &auth_key, secure, allow_machine: allow_machine_settings, peer: Some(peer.ip()) };
                        let _ = reply_tx.send(crate::settings::handle_list_agent_catalog(&access, request_id, member_id.as_deref()).await);
                    });
                }
                Ok(ClientMessage::ListDevices { request_id }) => {
                    let store = PairingStore::new(devices_path.as_ref().clone());
                    let _ = tx.send(handle_list_devices(&store, &device_id, request_id));
                }
                Ok(ClientMessage::SetDeviceStatus { request_id, pairing_key, device_id: target, action }) => {
                    // Off the reader loop: a wrong key waits a second under the settings lock.
                    let store = PairingStore::new(devices_path.as_ref().clone());
                    let lock = settings_lock.clone();
                    let auth_key = auth_key.clone();
                    let you = device_id.clone();
                    let reply_tx = tx.clone();
                    tokio::spawn(async move {
                        let reply = handle_set_device_status(&store, &lock, &auth_key, &you, request_id, &pairing_key, &target, action).await;
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::CreateDeviceInvite { request_id, pairing_key: given, name, ttl_minutes }) => {
                    let store = PairingStore::new(devices_path.as_ref().clone());
                    let (lock, auth_key, reply_tx) = (settings_lock.clone(), auth_key.clone(), tx.clone());
                    tokio::spawn(async move {
                        let _ = reply_tx.send(handle_create_device_invite(&store, &lock, &auth_key, request_id, &given, &name, ttl_minutes).await);
                    });
                }
                Ok(ClientMessage::ListDeviceInvites { request_id }) => {
                    let store = PairingStore::new(devices_path.as_ref().clone());
                    let _ = tx.send(handle_list_device_invites(&store, request_id));
                }
                Ok(ClientMessage::CancelDeviceInvite { request_id, pairing_key: given, name }) => {
                    let store = PairingStore::new(devices_path.as_ref().clone());
                    let (lock, auth_key, reply_tx) = (settings_lock.clone(), auth_key.clone(), tx.clone());
                    tokio::spawn(async move {
                        let _ = reply_tx.send(handle_cancel_device_invite(&store, &lock, &auth_key, request_id, &given, &name).await);
                    });
                }
                Ok(ClientMessage::RotatePairingKey { request_id, pairing_key: given }) => {
                    let key_file = pairing_key.file_path();
                    let (lock, auth_key, reply_tx) = (settings_lock.clone(), auth_key.clone(), tx.clone());
                    tokio::spawn(async move {
                        let _ = reply_tx.send(handle_rotate_pairing_key(key_file.as_deref(), &lock, &auth_key, request_id, &given).await);
                    });
                }
                Ok(ClientMessage::ListApiKeys { request_id }) => {
                    let store = api_keys.as_deref().map(|path| ApiKeyStore::new(path.clone()));
                    let _ = tx.send(handle_list_api_keys(store.as_ref(), member.as_ref().map(|m| m.id.as_str()), request_id));
                }
                Ok(ClientMessage::CreateApiKey { request_id, pairing_key, name, agent_id }) => {
                    spawn_api_key_change(&api_keys, &settings, &settings_lock, &auth_key, member.as_ref().map(|m| m.id.clone()), &tx, request_id, pairing_key, ApiKeyChange::Create { name, agent_id });
                }
                Ok(ClientMessage::RevokeApiKey { request_id, pairing_key, id }) => {
                    spawn_api_key_change(&api_keys, &settings, &settings_lock, &auth_key, member.as_ref().map(|m| m.id.clone()), &tx, request_id, pairing_key, ApiKeyChange::Revoke { id });
                }
                Ok(ClientMessage::SetApiKeyRaw { request_id, pairing_key, id, raw }) => {
                    spawn_api_key_change(&api_keys, &settings, &settings_lock, &auth_key, member.as_ref().map(|m| m.id.clone()), &tx, request_id, pairing_key, ApiKeyChange::SetRaw { id, raw });
                }
                Ok(ClientMessage::ModelEvent { request_id, event }) => {
                    if let Some(models) = &node_models {
                        models.deliver(request_id, event);
                    }
                }
                Ok(ClientMessage::ModelDone { request_id }) => {
                    if let Some(models) = &node_models {
                        models.finish(request_id);
                    }
                }
                Ok(ClientMessage::ModelError { request_id, message, transient }) => {
                    if let Some(models) = &node_models {
                        models.fail(request_id, message, transient);
                    }
                }
                Ok(ClientMessage::ListNodes { request_id }) => {
                    let pairing = PairingStore::new(devices_path.as_ref().clone());
                    let _ = tx.send(handle_list_nodes(&nodes, &pairing, settings.as_deref(), request_id));
                }
                Ok(ClientMessage::SetNodeAccess { request_id, pairing_key, device_id: node_id, enabled, agents, require_approval }) => {
                    let (nodes, settings, lock, auth_key, reply_tx) = (nodes.clone(), settings.clone(), settings_lock.clone(), auth_key.clone(), tx.clone());
                    let pairing = PairingStore::new(devices_path.as_ref().clone());
                    tokio::spawn(async move {
                        let access = warden_bootstrap::NodeAccessConfig { id: node_id, enabled, agents, require_approval };
                        let reply = handle_set_node_access(&nodes, &pairing, settings.as_deref(), &lock, &auth_key, request_id, &pairing_key, access).await;
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::ListAgentTasks { request_id }) => {
                    let _ = tx.send(crate::agent_task_list::handle_list_agent_tasks(agent_tasks.as_deref().map(|p| p.as_path()), member.is_none(), request_id));
                }
                Ok(ClientMessage::ListGrants { request_id }) => {
                    let _ = tx.send(grant_list(&grants, request_id));
                }
                Ok(ClientMessage::RevokeGrant { request_id, conversation_id, agent_id, covers }) => {
                    grants.revoke(&conversation_id, agent_id.as_deref(), &covers);
                    let _ = tx.send(grant_list(&grants, request_id));
                }
                Ok(ClientMessage::ListActivity { request_id }) => {
                    let dirs: Vec<&Path> = std::iter::once(conversation_dirs.device.as_path()).chain(conversation_dirs.tasks.as_deref()).collect();
                    let config_path = settings.as_deref().map(|host| host.config_path());
                    let _ = tx.send(crate::activity_list::handle_list_activity(agent_tasks.as_deref().map(|p| p.as_path()), config_path.as_deref(), &dirs, member.is_none(), request_id));
                }
                Ok(ClientMessage::ListSshAudit { request_id }) => {
                    // P47 — reads a file that can be large, so off the reader loop.
                    let (path, is_owner, reply_tx) = (ssh_audit.clone(), member.is_none(), tx.clone());
                    tokio::task::spawn_blocking(move || {
                        let _ = reply_tx.send(crate::ssh_audit_list::handle_list_ssh_audit(path.as_deref().map(|p| p.as_path()), is_owner, request_id));
                    });
                }
                Ok(ClientMessage::ControlAgentTask { request_id, pairing_key, task_id, action }) => {
                    let (log, auth_key, is_owner, reply_tx) = (agent_tasks.clone(), auth_key.clone(), member.is_none(), tx.clone());
                    tokio::spawn(async move {
                        let reply = crate::agent_task_list::handle_control_agent_task(log.as_deref().map(|p| p.as_path()), is_owner, &auth_key, request_id, &pairing_key, &task_id, &action).await;
                        let _ = reply_tx.send(reply);
                    });
                }
                Ok(ClientMessage::ListTasks { request_id }) => {
                    let _ = tx.send(handle_list_tasks(tasks.as_ref(), settings.as_deref(), request_id));
                }
                Ok(ClientMessage::SaveTask { request_id, pairing_key, original_id, task }) => {
                    spawn_task_change(&tasks, &settings, &shared_orchestrator, &settings_lock, &auth_key, &tx, request_id, pairing_key, TaskChange::Save { original_id, task });
                }
                Ok(ClientMessage::SetTaskEnabled { request_id, pairing_key, id, enabled }) => {
                    spawn_task_change(&tasks, &settings, &shared_orchestrator, &settings_lock, &auth_key, &tx, request_id, pairing_key, TaskChange::SetEnabled { id, enabled });
                }
                Ok(ClientMessage::DeleteTask { request_id, pairing_key, id }) => {
                    spawn_task_change(&tasks, &settings, &shared_orchestrator, &settings_lock, &auth_key, &tx, request_id, pairing_key, TaskChange::Delete { id });
                }
                Ok(ClientMessage::RunTask { request_id, pairing_key, id }) => {
                    spawn_task_change(&tasks, &settings, &shared_orchestrator, &settings_lock, &auth_key, &tx, request_id, pairing_key, TaskChange::Run { id });
                }
                Ok(ClientMessage::ListWebhooks { request_id }) => {
                    let _ = tx.send(handle_list_webhooks(webhooks.as_ref(), settings.as_deref(), request_id));
                }
                Ok(ClientMessage::SaveWebhook { request_id, pairing_key, original_id, webhook }) => {
                    spawn_webhook_change(&webhooks, &settings, &settings_lock, &auth_key, &tx, request_id, pairing_key, WebhookChange::Save { original_id, webhook });
                }
                Ok(ClientMessage::SetWebhookEnabled { request_id, pairing_key, id, enabled }) => {
                    spawn_webhook_change(&webhooks, &settings, &settings_lock, &auth_key, &tx, request_id, pairing_key, WebhookChange::SetEnabled { id, enabled });
                }
                Ok(ClientMessage::DeleteWebhook { request_id, pairing_key, id }) => {
                    spawn_webhook_change(&webhooks, &settings, &settings_lock, &auth_key, &tx, request_id, pairing_key, WebhookChange::Delete { id });
                }
                Ok(ClientMessage::CreateWebhookCredential { request_id, pairing_key, id }) => {
                    spawn_webhook_change(&webhooks, &settings, &settings_lock, &auth_key, &tx, request_id, pairing_key, WebhookChange::CreateCredential { id });
                }
                Ok(ClientMessage::RevokeWebhookCredential { request_id, pairing_key, id }) => {
                    spawn_webhook_change(&webhooks, &settings, &settings_lock, &auth_key, &tx, request_id, pairing_key, WebhookChange::RevokeCredential { id });
                }
                Ok(ClientMessage::RequestSyncStatus { request_id }) => {
                    // Computes the pending diff over the whole vault: off the reader loop.
                    let sync = sync.clone();
                    let reply_tx = tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = reply_tx.send(handle_sync_status(sync.as_deref(), request_id));
                    });
                }
                Ok(ClientMessage::SyncAction { request_id, pairing_key, action }) => {
                    // A round or a pairing takes seconds; a wrong key waits one under the settings lock.
                    let (sync, settings, shared) = (sync.clone(), settings.clone(), shared_orchestrator.clone());
                    let (lock, auth_key) = (settings_lock.clone(), auth_key.clone());
                    let reply_tx = tx.clone();
                    tokio::spawn(async move {
                        let access = SyncAccess { runner: sync.as_deref(), lock: &lock, auth_key: &auth_key, settings: settings.as_deref(), shared: &shared };
                        let _ = reply_tx.send(handle_sync_action(&access, request_id, &pairing_key, action).await);
                    });
                }
                Ok(ClientMessage::MoveConversation { request_id, conversation_id, project_id }) => {
                    // P103 — the project has to be one of this person's own, so it is looked up in their vault.
                    let store = ProjectStore::new(person_vault(member.as_ref(), settings.as_deref(), &orchestrator.current(), &space_vaults));
                    let _ = tx.send(crate::conversations::handle_move_conversation(&conversation_dirs, request_id, conversation_id, project_id, |id| store.exists(id)));
                }
                Ok(message @ (ClientMessage::ListConversations { .. } | ClientMessage::OpenAgentChannel { .. } | ClientMessage::RenameConversation { .. } | ClientMessage::DeleteConversation { .. } | ClientMessage::SetConversationFlags { .. })) => {
                    // P78 — small file I/O, answered inline like `RequestHistory`.
                    // P124 — only the owner runs code tasks, so a member's list marks none.
                    let store = ProjectStore::new(orchestrator.current().vault().clone());
                    let is_code = member.is_none();
                    if let Some(reply) = handle_conversation_request_in(&conversation_dirs, message, |id| is_code && store.get(id).is_ok_and(|p| p.code && p.workdir.is_some())) {
                        let _ = tx.send(reply);
                    }
                }
                Ok(ClientMessage::Goodbye { reason }) => {
                    tracing::info!(%device_id, ?reason, "device said goodbye");
                    break;
                }
                Ok(ClientMessage::Hello { .. }) => {
                    tracing::debug!(%device_id, "sent a second Hello, ignoring");
                }
                Ok(ClientMessage::Discover) => {
                    tracing::debug!(%device_id, "sent Discover after Hello, ignoring");
                }
                Err(err) => {
                    tracing::warn!(%device_id, "sent an unparseable message: {err}");
                    break;
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    devices.lock().unwrap().remove(&device_id);
    if nodes.disconnect(&device_id, &tool_channel) {
        refresh_node_mcp_tools(&shared_orchestrator, node_tools.as_ref());
    }
    if let Some(models) = &node_models {
        models.close(&device_name);
    }
    // Calls still waiting on this device (a node's long command) fail now instead of at their timeout.
    tool_channel.close();
    // Nobody is left to answer: open approvals count as a no right away.
    approver.close();
    // `tool_channel`, the approver and this connection's own `Orchestrator` (its `RemoteTool`s) hold
    // `tx` clones too — dropped here so the writer task actually ends once in-flight `Chat` tasks
    // finish, instead of waiting on a sender that lives as long as this function.
    drop((tx, tool_channel, orchestrator, approver));
    writer_task.await.ok();

    Ok(())
}

/// A `Chat` turn's orchestrator speaking as the configured agent `agent_id` (P46), and its persona.
/// The config is read fresh from the hub's settings file, so an agent created or edited a moment ago
/// (web settings, `manage_agents`, the desktop) is what answers. `message_agent` writes into this
/// device's conversations and tells it through `ConversationsChanged` — through a weak sender, so an
/// agent still answering after the device left doesn't keep the connection's writer alive.
fn scope_chat_agent(
    base: &Orchestrator,
    settings: Option<&dyn SettingsHost>,
    agent_id: &str,
    viewer: Option<&str>,
    conversations_dir: &Path,
    tx: &mpsc::UnboundedSender<ServerMessage>,
) -> Result<(Orchestrator, String), String> {
    let host = settings.ok_or_else(|| "this hub has no settings file, so it has no agents".to_string())?;
    let path = host.config_path();
    let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
    // P84: only an agent this person sees — the owner their own, a member theirs and the shared ones.
    if !config.agents.iter().any(|a| a.id == agent_id && warden_bootstrap::users::agent_visible_to(a, viewer)) {
        return Err(format!("agent '{agent_id}' not found"));
    }
    let notify_tx = tx.downgrade();
    let extras = AgentExtras {
        conversations_dir: Some(conversations_dir.to_path_buf()),
        on_conversation_changed: Some(Arc::new(move |conversation_id: &str| {
            if let Some(tx) = notify_tx.upgrade() {
                let _ = tx.send(ServerMessage::ConversationsChanged { conversation_id: conversation_id.to_string() });
            }
        })),
        // A turn a person started: they read the channel themselves, and may be a member whose messages must not reach the owner's chats.
        forward_outreach: false,
    };
    let scoped = scope_to_agent(base, &config, Some(&path), agent_id, extras).ok_or_else(|| format!("agent '{agent_id}' not found"))?;
    let mut orchestrator = scoped.orchestrator;
    if let Some(provider_id) = &scoped.provider_id {
        let model = build_model_for(&config, provider_id, None).map_err(|e| format!("agent '{agent_id}' can't use its model '{provider_id}': {e:#}"))?;
        orchestrator = orchestrator.with_model(model);
    }
    Ok((orchestrator, scoped.persona))
}

/// One connection's view of the hub's orchestrator: the shared one, plus a `RemoteTool` for every
/// tool this device advertised in `Hello` (Phase 7.4). Built again only when a settings save has
/// swapped the shared orchestrator (P78), so a turn costs a pointer comparison, not a rebuild.
struct ConnectionOrchestrator {
    shared: SharedOrchestrator,
    tools: Vec<ToolSpec>,
    /// P122: what the device said about each of `tools`, by the name it advertised.
    hints: BTreeMap<String, RiskHints>,
    channel: RemoteToolChannel,
    device_id: String,
    /// The shared orchestrator this was built from, and what was built.
    built: Option<(Arc<Orchestrator>, Arc<Orchestrator>)>,
}

impl ConnectionOrchestrator {
    fn new(shared: SharedOrchestrator, tools: Vec<ToolSpec>, hints: BTreeMap<String, RiskHints>, channel: RemoteToolChannel, device_id: String) -> Self {
        Self { shared, tools, hints, channel, device_id, built: None }
    }

    fn current(&mut self) -> Arc<Orchestrator> {
        let base = self.shared.current();
        if self.tools.is_empty() {
            return base;
        }
        if let Some((from, built)) = &self.built {
            if Arc::ptr_eq(from, &base) {
                return built.clone();
            }
        }
        let built = Arc::new(self.with_device_tools(&base));
        self.built = Some((base, built.clone()));
        built
    }

    // P42: a client's advertised name can collide with the shared Orchestrator's own tools (vault,
    // shell, SSH, MCP servers) — the original real case was the phone's first `list_files`/
    // `read_file` colliding with the vault's own tools of the same name, which broke the next model
    // call with a provider-side "duplicate function" error rather than anything clear from Warden.
    // Deduped the same way `warden-bootstrap::register_mcp_tools` dedupes an MCP server's tools
    // (P46) — only renamed on a real collision, namespaced by this device's id, via the shared
    // `warden_core::tool::dedupe_tool_name`/`rename_tool`. `RemoteTool::call` sends the request
    // using its own internal spec, never what this wrapper reports, so the client is never told
    // about the rename — it keeps answering to the name it always advertised.
    fn with_device_tools(&self, base: &Orchestrator) -> Orchestrator {
        let mut per_connection = base.clone();
        for spec in &self.tools {
            let original = spec.name.clone();
            let existing: Vec<String> = per_connection.tools().iter().map(|t| t.spec().name).collect();
            let resolved = warden_core::tool::dedupe_tool_name(&existing, &self.device_id, &original);
            let remote = Arc::new(RemoteTool::new(spec.clone(), self.channel.clone(), REMOTE_TOOL_TIMEOUT).with_hints(self.hints.get(&original).copied()));
            if resolved == original {
                per_connection.register_tool(remote);
            } else {
                tracing::warn!(device_id = %self.device_id, "tool '{original}' collides with an already-registered tool — renamed to '{resolved}'");
                per_connection.register_tool(warden_core::tool::rename_tool(remote, resolved));
            }
        }
        per_connection
    }
}

/// Phase 9.3 gate on `CallDeviceTool`: the calling device must be `Approved` in the persistent
/// pairing registry — being connected and knowing the shared `auth_key` is no longer enough on
/// its own to route a call *to* someone else.
fn check_caller_approved(store: &PairingStore, caller_id: &str) -> Result<(), String> {
    match store.status(caller_id).map_err(|e| format!("failed to check pairing status: {e:#}"))? {
        Some(PairingStatus::Approved) => Ok(()),
        Some(PairingStatus::Revoked) => Err(format!("your device '{caller_id}' has been revoked and can no longer route tool calls")),
        Some(PairingStatus::Pending) | None => {
            Err(format!("your device '{caller_id}' is not approved for routing yet — ask the operator to run `warden-server devices approve {caller_id}`"))
        }
    }
}

/// Same gate as `check_caller_approved`, for the target side — only called once the target is
/// known to be connected (see the "not connected wins over not approved" note at the call site).
fn check_target_approved(store: &PairingStore, target_id: &str) -> Result<(), String> {
    match store.status(target_id).map_err(|e| format!("failed to check pairing status: {e:#}"))? {
        Some(PairingStatus::Approved) => Ok(()),
        Some(PairingStatus::Revoked) => Err(format!("device '{target_id}' has been revoked and can no longer be routed to")),
        Some(PairingStatus::Pending) | None => {
            Err(format!("device '{target_id}' is not approved for routing yet — ask the operator to run `warden-server devices approve {target_id}`"))
        }
    }
}

/// Turns a `Hello` down: `AuthError` with `reason`, then a policy close.
/// P104: after a turn was answered, asks the assistant whether it learned something worth suggesting as a skill
/// (`warden_bootstrap::learning`). Off unless `[learning] enabled`; the person's own orchestrator makes the calls,
/// so their spending limit counts. Never fails the turn: what goes wrong is only logged.
async fn learn_after_turn(orchestrator: &Orchestrator, settings: Option<&dyn SettingsHost>, conversations_dir: &Path, conversation_id: &str, agent_id: Option<&str>, member_id: Option<&str>) {
    let Some(config) = settings.and_then(|host| load_config_from_path(&host.config_path(), false).ok()) else {
        return;
    };
    // Read fresh each turn, so a member's toggle counts at their next one.
    warden_bootstrap::learning::learn_with_config("warden-server", orchestrator, &config, conversations_dir, conversation_id, agent_id, member_id).await;
}

/// Why a TruthID sign-in didn't come through.
enum TruthIdWait {
    /// Say this to the client and close.
    Refused(String),
    /// The client hung up while waiting; nothing to say.
    Gone,
}

/// Makes a challenge, hands the client its QR (`TruthIdChallenge`) and waits until the phone's answer is
/// checked (`truthid_login::handle_callback`), for as long as the answer window lasts. Returns the username
/// of the member it proved.
async fn wait_for_truthid<S: Transport>(
    sink: &mut WsSink<S>,
    stream: &mut futures_util::stream::SplitStream<WebSocketStream<S>>,
    settings: Option<&dyn SettingsHost>,
    logins: &TruthIdLogins,
) -> Result<String, TruthIdWait> {
    let public_url = settings
        .and_then(|host| load_config_from_path(&host.config_path(), false).ok())
        .and_then(|config| config.truthid_public_url)
        .map(|url| url.trim_end_matches('/').to_string());
    let Some((public_url, origin)) = public_url.as_deref().and_then(|url| truthid_login::origin_of(url).map(|origin| (url.to_string(), origin.to_string()))) else {
        return Err(TruthIdWait::Refused("signing in with a TruthID isn't set up on this hub: its owner has to set truthid_public_url to its https:// address".into()));
    };
    let now = truthid_login::now_ms();
    let challenge = warden_truthid::login::AuthChallenge::new(&origin, now);
    let nonce = challenge.nonce.clone();
    let payload = challenge.qr_payload(&format!("{public_url}{}", truthid_login::CALLBACK_PATH));
    let answer = logins.begin(challenge).map_err(|reason| TruthIdWait::Refused(reason.into()))?;
    let sent = send(sink, &ServerMessage::TruthIdChallenge { payload, expires_at_ms: now + truthid_login::QR_VALID_MS }).await;
    if sent.is_err() {
        logins.forget(&nonce);
        return Err(TruthIdWait::Gone);
    }
    let waited = tokio::time::timeout(Duration::from_millis(truthid_login::ANSWER_WINDOW_MS), async {
        tokio::pin!(answer);
        loop {
            tokio::select! {
                member = &mut answer => return Some(member),
                frame = stream.next() => match frame {
                    // The browser closed the page, or sent something that isn't for this stage.
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return None,
                    Some(Ok(_)) => continue,
                },
            }
        }
    })
    .await;
    logins.forget(&nonce);
    match waited {
        Ok(Some(Ok(member))) => Ok(member),
        // The answer came and was refused (the callback dropped its side): the log says why, the browser is told plainly.
        Ok(Some(Err(_))) => Err(TruthIdWait::Refused("that TruthID wasn't accepted: it isn't linked to anyone here, or its device isn't active".into())),
        Ok(None) => Err(TruthIdWait::Gone),
        Err(_) => Err(TruthIdWait::Refused("the TruthID login timed out — start again".into())),
    }
}

async fn reject<S: Transport>(sink: &mut WsSink<S>, reason: &str) -> anyhow::Result<()> {
    send(sink, &ServerMessage::AuthError { reason: reason.to_string() }).await?;
    sink.send(Message::Close(Some(CloseFrame { code: CloseCode::Policy, reason: reason.to_string().into() }))).await?;
    Ok(())
}

async fn send<S: Transport>(sink: &mut WsSink<S>, msg: &ServerMessage) -> anyhow::Result<()> {
    let json = serde_json::to_string(msg)?;
    sink.send(Message::Text(json.into())).await?;
    Ok(())
}

/// Resolution order: an explicit name (e.g. `--server-name`, or a value typed into the desktop's
/// embedded-server settings) > `WARDEN_SERVER_NAME` > OS hostname > a fixed literal — same
/// fallback shape `crates/warden-sync/src/pairing/join.rs::device_name()` uses, so a hub with
/// nothing configured still answers a discovery sweep with something recognizable instead of an
/// empty string. Shared by the standalone `warden-server` binary (`main.rs`) and the desktop's
/// embedded server (Phase 9.1 follow-up) so both resolve a name the same way.
pub fn resolve_server_name(explicit: Option<String>) -> String {
    explicit
        .or_else(|| std::env::var("WARDEN_SERVER_NAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "warden-server".to_string())
}

/// Every "always" this device gave (P122), as `GrantList`.
fn grant_list(book: &warden_core::autonomy::GrantBook, request_id: u64) -> ServerMessage {
    let grants = book.list().into_iter().map(|g| warden_server_protocol::protocol::GrantDto { conversation_id: g.conversation, agent_id: g.agent, covers: g.covers, last_used_ms: Some(g.last_used_ms) }).collect();
    ServerMessage::GrantList { request_id, grants, ttl_days: book.ttl_days() }
}

#[cfg(test)]
mod name_tests {
    use super::resolve_server_name;

    #[test]
    fn explicit_name_wins_over_everything() {
        assert_eq!(resolve_server_name(Some("My Hub".to_string())), "My Hub");
    }
}
