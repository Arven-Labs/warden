//! P236 fatia c: os comandos de escrita do `warden-server` leem e gravam o `config.toml` sob a mesma trava (`ConfigLock`), para não
//! apagar a mudança de outro gravador feita enquanto esperavam. Cada teste segura a trava, sobe o binário real (que fica esperando),
//! grava uma mudança "de outro gravador" e solta a trava: as duas mudanças têm de ficar no arquivo.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use warden_bootstrap::recovery::RecoveryPolicy;
use warden_bootstrap::users::{add_user, change_password, create_invite, remove_user, save_space, set_recovery_policy, SpaceConfig};
use warden_bootstrap::webhooks::{WebhookAuth, WebhookConfig};
use warden_bootstrap::{load_config_from_path, save_config, save_config_locked, ConfigLock, FileConfig, NodeAccessConfig, TaskConfig};

fn fresh_home(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("warden-config-cli-{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("warden")).unwrap();
    dir
}

fn config_path(home: &Path) -> PathBuf {
    home.join("warden").join("config.toml")
}

fn write(home: &Path, config: &FileConfig) {
    save_config(&config_path(home), config).unwrap();
}

fn read(home: &Path) -> FileConfig {
    load_config_from_path(&config_path(home), true).unwrap()
}

/// Segura a trava, sobe o comando, espera ele abrir `config.lock` (o fd no `/proc/<pid>/fd`), deixa o outro gravador mudar o
/// arquivo e solta a trava. No código novo o comando abre a trava antes de ler; no antigo ele lê antes e só abre a trava depois —
/// então quando o fd aparece, o código antigo já leu a versão velha e vai gravar por cima da mudança do outro.
fn run_while_another_writer_changes(home: &Path, args: &[&str], change: impl FnOnce(&mut FileConfig)) -> (bool, String, String) {
    let path = config_path(home);
    let lock = ConfigLock::acquire(&path).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_warden-server"))
        .args(args)
        .env("XDG_CONFIG_HOME", home)
        .env_remove("WARDEN_DATA_DIR")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_until_waiting_on_the_lock(&mut child, home);
    let mut config = load_config_from_path(&path, false).unwrap();
    change(&mut config);
    save_config_locked(&lock, &config).unwrap();
    drop(lock);
    let out = child.wait_with_output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

fn wait_until_waiting_on_the_lock(child: &mut std::process::Child, home: &Path) {
    use std::os::unix::fs::MetadataExt;
    let lock = home.join("warden").join("config.lock");
    let meta = std::fs::metadata(&lock).expect("the lock file exists while its holder is alive");
    let lock_id = (meta.dev(), meta.ino());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("the command ended ({status}) before reaching the settings lock");
        }
        let fds = match std::fs::read_dir(format!("/proc/{}/fd", child.id())) {
            Ok(fds) => fds,
            // The child exited between the two calls: the next turn reports its status.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => panic!("read /proc/<pid>/fd: {err}"),
        };
        let holds_lock_file = fds.filter_map(|entry| entry.ok()).any(|entry| {
            std::fs::metadata(entry.path()).is_ok_and(|m| (m.dev(), m.ino()) == lock_id)
        });
        if holds_lock_file {
            return;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the command did not reach the settings lock within 20 s");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn other_writer_sets_enable_shell(config: &mut FileConfig) {
    config.enable_shell = Some(true);
}

fn config_with_user() -> FileConfig {
    let mut config = FileConfig::default();
    add_user(&mut config, "ana", "Ana", "provisional-1").unwrap();
    config
}

fn config_with_encrypted_ana() -> FileConfig {
    let mut config = config_with_user();
    change_password(&mut config, "ana", "provisional-1", "anas-own-pass", None).unwrap();
    config
}

fn config_with_member_under_company() -> (FileConfig, String) {
    let mut config = FileConfig::default();
    let secret = set_recovery_policy(&mut config, RecoveryPolicy::Company, false).expect("a first key is made");
    add_user(&mut config, "ana", "Ana", "provisional-1").unwrap();
    change_password(&mut config, "ana", "provisional-1", "anas-own-pass", None).unwrap();
    (config, secret)
}

fn config_with_space() -> FileConfig {
    let mut config = config_with_user();
    save_space(&mut config, None, SpaceConfig { id: "casa".into(), folder: "notes".into(), readers: vec!["ana".into()], writers: Vec::new() }).unwrap();
    config
}

fn task(enabled: bool) -> TaskConfig {
    TaskConfig { id: "daily".into(), agent: None, prompt: "write".into(), every: Some("1d".into()), cron: None, once: None, timezone: None, enabled }
}

fn webhook(enabled: bool) -> WebhookConfig {
    WebhookConfig { id: "hook".into(), agent: None, prompt: "write".into(), enabled, auth: WebhookAuth::Token }
}

#[test]
fn users_add_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("users-add");
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["users", "add", "ana", "--name", "Ana"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'ana' added"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.users.iter().any(|u| u.id == "ana"));
}

#[test]
fn users_invite_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("users-invite");
    write(&home, &config_with_user());
    let (ok, _, stderr) = run_while_another_writer_changes(&home, &["users", "invite", "ana"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.users[0].invite.is_some());
}

#[test]
fn users_unlink_truthid_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("users-unlink");
    let mut config = config_with_user();
    create_invite(&mut config, "ana", 1).unwrap();
    write(&home, &config);
    let (ok, _, stderr) = run_while_another_writer_changes(&home, &["users", "unlink-truthid", "ana"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.users[0].invite.is_none());
}

#[test]
fn users_reset_password_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("users-reset");
    let config = config_with_user();
    let before = config.users[0].password_hash.clone();
    write(&home, &config);
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["users", "reset-password", "ana"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("New provisional password"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert_ne!(config.users[0].password_hash, before);
}

#[test]
fn users_remove_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("users-remove");
    write(&home, &config_with_user());
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["users", "remove", "ana"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'ana' removed"), "{stdout}");
    assert!(!stdout.contains("users restore"), "nothing encrypted was kept: no restore invitation: {stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.users.is_empty());
    assert!(config.removed_users.is_empty());
}

#[test]
fn users_remove_with_encrypted_data_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("users-remove-encrypted");
    write(&home, &config_with_encrypted_ana());
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["users", "remove", "ana"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("users restore ana"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.users.is_empty());
    assert!(config.removed_users.iter().any(|u| u.id == "ana"), "the key stays for restore");
}

#[test]
fn users_restore_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("users-restore");
    let mut config = config_with_encrypted_ana();
    remove_user(&mut config, "ana").unwrap();
    write(&home, &config);
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["users", "restore", "ana"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'ana' is back"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.users.iter().any(|u| u.id == "ana") && config.removed_users.is_empty());
}

#[test]
fn users_purge_keeps_what_another_writer_wrote_while_it_waited_for_the_lock_and_deletes_the_data() {
    let home = fresh_home("users-purge");
    let mut config = config_with_encrypted_ana();
    remove_user(&mut config, "ana").unwrap();
    write(&home, &config);
    let vault = home.join("warden").join("users").join("ana");
    let talks = home.join("warden").join("conversations-server").join("users").join("ana");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::create_dir_all(&talks).unwrap();
    std::fs::write(vault.join("note.md"), "private").unwrap();
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["users", "purge", "ana", "--yes"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("gone for good"), "{stdout}");
    assert!(!vault.exists() && !talks.exists());
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.removed_users.is_empty());
}

#[test]
fn spaces_add_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("spaces-add");
    write(&home, &config_with_user());
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["spaces", "add", "casa", "--folder", "notes", "--reader", "ana"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'casa' shared"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert_eq!(config.spaces.len(), 1);
    assert_eq!((config.spaces[0].id.as_str(), config.spaces[0].folder.as_str()), ("casa", "notes"));
    assert_eq!(config.spaces[0].readers, ["ana"]);
}

#[test]
fn spaces_add_updates_an_existing_space_when_another_writer_created_it_while_it_waited_for_the_lock() {
    let home = fresh_home("spaces-add-existing");
    write(&home, &config_with_user());
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["spaces", "add", "casa", "--folder", "notes", "--reader", "ana"], |config| {
        config.enable_shell = Some(true);
        save_space(config, None, SpaceConfig { id: "casa".into(), folder: "old".into(), readers: Vec::new(), writers: Vec::new() }).unwrap();
    });
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'casa' updated"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert_eq!(config.spaces.len(), 1);
    assert_eq!(config.spaces[0].folder, "notes");
}

#[test]
fn spaces_remove_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("spaces-remove");
    write(&home, &config_with_space());
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["spaces", "remove", "casa"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("no longer shared"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.spaces.is_empty());
}

#[test]
fn recovery_policy_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("recovery-policy");
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["recovery", "policy", "company"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("recovery policy: company"), "{stdout}");
    assert!(stdout.contains("Your recovery key"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert_eq!(config.recovery_policy, RecoveryPolicy::Company);
    assert!(config.recovery_public_key.is_some());
}

#[test]
fn recovery_policy_new_key_keeps_the_policy_and_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("recovery-policy-new-key");
    let mut config = FileConfig::default();
    set_recovery_policy(&mut config, RecoveryPolicy::Consent, false).expect("a first key is made");
    let old_key = config.recovery_public_key.clone().unwrap();
    write(&home, &config);
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["recovery", "policy", "--new-key"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("recovery policy: consent"), "{stdout}");
    assert!(stdout.contains("Your recovery key"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert_eq!(config.recovery_policy, RecoveryPolicy::Consent, "no policy given keeps the one in the file");
    assert_ne!(config.recovery_public_key.as_deref(), Some(old_key.as_str()), "a new key replaced the old one");
}

#[test]
fn recovery_recover_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("recovery-recover");
    let (config, owner_key) = config_with_member_under_company();
    write(&home, &config);
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["recovery", "recover", "ana", "--key", &owner_key], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'ana' recovered under the company policy"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert_eq!(config.users[0].recoveries.len(), 1);
}

#[test]
fn nodes_deny_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("nodes-deny");
    let config = FileConfig { nodes: vec![NodeAccessConfig { id: "n1".into(), enabled: true, agents: Vec::new(), require_approval: false }], ..FileConfig::default() };
    write(&home, &config);
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["nodes", "deny", "n1"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'n1' denied"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.nodes.iter().any(|n| n.id == "n1" && !n.enabled));
}

#[test]
fn tasks_add_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("tasks-add");
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["tasks", "add", "daily", "--prompt", "write", "--every", "1d"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'daily' added"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.tasks.iter().any(|t| t.id == "daily"));
}

#[test]
fn tasks_pause_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("tasks-pause");
    write(&home, &FileConfig { tasks: vec![task(true)], ..FileConfig::default() });
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["tasks", "pause", "daily"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'daily' paused"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(!config.tasks[0].enabled);
}

#[test]
fn tasks_resume_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("tasks-resume");
    write(&home, &FileConfig { tasks: vec![task(false)], ..FileConfig::default() });
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["tasks", "resume", "daily"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'daily' is on again"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.tasks[0].enabled);
}

#[test]
fn tasks_remove_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("tasks-remove");
    write(&home, &FileConfig { tasks: vec![task(true)], ..FileConfig::default() });
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["tasks", "remove", "daily"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'daily' removed"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.tasks.is_empty());
}

#[test]
fn webhooks_add_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("webhooks-add");
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["webhooks", "add", "hook", "--prompt", "write"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("webhook 'hook' added"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.webhooks.iter().any(|w| w.id == "hook" && w.enabled && w.auth == WebhookAuth::Token));
}

#[test]
fn webhooks_pause_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("webhooks-pause");
    write(&home, &FileConfig { webhooks: vec![webhook(true)], ..FileConfig::default() });
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["webhooks", "pause", "hook"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'hook' paused"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(!config.webhooks[0].enabled);
}

#[test]
fn webhooks_resume_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("webhooks-resume");
    write(&home, &FileConfig { webhooks: vec![webhook(false)], ..FileConfig::default() });
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["webhooks", "resume", "hook"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'hook' takes calls again"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.webhooks[0].enabled);
}

#[test]
fn webhooks_remove_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
    let home = fresh_home("webhooks-remove");
    write(&home, &FileConfig { webhooks: vec![webhook(true)], ..FileConfig::default() });
    let (ok, stdout, stderr) = run_while_another_writer_changes(&home, &["webhooks", "remove", "hook"], other_writer_sets_enable_shell);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("'hook' and its token removed"), "{stdout}");
    let config = read(&home);
    assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
    assert!(config.webhooks.is_empty());
}

#[test]
fn an_explicit_config_that_does_not_exist_is_refused_by_every_writing_command() {
    let home = fresh_home("missing-config");
    let missing = home.join("somewhere").join("config.toml");
    let path = missing.to_str().unwrap();
    let commands: &[&[&str]] = &[
        &["users", "--config", path, "add", "ana", "--name", "Ana"],
        &["users", "--config", path, "invite", "ana"],
        &["users", "--config", path, "unlink-truthid", "ana"],
        &["users", "--config", path, "reset-password", "ana"],
        &["users", "--config", path, "remove", "ana"],
        &["users", "--config", path, "restore", "ana"],
        &["users", "--config", path, "purge", "ana", "--yes"],
        &["spaces", "--config", path, "add", "casa", "--folder", "notes"],
        &["spaces", "--config", path, "remove", "casa"],
        &["recovery", "--config", path, "policy", "company"],
        &["recovery", "--config", path, "policy", "--new-key"],
        &["recovery", "--config", path, "recover", "ana", "--key", "x"],
        &["nodes", "--config", path, "deny", "n1"],
        &["nodes", "--config", path, "allow", "n1"],
        &["tasks", "--config", path, "add", "daily", "--prompt", "write", "--every", "1d"],
        &["tasks", "--config", path, "pause", "daily"],
        &["tasks", "--config", path, "resume", "daily"],
        &["tasks", "--config", path, "remove", "daily"],
        &["webhooks", "--config", path, "add", "hook", "--prompt", "write"],
        &["webhooks", "--config", path, "pause", "hook"],
        &["webhooks", "--config", path, "resume", "hook"],
        &["webhooks", "--config", path, "remove", "hook"],
    ];
    for args in commands {
        let out = Command::new(env!("CARGO_BIN_EXE_warden-server"))
            .args(*args)
            .env("XDG_CONFIG_HOME", &home)
            .env_remove("WARDEN_DATA_DIR")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{args:?}: a missing explicit config is an error");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("failed to read config file"), "{args:?}: {stderr}");
    }
    assert!(!missing.exists());
    assert!(!home.join("somewhere").exists(), "a refused path creates no folder or lock file");
}
