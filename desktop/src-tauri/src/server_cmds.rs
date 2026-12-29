//! Tauri commands backing the desktop app embedding its own `warden-server` hub (Phase 9.1
//! follow-up, "virar o hub desta rede") instead of that always being a separate process the
//! operator has to start by hand. Reuses the exact same `warden_server::Server`/paths the
//! standalone binary would — `AppState.orchestrator` (the same one the desktop's own chat already
//! uses) becomes the hub's `Orchestrator`, and `default_server_conversations_dir`/
//! `default_server_devices_path` (`warden-bootstrap`) are the same defaults `warden-server serve`
//! resolves to, so `WorkspaceView.tsx`'s existing device list/pairing UI works unmodified whether
//! the hub is this embedded one or a separate process on the same machine.
//!
//! `enabled` in the persisted `EmbeddedServerConfig` only ever flips via `start_embedded_server`/
//! `stop_embedded_server` — `save_embedded_server_config` (port/auth key/name) never touches it,
//! so editing those fields never silently turns the server on or off.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::State;
use tokio::sync::oneshot;
use warden_bootstrap::{
    default_config_path, default_server_conversations_dir, default_server_devices_path, default_tls_dir, generate_auth_key, is_strong_auth_key, load_config_from_path,
    EmbeddedServerConfig, MIN_AUTH_KEY_LEN,
};
use warden_core::orchestrator::Orchestrator;
use warden_server::{SettingsHost, SharedOrchestrator};

use crate::AppState;

/// The running embedded server's shutdown handle — consumed (sending stops the accept loop) by
/// `stop_embedded_server`. `bound_addr`/`server_name` are read back by the Settings UI as status.
pub struct EmbeddedServerHandle {
    shutdown_tx: oneshot::Sender<()>,
    pub(crate) bound_addr: SocketAddr,
    server_name: String,
    /// `wss://` URL clients should use — `Some` when started with TLS and a known host name (P36).
    secure_url: Option<String>,
    /// TLS without a known host name (a certificate with no `tls_host`): the web link can't be built.
    tls_without_host: bool,
    web_ui: bool,
    /// The daily `tailscale cert` renewal loop, aborted on stop so it doesn't outlive the hub.
    cert_renewal: Option<tokio::task::JoinHandle<()>>,
    /// The hub's orchestrator — replaced when the desktop's own Settings save (P78), so the hub
    /// runs on the new settings without a restart.
    pub(crate) orchestrator: SharedOrchestrator,
    /// Its scheduled tasks (P92): the Tasks screen's "Run now" goes through it, so a run never
    /// overlaps a scheduled one and the hub's devices hear when it's done.
    pub(crate) task_runner: Option<warden_server::scheduler::TaskRunner>,
    /// The nodes connected to it (P93), for the Workspace screen.
    pub(crate) node_registry: warden_server::nodes::NodeRegistry,
    /// Its devices' "always" (P122): the desktop's own Settings save tells it how they are kept now (`persist_grants`, `grant_ttl_days`).
    pub(crate) grants: Arc<warden_server::grant_registry::GrantRegistry>,
}

/// The embedded hub's web settings (P78): the desktop's own config file, built the way the desktop
/// builds its orchestrator, and handed to the desktop's chat as well once a save puts it in place.
struct DesktopHubSettings {
    config_path: PathBuf,
    desktop: Arc<Mutex<Result<Orchestrator, String>>>,
    /// The desktop's engine and models for `code_task` (P124): the orchestrators this host builds carry the tool too.
    engine: (warden_core::tool::code_task::CodeEngineSlot, warden_server::openai_api::EngineModelSlot),
}

#[async_trait::async_trait]
impl SettingsHost for DesktopHubSettings {
    fn config_path(&self) -> PathBuf {
        self.config_path.clone()
    }

    async fn build(&self) -> anyhow::Result<Orchestrator> {
        crate::code_cmds::bootstrap_desktop(&self.engine.0, &self.engine.1).await
    }

    fn installed(&self, orchestrator: &Orchestrator) {
        *self.desktop.lock().unwrap() = Ok(orchestrator.clone());
    }
}

impl EmbeddedServerHandle {
    pub(crate) fn stop(self) {
        let _ = self.shutdown_tx.send(());
        if let Some(renewal) = self.cert_renewal {
            renewal.abort();
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedServerConfigPayload {
    port: u16,
    listen_host: Option<String>,
    auth_key: String,
    server_name: Option<String>,
    tailscale_cert: bool,
    tls_cert: Option<String>,
    tls_key: Option<String>,
    tls_host: Option<String>,
    web_ui: bool,
}

impl From<EmbeddedServerConfig> for EmbeddedServerConfigPayload {
    fn from(c: EmbeddedServerConfig) -> Self {
        Self {
            port: c.port,
            listen_host: c.listen_host,
            auth_key: c.auth_key,
            server_name: c.server_name,
            tailscale_cert: c.tailscale_cert,
            tls_cert: c.tls_cert,
            tls_key: c.tls_key,
            tls_host: c.tls_host,
            web_ui: c.web_ui,
        }
    }
}

fn non_blank(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl EmbeddedServerConfigPayload {
    /// The form as it would be saved: blanks become `None`, then the same rules `warden-server
    /// serve`'s flags have (a valid address, TLS files together and not with Tailscale, a strong key).
    fn into_config(self, enabled: bool) -> Result<EmbeddedServerConfig, String> {
        let config = EmbeddedServerConfig {
            enabled,
            port: self.port,
            listen_host: non_blank(self.listen_host),
            auth_key: self.auth_key.trim().to_string(),
            server_name: non_blank(self.server_name),
            tailscale_cert: self.tailscale_cert,
            tls_cert: non_blank(self.tls_cert),
            tls_key: non_blank(self.tls_key),
            tls_host: non_blank(self.tls_host),
            web_ui: self.web_ui,
        };
        if config.port == 0 {
            return Err("Pick a valid port".to_string());
        }
        check_embedded_server_config(&config)?;
        Ok(config)
    }
}

/// Also run on every start, so a `config.toml` edited by hand fails with the same message.
fn check_embedded_server_config(config: &EmbeddedServerConfig) -> Result<(), String> {
    if config.auth_key.is_empty() {
        return Err("The auth key can't be blank".to_string());
    }
    if !is_strong_auth_key(&config.auth_key) {
        return Err(weak_auth_key_message());
    }
    if let Some(host) = &config.listen_host {
        host.parse::<IpAddr>().map_err(|_| format!("\"{host}\" is not an IP address (e.g. 0.0.0.0, 127.0.0.1 or 192.168.1.10)"))?;
    }
    match (&config.tls_cert, &config.tls_key) {
        (Some(_), None) | (None, Some(_)) => return Err("Informe o certificado e a chave privada juntos".to_string()),
        (Some(_), Some(_)) if config.tailscale_cert => {
            return Err("Pick only one: HTTPS through Tailscale or your own certificate".to_string());
        }
        (None, None) if config.tls_host.is_some() => return Err("The certificate name only applies with your own certificate".to_string()),
        _ => {}
    }
    Ok(())
}

fn listen_addr(config: &EmbeddedServerConfig) -> anyhow::Result<SocketAddr> {
    let host: IpAddr = config.listen_host.as_deref().unwrap_or("0.0.0.0").parse()?;
    Ok(SocketAddr::new(host, config.port))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedServerStatusPayload {
    running: bool,
    bound_addr: Option<String>,
    server_name: Option<String>,
    /// TLS-only, whether or not `secure_url` could be built.
    secure: bool,
    secure_url: Option<String>,
    /// Where to open the hub's web interface (P78) from this machine — `None` when it's turned
    /// off, this build has no web UI compiled in (`web/` never built), or TLS runs with no known
    /// host name to put in the link.
    web_url: Option<String>,
}

impl EmbeddedServerStatusPayload {
    fn stopped() -> Self {
        Self { running: false, bound_addr: None, server_name: None, secure: false, secure_url: None, web_url: None }
    }

    fn running(handle: &EmbeddedServerHandle) -> Self {
        Self {
            running: true,
            bound_addr: Some(handle.bound_addr.to_string()),
            server_name: Some(handle.server_name.clone()),
            secure: handle.secure_url.is_some() || handle.tls_without_host,
            secure_url: handle.secure_url.clone(),
            web_url: (handle.web_ui && web_ui_built() && !handle.tls_without_host).then(|| match &handle.secure_url {
                Some(url) => url.replacen("wss://", "https://", 1),
                None if handle.bound_addr.ip().is_unspecified() => format!("http://localhost:{}", handle.bound_addr.port()),
                None => format!("http://{}", handle.bound_addr),
            }),
        }
    }
}

impl EmbeddedServerHandle {
    /// Where a caller from another machine would reach this hub, as `http(s)://host:port` — the address a webhook is
    /// called at (P105). `None` for TLS with no known host name, where no address can be built.
    pub(crate) fn base_url(&self) -> Option<String> {
        if self.tls_without_host {
            return None;
        }
        Some(match &self.secure_url {
            Some(url) => url.replacen("wss://", "https://", 1),
            None if self.bound_addr.ip().is_unspecified() => format!("http://localhost:{}", self.bound_addr.port()),
            None => format!("http://{}", self.bound_addr),
        })
    }
}

fn web_ui_built() -> bool {
    use warden_server::WebAssets;
    warden_server::EmbeddedWebUi.get("index.html").is_some()
}

fn config_path() -> Result<std::path::PathBuf, String> {
    default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())
}

/// `None` when never configured — the Settings UI shows a freshly generated port/key suggestion
/// in that case (via `generate_embedded_server_auth_key`) instead of an empty, invalid form.
#[tauri::command]
pub fn get_embedded_server_config() -> Result<Option<EmbeddedServerConfigPayload>, String> {
    let path = config_path()?;
    let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
    let mut payload: Option<EmbeddedServerConfigPayload> = config.embedded_server.map(Into::into);
    // P36: show the key the hub really holds, so a rotation made elsewhere doesn't leave the form (and what is copied from it) stale.
    if let (Some(payload), Some(devices_path)) = (payload.as_mut(), default_server_devices_path()) {
        payload.auth_key = pairing_key_at(&payload.auth_key, &devices_path).current().to_string();
    }
    Ok(payload)
}

/// A fresh random secret for the "Auth key" field — never hand-typed, see `generate_auth_key`'s
/// own doc comment for why.
#[tauri::command]
pub fn generate_embedded_server_auth_key() -> String {
    generate_auth_key()
}

fn weak_auth_key_message() -> String {
    format!("The auth key needs at least {MIN_AUTH_KEY_LEN} characters — use \"Generate a new key\" to make one (devices already paired keep working)")
}

#[tauri::command]
pub fn save_embedded_server_config(config: EmbeddedServerConfigPayload) -> Result<(), String> {
    let path = config_path()?;
    save_embedded_server_in(&path, config)
}

/// Saves the embedded hub's form at `path` (P236): reads, applies and writes under the settings lock, so a change another writer
/// made while this waited stays.
fn save_embedded_server_in(path: &std::path::Path, config: EmbeddedServerConfigPayload) -> Result<(), String> {
    let mut file = load_config_from_path(path, false).map_err(|e| format!("{e:#}"))?;
    let enabled = file.embedded_server.as_ref().is_some_and(|c| c.enabled);
    file.embedded_server = Some(config.into_config(enabled)?);
    warden_bootstrap::save_config(path, &file).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn start_embedded_server(state: State<'_, AppState>) -> Result<EmbeddedServerStatusPayload, String> {
    let path = config_path()?;
    let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
    let server_config = config.embedded_server.clone().ok_or_else(|| "set the port and the auth key before turning it on".to_string())?;

    let handle = start_embedded_server_inner(&state, &server_config).await.map_err(|e| format!("{e:#}"))?;
    let status = EmbeddedServerStatusPayload::running(&handle);
    *state.embedded_server.lock().unwrap() = Some(handle);

    mark_embedded_server_running(&path, &server_config)?;

    Ok(status)
}

/// Marks the embedded hub as on at `path` (P236): flips only `enabled` on the file as it is when the lock is ours, so another
/// writer's change to the hub's fields (a rotated `auth_key`, a new port) stays for the next start — the running hub uses the
/// `server_config` it started with. When there is no block yet, it is created from `server_config` with `enabled = true`.
fn mark_embedded_server_running(path: &std::path::Path, server_config: &EmbeddedServerConfig) -> Result<(), String> {
    warden_bootstrap::update_config(path, false, |config| {
        match config.embedded_server.as_mut() {
            Some(current) => current.enabled = true,
            None => config.embedded_server = Some(EmbeddedServerConfig { enabled: true, ..server_config.clone() }),
        }
        Ok(())
    })
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn stop_embedded_server(state: State<'_, AppState>) -> Result<(), String> {
    if let Some(handle) = state.embedded_server.lock().unwrap().take() {
        handle.stop();
    }

    let path = config_path()?;
    mark_embedded_server_stopped(&path)
}

/// Marks the embedded hub as off at `path` (P236), under the settings lock: a change another writer made while this stopped
/// stays, and a file without `[embedded_server]` gets none. A missing config file is not created.
fn mark_embedded_server_stopped(path: &std::path::Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    warden_bootstrap::update_config(path, false, |config| {
        if let Some(current) = config.embedded_server.as_mut() {
            current.enabled = false;
        }
        Ok(())
    })
    .map_err(|e| format!("{e:#}"))
}

/// Stops the embedded hub, if it's running, and starts it again from the saved config — after a
/// change it only reads at start (the Tasks screen's "run here" switch). A hub that isn't running
/// stays off.
pub(crate) async fn restart_embedded_server(state: &AppState) -> Result<(), String> {
    let Some(handle) = state.embedded_server.lock().unwrap().take() else {
        return Ok(());
    };
    handle.stop();
    let config = load_config_from_path(&config_path()?, false).map_err(|e| format!("{e:#}"))?;
    let server_config = config.embedded_server.ok_or_else(|| "the embedded hub has no saved configuration".to_string())?;
    // The old accept loop lets go of the port a moment after the stop.
    let mut last_error = String::new();
    for _ in 0..30 {
        match start_embedded_server_inner(state, &server_config).await {
            Ok(handle) => {
                *state.embedded_server.lock().unwrap() = Some(handle);
                return Ok(());
            }
            Err(err) => last_error = format!("{err:#}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(format!("the embedded hub stopped but didn't start again: {last_error}"))
}

#[tauri::command]
pub fn embedded_server_status(state: State<'_, AppState>) -> EmbeddedServerStatusPayload {
    match state.embedded_server.lock().unwrap().as_ref() {
        Some(handle) => EmbeddedServerStatusPayload::running(handle),
        None => EmbeddedServerStatusPayload::stopped(),
    }
}

/// Shared by `start_embedded_server` and `run()`'s auto-start-on-launch (Phase 9.1 follow-up) —
/// builds and spawns the real `warden_server::Server`, wired to `serve_until` so the returned
/// handle's `shutdown_tx` actually stops it and frees the port later.
pub(crate) async fn start_embedded_server_inner(state: &AppState, config: &EmbeddedServerConfig) -> anyhow::Result<EmbeddedServerHandle> {
    let devices_path = default_server_devices_path().ok_or_else(|| anyhow::anyhow!("could not determine the OS config directory"))?;
    start_embedded_server_at(state, config, devices_path).await
}

/// The pairing key the hub holds right now (P36): the one in the config, unless the `pairing_key` file beside the device
/// registry (made by `devices rotate-key` or the Devices screen) holds a strong one, which wins — the same rule as `warden-server serve`.
fn pairing_key_at(config_key: &str, devices_path: &std::path::Path) -> warden_server::PairingKey {
    warden_server::PairingKey::new(config_key).with_file(warden_server::pairing_key::pairing_key_path_beside(devices_path))
}

/// `start_embedded_server_inner` with the device registry's place given, so a test keeps off the person's own.
async fn start_embedded_server_at(state: &AppState, config: &EmbeddedServerConfig, devices_path: std::path::PathBuf) -> anyhow::Result<EmbeddedServerHandle> {
    // P83 — also catches a short key saved before this check existed, on start and on auto-start;
    // the rest catches a config.toml edited by hand into something the form wouldn't save.
    check_embedded_server_config(config).map_err(|message| anyhow::anyhow!(message))?;
    let orchestrator = state.orchestrator.lock().unwrap().clone().map_err(|e| anyhow::anyhow!(e))?;
    let conversations_dir = default_server_conversations_dir().ok_or_else(|| anyhow::anyhow!("could not determine the OS config directory"))?;
    let key_file = warden_server::pairing_key::pairing_key_path_beside(&devices_path);
    if pairing_key_at(&config.auth_key, &devices_path).from_file() {
        eprintln!("desktop: pairing key taken from {} (changed with devices rotate-key or the Devices screen), not from the config", key_file.display());
    }
    let server_name = warden_server::resolve_server_name(config.server_name.clone());
    let addr = listen_addr(config)?;

    // P36: fetched/loaded before binding, so a Tailscale problem (not installed, HTTPS certs off)
    // or a bad certificate file fails the start with its own message instead of leaving a
    // half-configured hub running. Same two sources as `warden-server serve`'s `resolve_tls`.
    let (tls, tailscale_cert) = if config.tailscale_cert {
        let dir = default_tls_dir().ok_or_else(|| anyhow::anyhow!("could not determine the OS config directory"))?;
        let (tls, cert) = warden_server::HubTls::from_tailscale(&dir).await?;
        (Some(tls), Some(cert))
    } else if let (Some(cert), Some(key)) = (&config.tls_cert, &config.tls_key) {
        (Some(warden_server::HubTls::from_pem_files(cert, key, config.tls_host.clone())?), None)
    } else {
        (None, None)
    };

    let shared = SharedOrchestrator::new(orchestrator);
    // P103 b — the hub's code conversations run on the desktop's own engine (one opencode per folder for the whole app);
    // installing it again is harmless when the desktop already did.
    state.code.install_engine(state.orchestrator.clone());
    let code_engine = state.code.engine().ok_or_else(|| anyhow::anyhow!("the code engine is not installed"))?;
    let mut server = warden_server::Server::bind(addr, config.auth_key.clone(), server_name.clone(), shared.clone(), conversations_dir, devices_path)
        .await?
        // P36 — a key changed while the hub runs counts for it too, like `warden-server serve`.
        .with_pairing_key_file(key_file)
        // P78 — voice input from the web UI, with the same Whisper key as the desktop's mic button.
        .with_transcriber(Arc::new(warden_server::chat_input::WhisperTranscriber::new(None)))
        // P103 b — the conversations of code projects are tasks for the opencode, started per project folder.
        .with_code_engine(code_engine)
        // A phone's turn in a conversation is seen by the desktop's own buttons that move conversations.
        .with_code_turns(state.code.hub_turns());
    if config.web_ui {
        server = server.with_web_ui(Arc::new(warden_server::EmbeddedWebUi));
    }
    if let Some(config_path) = default_config_path() {
        server = server.with_settings(Arc::new(DesktopHubSettings { config_path, desktop: state.orchestrator.clone(), engine: state.code.slots() }));
        // P84 — members sign in to the embedded hub too, each with their own vault.
        if let Some(users_dir) = warden_bootstrap::users::default_users_dir() {
            server = server.with_users_dir(users_dir);
        }
    }
    // P61 — the web's Sync screen drives the desktop's own runner; the desktop already loops it.
    server = server.with_sync(state.sync_runner.clone(), None);
    // The Warden API (P12) on the same port, with the keys the Settings screen manages.
    if let Some(path) = warden_bootstrap::default_api_keys_path() {
        server = server.with_api(path);
    }
    // P92 — every device lists the tasks' conversations; this machine's own switch (outside the
    // synced config) decides whether this hub also runs them on schedule.
    if let Some(dir) = warden_bootstrap::default_server_tasks_dir() {
        let run = crate::task_cmds::run_tasks_here();
        server = server.with_tasks(warden_bootstrap::tasks::TaskStore::new(dir), run);
    }
    // P105 — `POST /hooks/<id>` with a webhook's credential, on the same port. The credentials live outside the synced
    // config (they belong to the machine that is called), and the conversations go next to the tasks' ones above.
    if let Some(path) = warden_bootstrap::default_webhook_tokens_path() {
        server = server.with_webhooks(path);
    }
    // P123 — the tasks agents delegate to each other are listed to the devices of this hub too.
    server = server.with_agent_tasks(warden_bootstrap::resolve_agent_tasks_path(std::env::var("WARDEN_AGENT_TASKS").ok()));
    // P122: the embedded hub keeps its devices' "always" as the standalone hub does.
    server = server.with_grants(warden_bootstrap::default_config_path().and_then(|path| warden_bootstrap::grant_policy_at(&path, false)));
    let task_runner = server.task_runner();
    let grants = server.grant_registry();
    let node_registry = server.node_registry();
    let bound_addr = server.local_addr()?;
    let secure_url = tls.as_ref().and_then(|tls| tls.secure_url(bound_addr.port()));
    let tls_without_host = tls.is_some() && secure_url.is_none();
    if let Some(tls) = tls {
        server = server.with_tls(tls);
    }
    let cert_renewal = tailscale_cert.map(|cert| tokio::spawn(cert.renewal()));
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    tokio::spawn(server.serve_until(async {
        let _ = shutdown_rx.await;
    }));
    Ok(EmbeddedServerHandle { shutdown_tx, bound_addr, server_name, secure_url, tls_without_host, web_ui: config.web_ui, cert_renewal, orchestrator: shared, task_runner, node_registry, grants })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not mocked: a real `Orchestrator` (via `bootstrap()`, pointed at a throwaway config with a
    /// fake-but-present API key — never actually calls the model, so the fake key is never
    /// exercised), a real `AppState`, a real `Server::bind`/`serve_until`, and a real client
    /// (`ServerConnection`) connecting over an actual TCP socket. Proves the whole embedded-server
    /// wiring — not just that the code compiles — the same bar the three earlier discovery slices
    /// held themselves to this session.
    #[tokio::test]
    async fn start_embedded_server_inner_binds_and_answers_real_hello_and_discover() {
        let temp_dir = std::env::temp_dir().join(format!(
            "desktop-embedded-server-test-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state = test_state(&temp_dir).await;

        let server_config =
            EmbeddedServerConfig { enabled: true, server_name: Some("Test Desktop".to_string()), ..EmbeddedServerConfig::new(0, "test-auth-key-long-enough-for-p83-check") };

        // The registry is the test's own, so a `pairing_key` file of the person's never changes the key under test.
        let handle = start_embedded_server_at(&state, &server_config, temp_dir.join("devices.json")).await.unwrap();
        assert!(state.code.engine().is_some(), "the hub's code conversations run on the desktop's engine");
        // `bound_addr` reflects the `0.0.0.0` bind host `local_addr()` reports — not a connectable
        // destination on every platform, so dial loopback explicitly with the same assigned port.
        let port = handle.bound_addr.port();

        let mut conn = warden_server::ServerConnection::connect(&format!("ws://127.0.0.1:{port}"), "dev-1", "Test Client", "test-auth-key-long-enough-for-p83-check")
            .await
            .unwrap();
        conn.ping(1).await.unwrap();
        assert!(matches!(conn.recv().await.unwrap(), Some(warden_server::ServerMessage::Pong { nonce: 1 })));

        let hubs = warden_server::discover_hubs_on(vec![std::net::Ipv4Addr::LOCALHOST], port, std::time::Duration::from_secs(10)).await.unwrap();
        assert_eq!(hubs.len(), 1);
        assert_eq!(hubs[0].server_name, "Test Desktop");
        assert_eq!(hubs[0].secure_url, None);
        assert_eq!(handle.secure_url, None);

        // P105 — the same port takes webhook calls. An id nobody made, with no credential, gets the hub's own 401: a hub
        // without `with_webhooks` would send the web page's 404 instead, and the Webhooks screen would manage something
        // nothing answers. Only reads the credentials file (an id that can't be in it), writes nothing.
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            stream.write_all(b"POST /hooks/zz-embedded-hub-test HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\n\r\nx").await.unwrap();
            let mut answer = String::new();
            tokio::time::timeout(std::time::Duration::from_secs(10), stream.read_to_string(&mut answer)).await.expect("no answer within 10 s").unwrap();
            assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
            assert!(answer.contains("invalid_token"), "{answer}");
        }

        handle.stop();
    }

    /// A real `AppState` over a throwaway config directory — see the test above for what is real in it.
    async fn test_state(temp_dir: &std::path::Path) -> crate::AppState {
        let config_path = temp_dir.join("config.toml");
        warden_bootstrap::save_config(
            &config_path,
            &warden_bootstrap::FileConfig {
                api_keys: warden_bootstrap::ApiKeys { gemini: Some("fake-key-for-test".to_string()), ..Default::default() },
                ..Default::default()
            },
        )
        .unwrap();

        let orchestrator = warden_bootstrap::bootstrap(
            Some(config_path.to_str().unwrap()),
            warden_bootstrap::Overrides { provider: Some(warden_bootstrap::Provider::Gemini), ..Default::default() },
            temp_dir.join("vault"),
        )
        .await
        .unwrap();

        let sync = warden_sync::SyncEngine::new(temp_dir.join("vault"), config_path, temp_dir.join("secrets.json"), temp_dir.join("manifest.json"));

        crate::AppState {
            orchestrator: Arc::new(std::sync::Mutex::new(Ok(orchestrator))),
            recording: std::sync::Mutex::new(None),
            sync,
            pending_push: std::sync::Mutex::new(None),
            pending_publish: std::sync::Mutex::new(None),
            pending_rotation: std::sync::Mutex::new(None),
            generated_files_root: temp_dir.join("generated"),
            embedded_server: std::sync::Mutex::new(None),
            approvals: std::sync::Arc::new(crate::approval::ApprovalBroker::default()),
            grants: Default::default(),
            code: crate::code_cmds::CodeState::default(),
            sync_runner: Arc::new(warden_bootstrap::auto_sync::SyncRunner::new(
                temp_dir.join("vault"),
                temp_dir.join("config.toml"),
                temp_dir.join("secrets.json"),
                temp_dir.join("manifest.json"),
                temp_dir.join("git-sync-repo"),
            )),
            lending: std::sync::Mutex::new(None),
            remote: std::sync::Mutex::new(None),
            arca_pair: Default::default(),
        }
    }

    /// P36: a `pairing_key` file beside the device registry wins over the config's key for the embedded hub, and the form shows it.
    #[tokio::test]
    async fn the_embedded_hub_takes_the_pairing_key_from_the_file_beside_the_registry() {
        let temp_dir = std::env::temp_dir().join(format!(
            "desktop-embedded-key-file-test-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state = test_state(&temp_dir).await;
        let devices_path = temp_dir.join("devices.json");
        let config_key = "test-auth-key-long-enough-for-p83-check";
        let file_key = warden_server::pairing_key::rotate_at(&warden_server::pairing_key::pairing_key_path_beside(&devices_path)).unwrap();
        let server_config = EmbeddedServerConfig { enabled: true, ..EmbeddedServerConfig::new(0, config_key) };

        let handle = start_embedded_server_at(&state, &server_config, devices_path.clone()).await.unwrap();
        let url = format!("ws://127.0.0.1:{}", handle.bound_addr.port());

        let err = warden_server::ServerConnection::connect(&url, "dev-1", "Test Client", config_key).await.err().expect("the config's key no longer pairs").to_string();
        assert!(err.contains("authentication rejected"), "{err}");
        warden_server::ServerConnection::connect(&url, "dev-2", "Test Client", &file_key).await.expect("the file's key pairs");
        assert_eq!(pairing_key_at(config_key, &devices_path).current().as_ref(), file_key);

        // Rotated again while it runs: the running hub reads the newest (the key itself pairs only the first device, so
        // the second one comes in with an invite — P36).
        let newest = warden_server::pairing_key::rotate_at(&warden_server::pairing_key::pairing_key_path_beside(&devices_path)).unwrap();
        assert_eq!(pairing_key_at(config_key, &devices_path).current().as_ref(), newest);
        let code = warden_server::PairingStore::new(devices_path.clone()).create_invite("dev-3", std::time::Duration::from_secs(60)).unwrap();
        warden_server::ServerConnection::connect(&url, "dev-3", "Test Client", &code).await.expect("an invite pairs the second device");

        handle.stop();
    }

    #[test]
    fn base_url_is_where_a_webhook_is_called() {
        // The address a caller from another machine would use — loopback standing in for an unspecified bind.
        let handle = |secure: Option<&str>, bound: &str, without_host: bool| EmbeddedServerHandle {
            shutdown_tx: tokio::sync::oneshot::channel().0,
            bound_addr: bound.parse().unwrap(),
            server_name: "Test".into(),
            secure_url: secure.map(str::to_string),
            tls_without_host: without_host,
            web_ui: true,
            cert_renewal: None,
            orchestrator: warden_server::SharedOrchestrator::new(warden_core::orchestrator::Orchestrator::new(
                std::sync::Arc::new(NoModel),
                std::sync::Arc::new(warden_core::memory::Vault::new(std::env::temp_dir().join("warden-base-url-test"))),
            )),
            task_runner: None,
            node_registry: warden_server::nodes::NodeRegistry::default(),
            grants: Arc::default(),
        };
        assert_eq!(handle(None, "0.0.0.0:7420", false).base_url().as_deref(), Some("http://localhost:7420"));
        assert_eq!(handle(None, "127.0.0.1:7420", false).base_url().as_deref(), Some("http://127.0.0.1:7420"));
        assert_eq!(handle(Some("wss://hub.ts.net:7420"), "0.0.0.0:7420", false).base_url().as_deref(), Some("https://hub.ts.net:7420"));
        assert_eq!(handle(None, "0.0.0.0:7420", true).base_url(), None, "TLS with no known host: no address to give");
    }

    /// A model that is never asked.
    struct NoModel;

    #[async_trait::async_trait]
    impl warden_core::model::ModelProvider for NoModel {
        async fn chat_stream(&self, _messages: Vec<warden_core::model::Message>, _tools: Vec<warden_core::tool::ToolSpec>) -> anyhow::Result<warden_core::model::ChatStream> {
            anyhow::bail!("not asked in this test")
        }
    }

    // Locks in the exact camelCase JSON shape `desktop/src/types.ts` expects.
    #[test]
    fn embedded_server_config_payload_serializes_as_camel_case() {
        let payload = EmbeddedServerConfigPayload::from(EmbeddedServerConfig { enabled: true, tailscale_cert: true, ..EmbeddedServerConfig::new(7420, "secret") });
        assert_eq!(
            serde_json::to_string(&payload).unwrap(),
            r#"{"port":7420,"listenHost":null,"authKey":"secret","serverName":null,"tailscaleCert":true,"tlsCert":null,"tlsKey":null,"tlsHost":null,"webUi":true}"#
        );
    }

    fn form() -> EmbeddedServerConfigPayload {
        EmbeddedServerConfig::new(7420, "k".repeat(64)).into()
    }

    #[test]
    fn saving_the_form_trims_blanks_and_keeps_every_serve_flag() {
        let payload = EmbeddedServerConfigPayload {
            listen_host: Some(" 127.0.0.1 ".into()),
            server_name: Some("  ".into()),
            tls_cert: Some("/etc/hub/cert.pem".into()),
            tls_key: Some("/etc/hub/key.pem".into()),
            tls_host: Some("".into()),
            web_ui: false,
            ..form()
        };
        let config = payload.into_config(true).unwrap();
        assert_eq!(config.listen_host.as_deref(), Some("127.0.0.1"));
        assert_eq!((config.server_name.as_deref(), config.tls_host.as_deref()), (None, None));
        assert!(config.enabled && !config.web_ui);
        assert_eq!(listen_addr(&config).unwrap(), "127.0.0.1:7420".parse().unwrap());
        assert_eq!(listen_addr(&EmbeddedServerConfig::new(7420, "k")).unwrap(), "0.0.0.0:7420".parse().unwrap());
    }

    #[test]
    fn the_form_refuses_what_serve_would_refuse() {
        let cases = [
            EmbeddedServerConfigPayload { port: 0, ..form() },
            EmbeddedServerConfigPayload { auth_key: "curta".into(), ..form() },
            EmbeddedServerConfigPayload { listen_host: Some("minha-maquina".into()), ..form() },
            EmbeddedServerConfigPayload { tls_cert: Some("/c.pem".into()), ..form() },
            EmbeddedServerConfigPayload { tls_cert: Some("/c.pem".into()), tls_key: Some("/k.pem".into()), tailscale_cert: true, ..form() },
            EmbeddedServerConfigPayload { tls_host: Some("hub.example.com".into()), ..form() },
        ];
        for case in cases {
            assert!(case.into_config(false).is_err());
        }
    }

    #[test]
    fn stopped_status_serializes_as_camel_case() {
        assert_eq!(
            serde_json::to_string(&EmbeddedServerStatusPayload::stopped()).unwrap(),
            r#"{"running":false,"boundAddr":null,"serverName":null,"secure":false,"secureUrl":null,"webUrl":null}"#
        );
    }

    fn temp_config(name: &str, config: &warden_bootstrap::FileConfig) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "warden-server-cmds-{name}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        warden_bootstrap::save_config(&path, config).unwrap();
        path
    }

    /// Another writer holds the settings lock for a moment and changes the file before letting go (P236).
    fn another_writer_changes(path: &std::path::Path, change: impl FnOnce(&mut warden_bootstrap::FileConfig) + Send + 'static) -> std::sync::mpsc::Receiver<()> {
        let path = path.to_path_buf();
        let (ready, is_ready) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lock = warden_bootstrap::ConfigLock::acquire(&path).unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let mut config = warden_bootstrap::load_config_from_path(&path, false).unwrap();
            change(&mut config);
            warden_bootstrap::save_config_locked(&lock, &config).unwrap();
        });
        is_ready
    }

    #[test]
    fn saving_the_embedded_config_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let path = temp_config("save-embedded-lock", &warden_bootstrap::FileConfig::default());
        let ready = another_writer_changes(&path, |config| config.topup_url = Some("https://example.com/credits".into()));
        ready.recv().unwrap();
        save_embedded_server_in(&path, form()).unwrap();
        let loaded = warden_bootstrap::load_config_from_path(&path, true).unwrap();
        assert_eq!(loaded.topup_url.as_deref(), Some("https://example.com/credits"), "the other writer's change stays");
        assert_eq!(loaded.embedded_server.map(|c| (c.port, c.enabled)), Some((7420, false)));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn marking_the_embedded_hub_running_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let key = "k".repeat(64);
        let seed = EmbeddedServerConfig::new(8080, &key);
        let path = temp_config("running-lock", &warden_bootstrap::FileConfig { embedded_server: Some(seed.clone()), ..Default::default() });
        let rotated = "n".repeat(64);
        let rotated_for_writer = rotated.clone();
        let ready = another_writer_changes(&path, move |config| {
            config.topup_url = Some("https://example.com/credits".into());
            if let Some(current) = config.embedded_server.as_mut() {
                current.port = 9090;
                current.auth_key = rotated_for_writer;
            }
        });
        ready.recv().unwrap();
        mark_embedded_server_running(&path, &seed).unwrap();
        let loaded = warden_bootstrap::load_config_from_path(&path, true).unwrap();
        assert_eq!(loaded.topup_url.as_deref(), Some("https://example.com/credits"), "the other writer's change stays");
        let embedded = loaded.embedded_server.unwrap();
        assert_eq!((embedded.enabled, embedded.port, embedded.auth_key), (true, 9090, rotated), "the hub's fields keep the other writer's rotation for the next start");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn marking_the_embedded_hub_running_sets_the_running_config_when_there_is_no_block() {
        let key = "k".repeat(64);
        let seed = EmbeddedServerConfig::new(8080, &key);
        let path = temp_config("running-none", &warden_bootstrap::FileConfig::default());
        let ready = another_writer_changes(&path, |config| config.topup_url = Some("https://example.com/credits".into()));
        ready.recv().unwrap();
        mark_embedded_server_running(&path, &seed).unwrap();
        let loaded = warden_bootstrap::load_config_from_path(&path, true).unwrap();
        assert_eq!(loaded.topup_url.as_deref(), Some("https://example.com/credits"), "the other writer's change stays");
        let embedded = loaded.embedded_server.unwrap();
        assert_eq!((embedded.enabled, embedded.port, embedded.auth_key), (true, 8080, key));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn stopping_without_an_embedded_hub_leaves_the_config_without_one() {
        let path = temp_config("stopped-none", &warden_bootstrap::FileConfig { topup_url: Some("https://example.com/credits".into()), ..Default::default() });
        mark_embedded_server_stopped(&path).unwrap();
        let loaded = warden_bootstrap::load_config_from_path(&path, true).unwrap();
        assert_eq!(loaded.topup_url.as_deref(), Some("https://example.com/credits"));
        assert!(loaded.embedded_server.is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn stopping_without_a_config_file_creates_none() {
        let dir = std::env::temp_dir().join(format!("warden-server-cmds-stopped-absent-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        mark_embedded_server_stopped(&path).unwrap();
        assert!(!path.exists(), "no config.toml is created");
        assert!(!path.with_extension("lock").exists(), "and no config.lock");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn marking_the_embedded_hub_stopped_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let key = "k".repeat(64);
        let seed = EmbeddedServerConfig { enabled: true, ..EmbeddedServerConfig::new(8080, &key) };
        let path = temp_config("stopped-lock", &warden_bootstrap::FileConfig { embedded_server: Some(seed), ..Default::default() });
        let ready = another_writer_changes(&path, |config| config.topup_url = Some("https://example.com/credits".into()));
        ready.recv().unwrap();
        mark_embedded_server_stopped(&path).unwrap();
        let loaded = warden_bootstrap::load_config_from_path(&path, true).unwrap();
        assert_eq!(loaded.topup_url.as_deref(), Some("https://example.com/credits"), "the other writer's change stays");
        assert_eq!(loaded.embedded_server.map(|c| c.enabled), Some(false));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }
}
