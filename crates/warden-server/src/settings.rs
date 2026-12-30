//! Settings over the wire (P78): what `RequestSettings`/`SaveSettings` answer, and the swappable
//! orchestrator a save reloads.
//!
//! A save is all-or-nothing. The pairing key is checked first (a device token alone can't change
//! settings), a new API key is refused on a connection that isn't encrypted or local, a change to what
//! reaches this machine (shell, MCP servers, SSH hosts, folders, the embedded hub; P119) is refused unless
//! the hub was started with `--allow-machine-settings` and the connection is encrypted or local, and the
//! file must still be the version the screen loaded. Then the new file is written and the host builds a
//! fresh orchestrator from it; if that fails (a provider with no key, say) the old file goes back
//! and nothing changes. Only then does the new orchestrator replace the old one. A turn already
//! running keeps the one it started with.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use warden_bootstrap::settings::{apply_hub_settings, config_version, hub_settings};
use warden_bootstrap::users::OrgAccess;
use warden_bootstrap::secrets::secrets_path;
use warden_bootstrap::{load_config_from_path, render_config, ConfigLock, FileConfig};
use warden_core::orchestrator::Orchestrator;
use warden_core::tool::Tool;
use warden_server_protocol::protocol::{AgentOrgEdit, CatalogAgentDto, CuratorDto, HubSettingsDto, HubSettingsUpdate, OrgAgentDto, TrustedPublisherDto};
use warden_server_protocol::ServerMessage;

/// How long a wrong pairing key waits before its answer, so guessing one over the socket is slow.
pub const WRONG_KEY_DELAY: Duration = Duration::from_secs(1);

/// How many sign-in attempts (a `Hello`) one address gets in `SIGN_IN_ATTEMPT_WINDOW` before it is turned away for
/// `SIGN_IN_LOCKOUT` (P142). A sign-in that works gives its attempt back, so only wrong guesses use these up.
pub const MAX_SIGN_IN_ATTEMPTS: u32 = 10;
pub const SIGN_IN_ATTEMPT_WINDOW: Duration = Duration::from_secs(10 * 60);
pub const SIGN_IN_LOCKOUT: Duration = Duration::from_secs(5 * 60);

/// The hub's orchestrator, which a settings save replaces while connections stay open. Each turn
/// takes `current()` once and keeps it for the whole turn.
///
/// Also carries the tools only the hub has (P93): the node tools, fixed (`set_extra_tools`), and the
/// tools of the MCP servers the connected nodes lend, which come and go with them
/// (`set_dynamic_tools`). Both sit on the current orchestrator and on every one a `replace` puts in,
/// so chat, the Warden API and scheduled tasks all get them.
#[derive(Clone)]
pub struct SharedOrchestrator {
    current: Arc<RwLock<Arc<Orchestrator>>>,
    parts: Arc<Mutex<Parts>>,
}

/// What `current` is built from, changed under one lock so two changes never lose each other.
struct Parts {
    /// The orchestrator as the settings built it, without the hub's own tools.
    base: Orchestrator,
    extras: Vec<Arc<dyn Tool>>,
    dynamic: Vec<Arc<dyn Tool>>,
}

impl SharedOrchestrator {
    pub fn new(orchestrator: Orchestrator) -> Self {
        Self::from(Arc::new(orchestrator))
    }

    pub fn current(&self) -> Arc<Orchestrator> {
        self.current.read().unwrap().clone()
    }

    pub fn replace(&self, orchestrator: Orchestrator) {
        self.change(|parts| parts.base = orchestrator);
    }

    /// Tools on every orchestrator from now on. Meant to be called once, when the hub starts serving.
    pub fn set_extra_tools(&self, tools: Vec<Arc<dyn Tool>>) {
        self.change(|parts| parts.extras = tools);
    }

    /// Replaces the tools that come and go (a node's MCP tools, P93) — called when a node joins or leaves.
    pub fn set_dynamic_tools(&self, tools: Vec<Arc<dyn Tool>>) {
        self.change(|parts| parts.dynamic = tools);
    }

    fn change(&self, edit: impl FnOnce(&mut Parts)) {
        let mut parts = self.parts.lock().unwrap_or_else(|e| e.into_inner());
        edit(&mut parts);
        let built = parts.extras.iter().chain(&parts.dynamic).fold(parts.base.clone(), |o, tool| o.with_tool(tool.clone()));
        *self.current.write().unwrap() = Arc::new(built);
    }
}

impl From<Arc<Orchestrator>> for SharedOrchestrator {
    fn from(orchestrator: Arc<Orchestrator>) -> Self {
        let parts = Parts { base: orchestrator.as_ref().clone(), extras: Vec::new(), dynamic: Vec::new() };
        Self { current: Arc::new(RwLock::new(orchestrator)), parts: Arc::new(Mutex::new(parts)) }
    }
}

/// What a hub process knows about its own settings: where its config file is and how it builds an
/// orchestrator from it (the standalone `warden-server` and the desktop's embedded hub differ in
/// both). Without one, the hub answers every settings request with an error.
#[async_trait]
pub trait SettingsHost: Send + Sync {
    fn config_path(&self) -> PathBuf;

    /// A fresh orchestrator from the file at `config_path()`, built the way this hub started.
    async fn build(&self) -> anyhow::Result<Orchestrator>;

    /// Caveats outside the file, e.g. a command-line flag that wins over it. One sentence each.
    fn notes(&self) -> Vec<String> {
        Vec::new()
    }

    /// Called with the new orchestrator once a save has put it in place — the desktop hands it to
    /// its own chat too.
    fn installed(&self, _orchestrator: &Orchestrator) {}
}

/// Whether a connection may carry a new API key: TLS, or a peer on this same machine.
pub fn is_secure(tls: bool, peer: std::net::IpAddr) -> bool {
    let local = match peer {
        std::net::IpAddr::V4(ip) => ip.is_loopback(),
        std::net::IpAddr::V6(ip) => ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
    };
    tls || local
}

/// Compares every byte, so how long a wrong key takes says nothing about how much of it was right.
pub(crate) fn keys_match(provided: &str, expected: &str) -> bool {
    let (a, b) = (provided.as_bytes(), expected.as_bytes());
    if a.is_empty() || a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn tool_names(orchestrator: &Orchestrator) -> Vec<String> {
    let mut names: Vec<String> = orchestrator.tools().iter().map(|t| t.spec().name).collect();
    names.sort();
    names.dedup();
    names
}

/// Whether this connection may save what reaches the hub's machine (P119), and if not, why: the hub has
/// to have been started to allow it (`--allow-machine-settings`), and the connection has to be encrypted
/// or local, the same rule a new API key is held to.
pub fn machine_gate(allow_machine: bool, secure: bool) -> Result<(), &'static str> {
    if !allow_machine {
        return Err("This hub was started without --allow-machine-settings, so the shell, MCP servers, SSH hosts, folders and embedded hub can only be changed on its own machine");
    }
    if !secure {
        return Err("The shell, MCP servers, SSH hosts, folders and embedded hub only change over an encrypted connection (https://) or from the hub's own machine");
    }
    Ok(())
}

fn view(host: &dyn SettingsHost, config: &FileConfig, orchestrator: &Orchestrator, access: &SettingsAccess<'_>) -> HubSettingsDto {
    let mut settings = hub_settings(config, tool_names(orchestrator), host.notes());
    match machine_gate(access.allow_machine, access.secure) {
        Ok(()) => settings.machine.writable = true,
        Err(reason) => settings.machine.blocked_reason = reason.to_string(),
    }
    settings
}

pub(crate) fn settings_error(request_id: u64, message: impl Into<String>) -> ServerMessage {
    ServerMessage::SettingsError { request_id, message: message.into(), conflict: false, auth_rejected: false }
}

const NO_SETTINGS: &str = "this hub doesn't offer its settings over the network";

/// What the settings handlers need from the hub and from the connection asking.
pub struct SettingsAccess<'a> {
    /// `None` on a hub that doesn't offer its settings.
    pub host: Option<&'a dyn SettingsHost>,
    pub shared: &'a SharedOrchestrator,
    /// Serializes saves on this hub, so two screens saving at once can't both pass the version check.
    pub lock: &'a tokio::sync::Mutex<()>,
    /// The hub's pairing key, which a save must repeat.
    pub auth_key: &'a str,
    /// Whether this connection may carry a new API key (`is_secure`).
    pub secure: bool,
    /// Whether the hub was started to let a save change what reaches its machine (`--allow-machine-settings`).
    pub allow_machine: bool,
    /// Who is asking, for the log line a machine change leaves. `None` where there is no connection to name.
    pub peer: Option<std::net::IpAddr>,
}

/// Answers `RequestSettings`.
pub fn handle_request_settings(access: &SettingsAccess<'_>, request_id: u64) -> ServerMessage {
    let Some(host) = access.host else {
        return settings_error(request_id, NO_SETTINGS);
    };
    let path = host.config_path();
    let loaded = config_version(&path).and_then(|version| Ok((version, load_config_from_path(&path, false)?)));
    match loaded {
        Ok((version, config)) => ServerMessage::Settings {
            request_id,
            settings: view(host, &config, &access.shared.current(), access),
            version,
            secrets_writable: access.secure,
        },
        Err(err) => settings_error(request_id, format!("{err:#}")),
    }
}

/// Answers `SaveSettings`. `grants` is the hub's "always" (P122), told at once how the saved `persist_grants` and `grant_ttl_days` want
/// them kept; `None` where the hub has none.
pub async fn handle_save_settings(
    access: &SettingsAccess<'_>,
    grants: Option<&crate::grant_registry::GrantRegistry>,
    request_id: u64,
    pairing_key: &str,
    base_version: &str,
    update: HubSettingsUpdate,
) -> ServerMessage {
    let Some(host) = access.host else {
        return settings_error(request_id, NO_SETTINGS);
    };
    let (shared, secure) = (access.shared, access.secure);
    let _saving = access.lock.lock().await;
    if !keys_match(pairing_key, access.auth_key) {
        tokio::time::sleep(WRONG_KEY_DELAY).await;
        return ServerMessage::SettingsError { request_id, message: "wrong pairing key".to_string(), conflict: false, auth_rejected: true };
    }
    if update.sets_a_secret() && !secure {
        return settings_error(
            request_id,
            "API keys can only be changed over an encrypted connection (https://) or from the hub's own machine — nothing was saved",
        );
    }
    // What reaches this machine (P119) is held to a stricter gate than the rest of a save: refused
    // before anything is read, let alone written.
    if update.machine.is_some() {
        if let Err(reason) = machine_gate(access.allow_machine, secure) {
            return settings_error(request_id, format!("{reason} — nothing was saved"));
        }
    }

    let path = host.config_path();
    let previous = match read_optional(&path) {
        Ok(bytes) => bytes,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    if warden_core::memory::content_version(previous.as_deref().unwrap_or_default()) != base_version {
        return ServerMessage::SettingsError {
            request_id,
            message: "the settings changed since this screen loaded them — reload to see the current ones".to_string(),
            conflict: true,
            auth_rejected: false,
        };
    }
    // Read before the config is loaded, so a key changed from here on is noticed at the write (P236).
    let previous_secrets = match read_secrets(&path) {
        Ok(bytes) => bytes,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    let existing = match load_config_from_path(&path, false) {
        Ok(config) => config,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    // A second read of the file, only to tell the log what a machine change changed (`FileConfig` isn't `Clone`).
    let before = update.machine.is_some().then(|| load_config_from_path(&path, false).ok()).flatten();
    let config = match apply_hub_settings(existing, update) {
        Ok(config) => config,
        Err(message) => return settings_error(request_id, message),
    };

    let written = match write_config(&path, previous.as_deref(), previous_secrets.as_deref(), &config) {
        Ok(Some(written)) => written,
        Ok(None) => return changed_meanwhile(request_id),
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    let orchestrator = match host.build().await {
        Ok(orchestrator) => orchestrator,
        Err(err) => {
            let restored = put_back(&path, &previous, &previous_secrets, &written);
            let mut message = format!("settings not saved — the hub couldn't start with them: {err:#}");
            if let Err(restore_err) = restored {
                message.push_str(&format!(" (and putting the previous file back failed: {restore_err:#})"));
            }
            return settings_error(request_id, message);
        }
    };

    // Now it is in force: say so in the hub's log, naming what changed and never a value.
    if let Some(before) = before {
        let from = access.peer.map(|ip| ip.to_string()).unwrap_or_else(|| "an unknown peer".to_string());
        tracing::warn!(%from, "machine settings changed: {}", warden_bootstrap::machine_settings::machine_change_summary(&before, &config));
    }
    let settings = view(host, &config, &orchestrator, access);
    host.installed(&orchestrator);
    shared.replace(orchestrator);
    if let Some(grants) = grants {
        grants.set_policy(warden_bootstrap::grant_policy(&path, &config));
    }
    // The version of what this save wrote, not of what the file holds after the restart: a change made meanwhile then makes the
    // screen's next save a conflict instead of being replaced by it (P236).
    ServerMessage::SettingsSaved { request_id, settings, version: warden_core::memory::content_version(&written.config) }
}

/// Answers `EditAgentOrg` (P120): one change to the organization of the agents from the tree, with the pairing key. It writes only the
/// agents (and what lists them) and starts the hub's orchestrator again, so a manager's reach follows the tree at once. Answered like a
/// save: the new settings, or an error that says why nothing changed.
pub async fn handle_edit_agent_org(access: &SettingsAccess<'_>, request_id: u64, pairing_key: &str, edit: &AgentOrgEdit) -> ServerMessage {
    let Some(host) = access.host else {
        return settings_error(request_id, NO_SETTINGS);
    };
    let _saving = access.lock.lock().await;
    if !keys_match(pairing_key, access.auth_key) {
        tokio::time::sleep(WRONG_KEY_DELAY).await;
        return ServerMessage::SettingsError { request_id, message: "wrong pairing key".to_string(), conflict: false, auth_rejected: true };
    }
    let (config, orchestrator, version) = match save_org_edit(host, request_id, edit, |_| Ok(())).await {
        Ok(done) => done,
        Err(reply) => return *reply,
    };
    // P140: a ready-made agent works with skills of the skills gallery, so they go in the vault with it, without replacing any the
    // person has. The agent is already saved: a skill that can't be written leaves it in place (the person can add the skill by hand).
    if let AgentOrgEdit::InstallCatalogAgent { id, .. } = edit {
        if let Some(entry) = warden_bootstrap::agent_catalog::entries().iter().find(|e| &e.id == id) {
            let done = warden_bootstrap::agent_catalog::install_skills(&warden_core::skill::SkillStore::new(orchestrator.vault().clone()), entry);
            tracing::info!(agent = %id, installed = ?done.installed, kept = ?done.kept, "installed a gallery agent");
        }
    }
    let settings = view(host, &config, &orchestrator, access);
    host.installed(&orchestrator);
    access.shared.replace(orchestrator);
    ServerMessage::SettingsSaved { request_id, settings, version }
}

/// Writes one organization edit and starts the orchestrator on it, putting the previous file back when the hub can't start with the
/// new one. `allow` looks at the config as it is on disk before anything changes (a member's access is read there, not trusted from
/// the connection). The caller holds the settings lock, and installs the orchestrator this hands back. With it comes the version of
/// the config file as this edit wrote it.
async fn save_org_edit(
    host: &dyn SettingsHost,
    request_id: u64,
    edit: &AgentOrgEdit,
    allow: impl FnOnce(&FileConfig) -> Result<(), Box<ServerMessage>>,
) -> Result<(FileConfig, Orchestrator, String), Box<ServerMessage>> {
    let fail = |message: String| Box::new(settings_error(request_id, message));
    let path = host.config_path();
    let previous = read_optional(&path).map_err(|err| fail(format!("{err:#}")))?;
    let previous_secrets = read_secrets(&path).map_err(|err| fail(format!("{err:#}")))?;
    let mut config = load_config_from_path(&path, false).map_err(|err| fail(format!("{err:#}")))?;
    allow(&config)?;
    warden_bootstrap::org_edit::apply_org_edit(&mut config, edit).map_err(fail)?;
    let written = write_config(&path, previous.as_deref(), previous_secrets.as_deref(), &config)
        .map_err(|err| fail(format!("{err:#}")))?
        .ok_or_else(|| Box::new(changed_meanwhile(request_id)))?;
    match host.build().await {
        Ok(orchestrator) => Ok((config, orchestrator, warden_core::memory::content_version(&written.config))),
        Err(err) => {
            let restored = put_back(&path, &previous, &previous_secrets, &written);
            let mut message = format!("not changed — the hub couldn't start with it: {err:#}");
            if let Err(restore_err) = restored {
                message.push_str(&format!(" (and putting the previous file back failed: {restore_err:#})"));
            }
            Err(fail(message))
        }
    }
}

pub(crate) fn org_refusal(request_id: u64, message: &str) -> Box<ServerMessage> {
    Box::new(ServerMessage::SettingsError { request_id, message: message.to_string(), conflict: false, auth_rejected: true })
}

/// The agents of the organization as a member sees them: the owner's, each with its position and superior and nothing else. A member's
/// own agents (P84) are not in the tree.
pub fn org_agents(config: &FileConfig) -> Vec<OrgAgentDto> {
    config.agents.iter().filter(|a| a.owner.is_none()).map(|a| OrgAgentDto { id: a.id.clone(), role: a.role.clone(), reports_to: a.reports_to.clone() }).collect()
}

fn org_access_of(config: &FileConfig, member: &str) -> OrgAccess {
    config.users.iter().find(|u| u.id == member).map(|u| u.org_access).unwrap_or_default()
}

/// Answers `ListAgentOrg` (P120): the tree, for the owner or for a member whose access is `view` or `edit`. The access is read from the
/// config on disk at the moment of the request, so taking it away takes effect on the next one.
pub async fn handle_list_agent_org(access: &SettingsAccess<'_>, request_id: u64, member: Option<&str>) -> ServerMessage {
    let Some(host) = access.host else {
        return settings_error(request_id, NO_SETTINGS);
    };
    let _reading = access.lock.lock().await;
    let config = match load_config_from_path(&host.config_path(), false) {
        Ok(config) => config,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    let level = member.map_or(OrgAccess::Edit, |id| org_access_of(&config, id));
    if !level.can_view() {
        return *org_refusal(request_id, NO_ORG_ACCESS);
    }
    ServerMessage::AgentOrgList { request_id, agents: org_agents(&config), access: level.as_str().to_string() }
}

/// Answers `ListAgentCatalog` (P140): the gallery of ready-made agents, each with its state among the owner's agents. The owner's only,
/// because the state looks at their agents (a member's reach for it is refused, like every other hub-wide view).
/// The trusted keys as they go on the wire: only the usable ones, the same that a package preview measures against.
fn publisher_dtos(config: &FileConfig) -> Vec<TrustedPublisherDto> {
    warden_bootstrap::skill_package::usable_publishers(&config.trusted_publishers).into_iter().map(|p| TrustedPublisherDto { key: p.key, name: p.name }).collect()
}

/// Answers `ListTrustedPublishers` (P160): the keys whose skill packages the owner trusts. The owner's only.
pub async fn handle_list_trusted_publishers(access: &SettingsAccess<'_>, request_id: u64, member: Option<&str>) -> ServerMessage {
    if member.is_some() {
        return *org_refusal(request_id, "only the workspace's owner sees that");
    }
    let Some(host) = access.host else {
        return settings_error(request_id, NO_SETTINGS);
    };
    let _reading = access.lock.lock().await;
    match load_config_from_path(&host.config_path(), false) {
        Ok(config) => ServerMessage::TrustedPublishers { request_id, publishers: publisher_dtos(&config) },
        Err(err) => settings_error(request_id, format!("{err:#}")),
    }
}

/// Answers `SaveTrustedPublishers` (P160): replaces `[[trusted_publishers]]` with `publishers` once they check out, under the settings
/// lock and the pairing key like any change of the owner's. Trusting a key only changes the label a package preview shows, so unlike
/// the machine's settings this does not need `--allow-machine-settings`, and nothing is started again: the list is read from the file
/// at each preview.
pub async fn handle_save_trusted_publishers(access: &SettingsAccess<'_>, request_id: u64, member: Option<&str>, pairing_key: &str, publishers: &[TrustedPublisherDto]) -> ServerMessage {
    if member.is_some() {
        return *org_refusal(request_id, "only the workspace's owner changes that");
    }
    let Some(host) = access.host else {
        return settings_error(request_id, NO_SETTINGS);
    };
    let _saving = access.lock.lock().await;
    if !keys_match(pairing_key, access.auth_key) {
        tokio::time::sleep(WRONG_KEY_DELAY).await;
        return ServerMessage::SettingsError { request_id, message: "wrong pairing key".to_string(), conflict: false, auth_rejected: true };
    }
    let list: Vec<_> = publishers.iter().map(|p| warden_bootstrap::skill_package::TrustedPublisher { key: p.key.clone(), name: p.name.clone() }).collect();
    let valid = match warden_bootstrap::skill_package::validate_publishers(&list) {
        Ok(valid) => valid,
        Err(message) => return settings_error(request_id, format!("{message} — nothing was saved")),
    };
    let path = host.config_path();
    let previous = match read_optional(&path) {
        Ok(previous) => previous,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    let previous_secrets = match read_secrets(&path) {
        Ok(bytes) => bytes,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    let mut config = match load_config_from_path(&path, false) {
        Ok(config) => config,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    config.trusted_publishers = valid;
    match write_config(&path, previous.as_deref(), previous_secrets.as_deref(), &config) {
        Ok(Some(_)) => ServerMessage::TrustedPublishers { request_id, publishers: publisher_dtos(&config) },
        Ok(None) => changed_meanwhile(request_id),
        Err(err) => settings_error(request_id, format!("{err:#}")),
    }
}

/// Answers `SaveCurators` (P160): replaces `[[curators]]` with `curators` once they check out, under the settings lock and the pairing
/// key like any change of the owner's. Like the trusted keys it only says where to look and whom to believe, so it does not need
/// `--allow-machine-settings`, and nothing is started again: the list is read from the file at each fetch.
pub async fn handle_save_curators(access: &SettingsAccess<'_>, request_id: u64, member: Option<&str>, pairing_key: &str, curators: &[CuratorDto]) -> ServerMessage {
    if member.is_some() {
        return *org_refusal(request_id, "only the workspace's owner changes that");
    }
    let Some(host) = access.host else {
        return settings_error(request_id, NO_SETTINGS);
    };
    let _saving = access.lock.lock().await;
    if !keys_match(pairing_key, access.auth_key) {
        tokio::time::sleep(WRONG_KEY_DELAY).await;
        return ServerMessage::SettingsError { request_id, message: "wrong pairing key".to_string(), conflict: false, auth_rejected: true };
    }
    let list: Vec<_> = curators.iter().map(|c| warden_bootstrap::curator::Curator { name: c.name.clone(), key: c.key.clone(), url: c.url.clone() }).collect();
    let valid = match warden_bootstrap::curator::validate_curators(&list) {
        Ok(valid) => valid,
        Err(message) => return settings_error(request_id, format!("{message} — nothing was saved")),
    };
    let path = host.config_path();
    let previous = match read_optional(&path) {
        Ok(previous) => previous,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    let previous_secrets = match read_secrets(&path) {
        Ok(bytes) => bytes,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    let mut config = match load_config_from_path(&path, false) {
        Ok(config) => config,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    config.curators = valid;
    match write_config(&path, previous.as_deref(), previous_secrets.as_deref(), &config) {
        Ok(Some(_)) => ServerMessage::Curators { request_id, curators: crate::curators::curator_dtos(&config) },
        Ok(None) => changed_meanwhile(request_id),
        Err(err) => settings_error(request_id, format!("{err:#}")),
    }
}

pub async fn handle_list_agent_catalog(access: &SettingsAccess<'_>, request_id: u64, member: Option<&str>) -> ServerMessage {
    if member.is_some() {
        return *org_refusal(request_id, "only the workspace's owner sees that");
    }
    let Some(host) = access.host else {
        return settings_error(request_id, NO_SETTINGS);
    };
    let _reading = access.lock.lock().await;
    let config = match load_config_from_path(&host.config_path(), false) {
        Ok(config) => config,
        Err(err) => return settings_error(request_id, format!("{err:#}")),
    };
    let skill_store = warden_core::skill::SkillStore::new(access.shared.current().vault().clone());
    let entries = warden_bootstrap::agent_catalog::entries()
        .iter()
        .map(|entry| CatalogAgentDto {
            id: entry.id.clone(),
            role: entry.role.clone(),
            description: entry.description.clone(),
            skills: entry.skills.clone(),
            skills_kept: warden_bootstrap::agent_catalog::skills_kept(&skill_store, entry),
            status: warden_bootstrap::agent_catalog::status(&config, entry).as_str().to_string(),
        })
        .collect();
    ServerMessage::AgentCatalog { request_id, entries }
}

const NO_ORG_ACCESS: &str ="the workspace's owner hasn't given you access to the organization of the agents";

/// Answers a member's `EditAgentOrg` (P120): their session is the authorization, as long as the owner gave them `edit`. Only the three
/// edits of the tree are theirs; the delegation models and model policies are the owner's. Same rules and same restart as the owner's
/// edit, answered with the tree they may see.
pub async fn handle_member_edit_agent_org(access: &SettingsAccess<'_>, request_id: u64, member: &str, edit: &AgentOrgEdit) -> ServerMessage {
    let Some(host) = access.host else {
        return settings_error(request_id, NO_SETTINGS);
    };
    if !matches!(edit, AgentOrgEdit::SetPosition { .. } | AgentOrgEdit::AddReport { .. } | AgentOrgEdit::Remove { .. }) {
        return *org_refusal(request_id, "only the workspace's owner changes that");
    }
    let _saving = access.lock.lock().await;
    let allow = |config: &FileConfig| match org_access_of(config, member).can_edit() {
        true => Ok(()),
        false => Err(org_refusal(request_id, "the workspace's owner hasn't let you change the organization of the agents")),
    };
    let (config, orchestrator, _) = match save_org_edit(host, request_id, edit, allow).await {
        Ok(done) => done,
        Err(reply) => return *reply,
    };
    host.installed(&orchestrator);
    access.shared.replace(orchestrator);
    ServerMessage::AgentOrgList { request_id, agents: org_agents(&config), access: OrgAccess::Edit.as_str().to_string() }
}

fn read_optional(path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("failed to read config file at {}", path.display())),
    }
}

/// `read_optional` for the secrets file next to `config_path`, naming it for what it is.
fn read_secrets(config_path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    let path = secrets_path(config_path);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("failed to read secrets file at {}", path.display())),
    }
}

/// What a save left on disk, so that undoing it undoes only that.
struct Written {
    config: Vec<u8>,
    secrets: Option<Vec<u8>>,
}

/// The answer to a save that would have written over somebody else's change (P236).
fn changed_meanwhile(request_id: u64) -> ServerMessage {
    ServerMessage::SettingsError {
        request_id,
        message: "the settings changed while this was being saved — nothing was saved, reload and try again".to_string(),
        conflict: true,
        auth_rejected: false,
    }
}

/// Whether the config file and the secrets file next to it hold exactly these bytes (`None`: the file is not there). Taken under the
/// `ConfigLock`, the answer holds until the write that follows against every writer that takes the lock too; an editor or a system
/// with no file locks can still come in between.
fn on_disk(path: &Path, config: Option<&[u8]>, secrets: Option<&[u8]>) -> anyhow::Result<bool> {
    Ok(read_optional(path)?.as_deref() == config && read_secrets(path)?.as_deref() == secrets)
}

/// `save_config`, but through a temporary file and a rename, so a reader never sees half a file.
/// Merged into `previous` (the file as it was read for the version check), keeping its comments
/// (P82). `None`, and nothing written, when either file is no longer what the caller read (P236): the config it built would undo
/// the other writer's change.
fn write_config(path: &Path, previous: Option<&[u8]>, previous_secrets: Option<&[u8]>, config: &FileConfig) -> anyhow::Result<Option<Written>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("failed to create config directory at {}", parent.display()))?;
    }
    // P131: the secrets (provider keys, MCP values, `[api_keys]`) go to `config.secrets.toml` first, as in `save_config`; before this the
    // hub's own save wrote them back into `config.toml` in plain text.
    // P236: the two files are written as one turn, after any other writer's.
    let lock = ConfigLock::acquire(path)?;
    if !on_disk(path, previous, previous_secrets)? {
        return Ok(None);
    }
    let previous = previous.and_then(|bytes| std::str::from_utf8(bytes).ok());
    let stripped = warden_bootstrap::secrets::store_and_strip(config, &lock, previous)?;
    let contents = render_config(previous, &stripped)?;
    // Read before the config goes in: failing afterwards would leave a change nobody knows how to undo.
    let secrets = read_secrets(path)?;
    write_atomic(path, contents.as_bytes())?;
    Ok(Some(Written { config: contents.into_bytes(), secrets }))
}

/// Undoes `write_config`: the config file and the secrets file next to it go back to what they were (a file there was not goes away).
/// Both, because the save moved the secrets across: a config put back alone would run on the keys the refused save wrote.
/// Only what the save left (`written`) is undone: if either file changed since, both stay as they are (P236).
fn put_back(path: &Path, previous: &Option<Vec<u8>>, previous_secrets: &Option<Vec<u8>>, written: &Written) -> anyhow::Result<()> {
    // P236: with no lock, or with files that can't be read, nothing is undone and nobody has looked at the disk: the refused
    // settings may still be there, and that is what the person has to hear.
    let still_refused = |err: anyhow::Error| {
        // The lock's own "busy" text speaks of a save that did not happen, which is not what failed here.
        let cause = format!("{err:#}").replace("; the settings were not saved, try again", "");
        tracing::warn!("could not put the previous settings back: {cause}");
        anyhow::anyhow!("the refused settings may still be in config.toml and its secrets file: check them before restarting the hub")
    };
    let _lock = ConfigLock::acquire(path).map_err(still_refused)?;
    if !on_disk(path, Some(&written.config), written.secrets.as_deref()).map_err(still_refused)? {
        tracing::warn!("the refused settings were not undone: config.toml or its secrets file changed since they were written");
        anyhow::bail!("the settings were changed again before the refused ones could be undone: check config.toml and its secrets file before restarting the hub");
    }
    match previous {
        Some(bytes) => write_atomic(path, bytes)?,
        None => std::fs::remove_file(path).context("failed to remove the new config file")?,
    }
    let secrets = secrets_path(path);
    match previous_secrets {
        Some(bytes) => warden_bootstrap::secrets::write_private(&secrets, bytes),
        None => match std::fs::remove_file(&secrets) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err).context("failed to remove the new secrets file"),
            _ => Ok(()),
        },
    }
}

/// Through `write_private` (P237): the file holds the git sync token and the pairing key, so it is for its owner only, as the one
/// `save_config` writes.
fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    // A hub before P237 staged the whole file, open to others, under this name; a crash could leave it there.
    if let Some(name) = path.file_name() {
        // Best effort: there is normally nothing there, and a save doesn't depend on it.
        let _ = std::fs::remove_file(path.with_file_name(format!(".{}.saving", name.to_string_lossy())));
    }
    warden_bootstrap::secrets::write_private(path, bytes).with_context(|| format!("failed to write config file at {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool that only has a name — enough to see which orchestrator carries it.
    struct Named(&'static str);

    #[async_trait]
    impl Tool for Named {
        fn spec(&self) -> warden_core::tool::ToolSpec {
            warden_core::tool::ToolSpec { name: self.0.to_string(), description: String::new(), parameters: serde_json::json!({ "type": "object" }) }
        }

        async fn call(&self, _args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
            Ok(serde_json::Value::Null)
        }
    }

    struct Silent;

    #[async_trait]
    impl warden_core::model::ModelProvider for Silent {
        async fn chat_stream(&self, _messages: Vec<warden_core::model::Message>, _tools: Vec<warden_core::tool::ToolSpec>) -> anyhow::Result<warden_core::model::ChatStream> {
            anyhow::bail!("not called")
        }
    }

    fn tool_names(shared: &SharedOrchestrator) -> Vec<String> {
        shared.current().tools().iter().map(|t| t.spec().name).collect()
    }

    #[test]
    fn extra_tools_survive_a_replace() {
        let vault = Arc::new(warden_core::memory::Vault::new(std::env::temp_dir().join("warden-shared-extras-test")));
        let shared = SharedOrchestrator::new(Orchestrator::new(Arc::new(Silent), vault.clone()));
        shared.set_extra_tools(vec![Arc::new(Named("list_nodes"))]);
        assert!(tool_names(&shared).contains(&"list_nodes".to_string()));
        // A settings save or a sync puts a fresh orchestrator in: the hub's own tools stay.
        shared.replace(Orchestrator::new(Arc::new(Silent), vault));
        assert_eq!(tool_names(&shared).iter().filter(|n| *n == "list_nodes").count(), 1);

        // A node joins with an MCP tool, then leaves: the fixed tools stay through both.
        shared.set_dynamic_tools(vec![Arc::new(Named("casa__query"))]);
        let names = tool_names(&shared);
        assert!(names.contains(&"casa__query".to_string()) && names.contains(&"list_nodes".to_string()));
        shared.set_dynamic_tools(Vec::new());
        let names = tool_names(&shared);
        assert!(!names.contains(&"casa__query".to_string()) && names.contains(&"list_nodes".to_string()));
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    use warden_bootstrap::{bootstrap, Overrides};
    use warden_server_protocol::protocol::{AdvancedSettingsDto, BotsSettingsDto, MachineEditDto, McpServerEditDto, ProviderEditDto, SecretEdit, SecretEntryEdit, SshHostDto};

    const KEY: &str = "pairing-key-0123456789";

    struct TestHost {
        dir: PathBuf,
        installed: AtomicUsize,
    }

    #[async_trait]
    impl SettingsHost for TestHost {
        fn config_path(&self) -> PathBuf {
            self.dir.join("config.toml")
        }

        async fn build(&self) -> anyhow::Result<Orchestrator> {
            bootstrap(Some(self.config_path().to_str().unwrap()), Overrides::default(), self.dir.join("vault")).await
        }

        fn notes(&self) -> Vec<String> {
            vec!["--model wins".to_string()]
        }

        fn installed(&self, _orchestrator: &Orchestrator) {
            self.installed.fetch_add(1, Ordering::SeqCst);
        }
    }

    const START: &str = r#"
enable_shell = false # desligado de propósito
active_provider = "main"

[api_keys]
whisper = "sk-whisper-kept-secret-abcdef"

# o provedor principal
[[providers]]
id = "main"
kind = "anthropic"
api_key = "sk-ant-original-secret-9999"
"#;

    /// The secrets file next to the test's config (`config.secrets.toml`), empty when there is none.
    fn secrets_text(host: &TestHost) -> String {
        std::fs::read_to_string(warden_bootstrap::secrets::secrets_path(&host.config_path())).unwrap_or_default()
    }

    async fn setup(name: &str) -> (TestHost, SharedOrchestrator) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "warden-hub-settings-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), START).unwrap();
        let host = TestHost { dir, installed: AtomicUsize::new(0) };
        let shared = SharedOrchestrator::new(host.build().await.unwrap());
        (host, shared)
    }

    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn access<'a>(host: Option<&'a dyn SettingsHost>, shared: &'a SharedOrchestrator, lock: &'a tokio::sync::Mutex<()>, secure: bool) -> SettingsAccess<'a> {
        SettingsAccess { host, shared, lock, auth_key: KEY, secure, allow_machine: false, peer: None }
    }

    fn load(host: &TestHost, shared: &SharedOrchestrator, secure: bool) -> (HubSettingsDto, String, bool) {
        match handle_request_settings(&access(Some(host), shared, &LOCK, secure), 1) {
            ServerMessage::Settings { settings, version, secrets_writable, .. } => (settings, version, secrets_writable),
            other => panic!("{other:?}"),
        }
    }

    fn untouched(settings: &HubSettingsDto) -> HubSettingsUpdate {
        HubSettingsUpdate {
            providers: settings
                .providers
                .iter()
                .map(|p| ProviderEditDto {
                    original_id: Some(p.id.clone()),
                    id: p.id.clone(),
                    kind: p.kind.clone(),
                    base_url: p.base_url.clone(),
                    model: p.model.clone(),
                    node: p.node.clone(),
                    api_key: SecretEdit::Keep,
                })
                .collect(),
            active_provider: settings.active_provider.clone(),
            agents: settings.agents.clone(),
            tavily_key: SecretEdit::Keep,
            whisper_key: SecretEdit::Keep,
            limits: settings.limits.clone(),
            prices: settings.prices.clone(),
            git_sync: None,
            combos: None,
            model_policies: None,
            outreach: None,
            tool_categories: None,
            persist_grants: None,
            grant_ttl_days: None,
            bots: None,
            telegram_token: SecretEdit::Keep,
            advanced: None,
            machine: None,
        }
    }

    async fn save(host: &TestHost, shared: &SharedOrchestrator, secure: bool, key: &str, version: &str, update: HubSettingsUpdate) -> ServerMessage {
        let lock = tokio::sync::Mutex::new(());
        handle_save_settings(&access(Some(host), shared, &lock, secure), None, 2, key, version, update).await
    }

    /// The same, on a hub started with `--allow-machine-settings` (or not).
    async fn save_machine(host: &TestHost, shared: &SharedOrchestrator, allow: bool, secure: bool, key: &str, version: &str, update: HubSettingsUpdate) -> ServerMessage {
        let lock = tokio::sync::Mutex::new(());
        let access = SettingsAccess { allow_machine: allow, ..access(Some(host), shared, &lock, secure) };
        handle_save_settings(&access, None, 2, key, version, update).await
    }

    fn machine_edit(settings: &HubSettingsDto) -> MachineEditDto {
        MachineEditDto {
            enable_shell: settings.machine.enable_shell,
            vault_path: settings.machine.vault_path.clone(),
            generated_path: settings.machine.generated_path.clone(),
            mcp_servers: Vec::new(),
            ssh_hosts: settings.machine.ssh_hosts.clone(),
            embedded_server: None,
        }
    }

    fn has_tool(shared: &SharedOrchestrator, name: &str) -> bool {
        shared.current().tools().iter().any(|t| t.spec().name == name)
    }

    /// P119: the view says whether the machine slice can be saved, and why not.
    #[tokio::test]
    async fn the_view_says_whether_the_machine_settings_can_be_saved_and_why_not() {
        let (host, shared) = setup("machine-view").await;
        let reason = |allow: bool, secure: bool| {
            let reply = handle_request_settings(&SettingsAccess { allow_machine: allow, ..access(Some(&host), &shared, &LOCK, secure) }, 1);
            let ServerMessage::Settings { settings, .. } = reply else { panic!("{reply:?}") };
            (settings.machine.writable, settings.machine.blocked_reason)
        };
        let (writable, why) = reason(false, true);
        assert!(!writable && why.contains("--allow-machine-settings"), "{why}");
        let (writable, why) = reason(true, false);
        assert!(!writable && why.contains("encrypted connection"), "{why}");
        assert_eq!(reason(true, true), (true, String::new()));
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// P119: a change to what reaches the machine is refused unless the hub was started to allow it and the
    /// connection is encrypted or local, and a refusal changes nothing; allowed, it is saved, applied on the
    /// rebuilt orchestrator and the file keeps its comments.
    #[tokio::test]
    async fn the_machine_slice_needs_the_flag_and_a_secure_connection() {
        let (host, shared) = setup("machine-gate").await;
        let before = shared.current();
        assert!(!has_tool(&shared, "shell"));
        let (settings, version, _) = load(&host, &shared, true);
        let mut update = untouched(&settings);
        let mut machine = machine_edit(&settings);
        machine.enable_shell = true;
        machine.generated_path = host.dir.join("generated").to_string_lossy().to_string();
        machine.ssh_hosts = vec![SshHostDto { id: "box".into(), host: "box.example.com".into(), user: "deploy".into(), port: 22, ..SshHostDto::default() }];
        update.machine = Some(Box::new(machine));

        // The pairing key is checked first, so a wrong one learns nothing about how the hub was started.
        let reply = save_machine(&host, &shared, false, true, "wrong", &version, update.clone()).await;
        assert!(matches!(reply, ServerMessage::SettingsError { auth_rejected: true, .. }), "{reply:?}");

        let reply = save_machine(&host, &shared, false, true, KEY, &version, update.clone()).await;
        let ServerMessage::SettingsError { message, auth_rejected: false, conflict: false, .. } = reply else { panic!("{reply:?}") };
        assert!(message.contains("--allow-machine-settings") && message.contains("nothing was saved"), "{message}");

        let reply = save_machine(&host, &shared, true, false, KEY, &version, update.clone()).await;
        let ServerMessage::SettingsError { message, .. } = reply else { panic!("{reply:?}") };
        assert!(message.contains("encrypted connection"), "{message}");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), START, "a refusal writes nothing");
        assert!(Arc::ptr_eq(&before, &shared.current()) && host.installed.load(Ordering::SeqCst) == 0);

        let reply = save_machine(&host, &shared, true, true, KEY, &version, update).await;
        let ServerMessage::SettingsSaved { settings, .. } = reply else { panic!("{reply:?}") };
        assert!(settings.machine.enable_shell && settings.machine.writable);
        assert_eq!(settings.machine.ssh_hosts.len(), 1);
        assert!(has_tool(&shared, "shell"), "the rebuilt orchestrator runs with the shell on");
        let text = std::fs::read_to_string(host.config_path()).unwrap();
        assert!(text.contains("enable_shell = true"), "{text}");
        assert!(text.contains("# o provedor principal\n[[providers]]"), "the rest of the file is as it was: {text}");
        assert!(!text.contains("sk-whisper-kept-secret-abcdef") && secrets_text(&host).contains("sk-whisper-kept-secret-abcdef"), "the key moved to the secrets file, it was not lost: {text}");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// P119: a new MCP value or Telegram token is a secret like an API key (encrypted or local only), while
    /// clearing the token sends nothing and the delegation settings need no special connection at all.
    #[tokio::test]
    async fn a_telegram_token_is_a_secret_and_the_delegation_settings_are_not() {
        let (host, shared) = setup("telegram").await;
        let (settings, version, _) = load(&host, &shared, false);
        assert!(!settings.telegram_token.set);

        let mut with_token = untouched(&settings);
        with_token.telegram_token = SecretEdit::Set("123456:ABC-token-long-enough".into());
        let reply = save(&host, &shared, false, KEY, &version, with_token.clone()).await;
        assert!(matches!(reply, ServerMessage::SettingsError { .. }), "refused over plain http: {reply:?}");
        let reply = save(&host, &shared, true, KEY, &version, with_token).await;
        let ServerMessage::SettingsSaved { settings, version, .. } = reply else { panic!("{reply:?}") };
        assert!(settings.telegram_token.set);
        assert!(!serde_json::to_string(&settings).unwrap().contains("ABC-token"), "the token never comes back");
        let saved = std::fs::read_to_string(host.config_path()).unwrap();
        assert!(!saved.contains("123456:ABC-token-long-enough"), "the token is not in config.toml: {saved}");
        assert!(secrets_text(&host).contains("123456:ABC-token-long-enough"), "it is in the secrets file");

        let mut tuning = untouched(&settings);
        tuning.advanced = Some(Box::new(AdvancedSettingsDto { delegate_max_depth: Some(3), max_delegated_calls: Some(80), max_parallel_jobs: Some(2), truthid_network: "base-mainnet".into(), truthid_rpc_url: String::new(), truthid_public_url: String::new() }));
        let reply = save(&host, &shared, false, KEY, &version, tuning).await;
        let ServerMessage::SettingsSaved { settings, version, .. } = reply else { panic!("saved over plain http, it holds no secret: {reply:?}") };
        assert_eq!((settings.advanced.delegate_max_depth, settings.advanced.max_delegated_calls), (Some(3), Some(80)));

        let mut cleared = untouched(&settings);
        cleared.telegram_token = SecretEdit::Clear;
        let reply = save(&host, &shared, false, KEY, &version, cleared).await;
        let ServerMessage::SettingsSaved { settings, .. } = reply else { panic!("clearing sends no secret: {reply:?}") };
        assert!(!settings.telegram_token.set);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// P119: an MCP server's new secret value is refused over a plain connection even where the hub allows machine settings.
    #[tokio::test]
    async fn a_new_mcp_secret_over_a_plain_connection_is_refused() {
        let (host, shared) = setup("mcp-secret").await;
        let (settings, version, _) = load(&host, &shared, true);
        let mut update = untouched(&settings);
        let mut machine = machine_edit(&settings);
        machine.mcp_servers = vec![McpServerEditDto {
            original_name: None,
            name: "notes".into(),
            kind: "http".into(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            url: "https://mcp.example.com".into(),
            headers: vec![SecretEntryEdit { key: "Authorization".into(), value: SecretEdit::Set("Bearer abc".into()) }],
            oauth: false,
        }];
        update.machine = Some(Box::new(machine));
        let reply = save_machine(&host, &shared, true, false, KEY, &version, update).await;
        assert!(matches!(reply, ServerMessage::SettingsError { .. }), "{reply:?}");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), START);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn loading_shows_the_editable_slice_without_any_secret() {
        let (host, shared) = setup("load").await;
        let reply = handle_request_settings(&access(Some(&host), &shared, &LOCK, false), 7);
        let json = serde_json::to_string(&reply).unwrap();
        assert!(!json.contains("original-secret") && !json.contains("kept-secret"), "{json}");

        let (settings, version, writable) = load(&host, &shared, false);
        assert_eq!(version, config_version(&host.config_path()).unwrap());
        assert!(!writable);
        assert_eq!(settings.providers[0].api_key.hint.as_deref(), Some("9999"));
        assert!(settings.tool_names.contains(&"read_file".to_string()));
        assert_eq!(settings.notes[0], "--model wins");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_save_writes_the_file_and_swaps_the_orchestrator() {
        let (host, shared) = setup("swap").await;
        let before = shared.current();
        let (settings, version, _) = load(&host, &shared, true);
        let mut update = untouched(&settings);
        update.providers[0].model = "claude-test".into();
        update.providers[0].api_key = SecretEdit::Set("sk-ant-new".into());

        let reply = save(&host, &shared, true, KEY, &version, update).await;
        let ServerMessage::SettingsSaved { settings, version: new_version, .. } = reply else { panic!("{reply:?}") };
        assert_eq!(settings.providers[0].model, "claude-test");
        assert_ne!(new_version, version);
        assert!(!Arc::ptr_eq(&before, &shared.current()), "the hub runs on the new orchestrator");
        assert_eq!(host.installed.load(Ordering::SeqCst), 1);

        let text = std::fs::read_to_string(host.config_path()).unwrap();
        // The keys (the new provider one and the whisper one the save carried over) are in the secrets file, not in `config.toml`.
        assert!(!text.contains("sk-ant-new") && !text.contains("sk-whisper-kept-secret-abcdef") && !text.contains("sk-ant-original-secret-9999"), "{text}");
        let secrets = secrets_text(&host);
        assert!(secrets.contains("sk-ant-new") && secrets.contains("sk-whisper-kept-secret-abcdef"), "{secrets}");
        assert!(text.contains("enable_shell = false"), "what the screen doesn't show is carried over: {text}");
        assert!(
            text.contains("enable_shell = false # desligado de propósito") && text.contains("# o provedor principal\n[[providers]]"),
            "comments written by hand survive a save (P82): {text}"
        );
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// P118: the bots block round-trips through the hub, and a save that doesn't carry it leaves it be.
    #[tokio::test]
    async fn the_bots_block_is_saved_shown_and_kept_when_a_save_leaves_it_out() {
        let (host, shared) = setup("bots").await;
        let (settings, version, _) = load(&host, &shared, true);
        assert_eq!(settings.bots.learning_max_per_day, 3);
        assert!(settings.bots.telegram_allowed_users.is_empty());

        let mut update = untouched(&settings);
        update.bots = Some(BotsSettingsDto { telegram_allowed_users: vec![42], whatsapp_allowed_chats: vec!["5511999999999".into()], ..settings.bots.clone() });
        let reply = save(&host, &shared, true, KEY, &version, update).await;
        let ServerMessage::SettingsSaved { settings, version, .. } = reply else { panic!("{reply:?}") };
        assert_eq!(settings.bots.telegram_allowed_users, [42]);
        let text = std::fs::read_to_string(host.config_path()).unwrap();
        assert!(text.contains("allowed_users = [42]") && text.contains("5511999999999"), "{text}");

        let reply = save(&host, &shared, true, KEY, &version, untouched(&settings)).await;
        let ServerMessage::SettingsSaved { settings, .. } = reply else { panic!("{reply:?}") };
        assert_eq!(settings.bots.telegram_allowed_users, [42], "a save without bots keeps them");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_wrong_pairing_key_changes_nothing() {
        let (host, shared) = setup("key").await;
        let (settings, version, _) = load(&host, &shared, true);
        for key in ["", "wrong", "pairing-key-0123456780"] {
            let reply = save(&host, &shared, true, key, &version, untouched(&settings)).await;
            assert!(matches!(reply, ServerMessage::SettingsError { auth_rejected: true, conflict: false, .. }), "{reply:?}");
        }
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), START);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_new_key_is_refused_over_a_plain_remote_connection_but_other_changes_go_through() {
        let (host, shared) = setup("plain").await;
        let (settings, version, _) = load(&host, &shared, false);
        let mut with_key = untouched(&settings);
        with_key.whisper_key = SecretEdit::Set("sk-whisper".into());
        let reply = save(&host, &shared, false, KEY, &version, with_key).await;
        let ServerMessage::SettingsError { message, .. } = reply else { panic!("{reply:?}") };
        assert!(message.contains("encrypted connection"), "{message}");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), START);

        let mut cleared = untouched(&settings);
        cleared.whisper_key = SecretEdit::Clear;
        let reply = save(&host, &shared, false, KEY, &version, cleared).await;
        assert!(matches!(reply, ServerMessage::SettingsSaved { .. }), "clearing a key sends no secret: {reply:?}");
        assert!(!std::fs::read_to_string(host.config_path()).unwrap().contains("sk-whisper"));
        assert!(!secrets_text(&host).contains("sk-whisper"), "a cleared key leaves the secrets file too");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_file_changed_since_loading_is_a_conflict() {
        let (host, shared) = setup("conflict").await;
        let (settings, version, _) = load(&host, &shared, true);
        let edited = format!("{START}\n# edited by hand\n");
        std::fs::write(host.config_path(), &edited).unwrap();
        let reply = save(&host, &shared, true, KEY, &version, untouched(&settings)).await;
        assert!(matches!(reply, ServerMessage::SettingsError { conflict: true, .. }), "{reply:?}");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), edited);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn settings_the_hub_cannot_start_with_are_rolled_back() {
        let (host, shared) = setup("rollback").await;
        let before = shared.current();
        let (settings, version, _) = load(&host, &shared, true);
        let mut update = untouched(&settings);
        update.providers[0].api_key = SecretEdit::Clear;
        update.providers[0].kind = "openai_compatible".into();
        let files = names_in(&host.dir);

        let reply = save(&host, &shared, true, KEY, &version, update).await;
        let ServerMessage::SettingsError { message, conflict: false, auth_rejected: false, .. } = reply else { panic!("{reply:?}") };
        assert!(message.starts_with("settings not saved"), "{message}");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), START, "the previous file is back");
        assert!(Arc::ptr_eq(&before, &shared.current()));
        assert_eq!(host.installed.load(Ordering::SeqCst), 0);
        // The one-time copy of a file that held plain keys (P131) and the lock (P236) stay; no temporary does, and no secrets file.
        let mut expected = files;
        expected.push("config.lock".to_string());
        expected.push("config.toml.bak".to_string());
        expected.sort();
        assert_eq!(names_in(&host.dir), expected);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// P236: another process holds the settings lock of `host` for a while and, before letting go, says what the config held.
    fn hold_config(host: &TestHost) -> std::thread::JoinHandle<String> {
        let config = host.config_path();
        let lock = config.with_extension("lock");
        let (ready, is_ready) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(lock).unwrap();
            file.lock().unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(700));
            std::fs::read_to_string(config).unwrap()
        });
        is_ready.recv().unwrap();
        holder
    }

    #[tokio::test]
    async fn a_save_from_the_screen_waits_for_the_settings_lock() {
        let (host, shared) = setup("locked-save").await;
        let (settings, version, _) = load(&host, &shared, true);
        let mut update = untouched(&settings);
        update.providers[0].model = "claude-test".into();
        let holder = hold_config(&host);
        let reply = save(&host, &shared, true, KEY, &version, update).await;
        assert!(matches!(reply, ServerMessage::SettingsSaved { .. }), "{reply:?}");
        assert_eq!(holder.join().unwrap(), START, "nothing was written while another writer held it");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn an_edit_of_the_organization_waits_for_the_settings_lock() {
        let (host, shared) = setup("locked-org").await;
        let holder = hold_config(&host);
        let lock = tokio::sync::Mutex::new(());
        let edit = AgentOrgEdit::AddReport { id: "reviewer".into(), persona: "Reviews code.".into(), role: None, reports_to: None };
        let reply = handle_edit_agent_org(&access(Some(&host), &shared, &lock, true), 5, KEY, &edit).await;
        assert!(matches!(reply, ServerMessage::SettingsSaved { .. }), "{reply:?}");
        assert_eq!(holder.join().unwrap(), START, "nothing was written while another writer held it");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn saving_the_trusted_publishers_waits_for_the_settings_lock() {
        let (host, shared) = setup("locked-publishers").await;
        let holder = hold_config(&host);
        let lock = tokio::sync::Mutex::new(());
        let publishers = [TrustedPublisherDto { key: "ab".repeat(32), name: "Ana".into() }];
        let reply = handle_save_trusted_publishers(&access(Some(&host), &shared, &lock, true), 6, None, KEY, &publishers).await;
        assert!(matches!(reply, ServerMessage::TrustedPublishers { .. }), "{reply:?}");
        assert_eq!(holder.join().unwrap(), START, "nothing was written while another writer held it");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn saving_the_curators_waits_for_the_settings_lock() {
        let (host, shared) = setup("locked-curators").await;
        let holder = hold_config(&host);
        let lock = tokio::sync::Mutex::new(());
        let curators = [CuratorDto { name: "Ana".into(), key: "cd".repeat(32), url: "https://example.com/index.json".into() }];
        let reply = handle_save_curators(&access(Some(&host), &shared, &lock, true), 7, None, KEY, &curators).await;
        assert!(matches!(reply, ServerMessage::Curators { .. }), "{reply:?}");
        assert_eq!(holder.join().unwrap(), START, "nothing was written while another writer held it");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn putting_the_previous_files_back_waits_for_the_settings_lock() {
        let (host, _shared) = setup("locked-rollback").await;
        std::fs::write(host.config_path(), "refused = 1\n").unwrap();
        let holder = hold_config(&host);
        put_back(&host.config_path(), &Some(START.as_bytes().to_vec()), &None, &wrote_refused()).unwrap();
        assert_eq!(holder.join().unwrap(), "refused = 1\n", "nothing was written while another writer held it");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), START);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn previous_files_that_cannot_be_put_back_are_said_to_be_still_refused() {
        let (host, _shared) = setup("stuck-rollback").await;
        std::fs::write(host.config_path(), "refused = 1\n").unwrap();
        let other = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(host.config_path().with_extension("lock")).unwrap();
        other.lock().unwrap();
        // On another thread, so a lock that never gives up fails the test instead of hanging it.
        let (done, result) = std::sync::mpsc::channel();
        let config = host.config_path();
        std::thread::spawn(move || done.send(put_back(&config, &Some(START.as_bytes().to_vec()), &None, &wrote_refused()).map_err(|e| format!("{e:#}"))));
        let err = result.recv_timeout(std::time::Duration::from_secs(30)).expect("it waited without limit").unwrap_err();
        assert_eq!(err, "the refused settings may still be in config.toml and its secrets file: check them before restarting the hub");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), "refused = 1\n");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// What the refused save of the tests above left on disk.
    fn wrote_refused() -> Written {
        Written { config: b"refused = 1\n".to_vec(), secrets: None }
    }

    #[tokio::test]
    async fn a_write_over_a_config_that_changed_since_it_was_read_is_refused() {
        let (host, _shared) = setup("stale-config").await;
        let path = host.config_path();
        let config = load_config_from_path(&path, false).unwrap();
        let read = std::fs::read(&path).unwrap();
        assert!(write_config(&path, Some(&read), None, &config).unwrap().is_some(), "a write from a fresh read goes through");

        let read = std::fs::read(&path).unwrap();
        let secrets = std::fs::read(secrets_path(&path)).unwrap();
        // A config with another key, so a refused write that had already reached the secrets file would show.
        let other_path = host.dir.join("other.toml");
        std::fs::write(&other_path, START.replace("sk-whisper-kept-secret-abcdef", "sk-whisper-another-secret-uvwxyz")).unwrap();
        let config = load_config_from_path(&other_path, false).unwrap();
        std::fs::write(&path, "# another writer\n").unwrap();
        assert!(write_config(&path, Some(&read), Some(&secrets), &config).unwrap().is_none(), "refused");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# another writer\n");
        assert_eq!(std::fs::read(secrets_path(&path)).unwrap(), secrets, "the keys weren't written either");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_write_over_keys_that_changed_since_they_were_read_is_refused() {
        let (host, _shared) = setup("stale-keys").await;
        let path = host.config_path();
        let config = load_config_from_path(&path, false).unwrap();
        let read = std::fs::read(&path).unwrap();
        std::fs::write(secrets_path(&path), "# another writer's keys\n").unwrap();
        assert!(write_config(&path, Some(&read), None, &config).unwrap().is_none(), "refused");
        assert_eq!(std::fs::read(&path).unwrap(), read);
        assert_eq!(secrets_text(&host), "# another writer's keys\n");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// P236: another process takes the settings lock of `host`, changes the config while the screen's save waits for it, and lets go.
    fn change_while_holding(host: &TestHost) -> std::thread::JoinHandle<()> {
        let config = host.config_path();
        let lock = config.with_extension("lock");
        let (ready, is_ready) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(lock).unwrap();
            file.lock().unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1500));
            std::fs::write(config, format!("{START}# another writer\n")).unwrap();
        });
        is_ready.recv().unwrap();
        holder
    }

    fn assert_refused_as_changed(host: &TestHost, reply: ServerMessage) {
        let ServerMessage::SettingsError { message, conflict, auth_rejected, .. } = reply else { panic!("{reply:?}") };
        assert_eq!(message, "the settings changed while this was being saved — nothing was saved, reload and try again");
        assert!(conflict && !auth_rejected, "conflict={conflict} auth_rejected={auth_rejected}");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), format!("{START}# another writer\n"), "the other change stays");
        assert!(!secrets_path(&host.config_path()).exists(), "the refused save wrote no keys");
    }

    /// A hub whose restart is when another writer comes in, and that may then fail to start. It keeps the config as the save wrote it.
    struct Meddling<'a> {
        host: &'a TestHost,
        fails: bool,
        written: Mutex<Vec<u8>>,
    }

    impl<'a> Meddling<'a> {
        fn new(host: &'a TestHost, fails: bool) -> Self {
            Self { host, fails, written: Mutex::new(Vec::new()) }
        }
    }

    #[async_trait]
    impl SettingsHost for Meddling<'_> {
        fn config_path(&self) -> PathBuf {
            self.host.config_path()
        }

        async fn build(&self) -> anyhow::Result<Orchestrator> {
            let written = std::fs::read(self.config_path())?;
            std::fs::write(self.config_path(), [written.as_slice(), b"# another writer\n"].concat())?;
            *self.written.lock().unwrap() = written;
            anyhow::ensure!(!self.fails, "boom");
            self.host.build().await
        }

        fn notes(&self) -> Vec<String> {
            Vec::new()
        }

        fn installed(&self, _orchestrator: &Orchestrator) {}
    }

    fn a_report() -> AgentOrgEdit {
        AgentOrgEdit::AddReport { id: "reviewer".into(), persona: "Reviews code.".into(), role: None, reports_to: None }
    }

    #[tokio::test]
    async fn a_change_made_during_the_restart_makes_the_next_save_of_the_screen_a_conflict() {
        let (host, shared) = setup("changed-restart").await;
        let (settings, version, _) = load(&host, &shared, true);
        let meddling = Meddling::new(&host, false);
        let lock = tokio::sync::Mutex::new(());
        let reply = handle_save_settings(&access(Some(&meddling), &shared, &lock, true), None, 2, KEY, &version, untouched(&settings)).await;
        let ServerMessage::SettingsSaved { settings, version, .. } = reply else { panic!("{reply:?}") };
        assert_eq!(version, warden_core::memory::content_version(&meddling.written.lock().unwrap()), "the version of what was saved");

        let reply = save(&host, &shared, true, KEY, &version, untouched(&settings)).await;
        assert!(matches!(reply, ServerMessage::SettingsError { conflict: true, .. }), "{reply:?}");
        assert!(std::fs::read_to_string(host.config_path()).unwrap().contains("# another writer\n"));
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn an_edit_of_the_organization_answers_the_version_it_wrote() {
        let (host, shared) = setup("changed-restart-org").await;
        let meddling = Meddling::new(&host, false);
        let lock = tokio::sync::Mutex::new(());
        let reply = handle_edit_agent_org(&access(Some(&meddling), &shared, &lock, true), 5, KEY, &a_report()).await;
        let ServerMessage::SettingsSaved { version, .. } = reply else { panic!("{reply:?}") };
        assert_eq!(version, warden_core::memory::content_version(&meddling.written.lock().unwrap()));
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_refused_save_of_the_screen_is_not_undone_over_a_change_made_during_the_restart() {
        let (host, shared) = setup("meddled-rollback").await;
        let (settings, version, _) = load(&host, &shared, true);
        let meddling = Meddling::new(&host, true);
        let lock = tokio::sync::Mutex::new(());
        let reply = handle_save_settings(&access(Some(&meddling), &shared, &lock, true), None, 2, KEY, &version, untouched(&settings)).await;
        let ServerMessage::SettingsError { message, .. } = reply else { panic!("{reply:?}") };
        assert_eq!(message, format!("settings not saved — the hub couldn't start with them: boom (and putting the previous file back failed: {CHANGED_AGAIN_TEXT})"));
        assert!(std::fs::read_to_string(host.config_path()).unwrap().ends_with("# another writer\n"));
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_refused_edit_of_the_organization_is_not_undone_over_a_change_made_during_the_restart() {
        let (host, shared) = setup("meddled-rollback-org").await;
        let meddling = Meddling::new(&host, true);
        let lock = tokio::sync::Mutex::new(());
        let reply = handle_edit_agent_org(&access(Some(&meddling), &shared, &lock, true), 5, KEY, &a_report()).await;
        let ServerMessage::SettingsError { message, .. } = reply else { panic!("{reply:?}") };
        assert_eq!(message, format!("not changed — the hub couldn't start with it: boom (and putting the previous file back failed: {CHANGED_AGAIN_TEXT})"));
        assert!(std::fs::read_to_string(host.config_path()).unwrap().ends_with("# another writer\n"));
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_rollback_that_cannot_read_the_files_says_the_refused_settings_are_still_there() {
        let (host, _shared) = setup("unreadable-rollback").await;
        std::fs::remove_file(host.config_path()).unwrap();
        std::fs::create_dir(host.config_path()).unwrap();
        let err = put_back(&host.config_path(), &Some(START.as_bytes().to_vec()), &None, &wrote_refused()).unwrap_err();
        assert_eq!(format!("{err:#}"), "the refused settings may still be in config.toml and its secrets file: check them before restarting the hub");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// The same as `change_while_holding`, for the secrets file alone.
    fn change_secrets_while_holding(host: &TestHost) -> std::thread::JoinHandle<()> {
        let secrets = secrets_path(&host.config_path());
        let lock = host.config_path().with_extension("lock");
        let (ready, is_ready) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(lock).unwrap();
            file.lock().unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1500));
            std::fs::write(secrets, "# another writer's keys\n").unwrap();
        });
        is_ready.recv().unwrap();
        holder
    }

    #[tokio::test]
    async fn the_trusted_publishers_are_saved_over_existing_keys_and_not_over_changed_ones() {
        let (host, shared) = setup("publishers-keys").await;
        let lock = tokio::sync::Mutex::new(());
        let publishers = [TrustedPublisherDto { key: "ab".repeat(32), name: "Ana".into() }];
        let access = access(Some(&host), &shared, &lock, true);
        let reply = handle_save_trusted_publishers(&access, 6, None, KEY, &publishers).await;
        assert!(matches!(reply, ServerMessage::TrustedPublishers { .. }), "{reply:?}");
        assert!(!secrets_text(&host).is_empty(), "the first save moved the keys to the secrets file");
        let reply = handle_save_trusted_publishers(&access, 7, None, KEY, &publishers).await;
        assert!(matches!(reply, ServerMessage::TrustedPublishers { .. }), "{reply:?}");

        let holder = change_secrets_while_holding(&host);
        let reply = handle_save_trusted_publishers(&access, 8, None, KEY, &publishers).await;
        holder.join().unwrap();
        assert!(matches!(reply, ServerMessage::SettingsError { conflict: true, .. }), "{reply:?}");
        assert_eq!(secrets_text(&host), "# another writer's keys\n");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn the_curators_are_saved_over_existing_keys_and_not_over_changed_ones() {
        let (host, shared) = setup("curators-keys").await;
        let lock = tokio::sync::Mutex::new(());
        let curators = [CuratorDto { name: "Ana".into(), key: "cd".repeat(32), url: "https://example.com/index.json".into() }];
        let access = access(Some(&host), &shared, &lock, true);
        let reply = handle_save_curators(&access, 6, None, KEY, &curators).await;
        assert!(matches!(reply, ServerMessage::Curators { .. }), "{reply:?}");
        assert!(!secrets_text(&host).is_empty(), "the first save moved the keys to the secrets file");
        let reply = handle_save_curators(&access, 7, None, KEY, &curators).await;
        assert!(matches!(reply, ServerMessage::Curators { .. }), "{reply:?}");

        let holder = change_secrets_while_holding(&host);
        let reply = handle_save_curators(&access, 8, None, KEY, &curators).await;
        holder.join().unwrap();
        assert!(matches!(reply, ServerMessage::SettingsError { conflict: true, .. }), "{reply:?}");
        assert_eq!(secrets_text(&host), "# another writer's keys\n");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_save_from_the_screen_does_not_write_over_a_change_made_while_it_waited() {
        let (host, shared) = setup("changed-save").await;
        let (settings, version, _) = load(&host, &shared, true);
        let mut update = untouched(&settings);
        update.providers[0].model = "claude-test".into();
        let holder = change_while_holding(&host);
        let reply = save(&host, &shared, true, KEY, &version, update).await;
        holder.join().unwrap();
        assert_refused_as_changed(&host, reply);
        assert_eq!(host.installed.load(Ordering::SeqCst), 0);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn an_edit_of_the_organization_does_not_write_over_a_change_made_while_it_waited() {
        let (host, shared) = setup("changed-org").await;
        let holder = change_while_holding(&host);
        let lock = tokio::sync::Mutex::new(());
        let edit = AgentOrgEdit::AddReport { id: "reviewer".into(), persona: "Reviews code.".into(), role: None, reports_to: None };
        let reply = handle_edit_agent_org(&access(Some(&host), &shared, &lock, true), 5, KEY, &edit).await;
        holder.join().unwrap();
        assert_refused_as_changed(&host, reply);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn saving_the_trusted_publishers_does_not_write_over_a_change_made_while_it_waited() {
        let (host, shared) = setup("changed-publishers").await;
        let holder = change_while_holding(&host);
        let lock = tokio::sync::Mutex::new(());
        let publishers = [TrustedPublisherDto { key: "ab".repeat(32), name: "Ana".into() }];
        let reply = handle_save_trusted_publishers(&access(Some(&host), &shared, &lock, true), 6, None, KEY, &publishers).await;
        holder.join().unwrap();
        assert_refused_as_changed(&host, reply);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn saving_the_curators_does_not_write_over_a_change_made_while_it_waited() {
        let (host, shared) = setup("changed-curators").await;
        let holder = change_while_holding(&host);
        let lock = tokio::sync::Mutex::new(());
        let curators = [CuratorDto { name: "Ana".into(), key: "cd".repeat(32), url: "https://example.com/index.json".into() }];
        let reply = handle_save_curators(&access(Some(&host), &shared, &lock, true), 7, None, KEY, &curators).await;
        holder.join().unwrap();
        assert_refused_as_changed(&host, reply);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    const CHANGED_AGAIN_TEXT: &str =
        "the settings were changed again before the refused ones could be undone: check config.toml and its secrets file before restarting the hub";

    #[tokio::test]
    async fn a_config_changed_after_the_refused_save_is_not_put_back() {
        let (host, _shared) = setup("rollback-stale-config").await;
        std::fs::write(host.config_path(), "other = 1\n").unwrap();
        let err = put_back(&host.config_path(), &Some(START.as_bytes().to_vec()), &None, &wrote_refused()).unwrap_err();
        assert_eq!(format!("{err:#}"), CHANGED_AGAIN_TEXT);
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), "other = 1\n");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn keys_changed_after_the_refused_save_are_not_put_back() {
        let (host, _shared) = setup("rollback-stale-keys").await;
        std::fs::write(host.config_path(), "refused = 1\n").unwrap();
        std::fs::write(secrets_path(&host.config_path()), "# another writer's keys\n").unwrap();
        let err = put_back(&host.config_path(), &Some(START.as_bytes().to_vec()), &None, &wrote_refused()).unwrap_err();
        assert_eq!(format!("{err:#}"), CHANGED_AGAIN_TEXT);
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), "refused = 1\n");
        assert_eq!(secrets_text(&host), "# another writer's keys\n");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn open_to_others(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(mode_of(path), 0o644);
    }

    /// P237: the file holds the git sync token and the pairing key, so what the screen saves is for its owner only.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_save_leaves_the_config_file_private_to_its_owner() {
        let (host, shared) = setup("private-save").await;
        open_to_others(&host.config_path());
        let (settings, version, _) = load(&host, &shared, true);
        let reply = save(&host, &shared, true, KEY, &version, untouched(&settings)).await;
        assert!(matches!(reply, ServerMessage::SettingsSaved { .. }), "{reply:?}");
        assert_eq!(mode_of(&host.config_path()), 0o600);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_rolled_back_config_file_is_private_to_its_owner() {
        let (host, shared) = setup("private-rollback").await;
        open_to_others(&host.config_path());
        let (settings, version, _) = load(&host, &shared, true);
        let mut update = untouched(&settings);
        update.providers[0].api_key = SecretEdit::Clear;
        update.providers[0].kind = "openai_compatible".into();
        let reply = save(&host, &shared, true, KEY, &version, update).await;
        let ServerMessage::SettingsError { message, .. } = reply else { panic!("{reply:?}") };
        assert!(message.starts_with("settings not saved"), "{message}");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), START);
        assert_eq!(mode_of(&host.config_path()), 0o600);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_folder_at_the_old_staging_name_does_not_stop_a_save() {
        let (host, shared) = setup("staging-folder").await;
        std::fs::create_dir(host.dir.join(".config.toml.saving")).unwrap();
        let (settings, version, _) = load(&host, &shared, true);
        let reply = save(&host, &shared, true, KEY, &version, untouched(&settings)).await;
        assert!(matches!(reply, ServerMessage::SettingsSaved { .. }), "{reply:?}");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_at_the_old_staging_name_is_not_written_through() {
        let (host, shared) = setup("staging-link").await;
        let other = host.dir.join("other-file");
        std::fs::write(&other, "keep").unwrap();
        std::os::unix::fs::symlink(&other, host.dir.join(".config.toml.saving")).unwrap();
        let (settings, version, _) = load(&host, &shared, true);
        let reply = save(&host, &shared, true, KEY, &version, untouched(&settings)).await;
        assert!(matches!(reply, ServerMessage::SettingsSaved { .. }), "{reply:?}");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep");
        assert!(std::fs::symlink_metadata(host.config_path()).unwrap().is_file());
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// The old temporary has the umask's mode and the whole file, and nothing else would ever take it away.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_save_removes_the_temporary_an_older_version_left_behind() {
        let (host, shared) = setup("old-leftover").await;
        let leftover = host.dir.join(".config.toml.saving");
        std::fs::write(&leftover, START).unwrap();
        let (settings, version, _) = load(&host, &shared, true);
        let reply = save(&host, &shared, true, KEY, &version, untouched(&settings)).await;
        assert!(matches!(reply, ServerMessage::SettingsSaved { .. }), "{reply:?}");
        assert!(!leftover.exists());
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_config_write_that_fails_says_so_and_leaves_nothing_behind() {
        let (host, _shared) = setup("write-fails").await;
        let target = host.dir.join("a-folder");
        std::fs::create_dir(&target).unwrap();
        let files = names_in(&host.dir);
        let err = write_atomic(&target, b"x = 1\n").unwrap_err();
        assert!(format!("{err:#}").starts_with("failed to write config file at"), "{err:#}");
        assert_eq!(names_in(&host.dir), files);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    /// P131: a save the hub cannot start with is undone in both files. The keys were already in the secrets file (the normal case after a
    /// first save), so putting `config.toml` back alone would have left the refused key to run.
    #[tokio::test]
    async fn a_rolled_back_save_puts_the_secrets_file_back_too() {
        let (host, shared) = setup("rollback-secrets").await;
        let (settings, version, _) = load(&host, &shared, true);
        let mut first = untouched(&settings);
        first.providers[0].model = "claude-test".into();
        let reply = save(&host, &shared, true, KEY, &version, first).await;
        let ServerMessage::SettingsSaved { settings, version, .. } = reply else { panic!("{reply:?}") };
        let config_then = std::fs::read_to_string(host.config_path()).unwrap();
        let secrets_then = secrets_text(&host);
        assert!(secrets_then.contains("sk-ant-original-secret-9999") && !config_then.contains("sk-ant-original-secret-9999"), "{config_then}\n{secrets_then}");

        let mut refused = untouched(&settings);
        refused.providers[0].api_key = SecretEdit::Set("sk-ant-rejected".into());
        refused.providers[0].kind = "openai_compatible".into();
        let reply = save(&host, &shared, true, KEY, &version, refused).await;
        let ServerMessage::SettingsError { message, .. } = reply else { panic!("{reply:?}") };
        assert!(message.starts_with("settings not saved"), "{message}");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), config_then, "the config is back");
        assert_eq!(secrets_text(&host), secrets_then, "and the secrets file is back, without the refused key");
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn invalid_input_is_refused_before_touching_the_file() {
        let (host, shared) = setup("invalid").await;
        let (settings, version, _) = load(&host, &shared, true);
        let mut update = untouched(&settings);
        update.active_provider = "ghost".into();
        let reply = save(&host, &shared, true, KEY, &version, update).await;
        let ServerMessage::SettingsError { message, .. } = reply else { panic!("{reply:?}") };
        assert!(message.contains("ghost"), "{message}");
        assert_eq!(std::fs::read_to_string(host.config_path()).unwrap(), START);
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[tokio::test]
    async fn a_hub_without_a_settings_host_says_so() {
        let (host, shared) = setup("none").await;
        let none = access(None, &shared, &LOCK, true);
        let reply = handle_request_settings(&none, 3);
        assert!(matches!(reply, ServerMessage::SettingsError { request_id: 3, .. }));
        let settings = hub_settings(&FileConfig::default(), Vec::new(), Vec::new());
        let reply = handle_save_settings(&none, None, 4, KEY, "", untouched(&settings)).await;
        assert!(matches!(reply, ServerMessage::SettingsError { request_id: 4, auth_rejected: false, .. }));
        std::fs::remove_dir_all(&host.dir).unwrap();
    }

    #[test]
    fn only_tls_or_this_machine_counts_as_secure() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert!(is_secure(true, ip("192.168.0.9")));
        assert!(is_secure(false, ip("127.0.0.1")));
        assert!(is_secure(false, ip("::1")));
        assert!(is_secure(false, ip("::ffff:127.0.0.1")));
        assert!(!is_secure(false, ip("192.168.0.9")));
        assert!(!is_secure(false, ip("100.64.1.2")), "Tailscale without TLS is still plain http in the browser");
    }

    #[test]
    fn keys_are_compared_whole() {
        assert!(keys_match(KEY, KEY));
        assert!(!keys_match("", ""), "an empty key never matches");
        assert!(!keys_match("pairing-key", KEY));
        assert!(!keys_match(&format!("{KEY}x"), KEY));
    }
}
