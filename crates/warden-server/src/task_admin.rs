//! Scheduled tasks (P92) from a client: the same list/create/edit/pause/remove/run as
//! `warden-server tasks`, for the web's Tasks screen. Listing is open to any paired device, like the
//! device list; every change asks for the pairing key again, with the same 1 s wait and the same
//! per-hub lock as a settings save — a task runs an agent on its own, with its tools and its spend.
//!
//! Changes write `[[tasks]]` in the config file and nothing else: the scheduler re-reads it, so the
//! orchestrator isn't rebuilt.

use std::sync::Arc;

use warden_bootstrap::tasks::{remove_task, set_task_enabled, task_infos, upsert_task};
use warden_bootstrap::{load_config_from_path, update_config};
use warden_server_protocol::protocol::TaskDto;
use warden_server_protocol::ServerMessage;

use crate::scheduler::TaskRunner;
use crate::settings::{keys_match, SettingsHost, SharedOrchestrator, WRONG_KEY_DELAY};

fn task_error(request_id: u64, message: String, auth_rejected: bool) -> ServerMessage {
    ServerMessage::TaskError { request_id, message, auth_rejected }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

fn list(runner: &TaskRunner, settings: &dyn SettingsHost, request_id: u64) -> anyhow::Result<ServerMessage> {
    let config = load_config_from_path(&settings.config_path(), false)?;
    let tasks = task_infos(&config.tasks, runner.store(), now_millis())?;
    Ok(ServerMessage::TaskList { request_id, tasks, runs_here: runner.runs_here() })
}

fn parts<'a>(runner: Option<&'a TaskRunner>, settings: Option<&'a dyn SettingsHost>) -> Result<(&'a TaskRunner, &'a dyn SettingsHost), String> {
    let runner = runner.ok_or_else(|| "this hub keeps no scheduled tasks".to_string())?;
    let settings = settings.ok_or_else(|| "this hub has no settings file, so it has no scheduled tasks".to_string())?;
    Ok((runner, settings))
}

/// Answers `ListTasks`.
pub fn handle_list_tasks(runner: Option<&TaskRunner>, settings: Option<&dyn SettingsHost>, request_id: u64) -> ServerMessage {
    match parts(runner, settings) {
        Ok((runner, settings)) => list(runner, settings, request_id).unwrap_or_else(|err| task_error(request_id, format!("{err:#}"), false)),
        Err(message) => task_error(request_id, message, false),
    }
}

/// What `SaveTask`/`SetTaskEnabled`/`DeleteTask`/`RunTask` asks for.
pub enum TaskChange {
    Save { original_id: Option<String>, task: TaskDto },
    SetEnabled { id: String, enabled: bool },
    Delete { id: String },
    Run { id: String },
}

/// Everything a task change needs from the connection.
pub struct TaskAccess<'a> {
    pub runner: Option<&'a TaskRunner>,
    pub settings: Option<&'a dyn SettingsHost>,
    pub shared: &'a SharedOrchestrator,
    pub lock: &'a tokio::sync::Mutex<()>,
    pub auth_key: &'a str,
}

/// Answers a task change with the updated `TaskList`. A run is started in the background; the
/// task's conversation changing (`ConversationsChanged`) tells when it's done.
pub async fn handle_task_change(access: &TaskAccess<'_>, request_id: u64, pairing_key: &str, change: TaskChange) -> ServerMessage {
    let (runner, settings) = match parts(access.runner, access.settings) {
        Ok(parts) => parts,
        Err(message) => return task_error(request_id, message, false),
    };
    let _serialized = access.lock.lock().await;
    if !keys_match(pairing_key, access.auth_key) {
        tokio::time::sleep(WRONG_KEY_DELAY).await;
        return task_error(request_id, "wrong pairing key".to_string(), true);
    }
    let config_path = settings.config_path();
    let result = match change {
        TaskChange::Run { id } => (|| -> anyhow::Result<()> {
            let config = load_config_from_path(&config_path, false)?;
            let task = config.tasks.iter().find(|t| t.id == id).cloned().ok_or_else(|| anyhow::anyhow!("no task named '{id}'"))?;
            task.schedule()?;
            let started = runner.start(access.shared.current(), Arc::new(config), config_path.clone(), task, true);
            anyhow::ensure!(started, "task '{id}' is still running");
            Ok(())
        })(),
        change => update_config(&config_path, false, |config| match change {
            TaskChange::Save { original_id, task } => upsert_task(config, original_id.as_deref(), task.into()),
            TaskChange::SetEnabled { id, enabled } => set_task_enabled(config, &id, enabled),
            TaskChange::Delete { id } => remove_task(config, &id),
            TaskChange::Run { .. } => unreachable!("a run is handled without writing the config"),
        }),
    };
    match result.and_then(|()| list(runner, settings, request_id)) {
        Ok(reply) => reply,
        Err(err) => task_error(request_id, format!("{err:#}"), false),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use async_trait::async_trait;
    use warden_bootstrap::tasks::TaskStore;
    use warden_bootstrap::{save_config, save_config_locked, ConfigLock, FileConfig};
    use warden_core::memory::Vault;
    use warden_core::model::{ChatStream, Message, ModelProvider};
    use warden_core::orchestrator::Orchestrator;
    use warden_core::tool::ToolSpec;

    use super::*;

    const KEY: &str = "pairing-key-0123456789";

    struct TestHost {
        path: PathBuf,
    }

    #[async_trait]
    impl SettingsHost for TestHost {
        fn config_path(&self) -> PathBuf {
            self.path.clone()
        }

        async fn build(&self) -> anyhow::Result<Orchestrator> {
            anyhow::bail!("not used")
        }
    }

    struct Silent;

    #[async_trait]
    impl ModelProvider for Silent {
        async fn chat_stream(&self, _messages: Vec<Message>, _tools: Vec<ToolSpec>) -> anyhow::Result<ChatStream> {
            anyhow::bail!("not called")
        }
    }

    fn setup(name: &str) -> (PathBuf, PathBuf) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "warden-task-admin-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        save_config(&path, &FileConfig::default()).unwrap();
        (dir, path)
    }

    /// Another writer holds the settings lock for a moment and changes the file before letting go (P236).
    fn another_writer_changes(path: &Path, change: impl FnOnce(&mut FileConfig) + Send + 'static) -> std::sync::mpsc::Receiver<()> {
        let path = path.to_path_buf();
        let (ready, is_ready) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lock = ConfigLock::acquire(&path).unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(700));
            let mut config = load_config_from_path(&path, false).unwrap();
            change(&mut config);
            save_config_locked(&lock, &config).unwrap();
        });
        is_ready
    }

    #[tokio::test]
    async fn a_task_save_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let (dir, path) = setup("save");
        let host = TestHost { path: path.clone() };
        let (changes, _rx) = tokio::sync::broadcast::channel(4);
        let runner = TaskRunner::new(TaskStore::new(dir.join("tasks")), changes, false);
        let shared = SharedOrchestrator::new(Orchestrator::new(Arc::new(Silent), Arc::new(Vault::new(dir.join("vault")))));
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let task = TaskDto {
            id: "digest".into(),
            agent_id: None,
            prompt: "write a digest".into(),
            every: None,
            cron: Some("0 8 * * *".into()),
            once: None,
            timezone: Some("UTC".into()),
            enabled: true,
        };
        let access = TaskAccess { runner: Some(&runner), settings: Some(&host), shared: &shared, lock: &lock, auth_key: KEY };
        let reply = handle_task_change(&access, 1, KEY, TaskChange::Save { original_id: None, task }).await;
        assert!(matches!(reply, ServerMessage::TaskList { .. }), "{reply:?}");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
        assert!(config.tasks.iter().any(|t| t.id == "digest"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
