//! Process-level smoke tests for the `warden` binary (Phase 1.9). These spawn the real
//! compiled binary rather than calling into warden-core's API directly, so they catch
//! wiring mistakes in `main.rs` itself — arg parsing, env var handling, exit codes — that
//! warden-core's own integration tests (`crates/warden-core/tests/pipeline.rs`) can't see.
//! Every scenario here fails before any network call is made, so no real API key is needed.

use std::io::Write;
use std::process::{Command, Stdio};

/// `env_clear()` alone doesn't fully isolate `dirs::config_dir()` from the real machine: with
/// `HOME` unset, the underlying `home` crate falls back to a libc/getpwuid lookup of the real
/// user's home directory, which can point at a real `~/.config/warden/config.toml` a user has
/// actually created (bit us for real once already — a machine with a real config file made
/// `fails_clearly_without_a_gemini_key` find that file's key and pass bootstrap instead of
/// failing). Pointing `HOME` at a fresh empty directory closes that gap for good.
fn warden_command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_warden"));
    cmd.env_clear();
    cmd.env("HOME", unique_temp_path("warden-cli-test-home"));
    cmd
}

fn temp_vault_path(name: &str) -> String {
    unique_temp_path(&format!("warden-cli-test-{name}")).to_string_lossy().to_string()
}

fn unique_temp_path(prefix: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

#[test]
fn fails_clearly_without_a_gemini_key() {
    let output = warden_command().output().unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("GEMINI_API_KEY"), "stderr was: {stderr}");
}

/// P117: `warden bots pair ...` answers without any model key, and a wrong code is a clear failure.
#[test]
fn bots_pair_runs_without_a_model_key() {
    let dir = unique_temp_path("warden-cli-test-bots");
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let config = config.to_string_lossy().to_string();

    let output = warden_command().args(["--config", &config, "bots", "pair", "list"]).output().unwrap();
    assert!(output.status.success(), "stderr was: {}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("No pairing requests"));

    let output = warden_command().args(["--config", &config, "bots", "pair", "approve", "ZZZZ-ZZZZ"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no pending pairing"), "stderr was: {}", String::from_utf8_lossy(&output.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// P117: `warden bots link/unlink` and `pair approve --as` answer without a model key, and refuse what
/// they can see is wrong (an unknown member, no hub) before asking anyone for a password.
#[test]
fn bots_link_unlink_and_approve_as_run_without_a_model_key() {
    let dir = unique_temp_path("warden-cli-test-bots-link");
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let config = config.to_string_lossy().to_string();
    let run = |args: &[&str]| {
        let mut full = vec!["--config", config.as_str(), "bots"];
        full.extend_from_slice(args);
        warden_command().args(full).stdin(Stdio::null()).output().unwrap()
    };

    let output = run(&["unlink", "ana"]);
    assert!(output.status.success(), "stderr was: {}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("wasn't linked"));

    let output = run(&["link", "ana", "--hub", "ws://127.0.0.1:1"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no member 'ana'"), "stderr was: {}", String::from_utf8_lossy(&output.stderr));

    let output = run(&["pair", "approve", "ZZZZ-ZZZZ", "--as", "ana"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no pending pairing"), "stderr was: {}", String::from_utf8_lossy(&output.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// P136: English is the default; `--lang pt-BR` and a Portuguese system locale switch the terminal's own text.
#[test]
fn the_terminal_speaks_english_by_default_and_portuguese_when_asked() {
    let dir = unique_temp_path("warden-cli-test-lang");
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let config = config.to_string_lossy().to_string();
    let listed = |extra: &[&str], locale: Option<&str>| {
        let mut command = warden_command();
        if let Some(locale) = locale {
            command.env("LANG", locale);
        }
        let mut args = vec!["--config", config.as_str()];
        args.extend_from_slice(extra);
        args.extend(["bots", "pair", "list"]);
        let output = command.args(args).output().unwrap();
        assert!(output.status.success(), "stderr was: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).to_string()
    };

    assert!(listed(&[], None).starts_with("No pairing requests"));
    assert!(listed(&["--lang", "pt-BR"], None).starts_with("Nenhum pedido de pareamento"));
    assert!(listed(&[], Some("pt_BR.UTF-8")).starts_with("Nenhum pedido de pareamento"), "the system locale is followed");
    assert!(listed(&["--lang", "en"], Some("pt_BR.UTF-8")).starts_with("No pairing requests"), "the flag wins over the system locale");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fails_clearly_without_an_openai_key_when_openai_selected() {
    let output = warden_command().args(["--provider", "openai"]).output().unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("OPENAI_API_KEY"), "stderr was: {stderr}");
}

#[test]
fn starts_up_and_exits_cleanly_with_a_key_present() {
    let vault_path = temp_vault_path("startup");

    let mut child = warden_command()
        .env("GEMINI_API_KEY", "fake-key-for-startup-test")
        .args(["--vault-path", &vault_path])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child.stdin.take().unwrap().write_all(b"exit\n").unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Warden"), "stdout was: {stdout}");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("TAVILY_API_KEY"), "stderr was: {stderr}");

    assert!(std::path::Path::new(&vault_path).is_dir(), "vault root should be created on startup");
}

/// The plain loop (stdin is a pipe, not a terminal) must not hand the 24-word recovery phrase to the model. The phrase is the 0xff
/// vector of arca-core `recovery.rs` (public), followed by `exit`: the process must end well, say so in the language asked for, and
/// not echo a word of the phrase on either stream. Only what does not depend on the network is held: with the phrase sent to the
/// model (the key is fake), the warning text would be missing; the "error: ..." line of a failed turn is checked only as a line that
/// STARTS with it, which no log line does (they start with a timestamp or a level).
#[test]
fn the_plain_loop_does_not_send_the_recovery_phrase_to_the_model_and_says_so() {
    let phrase = format!("{} vote", ["zoo"; 23].join(" "));
    for (lang, said) in [("en", "Do not type it here"), ("pt-BR", "Não a digite aqui")] {
        let vault_path = temp_vault_path("plain-phrase");
        let mut child = warden_command()
            .env("GEMINI_API_KEY", "fake-key-for-plain-phrase-test")
            .args(["--lang", lang, "--vault-path", &vault_path])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        child.stdin.take().unwrap().write_all(format!("{phrase}\nexit\n").as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(output.status.success(), "{lang}: stderr was: {stderr}");
        assert!(stderr.contains(said), "{lang}: the warning for the phrase is missing; stderr was: {stderr}");
        assert!(!stderr.lines().any(|line| line.starts_with("error: ") || line.starts_with("erro: ")), "{lang}: a turn ran for the phrase; stderr was: {stderr}");
        assert!(!stdout.contains("zoo zoo") && !stderr.contains("zoo zoo"), "{lang}: the phrase was echoed");
    }
}

#[test]
fn reads_api_key_and_vault_path_from_config_file() {
    let vault_path = temp_vault_path("from-config");
    let config_path = unique_temp_path("warden-cli-test-config").with_extension("toml");
    std::fs::write(
        &config_path,
        format!(
            "vault_path = \"{vault_path}\"\n\n[api_keys]\ngemini = \"fake-key-from-config\"\n",
        ),
    )
    .unwrap();

    let mut child = warden_command()
        .args(["--config", config_path.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child.stdin.take().unwrap().write_all(b"exit\n").unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(output.status.success(), "stderr was: {}", String::from_utf8_lossy(&output.stderr));
    assert!(std::path::Path::new(&vault_path).is_dir(), "vault root should be created from the config file's path");

    std::fs::remove_file(&config_path).ok();
}

#[test]
fn fails_clearly_when_explicit_config_path_is_missing() {
    let missing_config_path = unique_temp_path("warden-cli-test-missing-config").with_extension("toml");

    let output = warden_command()
        .env("GEMINI_API_KEY", "fake-key")
        .args(["--config", missing_config_path.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("config file"), "stderr was: {stderr}");
}
