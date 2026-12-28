//! Automatic vault sync (P61/P71): the agent always works on the local disk, and this keeps that
//! disk in step with the sync backend configured in `config.toml`. Shared by the desktop (its
//! 5-minute loop) and the standalone hub (the same loop, plus "sync now"/init/pair from the web
//! and from `warden-server sync`), so both run exactly the same rounds.
//!
//! One round rereads `config.toml`: with `[git_sync]` it pulls, then pushes, through
//! `GitSyncEngine`; without it, it only pulls through the Arweave `SyncEngine`, because an Arweave
//! push waits for a TruthID phone approval and never runs unattended. A device that has no vault
//! key yet (`sync_secrets.json`) has nothing to do. Rounds never overlap: the loop, a "sync now",
//! an init and a pairing all take the same lock.
//!
//! A device already in the group can also show a pairing code (`start_hosting`, P88) so another
//! one joins through it. That waits up to `PAIRING_TIMEOUT` in the background and only reads the
//! vault key, so it stays out of the rounds' lock.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// Re-exported for `warden-server sync host`, which says how long the code lasts and which ports to open.
pub use warden_sync::pairing::protocol::{PAIRING_PORTS, PAIRING_TIMEOUT};
use warden_sync::{GitSyncEngine, SyncEngine};

use crate::load_config_from_path;

/// How often the loop runs a round — the first one right away, covering "just opened after
/// being away".
pub const AUTO_SYNC_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// How long after the last finished integrity round of the arca copy the next one is due (arca ADR 0017: the consumer schedules it).
pub const ARCA_VERIFY_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// How often the verify loop looks at the clock. A round runs only when `ARCA_VERIFY_EVERY` has passed since the last one, so this
/// is the delay a due round can have, and the way an app opened after being away verifies soon.
pub const ARCA_VERIFY_CHECK: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncBackend {
    /// No vault key on this device yet.
    NotSetUp,
    Git,
    Arweave,
    /// The vault is in arca mode (arca ADR 0012): the arca writes it, whatever `[git_sync]` says.
    Arca,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledSummary {
    /// The Arweave tx applied; `None` for git, which can apply several commits in one pull.
    pub tx_id: Option<String>,
    pub files_written: usize,
    pub files_deleted: usize,
    pub config_updated: bool,
    /// MCP OAuth login files (`<server>.json`) the pull wrote or removed (P54).
    pub oauth_logins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushedSummary {
    pub commit_sha: String,
    pub files_changed: usize,
    pub config_changed: bool,
}

/// What one round did. `pulled`/`pushed` are only set when something actually moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub at_ms: i64,
    pub backend: SyncBackend,
    pub pulled: Option<PulledSummary>,
    pub pushed: Option<PushedSummary>,
    pub error: Option<String>,
    /// The automatic loop did not run this round because a key rotation is in progress (`set_rotation_in_progress`). Not an error:
    /// the round was skipped on purpose, and it runs again as soon as the rotation is confirmed or cancelled. A "sync now" is never
    /// skipped, so only a report the loop made can have this set. It stays as the last round (`SyncState::last_round`) until the next
    /// tick that runs, so a screen reading it right after the rotation ended can still see "paused".
    pub paused_for_rotation: bool,
}

impl SyncReport {
    /// Whether this round brought a new `config.toml`, so whoever built an orchestrator from the
    /// old one should rebuild it.
    pub fn config_updated(&self) -> bool {
        self.pulled.as_ref().is_some_and(|p| p.config_updated)
    }

    /// Whether whoever built an orchestrator before this round should rebuild it: a new `config.toml`, or an MCP OAuth login
    /// that arrived. A server with no login when the orchestrator was built was never connected, and one whose login came
    /// from another device may have a different client id than the one the live connection holds.
    pub fn needs_reload(&self) -> bool {
        self.pulled.as_ref().is_some_and(|p| p.config_updated || !p.oauth_logins.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncState {
    pub backend: SyncBackend,
    /// `[git_sync]`'s URL, never its token.
    pub git_remote: Option<String>,
    pub last_synced_at_ms: Option<i64>,
    pub pending_vault_changes: usize,
    pub pending_config_changed: bool,
    pub pending_oauth_changes: usize,
    /// The most recent round this process ran, if any.
    pub last_round: Option<SyncReport>,
    /// Until when this device is showing a pairing code. The code itself is never part of the
    /// state: anyone who reads it can take the vault key.
    pub hosting_until_ms: Option<i64>,
    /// How the most recent pairing this device showed a code for ended.
    pub last_pairing: Option<PairingResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingResult {
    pub at_ms: i64,
    /// `None`: a device joined.
    pub error: Option<String>,
}

/// The code `start_hosting` is showing, and until when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedPairing {
    pub code: String,
    pub expires_at_ms: i64,
}

struct ActiveHosting {
    shown: HostedPairing,
    /// Tells apart the session a finishing task belongs to from a newer one.
    session: u64,
    task: tokio::task::AbortHandle,
}

#[derive(Default)]
struct Hosting {
    active: Option<ActiveHosting>,
    last: Option<PairingResult>,
    next_session: u64,
}

/// What one arca cycle did, as far as the loop's report needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArcaCycleSummary {
    /// Files the vault got from other devices (created, updated and removed).
    pub files_changed: usize,
}

/// Why an arca cycle failed. The runner stops on the first and retries on the second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArcaCycleError {
    /// The hub does not accept this device's token. Sending it again would only be refused again.
    AuthRejected(String),
    /// Anything else (hub down, a refused apply, no saved hub): tried again on the next round.
    Other(String),
}

pub type ArcaCycleFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<ArcaCycleSummary, ArcaCycleError>> + Send>>;

/// Runs one arca cycle against the saved hub with that id. The host installs it (`with_arca_cycle`): the hub's address and token
/// live in the host's own files, and this crate knows neither.
pub type ArcaCycle = Arc<dyn Fn(String) -> ArcaCycleFuture + Send + Sync>;

/// What one integrity round of the copy the hub holds found, as far as the loop needs. The host keeps the details for its screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArcaVerifySummary {
    pub clean: bool,
}

pub type ArcaVerifyFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<ArcaVerifySummary, ArcaCycleError>> + Send>>;

/// Runs one integrity round against the saved hub with that id (`SyncEngine::arca_verify`). Installed by the host, like `ArcaCycle`.
pub type ArcaVerify = Arc<dyn Fn(String) -> ArcaVerifyFuture + Send + Sync>;

/// What `verify_if_due` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyRound {
    /// Nothing ran: not due yet, no host callback, the mode is off, no hub chosen, or the hub already refused this device.
    NotRun,
    Ran(Result<ArcaVerifySummary, ArcaCycleError>),
}

/// The hub whose token was rejected and the detail of that rejection: the cycle's or the integrity check's, whichever got it last
/// (the first one stops the loop; after `resume_arca`, the next one is the one that stops it again). While a halt is held `arca_round`
/// does not call the cycle again, but the check does not take the runner's lock: a cycle already in flight can finish afterwards and
/// record a newer `LoopReport` (another error included), while this halt remains what stops the loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArcaHalt {
    pub hub_id: String,
    pub detail: String,
}

/// Whether a round is due: `last_at_ms` is when the last finished one ran (0 before any). A clock that went back (`last_at_ms` in the
/// future) counts as due, so a wrong clock cannot silence the check until the time catches up.
pub fn verify_is_due(last_at_ms: u64, now_ms: u64) -> bool {
    last_at_ms > now_ms || now_ms - last_at_ms >= ARCA_VERIFY_EVERY.as_millis() as u64 || last_at_ms == 0
}

pub struct SyncRunner {
    vault_path: PathBuf,
    config_path: PathBuf,
    secrets_path: PathBuf,
    manifest_path: PathBuf,
    git_repo_path: PathBuf,
    lock: tokio::sync::Mutex<()>,
    last: Mutex<Option<SyncReport>>,
    hosting: Arc<Mutex<Hosting>>,
    /// `None` on hosts that do not sync with the arca: a vault in arca mode is then left alone, quietly.
    arca_cycle: Option<ArcaCycle>,
    /// `None` on hosts that do not check the arca copy.
    arca_verify: Option<ArcaVerify>,
    /// The hub whose token was rejected and the detail of the rejection that stopped the loop. Kept in memory only, so a restart tries
    /// once more.
    arca_halted: Mutex<Option<ArcaHalt>>,
    /// A key rotation's key is waiting in the host's slot for its confirmation (`set_rotation_in_progress`). Memory only, like the
    /// rotation itself.
    rotation_waiting: AtomicBool,
    /// How many confirmations are running (`confirming_rotation`). A confirmation takes the key out of the slot at once, so the slot
    /// alone would say "nothing in progress" while it writes.
    rotation_confirming: AtomicUsize,
    /// A confirmation stopped half way (the new epoch may be out in the local store, the key not saved yet) and the rotation was not
    /// confirmed with success or cancelled since (`set_rotation_half_done`). Independent of `rotation_waiting` on purpose: a refused
    /// try after the stop clears `waiting` (the key left the slot) and must not end this. Memory only, so a restart ends it.
    rotation_half_done: AtomicBool,
    /// How many times the person cancelled a rotation (`note_rotation_cancel`). Only ever goes up, so a confirmation can tell "a
    /// cancel came while I ran" (the value moved) from "there was a cancel once" (the value it read at the start already has it).
    rotation_cancels: AtomicU64,
}

/// Held by a rotation's confirmation for as long as it runs; the loop stays paused until it is dropped, whichever way the
/// confirmation ends (a panic included).
pub struct RotationConfirming<'a>(&'a AtomicUsize);

impl Drop for RotationConfirming<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SyncRunner {
    pub fn new(vault_path: PathBuf, config_path: PathBuf, secrets_path: PathBuf, manifest_path: PathBuf, git_repo_path: PathBuf) -> Self {
        Self {
            vault_path,
            config_path,
            secrets_path,
            manifest_path,
            git_repo_path,
            lock: tokio::sync::Mutex::new(()),
            last: Mutex::new(None),
            hosting: Arc::default(),
            arca_cycle: None,
            arca_verify: None,
            arca_halted: Mutex::new(None),
            rotation_waiting: AtomicBool::new(false),
            rotation_confirming: AtomicUsize::new(0),
            rotation_half_done: AtomicBool::new(false),
            rotation_cancels: AtomicU64::new(0),
        }
    }

    /// Counts one cancel of a rotation. The host calls it from `rotation_cancel`, under the lock of the slot, together with the
    /// other writes of the cancel.
    pub fn note_rotation_cancel(&self) {
        self.rotation_cancels.fetch_add(1, Ordering::SeqCst);
    }

    /// How many cancels were counted (`note_rotation_cancel`) since this runner was created. A confirmation reads it when it starts
    /// and compares it when it ends.
    pub fn rotation_cancels(&self) -> u64 {
        self.rotation_cancels.load(Ordering::SeqCst)
    }

    /// Tells the runner whether a rotation was left half done (a confirmation stopped after it may have written something). The host
    /// raises it on that stop, and lowers it only when a confirmation succeeds or the person cancels. Like `set_rotation_in_progress`,
    /// it is set from the rotation functions only, under the lock of the slot.
    pub fn set_rotation_half_done(&self, half_done: bool) {
        self.rotation_half_done.store(half_done, Ordering::SeqCst);
    }

    /// Whether a rotation was left half done and not finished or cancelled since. Not the same as `rotation_in_progress`: this one
    /// is the state itself, so a test can tell a pause that is kept on purpose from a guard that leaked. The desktop reads it for
    /// the status line of the Sync screen (`mode_status` in `desktop/src-tauri/src/arca_mode_cmds.rs` fills `ModeStatus.rotation_half_done`
    /// from it); the report of a round still only says `paused_for_rotation`.
    pub fn rotation_half_done(&self) -> bool {
        self.rotation_half_done.load(Ordering::SeqCst)
    }

    /// Tells the runner whether a rotation's key is waiting for its confirmation. The host sets it from the rotation functions only,
    /// under the lock of the slot the key waits in, so the answer it gives follows the slot at the moment of each call. (A rotation
    /// left half done has no key in the slot and is told apart: `set_rotation_half_done`.)
    pub fn set_rotation_in_progress(&self, waiting: bool) {
        self.rotation_waiting.store(waiting, Ordering::SeqCst);
    }

    /// Marks a confirmation as running until the returned guard is dropped. Take it while the key is still in the slot's lock.
    pub fn confirming_rotation(&self) -> RotationConfirming<'_> {
        self.rotation_confirming.fetch_add(1, Ordering::SeqCst);
        RotationConfirming(&self.rotation_confirming)
    }

    /// Whether the loop must stand by: a key waits for its confirmation, a confirmation is running, or a rotation was left half done.
    ///
    /// The ORDER of the reads matters (`waiting`, then `confirming`, then `half_done`). The host starts a confirmation by raising
    /// `confirming` and only then clearing `waiting` (`take_key_to_confirm`). Read in this order, a reader that sees `waiting`
    /// already cleared is sure to see `confirming` raised; read the other way round, it could see `confirming` at 0 (before the
    /// raise) and `waiting` false (after the clear) and let the loop run in that instant. The host also sets `half_done` while its
    /// guard is still held, so a reader that sees `confirming` back at 0 is sure to see the final `half_done`.
    pub fn rotation_in_progress(&self) -> bool {
        self.rotation_waiting.load(Ordering::SeqCst) || self.rotation_confirming.load(Ordering::SeqCst) > 0 || self.rotation_half_done.load(Ordering::SeqCst)
    }

    /// Lets the loop sync a vault that is in arca mode, with `cycle`.
    pub fn with_arca_cycle(mut self, cycle: ArcaCycle) -> Self {
        self.arca_cycle = Some(cycle);
        self
    }

    /// Lets `verify_if_due` check the copy of a vault in arca mode, with `verify`.
    pub fn with_arca_verify(mut self, verify: ArcaVerify) -> Self {
        self.arca_verify = Some(verify);
        self
    }

    /// Runs one integrity round on the hub the mode file names if one is due (`verify_is_due` on the state `arca_verify.json` keeps).
    /// It shares the stop of `arca_round`: a hub that refused this device's token is not asked again until `resume_arca`.
    pub async fn verify_if_due(&self, now_ms: u64) -> VerifyRound {
        use warden_sync::arca_mode::{load_mode, load_verify_state, mode_path_for, verify_state_path_for};
        let Some(verify) = &self.arca_verify else { return VerifyRound::NotRun };
        // A broken mode file is not "off" for the other engines, but here it only means there is nothing safe to ask: stay quiet,
        // the sync round already reports it.
        let Ok(Some(mode)) = load_mode(&mode_path_for(&self.manifest_path)) else { return VerifyRound::NotRun };
        let Some(hub_id) = mode.hub_id else { return VerifyRound::NotRun };
        if !verify_is_due(load_verify_state(&verify_state_path_for(&self.manifest_path)).last_at_ms, now_ms) {
            return VerifyRound::NotRun;
        }
        {
            let mut halted = self.arca_halted.lock().unwrap();
            match halted.as_ref().map(|halt| halt.hub_id.as_str()) {
                Some(stopped) if stopped == hub_id => return VerifyRound::NotRun,
                // The vault now points at another hub: the earlier stop was about the old one.
                Some(_) => *halted = None,
                None => {}
            }
        }
        let result = verify(hub_id.clone()).await;
        if let Err(ArcaCycleError::AuthRejected(detail)) = &result {
            *self.arca_halted.lock().unwrap() = Some(ArcaHalt { hub_id, detail: detail.clone() });
        }
        VerifyRound::Ran(result)
    }

    /// Looks every `check_every` whether a round is due and runs it, handing each round that ran to `on_round`. The caller spawns it.
    pub async fn run_verify_loop<F, Fut>(self: Arc<Self>, check_every: Duration, on_round: F)
    where
        F: Fn(&VerifyRound) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let mut ticker = tokio::time::interval(check_every);
        loop {
            ticker.tick().await;
            let round = self.verify_if_due(now_ms().max(0) as u64).await;
            match &round {
                VerifyRound::NotRun => continue,
                VerifyRound::Ran(Err(err)) => tracing::warn!("arca verify: {err:?}"),
                VerifyRound::Ran(Ok(summary)) if !summary.clean => tracing::warn!("arca verify: the copy the hub holds has a problem"),
                VerifyRound::Ran(Ok(_)) => {}
            }
            on_round(&round).await;
        }
    }

    /// Lifts the stop a rejected token caused (the person signed in again, or a manual sync worked).
    pub fn resume_arca(&self) {
        *self.arca_halted.lock().unwrap() = None;
    }

    /// What stopped the loop now: the hub and the detail of the rejection that did it (the loop's cycle's or the integrity check's).
    /// `None` until one does; cleared by `resume_arca` and when the vault points at another hub.
    pub fn arca_halt(&self) -> Option<ArcaHalt> {
        self.arca_halted.lock().unwrap().clone()
    }

    /// One round of a vault in arca mode: the cycle on the hub the mode file names, unless that hub already rejected this device.
    async fn arca_round(&self, report: &mut SyncReport, hub_id: Option<String>, cycle: &ArcaCycle) {
        let Some(hub_id) = hub_id else {
            report.error = Some("the arca mode is on but no hub is chosen: choose a hub in the Arca mode section of the Sync screen".to_string());
            return;
        };
        let rejected_msg = |detail: &str| format!("the hub does not accept this device ({detail}): sign in to the hub again, then use Sync now");
        {
            let mut halted = self.arca_halted.lock().unwrap();
            match halted.as_ref().map(|halt| halt.hub_id.as_str()) {
                Some(stopped) if stopped == hub_id => {
                    report.error = Some(rejected_msg("the token was refused earlier"));
                    return;
                }
                // The vault now points at another hub: the earlier stop was about the old one.
                Some(_) => *halted = None,
                None => {}
            }
        }
        match cycle(hub_id.clone()).await {
            Ok(summary) if summary.files_changed > 0 => {
                report.pulled = Some(PulledSummary {
                    tx_id: None,
                    files_written: summary.files_changed,
                    files_deleted: 0,
                    config_updated: false,
                    oauth_logins: Vec::new(),
                })
            }
            Ok(_) => {}
            Err(ArcaCycleError::AuthRejected(detail)) => {
                report.error = Some(rejected_msg(&detail));
                *self.arca_halted.lock().unwrap() = Some(ArcaHalt { hub_id, detail });
            }
            Err(ArcaCycleError::Other(detail)) => report.error = Some(detail),
        }
    }

    /// The paths every Warden install uses under the OS config dir (`warden_sync::paths`).
    pub fn with_default_paths(vault_path: PathBuf, config_path: PathBuf) -> Self {
        Self::new(
            vault_path,
            config_path,
            warden_sync::paths::default_sync_secrets_path().unwrap_or_else(|| PathBuf::from("sync_secrets.json")),
            warden_sync::paths::default_sync_manifest_path().unwrap_or_else(|| PathBuf::from("sync_manifest.json")),
            warden_sync::paths::default_git_sync_repo_path().unwrap_or_else(|| PathBuf::from("git-sync-repo")),
        )
    }

    fn arweave_engine(&self) -> SyncEngine {
        SyncEngine::new(self.vault_path.clone(), self.config_path.clone(), self.secrets_path.clone(), self.manifest_path.clone())
            .with_oauth_dir(crate::oauth_credentials_dir())
    }

    fn git_config(&self) -> anyhow::Result<Option<crate::GitSyncConfig>> {
        Ok(load_config_from_path(&self.config_path, false)?.git_sync)
    }

    /// Runs one round now, waiting for any round already running to finish first.
    pub async fn run_once(&self) -> SyncReport {
        let _serialized = self.lock.lock().await;
        self.round_and_record().await
    }

    /// One round, kept as the last one. The caller holds the round lock.
    async fn round_and_record(&self) -> SyncReport {
        let report = self.round().await;
        *self.last.lock().unwrap() = Some(report.clone());
        report
    }

    async fn round(&self) -> SyncReport {
        let mut report = SyncReport { at_ms: now_ms(), backend: SyncBackend::NotSetUp, pulled: None, pushed: None, error: None, paused_for_rotation: false };
        if !self.secrets_path.exists() {
            return report;
        }
        let git = match self.git_config() {
            Ok(git) => git,
            Err(err) => {
                report.error = Some(format!("{err:#}"));
                return report;
            }
        };
        // A vault in arca mode is written by the arca alone: the old engines never touch it (they would refuse, and the loop would
        // log that every round). A host that installed an arca cycle runs it on the saved hub; any other leaves the vault be, quietly.
        match warden_sync::arca_mode::load_mode(&warden_sync::arca_mode::mode_path_for(&self.manifest_path)) {
            Ok(None) => {}
            Ok(Some(mode)) => {
                report.backend = SyncBackend::Arca;
                if let Some(cycle) = &self.arca_cycle {
                    self.arca_round(&mut report, mode.hub_id, cycle).await;
                }
                return report;
            }
            Err(err) => {
                report.error = Some(format!("{err:#}"));
                return report;
            }
        }
        match git {
            Some(git) => {
                report.backend = SyncBackend::Git;
                let engine = GitSyncEngine::new(
                    self.vault_path.clone(),
                    self.config_path.clone(),
                    self.secrets_path.clone(),
                    self.manifest_path.clone(),
                    self.git_repo_path.clone(),
                    git.remote_url,
                    git.token,
                )
                .with_oauth_dir(crate::oauth_credentials_dir());
                match engine.pull().await {
                    Ok(o) => {
                        if o.files_written > 0 || o.files_deleted > 0 || o.config_updated || !o.oauth_logins.is_empty() {
                            report.pulled = Some(PulledSummary {
                                tx_id: None,
                                files_written: o.files_written,
                                files_deleted: o.files_deleted,
                                config_updated: o.config_updated,
                                oauth_logins: o.oauth_logins,
                            });
                        }
                    }
                    Err(err) => {
                        // Pushing on top of a state that may be stale would only be rejected.
                        report.error = Some(format!("pull: {err:#}"));
                        return report;
                    }
                }
                match engine.push().await {
                    Ok(Some(o)) => {
                        report.pushed = Some(PushedSummary { commit_sha: o.commit_sha, files_changed: o.files_changed, config_changed: o.config_changed })
                    }
                    Ok(None) => {}
                    Err(err) => report.error = Some(format!("push: {err:#}")),
                }
            }
            None => {
                report.backend = SyncBackend::Arweave;
                // Not paired with a TruthID phone yet: there's no owner to pull from, which isn't
                // an error worth repeating every round.
                match warden_sync::manifest::load_manifest(&self.manifest_path) {
                    Ok(manifest) if !manifest.is_paired() => return report,
                    Ok(_) => {}
                    Err(err) => {
                        report.error = Some(format!("{err:#}"));
                        return report;
                    }
                }
                match self.arweave_engine().pull().await {
                    Ok(o) => {
                        if o.files_written > 0 || o.files_deleted > 0 || o.config_updated || !o.oauth_logins.is_empty() {
                            report.pulled = Some(PulledSummary {
                                tx_id: o.tx_id,
                                files_written: o.files_written,
                                files_deleted: o.files_deleted,
                                config_updated: o.config_updated,
                                oauth_logins: o.oauth_logins,
                            });
                        }
                    }
                    Err(err) => report.error = Some(format!("pull: {err:#}")),
                }
            }
        }
        report
    }

    /// The round the loop runs on each tick: a normal round, unless a key rotation is in progress. Then nothing is pulled, so a tip
    /// forged by whoever holds the old key and a token not yet revoked is not accepted before the rotation recrypts what the device
    /// carries. The pause is only here and not in `round`, which "sync now" shares.
    ///
    /// It looks twice: before the round lock, so a paused tick does not queue behind a long "sync now", and again after taking it, so
    /// a tick that queued behind one while no rotation was in progress does not start a new cycle after the rotation began. A round
    /// that had already started when the rotation began still finishes.
    async fn loop_round(&self) -> SyncReport {
        if self.rotation_in_progress() {
            return self.paused_round();
        }
        let _serialized = self.lock.lock().await;
        if self.rotation_in_progress() {
            return self.paused_round();
        }
        self.round_and_record().await
    }

    /// The report of a tick the loop skipped because of a rotation, kept as the last round.
    fn paused_round(&self) -> SyncReport {
        // Rotation only exists in arca mode, so that is the backend the loop would have run.
        let report = SyncReport { at_ms: now_ms(), backend: SyncBackend::Arca, pulled: None, pushed: None, error: None, paused_for_rotation: true };
        *self.last.lock().unwrap() = Some(report.clone());
        report
    }

    /// Runs a round every `interval`, forever, handing each report to `on_report` and waiting for
    /// what it returns (the hub reloads its orchestrator there). The caller spawns it on its own
    /// runtime (Tauri's on the desktop, tokio's on the hub).
    pub async fn run_loop<F, Fut>(self: Arc<Self>, interval: Duration, on_report: F)
    where
        F: Fn(&SyncReport) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let mut ticker = tokio::time::interval(interval);
        loop {
            ticker.tick().await;
            let report = self.loop_round().await;
            if let Some(err) = &report.error {
                tracing::warn!("auto-sync: {err}");
            }
            if report.paused_for_rotation {
                tracing::info!("auto-sync: paused while a key rotation is in progress (confirm or cancel it to resume)");
            }
            on_report(&report).await;
        }
    }

    pub fn state(&self) -> anyhow::Result<SyncState> {
        let initialized = self.secrets_path.exists();
        let git = self.git_config()?;
        let status = self.arweave_engine().status()?;
        let arca = warden_sync::arca_mode::load_mode(&warden_sync::arca_mode::mode_path_for(&self.manifest_path))?.is_some();
        let backend = match (initialized, arca, &git) {
            (false, _, _) => SyncBackend::NotSetUp,
            (true, true, _) => SyncBackend::Arca,
            (true, false, Some(_)) => SyncBackend::Git,
            (true, false, None) => SyncBackend::Arweave,
        };
        Ok(SyncState {
            backend,
            git_remote: git.map(|g| g.remote_url),
            last_synced_at_ms: status.last_synced_at_ms,
            pending_vault_changes: status.pending_vault_changes,
            pending_config_changed: status.pending_config_changed,
            pending_oauth_changes: status.pending_oauth_changes,
            last_round: self.last.lock().unwrap().clone(),
            hosting_until_ms: self.active_hosting().map(|h| h.expires_at_ms),
            last_pairing: self.hosting.lock().unwrap().last.clone(),
        })
    }

    /// Makes this the first device of a sync group: a fresh vault key.
    pub async fn init_fresh(&self) -> anyhow::Result<()> {
        let _serialized = self.lock.lock().await;
        self.arweave_engine().init_fresh()
    }

    /// Joins a sync group through a device showing `code` (`/sync pair` / the desktop's Sync
    /// screen). With `host`, only that address is tried — the way to reach a device over
    /// Tailscale or any network the LAN sweep doesn't cover.
    pub async fn pair_join(&self, code: &str, host: Option<Ipv4Addr>) -> anyhow::Result<()> {
        let _serialized = self.lock.lock().await;
        let engine = self.arweave_engine();
        match host {
            Some(host) => engine.pairing_join_with_hosts(code, vec![host]).await,
            None => engine.pairing_join(code).await,
        }
    }
}

impl SyncRunner {
    /// Shows a pairing code other devices join through (`/sync pair <code>`, the desktop's Sync
    /// screen, `warden-server sync pair`), waiting in the background until one does or
    /// `PAIRING_TIMEOUT` runs out. Asking again while a code is up hands back the same one.
    pub async fn start_hosting(&self) -> anyhow::Result<HostedPairing> {
        if let Some(shown) = self.active_hosting() {
            return Ok(shown);
        }
        // Errors on a device without a vault key, with nothing to hand over.
        let host = self.pairing_host().await?;
        let shown = HostedPairing { code: host.code().to_string(), expires_at_ms: now_ms() + PAIRING_TIMEOUT.as_millis() as i64 };

        let mut hosting = self.hosting.lock().unwrap();
        // Another call got here first while this one was binding: keep that one, this listener
        // is dropped with `host`.
        if let Some(active) = hosting.active.as_ref().filter(|a| a.shown.expires_at_ms > now_ms()) {
            return Ok(active.shown.clone());
        }
        let session = hosting.next_session;
        hosting.next_session += 1;
        let slot = Arc::clone(&self.hosting);
        let task = tokio::spawn(async move {
            let error = host.wait_for_join().await.err().map(|err| format!("{err:#}"));
            let mut hosting = slot.lock().unwrap();
            if hosting.active.as_ref().is_some_and(|a| a.session == session) {
                hosting.active = None;
                hosting.last = Some(PairingResult { at_ms: now_ms(), error });
            }
        });
        hosting.active = Some(ActiveHosting { shown: shown.clone(), session, task: task.abort_handle() });
        Ok(shown)
    }

    /// Stops showing the code, closing its port. Nothing happens when none is up.
    pub fn cancel_hosting(&self) {
        let mut hosting = self.hosting.lock().unwrap();
        if let Some(active) = hosting.active.take() {
            active.task.abort();
            hosting.last = Some(PairingResult { at_ms: now_ms(), error: Some("cancelled".to_string()) });
        }
    }

    /// A pairing host for a caller that waits on it itself (`warden-server sync host`), outside
    /// `start_hosting`'s bookkeeping.
    pub async fn pairing_host(&self) -> anyhow::Result<warden_sync::pairing::PairingHost> {
        self.arweave_engine().pairing_host().await
    }

    fn active_hosting(&self) -> Option<HostedPairing> {
        let hosting = self.hosting.lock().unwrap();
        hosting.active.as_ref().map(|a| a.shown.clone())
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "warden-auto-sync-{name}-{}-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_round_that_only_brought_a_login_still_asks_for_a_reload() {
        let round = |pulled: Option<PulledSummary>| SyncReport { at_ms: 1, backend: SyncBackend::Git, pulled, pushed: None, error: None, paused_for_rotation: false };
        let summary = |config_updated: bool, logins: &[&str]| {
            Some(PulledSummary {
                tx_id: None,
                files_written: 0,
                files_deleted: 0,
                config_updated,
                oauth_logins: logins.iter().map(|name| name.to_string()).collect(),
            })
        };
        assert!(!round(None).needs_reload());
        assert!(!round(summary(false, &[])).needs_reload());
        assert!(round(summary(true, &[])).needs_reload());
        let only_a_login = round(summary(false, &["slack.json"]));
        assert!(only_a_login.needs_reload());
        assert!(!only_a_login.config_updated(), "the config did not change; only the login did");
    }

    fn bare_remote(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("remote.git");
        let status = std::process::Command::new("git").args(["init", "--bare", "-q", &path.to_string_lossy()]).status().unwrap();
        assert!(status.success());
        path
    }

    /// One device: its own vault, config, secrets, manifest and git clone under `dir/name`.
    fn device(dir: &std::path::Path, name: &str, remote: Option<&std::path::Path>) -> SyncRunner {
        let root = dir.join(name);
        std::fs::create_dir_all(root.join("vault")).unwrap();
        let config_path = root.join("config.toml");
        if let Some(remote) = remote {
            std::fs::write(&config_path, format!("[git_sync]\nremote_url = {:?}\ntoken = \"t\"\n", remote.to_string_lossy())).unwrap();
        }
        SyncRunner::new(root.join("vault"), config_path, root.join("secrets.json"), root.join("manifest.json"), root.join("git-repo"))
    }

    #[tokio::test]
    async fn a_device_without_a_key_does_nothing() {
        let dir = temp_dir("no-key");
        let remote = bare_remote(&dir);
        let runner = device(&dir, "a", Some(&remote));
        let report = runner.run_once().await;
        assert_eq!(report.backend, SyncBackend::NotSetUp);
        assert_eq!((report.pulled, report.pushed, report.error), (None, None, None));
        assert_eq!(runner.state().unwrap().backend, SyncBackend::NotSetUp);
    }

    #[tokio::test]
    async fn git_rounds_carry_notes_and_config_between_devices() {
        let dir = temp_dir("git");
        let remote = bare_remote(&dir);
        let a = device(&dir, "a", Some(&remote));
        a.init_fresh().await.unwrap();
        // Same key on the second device, the way pairing would leave it.
        let b = device(&dir, "b", Some(&remote));
        std::fs::copy(&a.secrets_path, &b.secrets_path).unwrap();

        std::fs::write(a.vault_path.join("nota.md"), "oi").unwrap();
        let report = a.run_once().await;
        assert_eq!(report.backend, SyncBackend::Git);
        assert_eq!(report.error, None);
        assert!(report.pushed.as_ref().is_some_and(|p| p.files_changed == 1), "{report:?}");
        assert_eq!(a.state().unwrap().pending_vault_changes, 0);

        // b's own config differs from a's, so b's first round pulls a's over it.
        std::fs::write(&b.config_path, format!("vault_path = \"x\"\n[git_sync]\nremote_url = {:?}\ntoken = \"t\"\n", remote.to_string_lossy())).unwrap();
        let report = b.run_once().await;
        assert_eq!(report.error, None, "{report:?}");
        assert!(report.config_updated(), "{report:?}");
        assert_eq!(std::fs::read_to_string(b.vault_path.join("nota.md")).unwrap(), "oi");
        assert_eq!(b.state().unwrap().last_round, Some(report));

        // Nothing new anywhere: a quiet round.
        let report = a.run_once().await;
        assert_eq!((report.pulled, report.pushed, report.error), (None, None, None));
    }

    #[tokio::test]
    async fn without_git_it_only_pulls_from_arweave() {
        let dir = temp_dir("arweave");
        let runner = device(&dir, "a", None);
        runner.init_fresh().await.unwrap();
        std::fs::write(runner.vault_path.join("nota.md"), "oi").unwrap();
        let state = runner.state().unwrap();
        assert_eq!((state.backend, state.git_remote, state.pending_vault_changes), (SyncBackend::Arweave, None, 1));
        // Not paired with a TruthID phone: nothing to pull from, and never a push.
        let report = runner.run_once().await;
        assert_eq!(report.backend, SyncBackend::Arweave);
        assert_eq!((report.pulled, report.pushed, report.error), (None, None, None));
    }

    /// A vault in arca mode is written by the arca alone (arca ADR 0012). The loop must leave it be, quietly: the engines refuse it,
    /// and an error here would be logged every five minutes for as long as the app is open.
    #[tokio::test]
    async fn a_vault_in_arca_mode_is_left_alone_and_the_round_is_not_an_error() {
        use warden_sync::arca_mode::{mode_path_for, save_mode, ArcaMode};
        let dir = temp_dir("arca-mode");
        let remote = bare_remote(&dir);
        let a = device(&dir, "a", Some(&remote));
        a.init_fresh().await.unwrap();
        std::fs::write(a.vault_path.join("nota.md"), "oi").unwrap();
        save_mode(&mode_path_for(&a.manifest_path), &ArcaMode { version: 1, enabled_at_ms: 1, hub_id: None, secret_accepted: false }).unwrap();

        let report = a.run_once().await;
        assert_eq!((&report.pulled, &report.pushed, &report.error), (&None, &None, &None), "{report:?}");
        let heads = std::process::Command::new("git").args(["ls-remote", &remote.to_string_lossy()]).output().unwrap();
        assert!(heads.stdout.is_empty(), "nothing may reach the git remote: {}", String::from_utf8_lossy(&heads.stdout));
    }

    /// The report and the status name the engine that runs the vault, not what the config says: with `[git_sync]` set, a vault in
    /// arca mode is still an arca vault (the web would otherwise show Git or Arweave for a vault neither of them touches).
    #[tokio::test]
    async fn a_vault_in_arca_mode_reports_the_arca_backend_even_with_git_configured_and_no_cycle() {
        use warden_sync::arca_mode::{mode_path_for, save_mode, ArcaMode};
        let dir = temp_dir("arca-backend-git");
        let remote = bare_remote(&dir);
        let a = device(&dir, "a", Some(&remote));
        a.init_fresh().await.unwrap();
        assert_eq!(a.state().unwrap().backend, SyncBackend::Git, "before the switch, the config decides");
        save_mode(&mode_path_for(&a.manifest_path), &ArcaMode { version: 1, enabled_at_ms: 1, hub_id: None, secret_accepted: false }).unwrap();

        assert_eq!(a.state().unwrap().backend, SyncBackend::Arca);
        assert_eq!(a.run_once().await.backend, SyncBackend::Arca);
    }

    #[tokio::test]
    async fn a_vault_in_arca_mode_without_git_reports_the_arca_backend_with_a_cycle_running() {
        let (cycle, _) = fake_cycle(vec![changed(0)]);
        let a = arca_device("arca-backend-cycle", Some("hub-1"), cycle).await;
        assert_eq!(a.state().unwrap().backend, SyncBackend::Arca);
        assert_eq!(a.run_once().await.backend, SyncBackend::Arca);
    }

    // ---- the automatic loop of the arca mode (arca ADR 0012, Warden P183) ----

    /// A fake arca cycle: remembers the hub each call got and answers from a script, one answer per call.
    fn fake_cycle(script: Vec<Result<ArcaCycleSummary, ArcaCycleError>>) -> (ArcaCycle, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let script = Arc::new(Mutex::new(std::collections::VecDeque::from(script)));
        let seen = calls.clone();
        let cycle: ArcaCycle = Arc::new(move |hub_id: String| {
            seen.lock().unwrap().push(hub_id);
            let answer = script.lock().unwrap().pop_front().expect("the script ran out: the cycle ran more often than expected");
            Box::pin(async move { answer })
        });
        (cycle, calls)
    }

    /// A device in arca mode (switch on, `hub_id` as given) with `cycle` installed.
    async fn arca_device(name: &str, hub_id: Option<&str>, cycle: ArcaCycle) -> SyncRunner {
        use warden_sync::arca_mode::{mode_path_for, save_mode, ArcaMode};
        let dir = temp_dir(name);
        let runner = device(&dir, "a", None).with_arca_cycle(cycle);
        runner.init_fresh().await.unwrap();
        save_mode(&mode_path_for(&runner.manifest_path), &ArcaMode { version: 1, enabled_at_ms: 1, hub_id: hub_id.map(String::from), secret_accepted: false }).unwrap();
        runner
    }

    fn point_at(runner: &SyncRunner, hub_id: &str) {
        use warden_sync::arca_mode::{load_mode, mode_path_for, save_mode, ArcaMode};
        let path = mode_path_for(&runner.manifest_path);
        let mode = load_mode(&path).unwrap().unwrap();
        save_mode(&path, &ArcaMode { hub_id: Some(hub_id.to_string()), ..mode }).unwrap();
    }

    fn changed(files: usize) -> Result<ArcaCycleSummary, ArcaCycleError> {
        Ok(ArcaCycleSummary { files_changed: files })
    }

    #[tokio::test]
    async fn an_arca_vault_with_a_hub_runs_one_cycle_per_round_on_that_hub() {
        let (cycle, calls) = fake_cycle(vec![changed(0), changed(0)]);
        let a = arca_device("arca-loop-runs", Some("hub-1"), cycle).await;
        for _ in 0..2 {
            let report = a.run_once().await;
            assert_eq!((&report.pulled, &report.pushed, &report.error), (&None, &None, &None), "{report:?}");
        }
        assert_eq!(*calls.lock().unwrap(), ["hub-1", "hub-1"]);
    }

    #[tokio::test]
    async fn the_files_a_cycle_changed_show_up_as_a_pull_in_the_report() {
        let (cycle, _) = fake_cycle(vec![changed(3)]);
        let a = arca_device("arca-loop-report", Some("hub-1"), cycle).await;
        let report = a.run_once().await;
        assert_eq!(report.error, None);
        assert_eq!(report.pulled.map(|p| p.files_written), Some(3));
        assert!(report.pushed.is_none());
    }

    #[tokio::test]
    async fn an_arca_vault_with_no_hub_waits_and_says_so_without_calling_the_cycle() {
        let (cycle, calls) = fake_cycle(vec![]);
        let a = arca_device("arca-loop-nohub", None, cycle).await;
        let report = a.run_once().await;
        assert!(calls.lock().unwrap().is_empty());
        assert!(report.error.as_deref().is_some_and(|e| e.contains("hub")), "the report must tell the person to pick a hub: {report:?}");
    }

    #[tokio::test]
    async fn a_rejected_token_stops_the_loop_and_says_to_sign_in_again() {
        let (cycle, calls) = fake_cycle(vec![Err(ArcaCycleError::AuthRejected("the hub does not accept this device".into()))]);
        let a = arca_device("arca-loop-rejected", Some("hub-1"), cycle).await;
        let first = a.run_once().await;
        assert!(first.error.as_deref().is_some_and(|e| e.contains("sign in")), "{first:?}");
        for _ in 0..2 {
            let again = a.run_once().await;
            assert!(again.error.as_deref().is_some_and(|e| e.contains("sign in")), "the stop must stay visible: {again:?}");
        }
        assert_eq!(calls.lock().unwrap().len(), 1, "a rejected token must not be sent to the hub again");
    }

    #[tokio::test]
    async fn the_runner_says_which_hub_it_stopped_on_until_it_resumes() {
        let (cycle, _) = fake_cycle(vec![Err(ArcaCycleError::AuthRejected("401 from the cycle".into()))]);
        let a = arca_device("arca-loop-halted-getter", Some("hub-1"), cycle).await;
        assert_eq!(a.arca_halt(), None, "nothing ran yet");
        a.run_once().await;
        assert_eq!(a.arca_halt().as_ref().map(|halt| halt.hub_id.as_str()), Some("hub-1"));
        assert_eq!(a.arca_halt(), Some(ArcaHalt { hub_id: "hub-1".to_string(), detail: "401 from the cycle".to_string() }));
        a.run_once().await;
        assert_eq!(a.arca_halt().as_ref().map(|halt| halt.hub_id.as_str()), Some("hub-1"), "a stopped round keeps it stopped");
        a.resume_arca();
        assert_eq!(a.arca_halt(), None);
        assert_eq!(a.arca_halt(), None, "the detail of the refusal goes with the stop");
    }

    #[tokio::test]
    async fn the_runner_is_not_stopped_by_a_hub_that_is_only_down_nor_by_a_good_cycle() {
        let (cycle, _) = fake_cycle(vec![Err(ArcaCycleError::Other("connection refused".into())), changed(0)]);
        let a = arca_device("arca-loop-not-halted", Some("hub-1"), cycle).await;
        a.run_once().await;
        assert_eq!(a.arca_halt(), None, "a hub that is down does not stop the loop");
        a.run_once().await;
        assert_eq!(a.arca_halt(), None);
    }

    #[tokio::test]
    async fn pointing_at_another_hub_clears_the_stop_the_runner_reports() {
        let (cycle, _) = fake_cycle(vec![Err(ArcaCycleError::AuthRejected("no".into())), changed(0)]);
        let a = arca_device("arca-loop-halted-otherhub", Some("hub-1"), cycle).await;
        a.run_once().await;
        point_at(&a, "hub-2");
        a.run_once().await;
        assert_eq!(a.arca_halt(), None);
    }

    #[tokio::test]
    async fn after_resume_the_cycle_runs_again() {
        let (cycle, calls) = fake_cycle(vec![Err(ArcaCycleError::AuthRejected("no".into())), changed(0)]);
        let a = arca_device("arca-loop-resume", Some("hub-1"), cycle).await;
        a.run_once().await;
        a.resume_arca();
        let report = a.run_once().await;
        assert_eq!(report.error, None, "{report:?}");
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn pointing_the_vault_at_another_hub_lifts_the_stop() {
        let (cycle, calls) = fake_cycle(vec![Err(ArcaCycleError::AuthRejected("no".into())), changed(0)]);
        let a = arca_device("arca-loop-otherhub", Some("hub-1"), cycle).await;
        a.run_once().await;
        point_at(&a, "hub-2");
        let report = a.run_once().await;
        assert_eq!(report.error, None, "{report:?}");
        assert_eq!(*calls.lock().unwrap(), ["hub-1", "hub-2"]);
    }

    #[tokio::test]
    async fn a_hub_that_is_down_is_an_error_but_does_not_stop_the_loop() {
        let (cycle, calls) = fake_cycle(vec![Err(ArcaCycleError::Other("pulling from the hub: connection refused".into())), changed(0)]);
        let a = arca_device("arca-loop-down", Some("hub-1"), cycle).await;
        let first = a.run_once().await;
        assert!(first.error.as_deref().is_some_and(|e| e.contains("connection refused")), "{first:?}");
        let second = a.run_once().await;
        assert_eq!(second.error, None, "{second:?}");
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    // ---- the loop stands by while a key rotation is in progress (warden P-49, round 5) ----

    /// A round the loop makes while the person reads the 24 words must not pull anything: a forged tip accepted before the new key
    /// recrypts what the device carries would be carried into the new epoch.
    #[tokio::test]
    async fn with_a_rotation_in_progress_the_loop_does_not_run_the_cycle_and_says_it_is_paused() {
        let (cycle, calls) = fake_cycle(vec![changed(3)]);
        let a = arca_device("arca-rotation-paused", Some("hub-1"), cycle).await;
        a.set_rotation_in_progress(true);
        for _ in 0..3 {
            let report = a.loop_round().await;
            assert!(report.paused_for_rotation, "the report must say why nothing ran: {report:?}");
            assert_eq!((&report.pulled, &report.pushed, &report.error), (&None, &None, &None), "waiting is not an error: {report:?}");
            assert_eq!(report.backend, SyncBackend::Arca);
        }
        assert!(calls.lock().unwrap().is_empty(), "the cycle ran during a rotation: {:?}", calls.lock().unwrap());
        assert_eq!(a.state().unwrap().last_round.map(|round| round.paused_for_rotation), Some(true), "the screen reads the last round from the state");
        // Not tied to the hub the vault points at.
        point_at(&a, "hub-2");
        assert!(a.loop_round().await.paused_for_rotation);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn without_a_rotation_the_loop_runs_the_cycle_as_before_and_does_not_say_paused() {
        let (cycle, calls) = fake_cycle(vec![changed(2)]);
        let a = arca_device("arca-rotation-none", Some("hub-1"), cycle).await;
        assert!(!a.rotation_in_progress(), "nothing is in progress on a new runner");
        let report = a.loop_round().await;
        assert!(!report.paused_for_rotation, "{report:?}");
        assert_eq!(report.pulled.map(|p| p.files_written), Some(2));
        assert_eq!(*calls.lock().unwrap(), ["hub-1"]);
    }

    /// The loop comes back whenever the host says the rotation is over (confirmed, failed for good, cancelled), and stands by again
    /// for a second rotation started after that.
    #[tokio::test]
    async fn the_loop_runs_again_when_the_rotation_is_over_and_stands_by_for_the_next_one() {
        let (cycle, calls) = fake_cycle(vec![changed(0), changed(0)]);
        let a = arca_device("arca-rotation-toggle", Some("hub-1"), cycle).await;
        a.set_rotation_in_progress(true);
        assert!(a.loop_round().await.paused_for_rotation);
        a.set_rotation_in_progress(false);
        let resumed = a.loop_round().await;
        assert!(!resumed.paused_for_rotation && resumed.error.is_none(), "{resumed:?}");
        assert_eq!(calls.lock().unwrap().len(), 1);

        a.set_rotation_in_progress(true);
        assert!(a.loop_round().await.paused_for_rotation);
        assert_eq!(calls.lock().unwrap().len(), 1, "a second rotation pauses it again");
        a.set_rotation_in_progress(false);
        assert!(!a.loop_round().await.paused_for_rotation);
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    /// A confirmation takes the key out of the slot at once, so for as long as it writes nothing "waits" any more: a cancel that comes
    /// meanwhile (the screen unmounting) would otherwise free the loop in the middle of it.
    #[tokio::test]
    async fn a_confirmation_that_is_running_keeps_the_loop_paused_even_when_no_key_waits() {
        let (cycle, calls) = fake_cycle(vec![changed(0)]);
        let a = arca_device("arca-rotation-confirming", Some("hub-1"), cycle).await;
        a.set_rotation_in_progress(true);
        let first = a.confirming_rotation();
        a.set_rotation_in_progress(false);
        assert!(a.rotation_in_progress(), "a confirmation is running");
        assert!(a.loop_round().await.paused_for_rotation);
        let second = a.confirming_rotation();
        drop(first);
        assert!(a.rotation_in_progress(), "the second confirmation is still running");
        drop(second);
        assert!(!a.rotation_in_progress(), "every way a confirmation ends drops its guard");
        assert!(calls.lock().unwrap().is_empty(), "the cycle ran while a confirmation did");
        assert!(!a.loop_round().await.paused_for_rotation);
        assert_eq!(*calls.lock().unwrap(), ["hub-1"]);
    }

    /// A rotation left half done keeps the loop paused with no key waiting and no confirmation running: the key is gone from the slot
    /// but the new epoch may be out in the local store, so what the pause guards against is still open.
    #[tokio::test]
    async fn a_rotation_left_half_done_keeps_the_loop_paused_with_no_key_waiting_and_no_confirmation_running() {
        let (cycle, calls) = fake_cycle(vec![changed(0)]);
        let a = arca_device("arca-rotation-half-done", Some("hub-1"), cycle).await;
        assert!(!a.rotation_half_done(), "nothing is half done on a new runner");
        a.set_rotation_half_done(true);
        a.set_rotation_in_progress(false);
        assert!(a.rotation_in_progress(), "half done: the loop must stand by");
        assert!(a.loop_round().await.paused_for_rotation);
        assert!(calls.lock().unwrap().is_empty(), "the cycle ran while a rotation was half done");
        a.set_rotation_half_done(false);
        assert!(!a.rotation_in_progress());
        assert!(!a.loop_round().await.paused_for_rotation);
        assert_eq!(*calls.lock().unwrap(), ["hub-1"]);
    }

    /// The count of cancels is what lets a confirmation tell a cancel that came while it ran from one that came before it began: it
    /// starts at 0 and only goes up, one per cancel, and no other call of the rotation moves it.
    #[tokio::test]
    async fn the_count_of_rotation_cancels_starts_at_zero_and_only_a_cancel_moves_it() {
        let (cycle, _calls) = fake_cycle(vec![changed(0)]);
        let a = arca_device("arca-rotation-cancel-count", Some("hub-1"), cycle).await;
        assert_eq!(a.rotation_cancels(), 0, "a new runner has seen no cancel");
        a.set_rotation_in_progress(true);
        a.set_rotation_half_done(true);
        drop(a.confirming_rotation());
        assert_eq!(a.rotation_cancels(), 0, "the other calls of a rotation do not count as a cancel");
        a.note_rotation_cancel();
        assert_eq!(a.rotation_cancels(), 1);
        a.note_rotation_cancel();
        assert_eq!(a.rotation_cancels(), 2, "each cancel counts, so two in a row are told apart from one");
    }

    /// A tick that passed the first look and queued behind a long "sync now" must look again once it has the round lock: a rotation
    /// may have begun meanwhile, and a cycle that starts after that is the one the pause is meant to stop.
    #[tokio::test(flavor = "current_thread")]
    async fn a_tick_that_queued_behind_a_sync_now_looks_again_before_it_starts_a_cycle() {
        let (cycle, calls) = fake_cycle(vec![]);
        let a = Arc::new(arca_device("arca-rotation-queued", Some("hub-1"), cycle).await);
        let sync_now = a.lock.lock().await;
        let tick = tokio::spawn({
            let a = a.clone();
            async move { a.loop_round().await }
        });
        // The precondition (the tick passed the first look and waits for the round lock) depends on the `current_thread` runtime above:
        // the spawned task only runs when this one yields, and then runs until it cannot go on. A tick that had got past the lock would
        // have run the cycle (the script is empty, so it would have panicked and finished); a tick that was paused would have
        // finished. So a tick that is not finished here is the one waiting for the lock.
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert!(!tick.is_finished(), "the tick must be waiting for the round lock, past its first look");
        assert!(!a.rotation_in_progress(), "and it passed that look with no rotation in progress");
        a.set_rotation_in_progress(true);
        drop(sync_now);
        let report = tokio::time::timeout(Duration::from_secs(5), tick).await.expect("the tick never finished").expect("the tick panicked (the cycle ran?)");
        assert!(report.paused_for_rotation, "{report:?}");
        assert!(calls.lock().unwrap().is_empty(), "a cycle started after the rotation began");
    }

    /// The other half: a paused tick does not queue behind a round that is running, and does not hold the lock.
    #[tokio::test]
    async fn a_paused_tick_does_not_wait_for_a_round_that_is_running() {
        let (cycle, _) = fake_cycle(vec![]);
        let a = arca_device("arca-rotation-no-wait", Some("hub-1"), cycle).await;
        a.set_rotation_in_progress(true);
        let sync_now = a.lock.lock().await;
        let report = tokio::time::timeout(Duration::from_secs(5), a.loop_round()).await.expect("a paused tick waited for the round lock");
        assert!(report.paused_for_rotation);
        drop(sync_now);
        assert!(a.lock.try_lock().is_ok(), "the paused tick left the lock taken");
    }

    /// "Sync now" goes through `run_once`, like the loop's rounds, so the pause lives in the loop and not in the round: a person who
    /// asks for a sync during a rotation gets it (the Sync screen, and the web's "sync now" of the embedded hub).
    #[tokio::test]
    async fn a_sync_now_is_not_paused_by_a_rotation_and_does_not_wait_for_the_paused_loop() {
        let (cycle, calls) = fake_cycle(vec![changed(1)]);
        let a = Arc::new(arca_device("arca-rotation-manual", Some("hub-1"), cycle).await);
        a.set_rotation_in_progress(true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(a.clone().run_loop(Duration::from_millis(10), move |report| {
            let _ = tx.send(report.clone());
            std::future::ready(())
        }));
        // The loop itself, through `run_loop` and not only `loop_round`: three ticks, none of them running the cycle.
        for _ in 0..3 {
            let report = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("the loop never ran a round").unwrap();
            assert!(report.paused_for_rotation, "{report:?}");
        }
        assert!(calls.lock().unwrap().is_empty(), "the loop ran the cycle during a rotation");

        let manual = tokio::time::timeout(Duration::from_secs(5), a.run_once()).await.expect("a sync now must not wait for the paused loop");
        task.abort();
        assert!(!manual.paused_for_rotation, "{manual:?}");
        assert_eq!(manual.error, None);
        assert_eq!(manual.pulled.map(|p| p.files_written), Some(1));
        assert_eq!(*calls.lock().unwrap(), ["hub-1"]);
    }

    #[tokio::test]
    async fn rounds_never_overlap() {
        let dir = temp_dir("lock");
        let remote = bare_remote(&dir);
        let runner = Arc::new(device(&dir, "a", Some(&remote)));
        runner.init_fresh().await.unwrap();
        std::fs::write(runner.vault_path.join("nota.md"), "oi").unwrap();
        let (one, two) = tokio::join!(runner.run_once(), runner.run_once());
        // Had they overlapped, both would push the same change and one would be rejected.
        assert_eq!((one.error, two.error), (None, None));
        assert_eq!([one.pushed.is_some(), two.pushed.is_some()].iter().filter(|p| **p).count(), 1);
    }

    #[tokio::test]
    async fn pairing_with_an_explicit_host_adopts_the_key() {
        let dir = temp_dir("pair");
        let a = device(&dir, "a", None);
        a.init_fresh().await.unwrap();
        let host = a.arweave_engine().pairing_host().await.unwrap();
        let code = host.code().to_string();
        let b = device(&dir, "b", None);
        let (joined, hosted) = tokio::join!(b.pair_join(&code, Some(Ipv4Addr::LOCALHOST)), host.wait_for_join());
        joined.unwrap();
        hosted.unwrap();
        assert_eq!(b.state().unwrap().backend, SyncBackend::Arweave);
        let key = |r: &SyncRunner| warden_sync::manifest::load_secrets(&r.secrets_path).unwrap().unwrap().vault_key;
        assert_eq!(key(&a), key(&b));
        // A second pairing would throw that key away.
        assert!(b.init_fresh().await.is_err());
    }

    #[tokio::test]
    async fn a_device_in_the_group_shows_a_code_another_joins_through() {
        let dir = temp_dir("host");
        let a = device(&dir, "a", None);
        assert!(a.start_hosting().await.is_err(), "no vault key, nothing to hand over");
        a.init_fresh().await.unwrap();

        let shown = a.start_hosting().await.unwrap();
        assert_eq!(a.start_hosting().await.unwrap(), shown, "asking again shows the same code");
        let state = a.state().unwrap();
        assert_eq!((state.hosting_until_ms, state.last_pairing), (Some(shown.expires_at_ms), None));

        let b = device(&dir, "b", None);
        b.pair_join(&shown.code, Some(Ipv4Addr::LOCALHOST)).await.unwrap();
        let key = |r: &SyncRunner| warden_sync::manifest::load_secrets(&r.secrets_path).unwrap().unwrap().vault_key;
        assert_eq!(key(&a), key(&b));

        // The host's side finishes right after the joiner's ack.
        let mut state = a.state().unwrap();
        for _ in 0..50 {
            if state.hosting_until_ms.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            state = a.state().unwrap();
        }
        assert_eq!(state.hosting_until_ms, None);
        assert_eq!(state.last_pairing.map(|p| p.error), Some(None));
    }

    #[tokio::test]
    async fn cancelling_closes_the_code() {
        let dir = temp_dir("host-cancel");
        let a = device(&dir, "a", None);
        a.init_fresh().await.unwrap();
        let shown = a.start_hosting().await.unwrap();
        a.cancel_hosting();
        let state = a.state().unwrap();
        assert_eq!(state.hosting_until_ms, None);
        assert_eq!(state.last_pairing.and_then(|p| p.error).as_deref(), Some("cancelled"));

        // Nobody answers on the pairing ports any more, so the joiner gives up.
        let b = device(&dir, "b", None);
        let joined = tokio::time::timeout(Duration::from_secs(3), b.pair_join(&shown.code, Some(Ipv4Addr::LOCALHOST))).await;
        assert!(!matches!(joined, Ok(Ok(()))), "{joined:?}");
        assert_eq!(b.state().unwrap().backend, SyncBackend::NotSetUp);
    }

    // ---- the integrity loop of the copy the hub holds (arca ADR 0017, Warden P183) ----

    const SIX_HOURS_MS: u64 = 6 * 60 * 60 * 1000;
    const NOW: u64 = 100 * SIX_HOURS_MS;

    /// A fake verify: remembers the hub each call got and answers from a script, one answer per call.
    fn fake_verify(script: Vec<Result<ArcaVerifySummary, ArcaCycleError>>) -> (ArcaVerify, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let script = Arc::new(Mutex::new(std::collections::VecDeque::from(script)));
        let seen = calls.clone();
        let verify: ArcaVerify = Arc::new(move |hub_id: String| {
            seen.lock().unwrap().push(hub_id);
            let answer = script.lock().unwrap().pop_front().expect("the script ran out: the verify ran more often than expected");
            Box::pin(async move { answer })
        });
        (verify, calls)
    }

    fn clean() -> Result<ArcaVerifySummary, ArcaCycleError> {
        Ok(ArcaVerifySummary { clean: true })
    }

    /// A device in arca mode with a verify installed (and a cycle that is never expected to run), whose last finished round was at `last_at_ms`.
    async fn verify_device(name: &str, hub_id: Option<&str>, verify: ArcaVerify, last_at_ms: u64) -> SyncRunner {
        use warden_sync::arca_mode::{save_verify_state, verify_state_path_for, ArcaVerifyState};
        let (cycle, _) = fake_cycle(vec![]);
        let runner = arca_device(name, hub_id, cycle).await.with_arca_verify(verify);
        save_verify_state(&verify_state_path_for(&runner.manifest_path), &ArcaVerifyState { next_offset: 0, last_at_ms, last_clean: true }).unwrap();
        runner
    }

    #[test]
    fn a_round_is_due_when_there_was_none_or_six_hours_have_passed() {
        assert!(verify_is_due(0, NOW), "no round yet");
        assert!(verify_is_due(NOW - SIX_HOURS_MS, NOW), "exactly six hours");
        assert!(verify_is_due(NOW - SIX_HOURS_MS - 1, NOW));
        assert!(!verify_is_due(NOW - SIX_HOURS_MS + 1, NOW), "one millisecond short");
        assert!(!verify_is_due(NOW - 1, NOW));
    }

    #[test]
    fn a_clock_that_went_back_counts_as_due() {
        assert!(verify_is_due(NOW + 1, NOW), "a last round in the future must not silence the check");
    }

    #[tokio::test]
    async fn a_due_round_runs_once_on_the_hub_the_mode_names() {
        let (verify, calls) = fake_verify(vec![clean()]);
        let a = verify_device("verify-due", Some("hub-1"), verify, NOW - SIX_HOURS_MS).await;
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::Ran(clean()));
        assert_eq!(*calls.lock().unwrap(), ["hub-1"]);
    }

    #[tokio::test]
    async fn a_first_ever_round_runs_at_once() {
        let (verify, calls) = fake_verify(vec![clean()]);
        let a = verify_device("verify-first", Some("hub-1"), verify, 0).await;
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::Ran(clean()));
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_recent_round_is_not_repeated() {
        let (verify, calls) = fake_verify(vec![]);
        let a = verify_device("verify-recent", Some("hub-1"), verify, NOW - 60_000).await;
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::NotRun);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unreadable_state_counts_as_never_run() {
        use warden_sync::arca_mode::verify_state_path_for;
        let (verify, calls) = fake_verify(vec![clean()]);
        let a = verify_device("verify-badstate", Some("hub-1"), verify, NOW).await;
        std::fs::write(verify_state_path_for(&a.manifest_path), b"{ not json").unwrap();
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::Ran(clean()));
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn without_the_arca_mode_nothing_is_verified() {
        let (verify, calls) = fake_verify(vec![]);
        let dir = temp_dir("verify-off");
        let a = device(&dir, "a", None).with_arca_verify(verify);
        a.init_fresh().await.unwrap();
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::NotRun);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn with_no_hub_chosen_nothing_is_verified() {
        let (verify, calls) = fake_verify(vec![]);
        let a = verify_device("verify-nohub", None, verify, 0).await;
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::NotRun);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_host_without_a_verify_installed_does_nothing() {
        let (cycle, _) = fake_cycle(vec![]);
        let a = arca_device("verify-none", Some("hub-1"), cycle).await;
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::NotRun);
    }

    #[tokio::test]
    async fn a_rejected_token_stops_the_verify_until_the_runner_resumes() {
        let (verify, calls) = fake_verify(vec![Err(ArcaCycleError::AuthRejected("401 from the check".into())), clean()]);
        let a = verify_device("verify-rejected", Some("hub-1"), verify, 0).await;
        assert!(matches!(a.verify_if_due(NOW).await, VerifyRound::Ran(Err(ArcaCycleError::AuthRejected(_)))));
        assert_eq!(a.arca_halt().as_ref().map(|halt| halt.hub_id.as_str()), Some("hub-1"));
        assert_eq!(a.arca_halt(), Some(ArcaHalt { hub_id: "hub-1".to_string(), detail: "401 from the check".to_string() }));
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::NotRun, "a refused token must not be sent again");
        assert_eq!(calls.lock().unwrap().len(), 1);
        a.resume_arca();
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::Ran(clean()));
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_stop_the_sync_cycle_put_on_the_hub_also_stops_the_verify() {
        let (cycle, _) = fake_cycle(vec![Err(ArcaCycleError::AuthRejected("no".into()))]);
        let (verify, calls) = fake_verify(vec![]);
        let a = arca_device("verify-shared-stop", Some("hub-1"), cycle).await.with_arca_verify(verify);
        a.run_once().await;
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::NotRun);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_hub_that_is_down_is_an_error_that_does_not_stop_the_verify() {
        let (verify, calls) = fake_verify(vec![Err(ArcaCycleError::Other("connection refused".into())), clean()]);
        let a = verify_device("verify-down", Some("hub-1"), verify, 0).await;
        assert!(matches!(a.verify_if_due(NOW).await, VerifyRound::Ran(Err(ArcaCycleError::Other(_)))));
        assert_eq!(a.arca_halt(), None);
        // The failed round saved nothing, so it is still due at the next look.
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::Ran(clean()));
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_round_that_found_a_problem_is_reported_as_such() {
        let (verify, _) = fake_verify(vec![Ok(ArcaVerifySummary { clean: false })]);
        let a = verify_device("verify-dirty", Some("hub-1"), verify, 0).await;
        assert_eq!(a.verify_if_due(NOW).await, VerifyRound::Ran(Ok(ArcaVerifySummary { clean: false })));
    }

    #[tokio::test]
    async fn the_loop_runs_a_due_round_at_once_and_hands_it_to_the_callback() {
        let (verify, _) = fake_verify(vec![clean(), clean()]);
        let a = Arc::new(verify_device("verify-loop", Some("hub-1"), verify, 0).await);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(a.clone().run_verify_loop(Duration::from_millis(10), move |round| {
            let _ = tx.send(round.clone());
            std::future::ready(())
        }));
        let first = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("the loop never ran a round").unwrap();
        task.abort();
        assert_eq!(first, VerifyRound::Ran(clean()));
    }
}
