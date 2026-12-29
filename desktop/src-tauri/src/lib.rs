mod api_key_cmds;
mod arca_mode_cmds;
mod arca_pair_cmds;
mod bot_cmds;
mod approval;
mod code_cmds;
mod config_paths;
mod conversation_watch;
mod git_sync_cmds;
mod hub_cmds;
mod lend_cmds;
mod mcp_login_cmds;
mod node_cmds;
mod people_cmds;
mod projects_cmds;
mod provider_cmds;
mod qr;
mod remote_cmds;
#[cfg(test)]
mod remote_ipc_test;
mod recording;
mod server_cmds;
mod share_cmds;
mod agent_catalog_cmds;
mod skills_cmds;
mod spend_cmds;
mod ssh_cmds;
mod sync_cmds;
mod agent_task_cmds;
mod task_cmds;
mod webhook_cmds;
mod vault_cmds;
mod workspace_cmds;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{AppHandle, Emitter, State};
use warden_bootstrap::settings::{
    check_active_provider, check_agents, check_combos, check_providers, config_version, default_models_by_kind, limits_into_config, prices_into_config,
};
use warden_bootstrap::{
    aggregate_usage, build_model_for, default_config_path, scope_to_agent, AgentExtras,
    default_conversations_dir, default_limit_configs, env_switches_limits_off, load_config, load_config_from_path,
    oauth_credential_store_path, resolve_generated_path, resolve_vault_path,
    append_messages, AgentConfig, AppendOptions, ChatRole as SavedRole, ConversationMessage, ApiKeys, ComboConfig, Conversation, FileConfig, GitSyncConfig, McpServerConfig, ModelPolicyConfig, OutreachConfig,
    Overrides,
    Provider, ProviderConfig, ThreadParent, UsageSummary,
};
use warden_core::model::{Attachment, Message};
use warden_core::orchestrator::Orchestrator;
use warden_core::spend::SpendContext;
use warden_server_protocol::protocol::{LimitSettingsDto, PriceSettingsDto};

/// The file of this computer's own "always" (P122) in the `grants/` folder beside the config.
const DESKTOP_GRANTS_FILE: &str = "desktop.json";

struct AppState {
    /// Shared (`Arc`) with the embedded hub's settings host, which puts the orchestrator a web
    /// settings save builds here too (P78).
    orchestrator: Arc<Mutex<Result<Orchestrator, String>>>,
    /// Set between a `start_recording`/`stop_recording` pair (P28) — `None` otherwise.
    recording: Mutex<Option<recording::ActiveRecording>>,
    /// P37 — the vault+config sync engine (Arweave via TruthID). No `Mutex` around the engine
    /// itself: every method takes `&self` and does its own file I/O, nothing mutates in memory.
    sync: warden_sync::SyncEngine,
    /// Set by `sync_cmds::sync_push_begin`, taken by `sync_cmds::sync_push_await` — showing the
    /// QR and blocking on the TruthID phone are deliberately separate IPC calls.
    pending_push: Mutex<Option<warden_sync::push::BeginPushResult>>,
    /// A skill package waiting for the TruthID phone to pin it (P160): `skill_publish_begin` fills it, `skill_publish_await` takes it.
    pending_publish: Mutex<Option<warden_sync::publish::BeginPublish>>,
    /// The new vault key of a rotation (P-49) that the person has not confirmed: `arca_rotation_begin` fills it, `arca_rotation_confirm`
    /// takes it. The key never goes back to the screen; only its phrase goes out, once.
    pending_rotation: arca_mode_cmds::RotationSlot,
    /// Resolved once at startup, same as `sync`'s vault path below — the trusted root
    /// `open_generated_file` (P64) confines every path it's willing to open to, so a path a
    /// malicious/prompt-injected tool result claimed can never be opened outside of it.
    generated_files_root: PathBuf,
    /// Set while the desktop is embedding its own `warden-server` hub (Phase 9.1 follow-up, "virar
    /// o hub desta rede") — `None` when stopped. See `server_cmds.rs`.
    embedded_server: Mutex<Option<server_cmds::EmbeddedServerHandle>>,
    /// Actions waiting for the user's yes/no (P47 SSH, P46 `manage_agents`) — see `approval::TauriApprover`.
    approvals: Arc<approval::ApprovalBroker>,
    /// What the person said "always" to (P122), per conversation and agent, until the app closes.
    grants: warden_core::autonomy::GrantBook,
    /// P103 b — the opencode that runs a code project's conversations, started with the first one. See `code_cmds.rs`.
    code: code_cmds::CodeState,
    /// P61/P71 — the automatic vault sync: looped by `sync_cmds::spawn_auto_sync` and handed to the
    /// embedded hub, which answers the web's Sync screen with it, so the two never sync at once.
    sync_runner: Arc<warden_bootstrap::auto_sync::SyncRunner>,
    /// P97 — this computer lent to a hub as a node, while on. See `lend_cmds.rs`.
    lending: Mutex<Option<lend_cmds::LendHandle>>,
    /// P102 — the hub whose engine the native screens are using instead of this computer's, while one is picked. See
    /// `remote_cmds.rs`.
    remote: Mutex<Option<remote_cmds::RemoteSession>>,
    /// P182 — the one arca pairing that may run at a time, and the way the screen answers it. See `arca_pair_cmds.rs`.
    arca_pair: arca_pair_cmds::PairSlot,
}

/// Mirrors the frontend's `ChatRole`/`ChatMessage` (`desktop/src/types.ts`) — only the two
/// roles ever shown in the chat UI. Deliberately separate from `warden_bootstrap::Conversation`
/// (which is what actually gets persisted, see `list_conversations`/`save_conversation` below):
/// `send_message`'s `history` param only ever needs role+content, not the id/timestamps a
/// persisted message carries.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ChatRole {
    User,
    Assistant,
}

/// Mirrors the frontend's `Attachment` (`desktop/src/types.ts`) — an inline image (P28),
/// base64-encoded with no `data:...;base64,` prefix.
#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct AttachmentPayload {
    mime_type: String,
    data: String,
}

impl From<AttachmentPayload> for Attachment {
    fn from(a: AttachmentPayload) -> Self {
        Attachment { mime_type: a.mime_type, data: a.data }
    }
}

/// The inverse — media extracted from an MCP tool result (P64 frente 2) comes back from the
/// orchestrator as `Attachment` and needs to cross the IPC boundary as `AttachmentPayload`.
impl From<Attachment> for AttachmentPayload {
    fn from(a: Attachment) -> Self {
        AttachmentPayload { mime_type: a.mime_type, data: a.data }
    }
}

#[derive(Deserialize)]
struct ChatTurn {
    role: ChatRole,
    content: String,
    #[serde(default)]
    attachments: Vec<AttachmentPayload>,
}

impl From<ChatTurn> for Message {
    fn from(turn: ChatTurn) -> Self {
        match turn.role {
            ChatRole::User => Message::user_with_attachments(turn.content, turn.attachments.into_iter().map(Into::into).collect()),
            ChatRole::Assistant => Message::assistant(turn.content),
        }
    }
}

/// Extensions this build accepts for an attachment, images and PDFs — kept in sync with the file
/// dialog filter the frontend opens (`MessageInput.tsx`) and with what the hub takes
/// (`USER_ATTACHMENT_MIME_TYPES`). Anything else is rejected here rather than silently forwarded
/// to a model provider that wouldn't know what to do with it.
fn attachment_mime_type_for_extension(extension: &str) -> Option<&'static str> {
    match extension.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "pdf" => Some(warden_core::model::PDF_MIME_TYPE),
        _ => None,
    }
}

/// The biggest file `read_attachment` takes: what fits in the 12 MiB of base64 the hub allows a turn
/// (`MAX_ATTACHMENTS_BASE64_BYTES`), so a file the hub would refuse is refused here, before it is read.
const MAX_ATTACHMENT_FILE_BYTES: u64 = 9 * 1024 * 1024;

/// Reads a local image or PDF picked from the attach button's file dialog and returns it
/// base64-encoded, ready to hand back to `send_message` as an `AttachmentPayload` (P28).
#[tauri::command]
fn read_attachment(path: String) -> Result<AttachmentPayload, String> {
    let path = PathBuf::from(path);
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    let mime_type = attachment_mime_type_for_extension(extension).ok_or_else(|| "Unsupported file type".to_string())?;

    let size = std::fs::metadata(&path).map_err(|e| format!("{e:#}"))?.len();
    if size > MAX_ATTACHMENT_FILE_BYTES {
        return Err(format!("This file is {:.1} MB; the most a message can carry is {} MB", size as f64 / 1024.0 / 1024.0, MAX_ATTACHMENT_FILE_BYTES / 1024 / 1024));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("{e:#}"))?;
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);

    Ok(AttachmentPayload { mime_type: mime_type.to_string(), data })
}

/// The extensions of the text and code files that go into the message text (P157). A closed list: a file without an extension
/// or with an unknown one (a key, a `.env`) is not read by mistake when dragged in. Mirrored in `desktop/src/lib/attachments.ts`.
const TEXT_FILE_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "csv", "tsv", "json", "yaml", "yml", "toml", "xml", "html", "css", "js", "ts", "tsx", "jsx", "py", "rs", "go", "java", "c", "h", "cpp", "sh",
    "sql", "log", "ini",
];

/// The biggest text file `read_text_file` takes. It becomes part of the prompt, so the cap is about the model's context and not
/// the hub's attachment limit. Mirrored in `desktop/src/lib/attachments.ts`.
const MAX_TEXT_FILE_BYTES: u64 = 1024 * 1024;

/// What `read_text_file` hands back: the file's name (not its path) and its text.
#[derive(Serialize)]
struct TextFilePayload {
    name: String,
    text: String,
}

/// Reads a text or code file picked or dragged in, to be put in the message text (P157). Only a listed extension, valid UTF-8, up to
/// `MAX_TEXT_FILE_BYTES`.
#[tauri::command]
fn read_text_file(path: String) -> Result<TextFilePayload, String> {
    let path = PathBuf::from(path);
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    if !TEXT_FILE_EXTENSIONS.contains(&extension.as_str()) {
        return Err("Unsupported file type".to_string());
    }
    let size = std::fs::metadata(&path).map_err(|e| format!("{e:#}"))?.len();
    if size > MAX_TEXT_FILE_BYTES {
        return Err(format!("This file is {:.1} MB; the most a message can take is {} MB", size as f64 / 1024.0 / 1024.0, MAX_TEXT_FILE_BYTES / 1024 / 1024));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("{e:#}"))?;
    let text = String::from_utf8(bytes).map_err(|_| "This file is not valid UTF-8 text".to_string())?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
    Ok(TextFilePayload { name, text })
}

/// A markdown vault is meant to be human-browsable (like an Obsidian vault), unlike opaque
/// app data — so it goes directly under the home dir, not the hidden OS data-dir. A CLI user
/// can rely on their own working directory for the default relative "vault" path; a
/// double-clicked GUI app has no such predictable cwd.
fn desktop_default_vault_path() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join("Warden").join("vault")
}

/// What `send_message` hands back over IPC — the frontend's `ChatMessage.usage` (`desktop/src/
/// types.ts`) mirrors this field for field.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SendMessageResult {
    content: String,
    usage: Option<warden_core::model::Usage>,
    /// Media extracted from an MCP tool's result during this turn (P64 frente 2) — empty when no
    /// tool call produced any.
    attachments: Vec<AttachmentPayload>,
    /// Paths of files actually written to disk this turn (P64) — `generate_document`'s own
    /// result, or oversized MCP media spilled to disk. Feeds the chat UI's "Open" affordance via
    /// `open_generated_file`.
    generated_files: Vec<String>,
    /// The turn's provider failed and a reserve answered (P79) — the chat shows a discreet line
    /// above the answer. Not saved with the conversation.
    fallbacks: Vec<warden_server_protocol::protocol::ProviderFallbackDto>,
    /// The provider that answered the turn (P126): the window saves it with the answer (`answeredBy`), so the usage is told under it even
    /// when the selector was left on the default. `None` for a model that carries no id and for a code task.
    provider_id: Option<String>,
    /// The combo (P90) the turn's model was picked as (P126), saved in `answeredBy.comboId` so the usage groups the answer under it too.
    /// `None` for a provider picked by itself and for a code task.
    combo_id: Option<String>,
    /// The turn's usage told per agent and provider (P126), only when more than one pair ran it (a reserve took over partway, or
    /// sub-agents ran another model): the window saves it in `answeredBy.slices`. Empty otherwise.
    usage_slices: Vec<warden_core::budget::UsageSlice>,
    /// The exchange is already in the conversation on disk (a code project's task saves its own, P103 b), so the
    /// window must not append it again — only reload it.
    already_saved: bool,
}

/// `agent_id`/`provider_id` are the per-conversation selectors (closes P3) — the frontend sends
/// an explicit `null` for either when not overriding, rather than omitting the key, so this stays
/// unambiguous `Option<String>` deserialization. Both only ever affect this one call: `history`
/// (built fresh from the conversation's stored messages each time) is what makes a mid-conversation
/// switch apply "from here on" without needing to touch anything already said.
///
/// `project_id` (P103) is the project of the conversation (the one it was created in), or `null`: the turn then runs on
/// the project's folder, with its instructions. A project that was removed since is read as no project.
///
/// `workdir` (P102) is the folder of this computer a conversation in no project works in (the one it was created with),
/// or `null`: `read_file`, `write_file` and the shell act there, and the shell asks before every command.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn send_message(
    app: AppHandle,
    state: State<'_, AppState>,
    history: Vec<ChatTurn>,
    content: String,
    attachments: Vec<AttachmentPayload>,
    agent_id: Option<String>,
    provider_id: Option<String>,
    project_id: Option<String>,
    conversation_id: Option<String>,
    code_mode: Option<String>,
    workdir: Option<String>,
) -> Result<SendMessageResult, String> {
    let base = { state.orchestrator.lock().unwrap().clone() }?;
    // Spends as the desktop (P4) — set before scoping, so the agents this one delegates or writes to
    // spend the same way.
    let mut orchestrator = base.clone().with_spend_context(SpendContext::new("desktop"));
    let history: Vec<Message> = history.into_iter().map(Into::into).collect();
    let attachments: Vec<Attachment> = attachments.into_iter().map(Into::into).collect();

    let mut persona = None;
    if agent_id.is_some() || provider_id.is_some() {
        let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
        let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;

        if let Some(id) = &agent_id {
            // `message_agent` writes into the same conversations the sidebar lists, and tells the
            // window to reload them.
            let notify_app = app.clone();
            let extras = AgentExtras {
                conversations_dir: default_conversations_dir(),
                on_conversation_changed: Some(Arc::new(move |conversation_id: &str| {
                    let _ = notify_app.emit("conversations-changed", conversation_id.to_string());
                })),
                // The person is at the window and reads the channel themselves (P121).
                forward_outreach: false,
            };
            if let Some(scoped) = scope_to_agent(&orchestrator, &config, Some(&path), id, extras) {
                persona = Some(scoped.persona);
                orchestrator = scoped.orchestrator;
            }
        }
        if let Some(id) = &provider_id {
            let model = build_model_for(&config, id, None).map_err(|e| format!("{e:#}"))?;
            orchestrator = orchestrator.with_model(model);
        }
    }

    // After the agent and the model: the project narrows what the turn can reach, whoever is speaking.
    if let Some(id) = project_id.as_deref() {
        // P103 b: a code project's conversations are tasks for the opencode, run here as the hub runs them for the web.
        // Running the ordinary turn with a shell instead is not what the person asked the project for.
        let projects = warden_core::project::ProjectStore::new(orchestrator.vault().clone());
        if let Some(conversation_id) = conversation_id.as_deref() {
            let dir = share_cmds::conversation_dir(conversation_id)?;
            let code = warden_bootstrap::code_turn::code_project(&projects, &dir, conversation_id, Some(id)).map_err(|e| format!("{e:#}"))?;
            if let Some(project) = code {
                // The window says its mode with every task, so a mode it shows is the mode that applies.
                state.code.set_mode(conversation_id, code_mode.as_deref().unwrap_or("manual"));
                let content = code_cmds::run_turn(app, &state, &base, project, conversation_id, &content, attachments).await?;
                return Ok(SendMessageResult { content, usage: None, attachments: Vec::new(), generated_files: Vec::new(), fallbacks: Vec::new(), provider_id: None, combo_id: None, usage_slices: Vec::new(), already_saved: true });
            }
        }
        if projects.get(id).is_ok_and(|p| p.code) {
            return Err("This code project has no working folder: set one in its settings.".to_string());
        }
        if let Some(scoped) = warden_bootstrap::scope_to_project(&orchestrator, id).map_err(|e| format!("{e:#}"))? {
            orchestrator = scoped;
        }
    } else if let Some(folder) = workdir.as_deref() {
        // P102: a conversation in no project may work in a folder of this computer, picked before its first message.
        // The window is the owner's, so any folder goes; one that is gone is an error, not a quiet fall back to the vault.
        orchestrator = warden_bootstrap::scope_to_workdir(&orchestrator, folder).map_err(|e| format!("{e:#}"))?;
    }

    // Tools that need a human "yes" (SSH hosts with `require_approval`, `manage_agents`) ask through
    // the window; every other channel has no approver and those actions are refused there.
    // P122: an "always" to a tool call holds for this conversation and agent, so the same kind of action isn't asked again.
    let live = app.clone();
    let asks = Arc::new(approval::TauriApprover { app, broker: state.approvals.clone() });
    let grants = state.grants.of(conversation_id.as_deref().unwrap_or(""), agent_id.as_deref());
    let orchestrator = orchestrator.with_approver(Arc::new(warden_core::autonomy::RememberingApprover::new(asks, grants)));
    // The Stop button (P157): `cancel_turn` ends this turn where it is, and what the model had written is the answer.
    let orchestrator = match conversation_id.as_deref() {
        Some(id) => orchestrator.with_stop(state.code.register_stop(id)),
        None => orchestrator,
    };
    let stop_id = conversation_id.clone();
    // P124: what a tool says about its work while it runs (a `code_task` editing and running commands) reaches the window as it happens,
    // and so do the model's own words as it writes them (P157). The answer that ends the turn has the whole text and replaces them.
    let on_live = conversation_id.map(|id| {
        let mut feed = warden_server_protocol::protocol::LiveFeed::new();
        move |event: &warden_core::model::StreamEvent| {
            for event in feed.on_event(event) {
                let _ = live.emit("chat-event", json!({ "conversationId": id, "event": event }));
            }
        }
    });
    let outcome = match on_live {
        Some(on_event) => orchestrator.handle_turn_streaming(&history, &content, attachments, persona.as_deref(), on_event).await,
        None => orchestrator.handle_turn(&history, &content, attachments, persona.as_deref()).await,
    };
    if let Some(id) = &stop_id {
        state.code.finish_stop(id);
    }
    let outcome = outcome.map_err(|e| format!("{e:#}"))?;
    Ok(SendMessageResult {
        content: outcome.content,
        usage: outcome.usage,
        attachments: outcome.attachments.into_iter().map(Into::into).collect(),
        generated_files: outcome.generated_files,
        fallbacks: outcome.fallbacks.into_iter().map(Into::into).collect(),
        provider_id: outcome.provider_id,
        combo_id: outcome.combo_id,
        usage_slices: if outcome.usage_slices.len() > 1 { outcome.usage_slices } else { Vec::new() },
        already_saved: false,
    })
}

/// Names of every tool the running orchestrator has, for the Settings screen's per-agent tool list
/// (P46). Empty while the orchestrator failed to start.
#[tauri::command]
fn list_tool_names(state: State<'_, AppState>) -> Vec<String> {
    let guard = state.orchestrator.lock().unwrap();
    guard.as_ref().map(|o| o.tools().iter().map(|t| t.spec().name).collect()).unwrap_or_default()
}

/// Opens a file `generate_document`/oversized MCP media (P64) wrote to disk with the OS default
/// app for it, from the chat UI's "Open" affordance. Canonicalizes both `path` and the trusted
/// `generated_files_root` and refuses anything outside it — defense in depth on top of
/// `generate_document`'s own `filename` validation, since this command is what actually turns a
/// path a tool claimed into a one-click action on the user's filesystem.
#[tauri::command]
fn open_generated_file(state: State<'_, AppState>, path: String) -> Result<(), String> {
    let root = std::fs::canonicalize(&state.generated_files_root).map_err(|e| format!("{e:#}"))?;
    let target = std::fs::canonicalize(&path).map_err(|e| format!("{e:#}"))?;
    if !target.starts_with(&root) {
        return Err("refusing to open a file outside the generated-files directory".to_string());
    }
    tauri_plugin_opener::open_path(target, None::<&str>).map_err(|e| format!("{e:#}"))
}

/// Transcribes a voice recording from the composer's mic button (P28 part 2) — always via a
/// dedicated Whisper API key, independent of which chat provider is active, so voice input works
/// the same regardless of whether Gemini/OpenAI/Anthropic is selected.
#[tauri::command]
async fn transcribe_audio(audio: AttachmentPayload) -> Result<String, String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
    let api_key = config
        .api_keys
        .whisper
        .filter(|k| !k.is_empty())
        .ok_or_else(|| "Set a Whisper API key in Settings to enable voice input".to_string())?;

    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &audio.data).map_err(|e| format!("{e:#}"))?;
    // `stop_recording` always produces `audio/wav` (native capture, P28).
    let filename = warden_core::transcribe::audio_filename_for_mime_type(&audio.mime_type);

    warden_core::transcribe::transcribe_audio(&api_key, bytes, filename).await.map_err(|e| format!("{e:#}"))
}

/// Synthesizes speech from an assistant message's text (P28 part 3, the per-message speaker
/// button) — reuses the same Whisper API key as `transcribe_audio`, since both are OpenAI audio
/// endpoints on the same account.
#[tauri::command]
async fn synthesize_speech(text: String) -> Result<AttachmentPayload, String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
    let api_key = config
        .api_keys
        .whisper
        .filter(|k| !k.is_empty())
        .ok_or_else(|| "Set a Whisper API key in Settings to enable text-to-speech".to_string())?;

    let bytes = warden_core::speech::synthesize_speech(&api_key, &text).await.map_err(|e| format!("{e:#}"))?;
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
    Ok(AttachmentPayload { mime_type: "audio/mpeg".to_string(), data })
}

/// Starts native mic capture for the composer's record button (P28) — see `recording` module's
/// doc comment for why this doesn't use the browser's `getUserMedia` instead. Fails immediately
/// if there's no microphone, rather than only once `stop_recording` is called.
#[tauri::command]
fn start_recording(state: State<'_, AppState>) -> Result<(), String> {
    let mut slot = state.recording.lock().unwrap();
    if slot.is_some() {
        return Err("Already recording".to_string());
    }
    *slot = Some(recording::start()?);
    Ok(())
}

/// Stops the active recording and returns it as a WAV `AttachmentPayload`, ready to hand to
/// `transcribe_audio`.
#[tauri::command]
fn stop_recording(state: State<'_, AppState>) -> Result<AttachmentPayload, String> {
    let active = state.recording.lock().unwrap().take().ok_or_else(|| "Not recording".to_string())?;
    let (samples, sample_rate) = active.stop()?;
    let wav_bytes = recording::encode_wav(&samples, sample_rate)?;
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, wav_bytes);
    Ok(AttachmentPayload { mime_type: "audio/wav".to_string(), data })
}

/// One entry of the provider registry (Session 35), as read/written by the Settings screen.
/// API keys are returned in plain text (the user's own explicit choice for this app — shown
/// masked with a reveal toggle client-side) rather than just a "configured" boolean, since the
/// form is meant to be directly editable. Empty string means "not set" throughout, mirroring the
/// `ChatTurn` convention of keeping the IPC boundary in plain strings instead of `Option`/`null`.
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ProviderPayload {
    id: String,
    kind: Provider,
    api_key: String,
    base_url: String,
    model: String,
    /// Kind "node" only (P93): the node's device id.
    #[serde(default)]
    node: String,
}

/// One entry of the agent registry (closes P3), as read/written by the Settings screen — same
/// "flat list, `id` doubles as display name" shape as `ProviderPayload`. `provider_id` empty
/// string means "no default model" (mirrors every other "not set" field in this file).
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct AgentPayload {
    id: String,
    persona: String,
    provider_id: String,
    /// Opt-in (P46/P60) for the `delegate_to_agent` tool — see `AgentConfig::can_delegate_to_agents`.
    can_delegate_to_agents: bool,
    /// Opt-in (P46) for the `manage_agents` tool — see `AgentConfig::can_manage_agents`.
    #[serde(default)]
    can_manage_agents: bool,
    /// Opt-in (P46) for the `message_agent` tool — see `AgentConfig::can_message_agents`.
    #[serde(default)]
    can_message_agents: bool,
    /// Opt-in (P92) for the `manage_tasks` tool — see `AgentConfig::can_manage_tasks`.
    #[serde(default)]
    can_manage_tasks: bool,
    /// Tool isolation (P46) — see `AgentConfig::allowed_tools`. `None` (JSON `null`) = every tool.
    #[serde(default)]
    allowed_tools: Option<Vec<String>>,
    /// P122 — 1 only answers, 2 suggests, 3 asks before every change, 4 acts on its own — see `AgentConfig::autonomy`.
    #[serde(default = "warden_bootstrap::default_autonomy")]
    autonomy: u8,
    /// P122 — the kinds of action that need a person's yes even at autonomy 4, by id — see `AgentConfig::approval_required`.
    #[serde(default)]
    approval_required: Vec<String>,
    /// P120 — the agent's role in the organization and the agent it reports to; only shown for now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reports_to: Option<String>,
    /// P84 — the people this agent is shared with (`"*"` = everyone) — see `AgentConfig::shared_with`.
    #[serde(default)]
    shared_with: Vec<String>,
    /// P123 — the models this agent may pick for its delegations, the first being the default — see `AgentConfig::delegation_models`.
    #[serde(default)]
    delegation_models: Vec<String>,
    /// P122 — may the agent start background work (`jobs`) and create temporary workers (`delegate_task`); on when absent.
    #[serde(default = "payload_true")]
    can_start_tasks: bool,
    #[serde(default = "payload_true")]
    can_create_workers: bool,
    /// P122 — may the agent start a message to the person (`message_user`) and pick the model of a delegation; on when absent.
    #[serde(default = "payload_true")]
    can_message_user: bool,
    #[serde(default = "payload_true")]
    can_choose_models: bool,
}

fn payload_true() -> bool {
    true
}

/// IPC shape for `GitSyncConfig` (P63/P71 Settings UI) — same "dedicated payload struct for
/// `camelCase` field names" reasoning as `ProviderPayload`. All-or-nothing: either both
/// fields are filled in (parses to `Some(GitSyncConfig)`) or the whole section is left blank
/// (`None`) — `save_settings` rejects anything in between before it ever reaches disk.
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct GitSyncConfigPayload {
    remote_url: String,
    token: String,
}

impl From<GitSyncConfig> for GitSyncConfigPayload {
    fn from(c: GitSyncConfig) -> Self {
        GitSyncConfigPayload { remote_url: c.remote_url, token: c.token }
    }
}

/// What the settings screen reads.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsSnapshot {
    providers: Vec<ProviderPayload>,
    active_provider: String,
    vault_path: String,
    /// Where `generate_document` and oversized MCP media (P64/P66) get written — empty string
    /// means "unset", same convention as `vault_path`, resolving at bootstrap time to a sibling
    /// of the vault path (see `resolve_generated_path`).
    generated_path: String,
    tavily_key: String,
    /// OpenAI API key for Whisper transcription (P28 part 2) — dedicated, independent of which
    /// provider is active for chat. Same "not set" = empty string convention as `tavily_key`.
    whisper_key: String,
    enable_shell: bool,
    /// Default model per provider kind, keyed by the same string the frontend uses for `kind`
    /// (`"gemini"`/`"openai"`/`"anthropic"`) — shown as the Model field's placeholder. No entry
    /// for `openai_compatible`, which has no universal default (see `default_model_for`).
    default_models: std::collections::BTreeMap<String, String>,
    /// External MCP servers (Phase 5.2/P25) — `McpServerConfig`'s own fields, for either
    /// transport (`name`/`command`/`args`/`env` for stdio, `name`/`url`/`headers` for HTTP), are
    /// already single-word, so the untagged enum round-trips over IPC as-is with no dedicated
    /// payload type (unlike `ProviderPayload`, which needed one for the `camelCase` API key
    /// field names).
    mcp_servers: Vec<McpServerConfig>,
    /// The agent registry (closes P3) — named personas a conversation can pick, alongside its
    /// model.
    agents: Vec<AgentPayload>,
    /// Connection details for the git sync backend (P63/P71) — `None` until the user fills in the
    /// form on the "Sync via Git" section. The transport the Sync screen's manual push/pull and the
    /// auto-sync loop use.
    git_sync: Option<GitSyncConfigPayload>,
    /// Named routing combos (P90) — `ComboConfig` as is: its fields are already single words.
    combos: Vec<ComboConfig>,
    /// Named model policies (P123): "fast", "reasoning"..., each answered by a provider or combo, offered to an agent that delegates.
    model_policies: Vec<ModelPolicyConfig>,
    /// The agents allowed to start messages (P121, `[[outreach]]`): each gets `message_user`, and `forward` names the bots it also reaches.
    outreach: Vec<OutreachConfig>,
    /// The person's own map of tools to risk categories (P122, `[[tool_categories]]`): `tool` and `category` (`delete_data`...).
    tool_categories: Vec<warden_bootstrap::risk::ToolCategoryConfig>,
    /// Whether an "always" a person gave (P122) is kept in a file and survives a restart (`persist_grants`; on unless the file says `false`).
    persist_grants: bool,
    /// Days an "always" may go unused before it lapses (`grant_ttl_days`), the built-in term when the file says nothing.
    grant_ttl_days: u32,
    /// SSH servers the AI can run commands on (P47) — see `ssh_cmds::SshHostPayload`.
    ssh_hosts: Vec<ssh_cmds::SshHostPayload>,
    /// The spending limits in `config.toml` (P4). `None` = no `[[limits]]` at all, which means the
    /// built-in safety net is in force (`default_limits`); `Some([])` = every limit switched off.
    /// The two are different on purpose, so they are different here too.
    limits: Option<Vec<LimitSettingsDto>>,
    /// The safety net as editable entries, for "customize" to start from — the numbers live in
    /// `warden_bootstrap::spend`, not in the frontend.
    default_limits: Vec<LimitSettingsDto>,
    /// `WARDEN_SPEND_LIMITS=off` in the environment beats whatever the file says; the screen says so.
    limits_disabled_by_env: bool,
    /// What each model charges per million tokens — nothing is built in.
    prices: Vec<PriceSettingsDto>,
    /// The settings files' version (config.toml and its secrets file, P78/P236), sent back on save: the hub's web settings
    /// write the same files, and a save over a change made there must be refused, not silently undo it.
    version: String,
}

#[derive(Deserialize)]
struct SettingsFormPayload {
    version: String,
    providers: Vec<ProviderPayload>,
    active_provider: String,
    vault_path: String,
    generated_path: String,
    tavily_key: String,
    whisper_key: String,
    enable_shell: bool,
    mcp_servers: Vec<McpServerConfig>,
    agents: Vec<AgentPayload>,
    git_sync: Option<GitSyncConfigPayload>,
    combos: Vec<ComboConfig>,
    /// Named model policies (P123). Left out (`null`) keeps the ones on disk, dropping any whose model this save removed.
    #[serde(default)]
    model_policies: Option<Vec<ModelPolicyConfig>>,
    /// The agents allowed to start messages (P121). Left out (`null`) keeps the ones on disk whose agent this save kept.
    #[serde(default)]
    outreach: Option<Vec<OutreachConfig>>,
    /// The map of tools to risk categories (P122). Left out (`null`) keeps the one on disk.
    #[serde(default)]
    tool_categories: Option<Vec<warden_bootstrap::risk::ToolCategoryConfig>>,
    /// Whether an "always" is kept in a file (P122). Left out (`null`) keeps what the file says. Read when the app starts.
    #[serde(default)]
    persist_grants: Option<bool>,
    /// Days an "always" may go unused (P122), 1 to `MAX_GRANT_TTL_DAYS`. Left out (`null`) keeps what the file says. Read when the app starts.
    #[serde(default)]
    grant_ttl_days: Option<u32>,
    ssh_hosts: Vec<ssh_cmds::SshHostPayload>,
    // No `#[serde(default)]` on these two: a form that forgot to send them must fail loudly, not
    // read as "no limits configured" and quietly swap the user's own limits for the safety net.
    limits: Option<Vec<LimitSettingsDto>>,
    prices: Vec<PriceSettingsDto>,
}

/// The version of the settings files at `path`: `config.toml` and its secrets file (P236), so a change made to a provider key
/// alone also looks like a conflict to a screen that loaded before it. Missing files have the version of an empty one.
fn settings_version(path: &std::path::Path) -> anyhow::Result<String> {
    use anyhow::Context as _;
    let secrets_path = warden_bootstrap::secrets::secrets_path(path);
    let secrets = match std::fs::read(&secrets_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err).with_context(|| format!("failed to read secrets file at {}", secrets_path.display())),
    };
    Ok(format!("{}:{}", config_version(path)?, warden_core::memory::content_version(&secrets)))
}

#[tauri::command]
fn get_settings() -> Result<SettingsSnapshot, String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    let version = settings_version(&path).map_err(|e| format!("{e:#}"))?;
    let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
    let grant_ttl_days = warden_bootstrap::grant_ttl_days(&config);

    Ok(SettingsSnapshot {
        providers: config
            .providers
            .into_iter()
            .map(|p| ProviderPayload {
                id: p.id,
                kind: p.kind,
                api_key: p.api_key.unwrap_or_default(),
                base_url: p.base_url.unwrap_or_default(),
                model: p.model.unwrap_or_default(),
                node: p.node.unwrap_or_default(),
            })
            .collect(),
        active_provider: config.active_provider.unwrap_or_default(),
        vault_path: config.vault_path.unwrap_or_default(),
        generated_path: config.generated_path.unwrap_or_default(),
        tavily_key: config.api_keys.tavily.unwrap_or_default(),
        whisper_key: config.api_keys.whisper.unwrap_or_default(),
        enable_shell: config.enable_shell.unwrap_or(false),
        default_models: default_models_by_kind(),
        mcp_servers: config.mcp_servers,
        // P84 — members' own agents are theirs: not on this screen, and kept as they are on save.
        agents: config
            .agents
            .into_iter()
            .filter(|a| a.owner.is_none())
            .map(|a| AgentPayload {
                id: a.id,
                persona: a.persona,
                provider_id: a.provider_id.unwrap_or_default(),
                can_delegate_to_agents: a.can_delegate_to_agents,
                can_manage_agents: a.can_manage_agents,
                can_message_agents: a.can_message_agents,
                can_manage_tasks: a.can_manage_tasks,
                allowed_tools: a.allowed_tools,
                autonomy: a.autonomy,
                approval_required: a.approval_required.iter().map(|c| c.as_str().to_string()).collect(),
                role: a.role,
                reports_to: a.reports_to,
                shared_with: a.shared_with,
                delegation_models: a.delegation_models,
                can_start_tasks: a.can_start_tasks,
                can_create_workers: a.can_create_workers,
                can_message_user: a.can_message_user,
                can_choose_models: a.can_choose_models,
            })
            .collect(),
        git_sync: config.git_sync.map(GitSyncConfigPayload::from),
        combos: config.combos,
        model_policies: config.model_policies,
        outreach: config.outreach,
        tool_categories: config.tool_categories,
        persist_grants: config.persist_grants != Some(false),
        grant_ttl_days,
        ssh_hosts: config.ssh_hosts.into_iter().map(Into::into).collect(),
        limits: config.limits.map(|l| l.into_iter().map(Into::into).collect()),
        default_limits: default_limit_configs().into_iter().map(Into::into).collect(),
        limits_disabled_by_env: env_switches_limits_off(std::env::var("WARDEN_SPEND_LIMITS").ok().as_deref()),
        prices: config.prices.into_iter().map(Into::into).collect(),
        version,
    })
}

#[tauri::command]
async fn save_settings(state: State<'_, AppState>, payload: SettingsFormPayload) -> Result<(), String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    let config = save_settings_config(&path, payload)?;
    apply_grant_policy(&state, &path, &config);
    reload_orchestrator(&state).await;
    Ok(())
}

/// Checks the version the screen loaded, builds and saves the Settings form's config at `path` (P236): all of it under the settings
/// lock, so a change another writer made while this waited is refused as a version conflict and stays.
fn save_settings_config(path: &std::path::Path, payload: SettingsFormPayload) -> Result<FileConfig, String> {
    warden_bootstrap::update_config(path, false, |existing| {
        // P78: the hub's web settings write this same file. A form loaded before such a save would
        // otherwise put the old values (keys included) straight back.
        if settings_version(path)? != payload.version {
            anyhow::bail!("the settings changed since this screen loaded them (from the web settings or by hand) — reopen Settings to see them");
        }
        let config = build_settings_config(payload, existing.clone()).map_err(anyhow::Error::msg)?;
        *existing = config.clone();
        Ok(config)
    })
    .map_err(|e| format!("{e:#}"))
}

/// Builds the config a Settings form save writes, carrying forward what the form does not own (P236).
fn build_settings_config(payload: SettingsFormPayload, existing: FileConfig) -> Result<FileConfig, String> {
    fn non_empty(s: String) -> Option<String> {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    // The Telegram bot token is edited in the bots section (P118) and the delegation ceilings in the web
    // settings (P119); this form has neither, so it carries them forward. Loaded up front so every
    // "carry forward instead of wiping" field below can reference it.
    let providers = check_providers(
        payload
            .providers
            .into_iter()
            .map(|p| ProviderConfig { id: p.id, kind: p.kind, api_key: Some(p.api_key), base_url: Some(p.base_url), model: Some(p.model), node: Some(p.node) })
            .collect(),
    )?;

    let mut mcp_servers = Vec::with_capacity(payload.mcp_servers.len());
    for s in payload.mcp_servers {
        mcp_servers.push(match s {
            McpServerConfig::Stdio { name, command, args, env } => {
                let name = name.trim().to_string();
                let command = command.trim().to_string();
                if name.is_empty() {
                    return Err("every MCP server needs a name".to_string());
                }
                if command.is_empty() {
                    return Err(format!("MCP server '{name}' needs a command"));
                }
                McpServerConfig::Stdio { name, command, args, env }
            }
            McpServerConfig::Http { name, url, headers, oauth } => {
                let name = name.trim().to_string();
                let url = url.trim().to_string();
                if name.is_empty() {
                    return Err("every MCP server needs a name".to_string());
                }
                if url.is_empty() {
                    return Err(format!("MCP server '{name}' needs a URL"));
                }
                McpServerConfig::Http { name, url, headers, oauth }
            }
        });
    }

    let combos = check_combos(payload.combos, &providers)?;
    let owners_agents = payload
        .agents
        .into_iter()
        .map(|a| {
            Ok(AgentConfig {
                id: a.id,
                persona: a.persona,
                provider_id: Some(a.provider_id),
                can_delegate_to_agents: a.can_delegate_to_agents,
                can_manage_agents: a.can_manage_agents,
                can_message_agents: a.can_message_agents,
                can_manage_tasks: a.can_manage_tasks,
                allowed_tools: a.allowed_tools,
                autonomy: a.autonomy,
                approval_required: warden_bootstrap::settings::categories_from_ids(&a.approval_required)?,
                role: a.role,
                reports_to: a.reports_to,
                owner: None,
                shared_with: warden_bootstrap::users::clean_shares(a.shared_with, &existing.users),
                delegation_models: a.delegation_models,
                can_start_tasks: a.can_start_tasks,
                can_create_workers: a.can_create_workers,
                can_message_user: a.can_message_user,
                can_choose_models: a.can_choose_models,
            })
        })
        .collect::<Result<Vec<AgentConfig>, String>>()?;
    let agents = check_agents(
        owners_agents.into_iter().chain(existing.agents.iter().filter(|a| a.owner.is_some()).cloned()).collect(),
        &providers,
        &combos,
    )?;

    let ssh_hosts = ssh_cmds::hosts_into_config(payload.ssh_hosts, &agents)?;

    let limits = payload.limits.map(limits_into_config).transpose()?;
    let prices = prices_into_config(payload.prices)?;

    let active_provider = check_active_provider(&payload.active_provider, &providers, &combos)?;

    // All-or-nothing (P63/P71): a URL without a token (or the reverse) can't sync anything, so it's
    // rejected here rather than silently written half-formed.
    let git_sync = match payload.git_sync {
        Some(g) => {
            let remote_url = g.remote_url.trim().to_string();
            let token = g.token.trim().to_string();
            match (remote_url.is_empty(), token.is_empty()) {
                (true, true) => None,
                (false, false) => Some(GitSyncConfig { remote_url, token }),
                _ => return Err("git sync fields (remote URL and token) must be filled in together, or left entirely blank".to_string()),
            }
        }
        None => None,
    };

    // Named model policies (P123): what the form sent, checked; with none sent, the ones on disk whose model this save kept.
    let model_policies = match payload.model_policies {
        Some(policies) => warden_bootstrap::settings::check_policies(policies, &providers, &combos)?,
        None => existing.model_policies.iter().filter(|p| providers.iter().any(|x| x.id == p.model) || combos.iter().any(|c| c.id == p.model)).cloned().collect(),
    };

    // The agents allowed to start messages (P121): what the form sent, checked against the agents as this save leaves them; with none
    // sent, the ones on disk whose agent is still there.
    let tool_categories = match payload.tool_categories {
        Some(list) => warden_bootstrap::settings::check_tool_categories(list)?,
        None => existing.tool_categories.clone(),
    };
    let outreach = match payload.outreach {
        Some(list) => warden_bootstrap::settings::check_outreach(list, &agents)?,
        None => existing.outreach.iter().filter(|o| agents.iter().any(|a| a.owner.is_none() && a.id == o.agent)).cloned().collect(),
    };

    let config = FileConfig {
        // The legacy single-provider fields are only ever read as a fallback when `providers`
        // is empty (see `resolve_model_provider` in warden-bootstrap) — once this screen has
        // saved at least once, the registry below is authoritative, so clear them instead of
        // leaving stale duplicate secrets sitting in the file.
        provider: None,
        model: None,
        vault_path: non_empty(payload.vault_path),
        generated_path: non_empty(payload.generated_path),
        enable_shell: Some(payload.enable_shell),
        // No Settings-screen UI yet (P46, config.toml/env-only advanced knobs: `delegate_max_depth`, `max_delegated_calls`,
        // `max_parallel_jobs`) — carry forward whatever was on disk instead of wiping it, same reasoning as `telegram_bot_token` above.
        delegate_max_depth: existing.delegate_max_depth,
        max_delegated_calls: existing.max_delegated_calls,
        max_parallel_jobs: existing.max_parallel_jobs,
        // Spending limits and prices (P4): edited on the Settings screen (`spend_cmds`).
        limits,
        prices,
        api_keys: ApiKeys {
            gemini: None,
            openai: None,
            tavily: non_empty(payload.tavily_key),
            telegram_bot_token: existing.api_keys.telegram_bot_token,
            whisper: non_empty(payload.whisper_key),
        },
        providers,
        active_provider,
        model_policies,
        combos,
        legacy_fallback_providers: Vec::new(),
        mcp_servers,
        agents,
        // Read and dropped (Session 105): the vault always lives locally now.
        legacy_storage_provider: None,
        legacy_remote_node: None,
        git_sync,
        // Owned by `server_cmds::save_embedded_server_config`/`start_embedded_server`, not this
        // general Settings save — carry forward unchanged, same reasoning as `git_sync` above.
        embedded_server: existing.embedded_server,
        ssh_hosts,
        // Scheduled tasks (P92) have no Settings screen yet — carry them forward.
        tasks: existing.tasks,
        // Incoming webhooks (P105) have no Settings screen either (`warden-server webhooks`): dropping them here would delete them.
        webhooks: existing.webhooks,
        outreach,
        tool_categories,
        // Whether an "always" is kept in a file, and for how long (P122): what the form sends, or what the file says when it sends nothing.
        persist_grants: payload.persist_grants.or(existing.persist_grants),
        grant_ttl_days: payload.grant_ttl_days.map_or(Ok(existing.grant_ttl_days), |days| warden_bootstrap::settings::check_grant_ttl_days(days, existing.grant_ttl_days))?,
        // Nodes (P93) are edited on the Workspace screen (`node_cmds`), not this form.
        nodes: existing.nodes,
        // People (P84) are managed on the Workspace screen and the hub, not this form.
        users: existing.users,
        // Removed members keep their wrapped key here (P84 slice 4): dropping it would lose their data.
        removed_users: existing.removed_users,
        // The workspace's recovery policy and the owner's public key (parte B) are set with `warden-server recovery`.
        recovery_policy: existing.recovery_policy,
        recovery_public_key: existing.recovery_public_key,
        spaces: existing.spaces,
        // Where a member's TruthID is looked up (slice 5) is set in the config file.
        truthid_network: existing.truthid_network,
        truthid_rpc_url: existing.truthid_rpc_url,
        truthid_public_url: existing.truthid_public_url,
        // The address to buy more hosted credit (P168) is set in the config file only, so saving the settings keeps it.
        topup_url: existing.topup_url,
        // Whose skill packages are trusted (P160) is set in the config file only, so saving the settings keeps it.
        trusted_publishers: existing.trusted_publishers,
        // The curators the person takes packages from (P160) are set in the config file only, so saving the settings keeps them.
        curators: existing.curators,
        // `[learning]` is set in the config file (P104).
        learning: existing.learning,
        // Who may talk to the Telegram and WhatsApp bots (P117): set in the config file, carried forward so a Settings save doesn't wipe the lists.
        telegram: existing.telegram,
        whatsapp: existing.whatsapp,
        // The hub the bots ask for a member's chats, and who speaks as whom, are set with `warden bots` (P117).
        bot_hub: existing.bot_hub,
    };
    // A model a person took out of the lists above no longer lingers in an agent's limit on what it delegates with (P123).
    let mut config = config;
    warden_bootstrap::prune_delegation_models(&mut config);

    Ok(config)
}

/// Tells the "always" of this computer, and of the embedded hub when it runs, how `config` wants them kept (P122: `persist_grants`,
/// `grant_ttl_days`), so a save from the Settings screen holds at once instead of at the next start.
fn apply_grant_policy(state: &AppState, config_path: &std::path::Path, config: &FileConfig) {
    let policy = warden_bootstrap::grant_policy(config_path, config);
    state.grants.reconfigure(policy.as_ref().map(|p| (p.dir.join(DESKTOP_GRANTS_FILE), p.ttl)));
    if let Some(hub) = state.embedded_server.lock().unwrap().as_ref() {
        hub.grants.set_policy(policy);
    }
}

/// One change to the organization of the agents from the tree (P120): a position, a new report, a removal. Only the agents (and what lists
/// them) are written, so a screen open on the settings form isn't overwritten; the orchestrator starts again so a manager's reach follows
/// the tree at once. A change the hierarchy refuses comes back as the error, and nothing is written.
#[tauri::command]
async fn edit_agent_org(state: State<'_, AppState>, edit: warden_server_protocol::protocol::AgentOrgEdit) -> Result<(), String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    edit_agent_org_at(&path, &edit)?;
    reload_orchestrator(&state).await;
    // P140: a ready-made agent works with skills of the skills gallery, so they go in the vault with it.
    if let warden_server_protocol::protocol::AgentOrgEdit::InstallCatalogAgent { id, .. } = &edit {
        agent_catalog_cmds::install_skills_of(&state, id);
    }
    Ok(())
}

/// Applies one organization edit to the config at `path` and saves it under the settings lock (P236), so a change another writer
/// made while this waited stays.
fn edit_agent_org_at(path: &std::path::Path, edit: &warden_server_protocol::protocol::AgentOrgEdit) -> Result<(), String> {
    let mut config = load_config_from_path(path, false).map_err(|e| format!("{e:#}"))?;
    warden_bootstrap::org_edit::apply_org_edit(&mut config, edit)?;
    warden_bootstrap::save_config(path, &config).map_err(|e| format!("{e:#}"))
}

/// Rebuilds the orchestrator from the config file for the desktop's chat and, when the embedded
/// hub is running, for the hub too (P78) — before this, the hub kept the orchestrator it started
/// with until it was restarted. A config the orchestrator can't start with leaves the hub on its
/// current one; the desktop shows the error in its chat.
async fn reload_orchestrator(state: &AppState) {
    let (engine_slot, engine_models) = state.code.slots();
    let new_orchestrator = code_cmds::bootstrap_desktop(&engine_slot, &engine_models).await.map_err(|e| format!("{e:#}"));
    if let (Ok(orchestrator), Some(hub)) = (&new_orchestrator, state.embedded_server.lock().unwrap().as_ref()) {
        hub.orchestrator.replace(orchestrator.clone());
    }
    *state.orchestrator.lock().unwrap() = new_orchestrator;
}

/// Whether an OAuth-authenticated MCP server (PENDING.md P26) already has a token on disk.
/// No network call — matches the "no dedicated health-check system" scope every other MCP
/// server transport has today; a truly expired/unrefreshable token is only surfaced the next
/// time `bootstrap()` actually tries to connect.
#[tauri::command]
fn mcp_oauth_status(name: String) -> bool {
    oauth_credential_store_path(&name).is_file()
}

/// Runs the interactive OAuth authorization flow for one HTTP MCP server (Settings' "Connect"
/// button) — opens the system browser via `tauri_plugin_opener`, waits for the redirect, and
/// persists the resulting token. Safe to call again on an already-connected server: it
/// short-circuits without touching the browser (see `authorize_interactively`'s doc comment).
#[tauri::command]
async fn mcp_oauth_connect(state: State<'_, AppState>, name: String, url: String) -> Result<(), String> {
    let credential_store_path = oauth_credential_store_path(&name);
    warden_core::tool::mcp_oauth::authorize_interactively(&name, &url, &credential_store_path, |auth_url| {
        let _ = tauri_plugin_opener::open_url(auth_url, None::<&str>);
    })
    .await
    .map_err(|e| format!("{e:#}"))?;

    reload_orchestrator(&state).await;
    Ok(())
}

/// Forgets a server's stored OAuth token (Settings' "Disconnect" button) — its next connection
/// attempt starts a fresh authorization instead of trying to reuse or refresh the old one.
#[tauri::command]
async fn mcp_oauth_disconnect(state: State<'_, AppState>, name: String) -> Result<(), String> {
    warden_core::tool::mcp_oauth::forget_credentials(&oauth_credential_store_path(&name)).await.map_err(|e| format!("{e:#}"))?;

    reload_orchestrator(&state).await;
    Ok(())
}

#[tauri::command]
fn list_conversations() -> Result<Vec<Conversation>, String> {
    let dir = default_conversations_dir().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    // The ones shared with the hub (P124) are in its folder: they are listed here too.
    share_cmds::all_conversations(&dir, share_cmds::hub_dir().as_deref()).map_err(|e| format!("{e:#}"))
}

/// Adds messages to a conversation (creating it on the first one) and returns it as saved (P87).
/// The screen used to save the whole conversation it held, which erased anything another writer
/// added meanwhile — an agent answering a `message_agent` note in the "A → B" conversation, or the
/// CLI leaving one. Appending re-reads the file under the bootstrap's write lock instead.
///
/// When the messages end with the assistant's answer the turn is over, and the assistant may look for something to
/// learn from it (P115 g, `learn_in_background`) — the desktop's counterpart to what the hub and the chat bots do
/// after a turn.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn append_conversation_messages(
    state: State<'_, AppState>,
    conversation_id: String,
    messages: Vec<ConversationMessage>,
    title_seed: String,
    agent_id: Option<String>,
    provider_id: Option<String>,
    project_id: Option<String>,
    workdir: Option<String>,
    thread_of: Option<ThreadParent>,
    replace_from: Option<String>,
) -> Result<Conversation, String> {
    let dir = share_cmds::conversation_dir(&conversation_id)?;
    let answered = ends_with_an_answer(&messages);
    // `project_id`, `workdir` and `thread_of` only count when this call creates the conversation (P103, P102, P125): an
    // existing one keeps its own, and a conversation in a project has no folder. `replace_from` (P157) drops that message
    // and all that followed in this same write, for "regenerate" and "edit".
    let options = AppendOptions { title_seed: &title_seed, agent_id: agent_id.as_deref(), provider_id: Some(provider_id.as_deref()), project_id: project_id.as_deref(), workdir: workdir.as_deref(), thread_of: thread_of.as_ref(), replace_from: replace_from.as_deref(), create: true, ..Default::default() };
    let conversation = append_messages(&dir, &conversation_id, options, messages)
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| "the conversation could not be created".to_string())?;
    if answered {
        learn_in_background(&state, dir, conversation_id, agent_id, provider_id);
    }
    Ok(conversation)
}

/// Puts conversation `id` in project `project`, or out of any with `None` (P103), and returns it as saved. The project
/// has to exist in this vault. Split from the command so it can be tested without a window.
fn move_conversation_in(dir: &std::path::Path, store: &warden_core::project::ProjectStore, id: &str, project: Option<&str>) -> Result<Conversation, String> {
    // The ids are the window's own UUIDs; this keeps anything else from becoming a path.
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(format!("invalid conversation id '{id}'"));
    }
    if let Some(project) = project {
        warden_core::project::validate_id(project).map_err(|e| format!("{e:#}"))?;
        if !store.exists(project) {
            return Err(format!("no project '{project}'"));
        }
    }
    if !warden_bootstrap::set_conversation_project(dir, id, project).map_err(|e| format!("{e:#}"))? {
        return Err(format!("no conversation with id '{id}'"));
    }
    warden_bootstrap::load_conversation(dir, id).map_err(|e| format!("{e:#}"))?.ok_or_else(|| format!("no conversation with id '{id}'"))
}

/// Moves a conversation into a project, or out of any (P103): the next turn runs in the new scope, and what was already
/// said stays in the conversation.
#[tauri::command]
fn move_conversation(state: State<'_, AppState>, conversation_id: String, project_id: Option<String>) -> Result<Conversation, String> {
    let dir = share_cmds::conversation_dir(&conversation_id)?;
    let orchestrator = { state.orchestrator.lock().unwrap().clone() }?;
    let store = warden_core::project::ProjectStore::new(orchestrator.vault().clone());
    move_conversation_in(&dir, &store, &conversation_id, project_id.as_deref())
}

/// Gives conversation `id` a new title (the sidebar's rename) and returns it as saved. Split from the command so it can
/// be tested without a window.
fn rename_conversation_in(dir: &std::path::Path, id: &str, title: &str) -> Result<Conversation, String> {
    if !warden_server::conversations::is_valid_id(id) {
        return Err(format!("invalid conversation id '{id}'"));
    }
    if !warden_bootstrap::rename_conversation(dir, id, title).map_err(|e| format!("{e:#}"))? {
        return Err(format!("no conversation with id '{id}'"));
    }
    warden_bootstrap::load_conversation(dir, id).map_err(|e| format!("{e:#}"))?.ok_or_else(|| format!("no conversation with id '{id}'"))
}

/// Deletes conversation `id` and the threads opened from it (P125). A conversation with a turn or a task running is
/// refused: the turn would save into a conversation that is gone.
fn delete_conversation_in(dir: &std::path::Path, id: &str, running: bool) -> Result<(), String> {
    if !warden_server::conversations::is_valid_id(id) {
        return Err(format!("invalid conversation id '{id}'"));
    }
    if running {
        return Err("a turn is running in this conversation: stop it first".to_string());
    }
    if !warden_bootstrap::delete_conversation(dir, id).map_err(|e| format!("{e:#}"))? {
        return Err(format!("no conversation with id '{id}'"));
    }
    Ok(())
}

/// Pins or archives conversation `id` (P157) and returns it as saved; a flag left `None` stays as it is. Split from the
/// command so it can be tested without a window.
fn set_conversation_flags_in(dir: &std::path::Path, id: &str, pinned: Option<bool>, archived: Option<bool>) -> Result<Conversation, String> {
    if !warden_server::conversations::is_valid_id(id) {
        return Err(format!("invalid conversation id '{id}'"));
    }
    if !warden_bootstrap::set_conversation_flags(dir, id, pinned, archived).map_err(|e| format!("{e:#}"))? {
        return Err(format!("no conversation with id '{id}'"));
    }
    warden_bootstrap::load_conversation(dir, id).map_err(|e| format!("{e:#}"))?.ok_or_else(|| format!("no conversation with id '{id}'"))
}

#[tauri::command]
fn set_conversation_flags(conversation_id: String, pinned: Option<bool>, archived: Option<bool>) -> Result<Conversation, String> {
    let dir = share_cmds::conversation_dir(&conversation_id)?;
    set_conversation_flags_in(&dir, &conversation_id, pinned, archived)
}

#[tauri::command]
fn rename_conversation(conversation_id: String, title: String) -> Result<Conversation, String> {
    let dir = share_cmds::conversation_dir(&conversation_id)?;
    rename_conversation_in(&dir, &conversation_id, &title)
}

#[tauri::command]
fn delete_conversation(state: State<'_, AppState>, conversation_id: String) -> Result<(), String> {
    let dir = share_cmds::conversation_dir(&conversation_id)?;
    delete_conversation_in(&dir, &conversation_id, state.code.is_running(&conversation_id))
}

/// Whether the last of `messages` is the assistant's: the turn was answered, so there's something to look at.
fn ends_with_an_answer(messages: &[ConversationMessage]) -> bool {
    messages.last().is_some_and(|m| m.role == SavedRole::Assistant)
}

/// After a saved turn, lets the assistant learn from the conversation (P104) without making the window wait or
/// failing the save: the config is read fresh each time (`[learning]` is off unless the owner turned it on), the model
/// is the one the conversation picked, and whatever goes wrong is only logged.
fn learn_in_background(state: &State<'_, AppState>, dir: PathBuf, conversation_id: String, agent_id: Option<String>, provider_id: Option<String>) {
    let Ok(orchestrator) = state.orchestrator.lock().unwrap().clone() else { return };
    tauri::async_runtime::spawn(async move {
        let Some(path) = default_config_path() else { return };
        let Ok(config) = load_config_from_path(&path, false) else { return };
        if !config.learning.enabled {
            return;
        }
        let mut orchestrator = orchestrator.with_spend_context(SpendContext::new("desktop"));
        if let Some(id) = &provider_id {
            if let Ok(model) = build_model_for(&config, id, None) {
                orchestrator = orchestrator.with_model(model);
            }
        }
        warden_bootstrap::learning::learn_with_config("warden-desktop", &orchestrator, &config, &dir, &conversation_id, agent_id.as_deref(), None).await;
    });
}

/// Backs the "Usage" nav view — the same on-demand aggregation the `usage_stats` tool (`warden-
/// bootstrap`'s `usage.rs`) gives the model itself, read fresh from disk on every call rather than
/// cached, so it can never show a stale number after a new message is sent.
#[tauri::command]
fn usage_summary() -> Result<UsageSummary, String> {
    let dir = default_conversations_dir().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    let conversations = share_cmds::all_conversations(&dir, share_cmds::hub_dir().as_deref()).map_err(|e| format!("{e:#}"))?;
    Ok(aggregate_usage(&conversations))
}

/// Where sync tracking state lives — same OS config dir as `config.toml`, just a different file
/// (`warden_sync::paths`), so a fallback matches the same spirit as `default_config_path`'s own
/// callers elsewhere in this file (an OS with no resolvable config dir is exotic enough that a
/// relative-path fallback is fine, never hit in practice).
fn sync_secrets_path() -> PathBuf {
    warden_sync::paths::default_sync_secrets_path().unwrap_or_else(|| PathBuf::from("sync_secrets.json"))
}

fn sync_manifest_path() -> PathBuf {
    warden_sync::paths::default_sync_manifest_path().unwrap_or_else(|| PathBuf::from("sync_manifest.json"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // The events from warden-core and warden-bootstrap (P143 d) go nowhere without a subscriber.
    warden_bootstrap::logging::init_compact();
    // Made first: the orchestrator's `code_task` looks for the engine in the slots it holds (P124).
    let code = code_cmds::CodeState::default();
    let (engine_slot, engine_models) = code.slots();
    let orchestrator = tauri::async_runtime::block_on(code_cmds::bootstrap_desktop(&engine_slot, &engine_models)).map_err(|e| format!("{e:#}"));
    let sync_config_path = default_config_path().unwrap_or_else(|| PathBuf::from("config.toml"));
    // P122: where this computer keeps the "always" a person gave, or nothing when `persist_grants = false`.
    let grant_policy = warden_bootstrap::grant_policy_at(&sync_config_path, false);
    // Was hardcoded to `desktop_default_vault_path()` regardless of `config.vault_path` — a bug
    // (P61): the chat `Orchestrator` above already respects a custom vault path via `bootstrap()`,
    // but sync silently kept mirroring `~/Warden/vault` instead. Resolved the same way `bootstrap()`
    // does internally, via the now-shared `resolve_vault_path`; falls back to the old hardcoded
    // default if the config can't even be loaded (same resilience as the `Orchestrator` above —
    // the window still opens either way).
    let sync_vault_path = load_config(None)
        .map(|config| resolve_vault_path(&Overrides::default(), &config, desktop_default_vault_path()))
        .unwrap_or_else(|_| desktop_default_vault_path());
    // Same resolution `bootstrap()` uses internally for `generate_document`'s directory (P64) —
    // computed independently here (rather than threaded out of `bootstrap()`) because
    // `open_generated_file` needs it outside of any chat turn, at app startup. Falls back to the
    // exact same "sibling of the vault path" formula `resolve_generated_path` uses when there's
    // no config override, for the rare case the config can't even be loaded.
    let generated_files_root = load_config(None)
        .map(|config| resolve_generated_path(&config, &sync_vault_path))
        .unwrap_or_else(|_| sync_vault_path.parent().unwrap_or(std::path::Path::new(".")).join("generated"));
    // The loop's arca cycle gets an engine of its own over the same paths: the lock that keeps two syncs apart is a file, so it also
    // serializes the loop with the "Sync now" button (`arca_mode_cmds`), which uses `AppState.sync`.
    let arca_loop_engine = Arc::new(
        warden_sync::SyncEngine::new(sync_vault_path.clone(), sync_config_path.clone(), sync_secrets_path(), sync_manifest_path())
            .with_oauth_dir(warden_bootstrap::oauth_credentials_dir()),
    );
    let arca_verify_engine = arca_loop_engine.clone();
    // What each cycle of the loop did, kept for the screen (`arca_loop_last`); the loop used to throw the report away.
    let arca_loop_last = Arc::new(arca_mode_cmds::ArcaLoopLast::default());
    let arca_cycle: warden_bootstrap::auto_sync::ArcaCycle = Arc::new({
        let arca_loop_last = arca_loop_last.clone();
        move |hub_id: String| {
            let engine = arca_loop_engine.clone();
            let last = arca_loop_last.clone();
            Box::pin(async move {
                let now = arca_mode_cmds::now_ms();
                let paths = config_paths::saved_hubs_file().and_then(|hubs| config_paths::config_file().map(|config| (hubs, config)));
                match paths {
                    Ok((hubs_path, config_file)) => arca_mode_cmds::loop_cycle_recording(&engine, &hubs_path, &config_file, &hub_id, now, &last).await,
                    Err(message) => Err(arca_mode_cmds::record_failure(&last, now, message)),
                }
            })
        }
    });
    // The integrity round of the copy the hub holds (`ARCA_VERIFY_EVERY`): same engine paths as the cycle, its own loop and its own record.
    let arca_verify_last = Arc::new(arca_mode_cmds::ArcaVerifyLast::default());
    let arca_verify: warden_bootstrap::auto_sync::ArcaVerify = Arc::new({
        let engine = arca_verify_engine;
        let arca_verify_last = arca_verify_last.clone();
        move |hub_id: String| {
            let engine = engine.clone();
            let last = arca_verify_last.clone();
            Box::pin(async move {
                let now = arca_mode_cmds::now_ms();
                let paths = config_paths::saved_hubs_file().and_then(|hubs| config_paths::config_file().map(|config| (hubs, config)));
                match paths {
                    Ok((hubs_path, config_file)) => arca_mode_cmds::verify_cycle_recording(&engine, &hubs_path, &config_file, &hub_id, now, &last).await,
                    Err(message) => {
                        last.record(arca_mode_cmds::VerifyReport::from_round(now, &Err(warden_bootstrap::auto_sync::ArcaCycleError::Other(message.clone()))));
                        Err(warden_bootstrap::auto_sync::ArcaCycleError::Other(message))
                    }
                }
            })
        }
    });
    let sync_runner = Arc::new(
        warden_bootstrap::auto_sync::SyncRunner::with_default_paths(sync_vault_path.clone(), sync_config_path.clone()).with_arca_cycle(arca_cycle).with_arca_verify(arca_verify),
    );
    let sync = warden_sync::SyncEngine::new(sync_vault_path, sync_config_path, sync_secrets_path(), sync_manifest_path())
        .with_oauth_dir(warden_bootstrap::oauth_credentials_dir());

    let app_state = AppState {
        orchestrator: Arc::new(Mutex::new(orchestrator)),
        recording: Mutex::new(None),
        sync,
        pending_push: Mutex::new(None),
        pending_publish: Mutex::new(None),
        pending_rotation: Mutex::new(None),
        generated_files_root,
        embedded_server: Mutex::new(None),
        approvals: Arc::new(approval::ApprovalBroker::default()),
        // P122: this computer's own "always", in a file beside the config unless `persist_grants = false`.
        grants: match &grant_policy {
            Some(policy) => warden_core::autonomy::GrantBook::persistent(policy.dir.join(DESKTOP_GRANTS_FILE), policy.ttl),
            None => Default::default(),
        },
        code,
        sync_runner: sync_runner.clone(),
        lending: Mutex::new(None),
        remote: Mutex::new(None),
        arca_pair: arca_pair_cmds::PairSlot::default(),
    };
    // The engine goes where `code_task` looks, following the orchestrator the desktop holds; nothing starts until a task asks.
    app_state.code.install_engine(app_state.orchestrator.clone());

    // Phase 9.1 follow-up ("virar o hub desta rede") — a previously-enabled embedded server comes
    // back up on every launch, same always-on-service expectation as Jellyfin/similar self-hosted
    // apps; the operator flips it off explicitly (`stop_embedded_server`) rather than it silently
    // needing to be turned back on by hand every time.
    if let Ok(config) = load_config(None) {
        if let Some(server_config) = config.embedded_server.filter(|c| c.enabled) {
            match tauri::async_runtime::block_on(server_cmds::start_embedded_server_inner(&app_state, &server_config)) {
                Ok(handle) => {
                    eprintln!("desktop: embedded server auto-started on {}", handle.bound_addr);
                    *app_state.embedded_server.lock().unwrap() = Some(handle);
                }
                Err(err) => eprintln!("desktop: failed to auto-start the embedded server: {err:#}"),
            }
        }
    }
    // P97 — same for this computer lent to a hub: on at close, on again at launch. After the
    // embedded hub, so the "that's your own hub" check sees its port.
    lend_cmds::restore_lending(&app_state);

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(move |app| {
            // P71 — pulls (and, for the git backend, pushes) the vault automatically every few
            // minutes instead of requiring a manual click, for as long as the app stays open. See
            // `sync_cmds::spawn_auto_sync`'s own doc comment for what this does and doesn't cover.
            sync_cmds::spawn_arca_verify(app.handle().clone(), sync_runner.clone());
            sync_cmds::spawn_auto_sync(app.handle().clone(), sync_runner);
            // P87 — a conversation another process writes (the CLI leaving a note for an agent) reaches the window too.
            conversation_watch::spawn(app.handle().clone());
            Ok(())
        })
        .manage(app_state)
        .manage(arca_loop_last)
        .manage(arca_verify_last)
        .manage(mcp_login_cmds::McpLoginListener::default())
        .invoke_handler(tauri::generate_handler![
            send_message,
            list_tool_names,
            approval::resolve_approval,
            code_cmds::cancel_turn,
            code_cmds::set_code_mode,
            open_generated_file,
            read_attachment,
            read_text_file,
            transcribe_audio,
            synthesize_speech,
            start_recording,
            stop_recording,
            get_settings,
            save_settings,
            list_conversations,
            append_conversation_messages,
            usage_summary,
            mcp_oauth_status,
            mcp_oauth_connect,
            mcp_oauth_disconnect,
            sync_cmds::sync_status,
            sync_cmds::sync_init,
            sync_cmds::sync_push_begin,
            sync_cmds::sync_push_await,
            sync_cmds::sync_pull,
            sync_cmds::pairing_start,
            sync_cmds::pairing_join,
            git_sync_cmds::git_sync_configured,
            git_sync_cmds::git_sync_push,
            git_sync_cmds::git_sync_pull,
            vault_cmds::list_vault_files,
            spend_cmds::spend_status,
            spend_cmds::extend_spend_limit,
            vault_cmds::read_vault_note,
            vault_cmds::save_vault_note,
            vault_cmds::delete_vault_note,
            vault_cmds::search_vault,
            ssh_cmds::test_ssh_host,
            ssh_cmds::list_ssh_audit,
            provider_cmds::test_provider_key,
            move_conversation,
            rename_conversation,
            delete_conversation,
            set_conversation_flags,
            share_cmds::share_conversation,
            share_cmds::shared_conversation_ids,
            share_cmds::share_all_conversations,
            share_cmds::unshare_all_conversations,
            projects_cmds::list_projects,
            projects_cmds::save_project,
            projects_cmds::delete_project,
            skills_cmds::list_skills,
            skills_cmds::save_skill,
            skills_cmds::delete_skill,
            agent_catalog_cmds::list_agent_catalog,
            skills_cmds::list_skill_catalog,
            skills_cmds::install_catalog_skill,
            skills_cmds::export_skill_package,
            skills_cmds::preview_skill_package,
            skills_cmds::list_trusted_publishers,
            skills_cmds::save_trusted_publishers,
            skills_cmds::list_curators,
            skills_cmds::save_curators,
            skills_cmds::fetch_curator_index,
            skills_cmds::fetch_curator_package,
            mcp_login_cmds::mcp_login_listen,
            mcp_login_cmds::mcp_login_wait,
            mcp_login_cmds::mcp_login_cancel,
            skills_cmds::sign_skill_package,
            skills_cmds::create_signing_key,
            skills_cmds::signing_key_public,
            skills_cmds::install_skill_package,
            skills_cmds::fetch_skill_package,
            skills_cmds::read_skill_package_file,
            skills_cmds::write_skill_package_file,
            skills_cmds::skill_publish_begin,
            skills_cmds::skill_publish_await,
            skills_cmds::list_skill_files,
            skills_cmds::read_skill_attachment,
            skills_cmds::save_skill_attachment,
            skills_cmds::delete_skill_attachment,
            skills_cmds::generate_skill_draft,
            api_key_cmds::list_api_keys,
            api_key_cmds::create_api_key,
            api_key_cmds::revoke_api_key,
            api_key_cmds::set_api_key_raw,
            bot_cmds::get_bots_settings,
            bot_cmds::save_bots_settings,
            bot_cmds::approve_bot_pairing,
            bot_cmds::deny_bot_pairing,
            node_cmds::list_nodes,
            node_cmds::save_node_access,
            people_cmds::list_people,
            people_cmds::add_person,
            people_cmds::rename_person,
            people_cmds::reset_person_password,
            people_cmds::invite_person,
            people_cmds::unlink_person_truthid,
            people_cmds::set_person_tools,
            people_cmds::set_person_workdirs,
            people_cmds::set_person_models,
            people_cmds::remove_person,
            people_cmds::list_shared_spaces,
            people_cmds::save_shared_space,
            people_cmds::remove_shared_space,
            lend_cmds::get_lend_status,
            lend_cmds::lend_options,
            lend_cmds::start_lending,
            lend_cmds::stop_lending,
            agent_task_cmds::list_agent_tasks,
            agent_task_cmds::list_activity,
            agent_task_cmds::control_agent_task,
            agent_task_cmds::list_grants,
            agent_task_cmds::revoke_grant,
            edit_agent_org,
            task_cmds::list_tasks,
            task_cmds::save_task,
            task_cmds::set_task_enabled_cmd,
            task_cmds::delete_task,
            task_cmds::run_task_now,
            task_cmds::task_history,
            task_cmds::set_run_tasks_here,
            webhook_cmds::list_webhooks,
            webhook_cmds::save_webhook,
            webhook_cmds::set_webhook_enabled_cmd,
            webhook_cmds::delete_webhook,
            webhook_cmds::create_webhook_credential,
            webhook_cmds::revoke_webhook_credential,
            webhook_cmds::webhook_history,
            workspace_cmds::list_paired_devices,
            workspace_cmds::approve_paired_device,
            workspace_cmds::revoke_paired_device,
            workspace_cmds::list_device_invites,
            workspace_cmds::create_device_invite,
            workspace_cmds::cancel_device_invite,
            workspace_cmds::rotate_pairing_key,
            workspace_cmds::get_hub_pairing_config,
            workspace_cmds::save_hub_pairing_config,
            workspace_cmds::hub_pairing_qr_svg,
            workspace_cmds::discover_hubs,
            hub_cmds::list_hubs,
            hub_cmds::save_hub,
            hub_cmds::ensure_hub,
            hub_cmds::remove_hub,
            hub_cmds::open_hub_window,
            arca_pair_cmds::arca_pair_role,
            arca_pair_cmds::arca_pair_run,
            arca_pair_cmds::arca_swap_run,
            arca_pair_cmds::arca_pair_answer,
            arca_pair_cmds::arca_pair_cancel,
            arca_mode_cmds::arca_mode_status,
            arca_mode_cmds::arca_loop_last,
            arca_mode_cmds::arca_verify_last,
            arca_mode_cmds::arca_losers_list,
            arca_mode_cmds::arca_losers_clear,
            arca_mode_cmds::arca_kept_list,
            arca_mode_cmds::arca_kept_clear,
            arca_mode_cmds::arca_epochs_pending,
            arca_mode_cmds::arca_epochs_acknowledge,
            arca_mode_cmds::arca_rotation_begin,
            arca_mode_cmds::arca_rotation_resume,
            arca_mode_cmds::arca_rotation_confirm,
            arca_mode_cmds::arca_rotation_cancel,
            arca_mode_cmds::arca_rotation_leave,
            arca_mode_cmds::arca_mode_enable,
            arca_mode_cmds::arca_mode_accept_logins,
            arca_mode_cmds::arca_mode_revoke_logins,
            arca_mode_cmds::arca_mode_set_hub,
            arca_mode_cmds::arca_sync_run,
            arca_mode_cmds::arca_sync_allow_empty,
            remote_cmds::remote_connect,
            remote_cmds::remote_disconnect,
            remote_cmds::remote_status,
            remote_cmds::remote_request,
            remote_cmds::remote_chat,
            remote_cmds::remote_send,
            server_cmds::get_embedded_server_config,
            server_cmds::generate_embedded_server_auth_key,
            server_cmds::save_embedded_server_config,
            server_cmds::start_embedded_server,
            server_cmds::stop_embedded_server,
            server_cmds::embedded_server_status
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;
    use warden_bootstrap::save_config;

    fn said(role: SavedRole) -> ConversationMessage {
        ConversationMessage { id: "m".into(), role, content: "hi".into(), created_at: 1, usage: None, answered_by: None, attachments: Vec::new(), generated_files: Vec::new(), tools_used: Vec::new() }
    }

    /// A person who answers "always" to everything: the only way a grant is made.
    struct SaysAlways;

    #[async_trait::async_trait]
    impl warden_core::tool::Approver for SaysAlways {
        async fn approve(&self, _request: warden_core::tool::ApprovalRequest) -> bool {
            true
        }

        async fn ask(&self, _request: warden_core::tool::ApprovalRequest, _always: Option<&str>) -> warden_core::tool::Answer {
            warden_core::tool::Answer::Always
        }
    }

    #[tokio::test]
    async fn a_saved_term_and_a_saved_off_hold_for_this_computers_always_at_once() {
        let dir = std::env::temp_dir().join(format!("warden-desktop-apply-grants-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let config_path = dir.join("config.toml");
        let state = crate::remote_ipc_test::app_state(&dir);
        assert_eq!(state.grants.ttl_days(), None, "the test state starts with its always in memory");

        let seven = FileConfig { grant_ttl_days: Some(7), ..FileConfig::default() };
        apply_grant_policy(&state, &config_path, &seven);
        assert_eq!(state.grants.ttl_days(), Some(7), "a saved term reaches the book the chat already holds");

        use warden_core::tool::Approver;
        let asked = warden_core::tool::ApprovalRequest::new("shell", "tool_call", "");
        warden_core::autonomy::RememberingApprover::new(Arc::new(SaysAlways), state.grants.of("c1", None)).ask(asked, Some("shell")).await;
        let desktop_file = dir.join("grants").join(DESKTOP_GRANTS_FILE);
        assert!(desktop_file.exists());

        let off = FileConfig { persist_grants: Some(false), ..FileConfig::default() };
        apply_grant_policy(&state, &config_path, &off);
        assert_eq!(state.grants.ttl_days(), None);
        assert!(!desktop_file.exists(), "and turning it off takes the file away");
        assert_eq!(state.grants.list().len(), 1, "while what was given stays until the app closes");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_window_is_shown_what_a_tool_and_its_task_say_about_their_work_and_the_models_words() {
        use warden_core::code_engine::{CodeEvent, ToolEvent, ToolStatus};
        use warden_core::model::StreamEvent;
        use warden_server_protocol::protocol::{ChatEventDto, LiveFeed, ToolStatusDto};

        let row = ToolEvent { call_id: "repo:c1".into(), tool: "bash".into(), title: "Repo: cargo test".into(), status: ToolStatus::Running };
        let from_tool = |event| StreamEvent::ToolProgress { tool: "code_task".into(), event };
        assert_eq!(
            LiveFeed::new().on_event(&from_tool(CodeEvent::Tool(row))),
            vec![ChatEventDto::Tool { call_id: "repo:c1".into(), tool: "bash".into(), title: "Repo: cargo test".into(), status: ToolStatusDto::Running }]
        );
        assert_eq!(LiveFeed::new().on_event(&from_tool(CodeEvent::Notice("Repo: retrying".into()))), vec![ChatEventDto::Notice { text: "Repo: retrying".into() }]);
        assert_eq!(
            LiveFeed::new().on_event(&from_tool(CodeEvent::TaskText { source: "Repo".into(), text: "running the tests".into() })),
            vec![ChatEventDto::Text { text: "running the tests".into(), source: Some("Repo".into()) }],
            "a task's words are shown, told apart from another task's"
        );
        assert!(LiveFeed::new().on_event(&from_tool(CodeEvent::Session("ses_1".into()))).is_empty(), "the session is not for showing");
        // The model's own words are shown as it writes them (P157); enough of them to be worth sending go out without waiting.
        let words = "the model's own words ".repeat(20);
        let mut feed = LiveFeed::new();
        assert!(feed.on_event(&StreamEvent::ContentDelta("Hello ".into())).is_empty(), "the first words wait for more");
        assert_eq!(
            feed.on_event(&StreamEvent::ContentDelta(words.clone())),
            vec![ChatEventDto::Text { text: format!("Hello {words}"), source: None }]
        );
    }

    #[test]
    fn a_turn_is_over_when_the_saved_messages_end_with_the_assistants_answer() {
        assert!(ends_with_an_answer(&[said(SavedRole::User), said(SavedRole::Assistant)]));
        assert!(!ends_with_an_answer(&[said(SavedRole::User)]), "the person's message alone has no answer yet");
        assert!(!ends_with_an_answer(&[said(SavedRole::Assistant), said(SavedRole::User)]));
        assert!(!ends_with_an_answer(&[]));
    }

    #[test]
    fn a_conversation_moves_into_a_project_that_exists_and_out_again_and_nothing_else_will_do() {
        let root = std::env::temp_dir().join(format!("warden-desktop-move-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let dir = root.join("conversations");
        let store = warden_core::project::ProjectStore::new(Arc::new(warden_core::memory::Vault::new(root.join("vault"))));
        store.save(&warden_core::project::Project { id: "tax".into(), name: "Tax".into(), description: String::new(), instructions: String::new(), workdir: None, code: false }).unwrap();
        let options = AppendOptions { title_seed: "t", create: true, ..Default::default() };
        append_messages(&dir, "c1", options, vec![said(SavedRole::User)]).unwrap();

        assert_eq!(move_conversation_in(&dir, &store, "c1", Some("tax")).unwrap().project_id.as_deref(), Some("tax"));
        assert_eq!(move_conversation_in(&dir, &store, "c1", None).unwrap().project_id, None);
        for (what, id, project) in [("a project that isn't there", "c1", Some("nope")), ("a bad project id", "c1", Some("../x")), ("a conversation that isn't there", "ghost", Some("tax")), ("a bad conversation id", "../c1", None)] {
            assert!(move_conversation_in(&dir, &store, id, project).is_err(), "{what}");
        }
        assert_eq!(warden_bootstrap::load_conversation(&dir, "c1").unwrap().unwrap().project_id, None, "a refused move changes nothing");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_conversation_is_renamed_and_deleted_and_nothing_else_will_do() {
        let root = std::env::temp_dir().join(format!("warden-desktop-rename-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let dir = root.join("conversations");
        let options = AppendOptions { title_seed: "t", create: true, ..Default::default() };
        append_messages(&dir, "c1", options, vec![said(SavedRole::User)]).unwrap();

        assert_eq!(rename_conversation_in(&dir, "c1", "  Trip to Rome  ").unwrap().title, "Trip to Rome");
        assert_eq!(rename_conversation_in(&dir, "c1", &"x".repeat(300)).unwrap().title.chars().count(), 120);
        for (what, id, title) in [("an empty title", "c1", "   "), ("a conversation that isn't there", "ghost", "A"), ("a bad conversation id", "../c1", "A")] {
            assert!(rename_conversation_in(&dir, id, title).is_err(), "{what}");
        }
        assert_eq!(warden_bootstrap::load_conversation(&dir, "c1").unwrap().unwrap().title.chars().count(), 120, "a refused rename changes nothing");

        assert!(delete_conversation_in(&dir, "c1", true).is_err(), "a running turn keeps its conversation");
        assert!(warden_bootstrap::load_conversation(&dir, "c1").unwrap().is_some());
        delete_conversation_in(&dir, "c1", false).unwrap();
        assert!(warden_bootstrap::load_conversation(&dir, "c1").unwrap().is_none());
        assert!(delete_conversation_in(&dir, "c1", false).is_err(), "it is gone now");
        assert!(delete_conversation_in(&dir, "../c1", false).is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    /// P157: the sidebar pins and archives a conversation, one flag at a time, and a refused call changes nothing.
    #[test]
    fn a_conversation_is_pinned_and_archived_and_nothing_else_will_do() {
        let root = std::env::temp_dir().join(format!("warden-desktop-flags-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let dir = root.join("conversations");
        let options = AppendOptions { title_seed: "t", create: true, ..Default::default() };
        append_messages(&dir, "c1", options, vec![said(SavedRole::User)]).unwrap();
        let updated_at = warden_bootstrap::load_conversation(&dir, "c1").unwrap().unwrap().updated_at;

        let pinned = set_conversation_flags_in(&dir, "c1", Some(true), None).unwrap();
        assert_eq!((pinned.pinned, pinned.archived, pinned.updated_at), (true, false, updated_at));
        let archived = set_conversation_flags_in(&dir, "c1", None, Some(true)).unwrap();
        assert_eq!((archived.pinned, archived.archived), (false, true), "archiving unpins");
        for (what, id, pinned, archived) in [("a conversation that isn't there", "ghost", Some(true), None), ("a bad conversation id", "../c1", Some(true), None), ("nothing to change", "c1", None, None)] {
            assert!(set_conversation_flags_in(&dir, id, pinned, archived).is_err(), "{what}");
        }
        let kept = warden_bootstrap::load_conversation(&dir, "c1").unwrap().unwrap();
        assert_eq!((kept.pinned, kept.archived), (false, true), "a refused call changes nothing");
        std::fs::remove_dir_all(&root).ok();
    }

    /// P157: the attach button takes images and PDFs, nothing else, and nothing the hub would refuse for its size.
    #[test]
    fn an_attachment_is_an_image_or_a_pdf_and_small_enough_for_a_turn() {
        for (extension, mime) in [("png", "image/png"), ("JPG", "image/jpeg"), ("jpeg", "image/jpeg"), ("webp", "image/webp"), ("gif", "image/gif"), ("pdf", "application/pdf"), ("PDF", "application/pdf")] {
            assert_eq!(attachment_mime_type_for_extension(extension), Some(mime), "{extension}");
        }
        for extension in ["", "txt", "exe", "svg", "docx"] {
            assert_eq!(attachment_mime_type_for_extension(extension), None, "{extension}");
        }
        for mime in ["image/png", "image/jpeg", "image/webp", "image/gif", "application/pdf"] {
            assert!(warden_core::model::USER_ATTACHMENT_MIME_TYPES.contains(&mime), "the hub takes {mime}");
        }

        let root = std::env::temp_dir().join(format!("warden-desktop-attach-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&root).unwrap();
        let small = root.join("note.pdf");
        std::fs::write(&small, b"%PDF-1.4").unwrap();
        let read = read_attachment(small.to_string_lossy().into_owned()).unwrap();
        assert_eq!((read.mime_type.as_str(), read.data.as_str()), ("application/pdf", "JVBERi0xLjQ="));

        let big = root.join("big.pdf");
        std::fs::write(&big, vec![0u8; MAX_ATTACHMENT_FILE_BYTES as usize + 1]).unwrap();
        let refused = read_attachment(big.to_string_lossy().into_owned()).err().unwrap();
        assert!(refused.contains("the most a message can carry is 9 MB"), "{refused}");
        assert_eq!(read_attachment(root.join("a.txt").to_string_lossy().into_owned()).err().as_deref(), Some("Unsupported file type"));
        std::fs::remove_dir_all(&root).ok();
    }

    /// P157: a text or code file goes into the message text. Only a listed extension, valid UTF-8, up to 1 MiB; the answer carries
    /// the file's name and not its path.
    #[test]
    fn a_text_file_is_read_when_its_extension_is_listed_it_is_utf8_and_small() {
        let root = std::env::temp_dir().join(format!("warden-desktop-textfile-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&root).unwrap();
        let path = |name: &str| root.join(name).to_string_lossy().into_owned();

        std::fs::write(root.join("notes.md"), "# Título\nação\n").unwrap();
        let read = read_text_file(path("notes.md")).unwrap();
        assert_eq!((read.name.as_str(), read.text.as_str()), ("notes.md", "# Título\nação\n"), "the name only, the text as it is");
        std::fs::write(root.join("MAIN.RS"), "fn main() {}").unwrap();
        assert_eq!(read_text_file(path("MAIN.RS")).unwrap().text, "fn main() {}", "the extension is matched in any case");

        for name in ["a.txt", "a.json", "a.csv", "a.py", "a.ts", "a.tsx", "a.toml", "a.yaml", "a.sh", "a.sql", "a.log"] {
            std::fs::write(root.join(name), "x").unwrap();
            assert!(read_text_file(path(name)).is_ok(), "{name}");
        }

        std::fs::write(root.join("photo.png"), "x").unwrap();
        std::fs::write(root.join("id_rsa"), "x").unwrap();
        std::fs::write(root.join(".env"), "SECRET=1").unwrap();
        for name in ["photo.png", "id_rsa", ".env"] {
            assert_eq!(read_text_file(path(name)).err().as_deref(), Some("Unsupported file type"), "{name}");
        }

        std::fs::write(root.join("bad.txt"), [0x66u8, 0xff, 0xfe, 0x00]).unwrap();
        let not_utf8 = read_text_file(path("bad.txt")).err().unwrap();
        assert!(not_utf8.contains("UTF-8"), "{not_utf8}");

        std::fs::write(root.join("exact.txt"), vec![b'a'; MAX_TEXT_FILE_BYTES as usize]).unwrap();
        assert_eq!(read_text_file(path("exact.txt")).unwrap().text.len(), MAX_TEXT_FILE_BYTES as usize, "exactly the cap still goes");
        std::fs::write(root.join("big.txt"), vec![b'a'; MAX_TEXT_FILE_BYTES as usize + 1]).unwrap();
        let too_big = read_text_file(path("big.txt")).err().unwrap();
        assert!(too_big.contains("the most a message can take is 1 MB"), "{too_big}");

        assert!(read_text_file(path("missing.txt")).is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    fn settings_test_dir(name: &str) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "warden-desktop-settings-{name}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Another writer holds the settings lock for a moment and changes the file before letting go (P236).
    fn another_writer_changes_settings(path: &std::path::Path, change: impl FnOnce(&mut FileConfig) + Send + 'static) -> std::sync::mpsc::Receiver<()> {
        let path = path.to_path_buf();
        let (ready, is_ready) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lock = warden_bootstrap::ConfigLock::acquire(&path).unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let mut config = load_config_from_path(&path, false).unwrap();
            change(&mut config);
            warden_bootstrap::save_config_locked(&lock, &config).unwrap();
        });
        is_ready
    }

    fn settings_payload(version: &str, enable_shell: bool) -> SettingsFormPayload {
        SettingsFormPayload {
            version: version.to_string(),
            providers: Vec::new(),
            active_provider: String::new(),
            vault_path: String::new(),
            generated_path: String::new(),
            tavily_key: String::new(),
            whisper_key: String::new(),
            enable_shell,
            mcp_servers: Vec::new(),
            agents: Vec::new(),
            git_sync: None,
            combos: Vec::new(),
            model_policies: None,
            outreach: None,
            tool_categories: None,
            persist_grants: None,
            grant_ttl_days: None,
            ssh_hosts: Vec::new(),
            limits: None,
            prices: Vec::new(),
        }
    }

    #[test]
    fn a_settings_save_with_the_current_version_writes_the_form() {
        let dir = settings_test_dir("current-version");
        let path = dir.join("config.toml");
        save_config(&path, &FileConfig::default()).unwrap();
        let version = settings_version(&path).unwrap();
        let saved = save_settings_config(&path, settings_payload(&version, true)).unwrap();
        assert_eq!(saved.enable_shell, Some(true));
        assert_eq!(load_config_from_path(&path, true).unwrap().enable_shell, Some(true));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_settings_save_whose_secret_changed_while_it_waited_is_refused_and_keeps_the_other_change() {
        let dir = settings_test_dir("changed-secret-lock");
        let path = dir.join("config.toml");
        let provider = |key: &str| ProviderConfig { id: "main".into(), kind: Provider::Gemini, api_key: Some(key.into()), base_url: None, model: None, node: None };
        save_config(&path, &FileConfig { providers: vec![provider("old-key")], ..Default::default() }).unwrap();
        let version = settings_version(&path).unwrap();
        let ready = another_writer_changes_settings(&path, |config| {
            config.providers[0].api_key = Some("new-key".into());
        });
        ready.recv().unwrap();
        let result = save_settings_config(&path, settings_payload(&version, true));
        let err = result.expect_err("the version the screen loaded is no longer the files'");
        assert!(err.contains("the settings changed since this screen loaded them"), "{err}");
        let loaded = load_config_from_path(&path, true).unwrap();
        assert_eq!(loaded.providers[0].api_key.as_deref(), Some("new-key"), "the other writer's key stays");
        assert_ne!(loaded.enable_shell, Some(true), "the refused form was not saved");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_settings_save_whose_config_changed_while_it_waited_is_refused_and_keeps_the_other_change() {
        let dir = settings_test_dir("changed-config-lock");
        let path = dir.join("config.toml");
        save_config(&path, &FileConfig::default()).unwrap();
        let version = settings_version(&path).unwrap();
        let ready = another_writer_changes_settings(&path, |config| config.topup_url = Some("https://example.com/credits".into()));
        ready.recv().unwrap();
        let result = save_settings_config(&path, settings_payload(&version, true));
        let err = result.expect_err("the version the screen loaded is no longer the file's");
        assert!(err.contains("the settings changed since this screen loaded them"), "{err}");
        let loaded = load_config_from_path(&path, true).unwrap();
        assert_eq!(loaded.topup_url.as_deref(), Some("https://example.com/credits"), "the other writer's change stays");
        assert_ne!(loaded.enable_shell, Some(true), "the refused form was not saved");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_org_edit_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let dir = settings_test_dir("org-lock");
        let path = dir.join("config.toml");
        save_config(&path, &FileConfig::default()).unwrap();
        let ready = another_writer_changes_settings(&path, |config| config.topup_url = Some("https://example.com/credits".into()));
        ready.recv().unwrap();
        let edit = warden_server_protocol::protocol::AgentOrgEdit::AddReport { id: "ana".into(), persona: "Ana helps".into(), role: None, reports_to: None };
        edit_agent_org_at(&path, &edit).unwrap();
        let loaded = load_config_from_path(&path, true).unwrap();
        assert_eq!(loaded.topup_url.as_deref(), Some("https://example.com/credits"), "the other writer's change stays");
        assert!(loaded.agents.iter().any(|a| a.id == "ana"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
