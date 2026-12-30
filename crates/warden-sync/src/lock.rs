//! One sync at a time on this machine, across processes (P88). The `SyncRunner`'s mutex only
//! covers its own process, while the desktop's manual git buttons, `warden-server sync now` next
//! to a running `serve`, and the CLI's `/sync` each build their own engine over the same vault,
//! manifest and git clone. So the engines themselves take an OS file lock next to the manifest
//! (the state both backends share) around everything that writes it.
//!
//! Never nest two of these in one process: on Linux a second lock through another descriptor of
//! the same file waits for the first, even in the same process.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;

/// How long another sync may keep the lock before giving up — a git round over a slow network or
/// an Arweave push waiting on the phone can take minutes.
pub const LOCK_WAIT: Duration = Duration::from_secs(10 * 60);

const RETRY_EVERY: Duration = Duration::from_millis(250);

/// Held while it lives; closing the file releases the lock.
#[derive(Debug)]
pub struct SyncLock {
    _file: File,
}

/// The lock file guarding `manifest_path` (`sync_manifest.json` → `sync_manifest.lock`).
pub fn lock_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_extension("lock")
}

impl SyncLock {
    pub async fn acquire(path: &Path) -> anyhow::Result<Self> {
        Self::acquire_with_timeout(path, LOCK_WAIT).await
    }

    pub async fn acquire_with_timeout(path: &Path, wait: Duration) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
        let deadline = Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        anyhow::bail!("another Warden process is still syncing this vault ({})", path.display());
                    }
                    tokio::time::sleep(RETRY_EVERY).await;
                }
                Err(TryLockError::Error(err)) => return Err(err.into()),
            }
        }
    }
}

/// How long a write of the settings waits for another one.
const CONFIG_LOCK_WAIT: Duration = Duration::from_secs(10);

const CONFIG_RETRY_EVERY: Duration = Duration::from_millis(50);

/// What the person reads when the other writer doesn't let go in time. It speaks of the settings only: a caller may have done
/// something else before asking to save them.
const CONFIG_BUSY: &str = "another Warden process is changing the settings; the settings were not saved, try again";

/// The right to write `config.toml` and the secrets file next to it, held while it lives (P236): an OS lock on `config.lock` beside
/// the config. It covers writing only, so a change made from an older read still replaces a newer one, unless the writer compares
/// what is on disk once it holds the lock (the hub's settings screen does).
/// It is taken by waiting on this thread, and like `SyncLock` it must never be taken twice in one process. It is the last lock to be taken, and is never held
/// across an `.await`.
#[derive(Debug)]
pub struct ConfigLock {
    config_path: PathBuf,
    _file: Option<File>,
}

/// What to do when the system can't say whether the lock is free.
#[derive(Debug, PartialEq, Eq)]
enum LockFailure {
    GoUnlocked,
    TryAgain,
    Refuse,
}

/// Only a system that has no file locks at all writes without one, as every write did before. Any other failure refuses: it may be
/// passing, and writing anyway would drop the protection without anyone knowing.
fn lock_failure(err: &std::io::Error) -> LockFailure {
    match err.kind() {
        std::io::ErrorKind::Unsupported => LockFailure::GoUnlocked,
        std::io::ErrorKind::Interrupted => LockFailure::TryAgain,
        _ => LockFailure::Refuse,
    }
}

impl ConfigLock {
    pub fn acquire(config_path: &Path) -> anyhow::Result<Self> {
        Self::acquire_with_timeout(config_path, CONFIG_LOCK_WAIT)
    }

    fn acquire_with_timeout(config_path: &Path, wait: Duration) -> anyhow::Result<Self> {
        let path = config_path.with_extension("lock");
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).with_context(|| format!("failed to create config directory at {}", parent.display()))?;
        }
        // Looked at before opening: opening a FIFO to write waits for a reader, for good.
        match std::fs::symlink_metadata(&path) {
            Ok(found) if !found.is_file() => anyhow::bail!("{} is not a regular file: remove it and try again", path.display()),
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(err).with_context(|| format!("failed to look at {}", path.display()));
            }
            _ => {}
        }
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).with_context(|| format!("failed to open {}", path.display()))?;
        let deadline = Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { config_path: config_path.to_path_buf(), _file: Some(file) }),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(err)) => match lock_failure(&err) {
                    LockFailure::GoUnlocked => {
                        tracing::warn!("this system has no file locks, writing the settings without one: {err}");
                        return Ok(Self { config_path: config_path.to_path_buf(), _file: None });
                    }
                    LockFailure::TryAgain => {}
                    LockFailure::Refuse => return Err(err).with_context(|| format!("failed to lock {}", path.display())),
                },
            }
            if Instant::now() >= deadline {
                anyhow::bail!(CONFIG_BUSY);
            }
            std::thread::sleep(CONFIG_RETRY_EVERY);
        }
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config(name: &str) -> PathBuf {
        temp_lock(name).with_file_name("config.toml")
    }

    /// What another process would do to the lock file of `config`: whether it can take it now.
    fn is_free(config: &Path) -> bool {
        OpenOptions::new().create(true).truncate(false).write(true).open(config.with_extension("lock")).unwrap().try_lock().is_ok()
    }

    #[test]
    fn the_config_lock_holds_config_lock_beside_the_config_until_dropped() {
        let config = temp_config("config-held");
        let held = ConfigLock::acquire(&config).unwrap();
        assert!(!is_free(&config));
        assert_eq!(held.config_path(), config);
        drop(held);
        // Waits instead of looking once: a process another test forks can keep the lock until it execs (P128).
        ConfigLock::acquire_with_timeout(&config, Duration::from_secs(10)).unwrap();
    }

    #[test]
    fn the_config_lock_gives_up_with_the_text_the_person_reads() {
        let config = temp_config("config-busy");
        let other = OpenOptions::new().create(true).truncate(false).write(true).open(config.with_extension("lock")).unwrap();
        other.lock().unwrap();
        let started = Instant::now();
        // On another thread, so a lock that never gives up fails the test instead of hanging it.
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(ConfigLock::acquire_with_timeout(&config, Duration::from_millis(400)).map(|_| ()).map_err(|e| e.to_string())));
        let err = result.recv_timeout(Duration::from_secs(30)).expect("it waited without limit").unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(350), "{:?}", started.elapsed());
        assert_eq!(err, "another Warden process is changing the settings; the settings were not saved, try again");
    }

    #[cfg(unix)]
    #[test]
    fn the_config_lock_is_for_its_owner_only_and_makes_the_folder() {
        use std::os::unix::fs::PermissionsExt;
        let config = temp_config("config-mode").with_file_name("new-folder").join("config.toml");
        let _held = ConfigLock::acquire(&config).unwrap();
        let mode = std::fs::metadata(config.with_extension("lock")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_folder_where_the_config_lock_goes_is_an_error_that_names_it() {
        let config = temp_config("config-folder");
        std::fs::create_dir(config.with_extension("lock")).unwrap();
        let err = ConfigLock::acquire(&config).unwrap_err();
        assert!(format!("{err:#}").contains("config.lock"), "{err:#}");
    }

    /// Opening a FIFO to write waits for a reader, so it must be refused before it is opened.
    #[cfg(unix)]
    #[test]
    fn a_fifo_where_the_config_lock_goes_is_refused_without_waiting() {
        let config = temp_config("config-fifo");
        assert!(std::process::Command::new("mkfifo").arg(config.with_extension("lock")).status().unwrap().success());
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(ConfigLock::acquire(&config).map(|_| ()).map_err(|e| format!("{e:#}"))));
        let err = result.recv_timeout(Duration::from_secs(5)).expect("it waited on the FIFO").unwrap_err();
        assert!(err.contains("config.lock"), "{err}");
    }

    #[test]
    fn only_a_system_without_file_locks_writes_unlocked() {
        use std::io::{Error, ErrorKind};
        assert_eq!(lock_failure(&Error::from(ErrorKind::Unsupported)), LockFailure::GoUnlocked);
        assert_eq!(lock_failure(&Error::from(ErrorKind::Interrupted)), LockFailure::TryAgain);
        assert_eq!(lock_failure(&Error::from(ErrorKind::PermissionDenied)), LockFailure::Refuse);
        assert_eq!(lock_failure(&Error::other("no locks available")), LockFailure::Refuse);
    }

    fn temp_lock(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "warden-sync-lock-{name}-{}-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("sync_manifest.lock")
    }

    #[tokio::test]
    async fn a_second_holder_waits_for_the_first() {
        let path = temp_lock("wait");
        let first = SyncLock::acquire(&path).await.unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            drop(first);
        });
        let started = Instant::now();
        let _second = SyncLock::acquire(&path).await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(350), "{:?}", started.elapsed());
        release.await.unwrap();
    }

    #[tokio::test]
    async fn gives_up_after_the_wait() {
        let path = temp_lock("timeout");
        let _held = SyncLock::acquire(&path).await.unwrap();
        let err = SyncLock::acquire_with_timeout(&path, Duration::from_millis(300)).await.unwrap_err();
        assert!(err.to_string().contains("still syncing"), "{err}");
    }

    #[tokio::test]
    async fn dropping_releases_it() {
        let path = temp_lock("drop");
        drop(SyncLock::acquire(&path).await.unwrap());
        // Not `Duration::ZERO`: `holds_across_processes` forks in another test thread, and a child forked while this
        // descriptor was open keeps the lock (same open file description) until it execs, which under load is late (P128).
        SyncLock::acquire_with_timeout(&path, Duration::from_secs(10)).await.unwrap();
    }

    const CHILD_LOCK: &str = "WARDEN_SYNC_LOCK_CHILD";

    /// Run by `holds_across_processes` in a child process: takes the lock, says so, holds it a
    /// moment. Does nothing in a normal test run.
    #[tokio::test]
    async fn child_holds_the_lock() {
        let Ok(path) = std::env::var(CHILD_LOCK) else { return };
        let path = PathBuf::from(path);
        let _held = SyncLock::acquire(&path).await.unwrap();
        std::fs::write(path.with_extension("held"), "").unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
    }

    #[tokio::test]
    async fn holds_across_processes() {
        let path = temp_lock("process");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "lock::tests::child_holds_the_lock", "--nocapture"])
            .env(CHILD_LOCK, &path)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let marker = path.with_extension("held");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !marker.exists() {
            assert!(Instant::now() < deadline, "the child never took the lock");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(SyncLock::acquire_with_timeout(&path, Duration::ZERO).await.is_err(), "the child's lock is seen here");
        let started = Instant::now();
        let _mine = SyncLock::acquire(&path).await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(300), "{:?}", started.elapsed());
        assert!(child.wait().unwrap().success());
    }
}
