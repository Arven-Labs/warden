//! The arca sync cycle for one vault (arca ADR 0012, 0014): turn the mode on, then `snapshot → pull → merge → apply → push`
//! against a hub. The `vault` and `secret` (MCP logins) classes go in; `config` stays with the `warden-sync` engines.
//!
//! One thing the arca's `Engine` does not track for us is which manifest the folder *reflects*. `Engine::snapshot` builds on the
//! storage's tip, and `Engine::apply` takes the manifest the folder is at (`from`). Normally they are the same, but when a cycle
//! stops between `merge` and `apply` (a refused apply, a crash) the tip is ahead of the folder, and a snapshot taken then would
//! record the files the folder has not received yet as deleted, and push that deletion to every device. So the manifest the folder
//! reflects is kept in `arca_folder.json`, and a cycle that finds the tip ahead of it (or more than one tip) finishes that apply
//! first and takes no snapshot. Since no snapshot means no floor of the arca, that cycle checks by itself that a class is not emptied
//! compared with what the folder reflected, and holds back like the P206 if it is (`classes_emptied_since`, P208). A logins folder
//! that is gone holds the whole cycle back too, for the same reason: `folder` must not move past logins that were not written (P209).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use arca_core::crypto::{EpochKeys, VaultKey};
use arca_core::engine::{Engine, EngineError, MergeOutcome, Roots, Snapshot, VerifyMode};
use arca_core::heads::Head;
use arca_core::kept::KeptOriginal;
use arca_core::losers::{ClearReport, LoserCopy, Skip};
use arca_core::manifest::{FileEntry, Hash32, Manifest};
use arca_core::object::{ObjectId, ObjectKind};
pub use arca_core::recovery::RecoveryPhrase;
use arca_core::state::DeviceState;
use arca_core::store::verified_get;
// The store trait, its error and the local store, for a caller that is generic over where the hub's objects come from (`/arca restore`).
pub use arca_core::disk::DiskStore;
pub use arca_core::store::{BlobStore, StoreError};
// What a caller needs to name the hub it syncs with, and the class it may let be emptied, so it does not need `arca-core` of its own.
pub use arca_core::hub::{HubError, HubStore};
pub use arca_core::engine::ForeignEpoch as PendingEpoch;
pub use arca_core::manifest::Class;
use arca_core::replicate::ReplicateReport;
use arca_core::scan::Skipped;

use crate::arca_key_swap::KeySwapError;
use crate::arca_pairing::{history_of, History};
use crate::arca_mode::{
    anchor_path_for, conflicts_dir_for, folder_path_for, incomplete_path_for, load_mode, load_verify_state, mode_path_for, resolve_for_guard, save_mode, save_verify_state, state_path_for, store_path_for, swap_dir_for, swap_mark_path_for, verify_state_path_for, AnchorError, ArcaMode, ArcaVerifyState,
};
use crate::manifest::{close_to_owner, create_private_dir, write_atomic};
use crate::oauth::is_login_file_name;
use crate::SyncEngine;

/// Whether a failed cycle failed because the hub does not accept this device: the token is unknown (401) or the device is pending
/// or revoked (403). The arca's client reports both as the same `PermissionDenied`, so they cannot be told apart here, and need not
/// be: in both a retry sends the same token to be refused again. A hub that is down or slow is not one of these.
pub fn is_auth_rejected(err: &anyhow::Error) -> bool {
    use arca_core::store::StoreError;
    err.chain().any(|cause| matches!(cause.downcast_ref::<StoreError>(), Some(StoreError::Unavailable(std::io::ErrorKind::PermissionDenied))))
}

/// The subkeys the arca uses for this vault: `vault_key` at the epoch saved with it (warden ADR 0002). A vault that never rotated
/// has epoch 0, the epoch of its first manifest (ADR 0012, step c).
fn epoch_keys(secrets: &crate::manifest::SyncSecrets) -> EpochKeys {
    EpochKeys::derive(&VaultKey::from_bytes(secrets.vault_key), secrets.key_epoch)
}

/// A cycle that needs more merges than this is not converging: each merge joins one pair of tips.
const MAX_MERGES_PER_CYCLE: usize = 64;

/// P-25 (arca): how old a `.tmp-<16 hex>` of the arca's own store must be before the cycle sweeps it (`DiskStore::sweep_orphans`).
/// Hours, not minutes: the arca asks for it because a `put` of an object of up to 256 MiB on a slow disk, or a frozen process, keeps
/// its temporary for minutes, and a clock that jumps forward ages every live temporary at once. The hub sweeps with the same value
/// (`warden_server::arca_api::ORPHAN_MIN_AGE`; `warden-server/tests/arca_mode.rs` compares the two).
pub const ORPHAN_MIN_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// What the cycle keeps of the answer of the store sweep: the count, or 0 when it failed (the sweep is housekeeping, the cycle does
/// not depend on it). A failure is logged as a warning and nothing else: no screen reads `orphans_swept`, so 0 means "removed
/// nothing", not "found nothing", and a temporary the sweep cannot remove (a read-only `blob/`) stays, and is warned about, every cycle.
/// **Where the warning goes (read, not tested):** the stderr of the CLI and of a desktop started from a terminal. It is dropped, with
/// nothing to show it, on the phone (`warden-mobile-bridge` installs no subscriber) and in the Windows release of the desktop (no
/// console: `windows_subsystem = "windows"`), so there a failing sweep is as invisible as before; a logger for the phone is a task of
/// its own.
fn swept_or_zero(result: Result<usize, StoreError>) -> usize {
    match result {
        Ok(count) => count,
        Err(error) => {
            tracing::warn!("the sweep of old temporaries in the arca store failed: {error:?}");
            0
        }
    }
}

/// P207 (1): what the cycle keeps of the answer of the sweep of `arca-conflicts/`. Same promise as `swept_or_zero`, with its own
/// message: the failure is the arca engine's (a refused folder, an unreadable subfolder), not the store's.
/// Where the warning goes is the same as for `swept_or_zero` (the CLI and a desktop started from a terminal; nowhere on the phone and
/// in the Windows release). The `Debug` of `EngineError` carries no path, so no login name reaches the log.
fn conflict_sweep_or_zero(result: Result<usize, EngineError>) -> usize {
    match result {
        Ok(count) => count,
        Err(error) => {
            tracing::warn!("the sweep of old temporaries in the conflicts folder failed: {error:?}");
            0
        }
    }
}

/// P207 (1): puts the modification time of each regular file in `paths` at now, and says how many it did.
///
/// Why: `clear` leaves a work file (`.tmp-<16 hex>`) when it cannot give back what the person edited, and its `rename` keeps the
/// time of that edit, usually days old. The sweep removes what is `ORPHAN_MIN_AGE` old, so without this the next cycle (it waits
/// for the same `sync_lock` and enters right after the `clear`) would remove the edit before the banner is read. With it the file
/// has `ORPHAN_MIN_AGE` from now.
///
/// A path that is a link or not a regular file is skipped (it is not a work file of the arca, and what it points to is not ours to
/// touch); a path that is gone or that the system refuses is logged, and the others go on. What it did not renew, the caller counts
/// (`finish_losers_clear` → `kept_unprotected`) so the screen does not promise the 24 hours for it.
///
/// **Limits, read and not measured:** (1) the path is the one the arca gave "only to warn the person" (`losers.rs`, `remove_in`),
/// and here it is resolved again, so a folder in the middle swapped for a link would send the time change to another `.tmp-` file;
/// the check after the open (same device and inode as the `symlink_metadata` of the same path) closes a swap of the file itself, not
/// of a folder above it, and only a process of the same user can do either; **on Windows there is no such check** (`renew_one`).
/// (2) A `.tmp-` swapped for a FIFO between the check and the open would block the open with the `sync_lock` held; the same process
/// could do worse with that access. (3) On Windows, setting a time needs write access to the file (not read in the std source: opened
/// for write there), so a read-only file is not renewed there, and no test runs it (the `windows-check` workflow only compiles).
/// (4) On Unix the file is opened for reading, so a work file the owner cannot read (`0200`, `0000`) is not renewed; before, `0200`
/// was (opened for write). (5) A file system that accepts the call and ignores the time (some FUSE or SMB; not validated) would count
/// as renewed. For (3), (4) and the failures above the screen says the file was not protected; (5) is the one that is not told.
fn renew_modified(paths: &[std::path::PathBuf]) -> usize {
    let now = std::time::SystemTime::now();
    let mut renewed = 0;
    for path in paths {
        match std::fs::symlink_metadata(path) {
            Ok(before) if before.is_file() => match renew_one(path, &before, now) {
                Ok(()) => renewed += 1,
                Err(error) => tracing::warn!("could not renew the time of a work file left by the clear of conflict copies: {:?}", error.kind()),
            },
            Ok(_) => tracing::warn!("a work file left by the clear of conflict copies is not a regular file: its time was not renewed"),
            Err(error) => tracing::warn!("could not look at a work file left by the clear of conflict copies: {:?}", error.kind()),
        }
    }
    renewed
}

/// `renew_modified` for one file: opens it, checks it is still the file that was looked at, and sets its time.
fn renew_one(path: &Path, before: &std::fs::Metadata, now: std::time::SystemTime) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    // Unix: setting a time to a given value needs to own the file, not to write it, so a copy kept read-only (`0400`) is renewed too.
    options.read(true);
    #[cfg(windows)]
    options.write(true);
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let after = file.metadata()?;
        if (after.dev(), after.ino()) != (before.dev(), before.ino()) {
            return Err(std::io::Error::other("the work file is not the one that was looked at"));
        }
    }
    #[cfg(not(unix))]
    let _ = before;
    file.set_modified(now)
}

/// What `arca_clear_losers` answers once the arca's `clear` is done: the counts, the ids of what was not removed and how many work files
/// were left. P207 (1): the work files (`report.kept`) get their modification time renewed here, under the same `sync_lock`.
fn finish_losers_clear(dir: &Path, report: ClearReport, mut cleared: LosersCleared) -> LosersCleared {
    cleared.removed = report.removed;
    cleared.not_removed.extend(report.skipped.into_iter().map(|(file, skip)| (loser_id(dir, &file), not_cleared(skip))));
    cleared.kept_tmp = report.kept.len();
    let renewed = renew_modified(&report.kept);
    cleared.kept_unprotected = cleared.kept_tmp.saturating_sub(renewed);
    cleared
}

/// The refusal of a first rotation attempt over a vault folder with no file (`refuse_if_the_vault_was_emptied`). No local path and
/// nothing about the phrase or the key: on a resume no phrase was shown, and each screen says what to do with the one it showed.
/// The words "no file" are what the tests look for.
const VAULT_EMPTIED_REFUSAL: &str = concat!(
    "the vault folder has no file, but the newest manifest in this device's store lists vault files, so publishing the new key epoch now would send an empty vault to every device. ",
    "First check that the disk or mount point the folder lives on is mounted. ",
    "If this device pulled changes that it has not applied yet, sync first. ",
    "Otherwise put back ALL the vault files that you did not mean to delete, only files that were there before (for example from the trash) and NEVER an old backup as a whole, because files deleted on purpose would come back and be published to every device. ",
    "If you emptied the vault on purpose: put any one file in it, change the key, and only then delete it and sync"
);

/// The start of the refusal when the vault folder cannot be read at all (not "gone": that is `VAULT_EMPTIED_REFUSAL`); the error
/// of the operating system follows it. Nothing was written. It has no path: the error is the OS message only.
const VAULT_UNREADABLE_REFUSAL: &str = "the vault folder cannot be read, and the newest manifest in this device's store lists vault files, so no new key epoch was published. Check that the disk or mount point the folder lives on is mounted and that this program may read it, then try again: ";

/// How long `arca_recovery_phrase` waits for the sync lock: a person is at the screen, and the words must not show up minutes after
/// the yes that asked for them.
const PHRASE_LOCK_WAIT: Duration = Duration::from_secs(5);

/// What `Debug` shows instead of a sensitive field of a `secret` item (P192 g, arca#515; P197).
const REDACTED: &str = "<redacted>";

/// Why `SyncEngine::arca_recovery_phrase` did not hand out the words (warden ADR 0007). Each screen says it in its own words;
/// none of these carries a word of a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhraseRefusal {
    NotInArcaMode,
    /// A pairing whose head was not received yet: the key may already be old.
    PairingPending,
    /// The mark of a key swap (at this path) cannot be read or checked.
    MarkUnreadable(std::path::PathBuf),
    /// Another device seems to have changed the key.
    ChangedElsewhere,
    /// A manifest of the next epoch is in the local store and its key was not saved: a change started here, or a swap that left no
    /// mark.
    ChangeUnfinished,
    Failed(String),
}

/// A file of the logins folder that the snapshot left out (or the separate scan, when the logins are held back as emptied,
/// P214 (4)), and why (the arca's own reason text). The `Debug` hides `path` (a login's file name or folder; P197) and keeps the reason.
#[derive(Clone, PartialEq, Eq)]
pub struct SkippedLogin {
    /// Relative to the logins folder, `/` as separator. Escaped for display (`display_name`): not a key.
    pub path: String,
    pub reason: &'static str,
}

impl std::fmt::Debug for SkippedLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // without `..`: a new field in the struct is a compile error here, not a silent omission
        let SkippedLogin { path: _, reason } = self;
        f.debug_struct("SkippedLogin").field("path", &REDACTED).field("reason", reason).finish()
    }
}

/// A file of the vault folder that the snapshot left out, and why (the arca's own reason text; P184). The vault is a public class
/// (P197): `Debug` shows the path like the other vault payloads do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedVaultFile {
    /// Relative to the vault folder, `/` as separator. Escaped for display (`display_name`): not a key.
    pub path: String,
    pub reason: &'static str,
}

/// How many skipped vault files a screen lists; the rest is only counted (P184, owner's choice 2026-12-19). One constant for the CLI and
/// the desktop payload, so they cannot differ.
pub const VAULT_SKIPPED_SHOWN: usize = 20;

/// How many blobs of the hub copy one `arca_verify` round reads whole. Fixed until the real cost on a big vault is measured.
pub const VERIFY_SAMPLE_BLOBS: usize = 64;

/// What one `arca_verify` round found. Ids only (`blob/<hex>`), never a path or a file name. `clean == false` is not a success:
/// something is wrong, or something could not be checked (`unreadable`: try again).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArcaVerifyReport {
    pub manifests_ok: usize,
    pub rejected: Vec<String>,
    pub referenced_blobs: usize,
    pub missing: Vec<String>,
    pub corrupt: Vec<String>,
    pub unreadable: Vec<String>,
    pub sampled: usize,
    pub next_offset: usize,
    pub clean: bool,
}

impl ArcaSyncReport {
    /// The first `VAULT_SKIPPED_SHOWN` skipped vault files and how many more there are. The total is the sum of the two.
    pub fn vault_skipped_shown(&self) -> (&[SkippedVaultFile], usize) {
        let shown = self.vault_skipped.len().min(VAULT_SKIPPED_SHOWN);
        (&self.vault_skipped[..shown], self.vault_skipped.len() - shown)
    }
}

/// What one cycle did, for the caller to show. A cycle that returns `Ok` has replicated everything: an incomplete round is an error.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArcaSyncReport {
    /// This device wrote a new manifest because the vault changed since the last cycle.
    pub snapshot_created: bool,
    /// Objects copied from the hub into the local storage.
    pub pulled: usize,
    /// Merge manifests this cycle wrote.
    pub merges: usize,
    /// Conflicts those merges settled (in the vault the loser is kept as a `.conflito-*` copy; see `secret_losers_saved`).
    pub conflicts: usize,
    /// Losers of `config` and `secret` conflicts written now to `conflicts_dir_for`, in clear text (they are not in the manifest).
    pub secret_losers_saved: usize,
    /// `secret` entries of the tip that this device does not apply (a name that is not a login, or a login that is too big): a count,
    /// never the names.
    pub secret_ignored: usize,
    /// Files of the logins folder this device left out of the snapshot, with the arca's reason (a stray `.bak`, a reserved or
    /// case-colliding name). They stay on disk and are never sent. Local names, so unlike `secret_ignored` they are listed. It is
    /// empty when the cycle took no snapshot (the tip differs from the folder), so empty is not "nothing skipped" (P184); the one
    /// exception is the logins held back by P208/P214 (4), which lists what a scan leaves out (not the skips of the later read, a
    /// file that disappears or changes between the scan and the read).
    pub secret_skipped: Vec<SkippedLogin>,
    /// Files of the vault folder the snapshot of this cycle left out, with the arca's reason (a symlink, a reserved name, a file that
    /// is too big). The new manifest does not carry them, so they are not sent now; one that was synced before and is skipped
    /// only now can be removed from the other devices at their next cycle if their copy is unchanged (read in the arca's
    /// `engine.rs` plan, not measured). When every file was skipped the arca's floor takes the vault for emptied (`vault_emptied`):
    /// the whole vault leaves the cycle, the list comes from a separate scan, and the tip keeps the previous version of those files
    /// (the arca carries the classes that are off), so nothing is removed from the other devices in that case (read in `engine.rs`
    /// `build_snapshot`, `carried`; not measured). It is empty when the cycle took no snapshot (the tip differs from the folder), so
    /// empty is not "nothing skipped" (P184); the one exception is the vault held back by P208 (below), which lists what a scan
    /// leaves out. The list is complete: the screens show the first `VAULT_SKIPPED_SHOWN` (`vault_skipped_shown`). The separate scan only repeats the arca's `scan` phase, not the skips of the later read (a file that
    /// disappears or changes between the scan and the read).
    pub vault_skipped: Vec<SkippedVaultFile>,
    /// Files the recovery of an interrupted apply left alone because the disk no longer matched its journal: the person decides
    /// (on the `secret` class one can be an old login, still readable).
    pub recovered_kept: usize,
    /// Entries of the newest manifest that the apply did not apply here (write or remove) because their name has a character that can disguise a file
    /// name (P-42b): a count, never the names.
    pub entries_skipped: usize,
    /// Objects the hub holds that this vault cannot open (another vault's, an old version's, or forged): the pull ignores them and
    /// lists them again every cycle. A count, never the ids.
    pub forged: usize,
    /// The person accepted the logins but their folder is gone, or was recreated and lacks logins it had synced (P216): the whole
    /// cycle was left out, for every class (nothing pulled, applied or sent: P209), and a folder that is gone was not recreated empty,
    /// which would have removed every login for the group (P-36, 9f).
    pub secret_folder_missing: bool,
    /// No file of the vault was accepted on this computer (each is gone or was skipped): the arca refuses a snapshot that empties a whole class (arca#80), so the
    /// whole cycle ended after the snapshot (nothing pulled, applied or sent, for any class: P206) until the files are back or the
    /// person confirms the removal (`arca_sync_allowing_empty`), which sends it to the group. When the cycle took no snapshot because
    /// the tip is ahead of the folder or there are several tips (P208), the same test is made against the manifest the folder
    /// reflected, and the confirmation lets that cycle apply what came from the other devices and then take the snapshot that sends the
    /// removal (P213), so one confirmation of the class is enough, except when the apply refuses a file the tip updated and the
    /// person removed (the arca's `LocalChanges`, P213 a) and when BOTH classes are emptied (each click confirms one, and the other
    /// still holds the cycle back, P213 c).
    pub vault_emptied: bool,
    /// Same for the logins: the folder exists but has no login left that this device would apply (the arca counts only those).
    pub secret_emptied: bool,
    /// The cycle ended before the pull (right after the snapshot, or without one: P208) because a class was emptied (P206) or the logins folder is gone or lacks synced logins (P209, P216): the hub was not contacted at all, so this `Ok`
    /// proves nothing about the hub, the token or the address. A caller that adopts the hub after "a sync that worked" must not.
    pub cycle_skipped: bool,
    /// Files the vault got from other devices: created, updated and removed.
    pub files_changed: usize,
    /// Objects copied from the local storage to the hub.
    pub pushed: usize,
    /// P-25 (arca): temporaries (`.tmp-<16 hex>`) of this device's own store that the cycle removed because they were older than
    /// `ORPHAN_MIN_AGE`: what an interrupted `put` leaves behind (encrypted objects, no clear text). 0 also when the sweep failed.
    pub orphans_swept: usize,
    /// P207 (1): temporaries (`.tmp-<16 hex>`) of `arca-conflicts/` that the cycle removed because they were older than
    /// `ORPHAN_MIN_AGE`. **They can hold the clear text of a login** (a loser's copy, or what the person edited and `clear` could
    /// not give back), unlike `orphans_swept`. 0 also when the sweep failed.
    pub conflict_orphans_swept: usize,
}

/// A copy of the loser of a conflict, as the screen sees it: no absolute path and never the text (it is a login in clear text).
/// The `Debug` hides `id`, `path` and `sha_prefix` for a `secret` copy (the first two carry the login's file name; the last is 8
/// bytes of the clear text's sha256; P192 g, arca#515).
#[derive(Clone, PartialEq, Eq)]
pub struct LoserItem {
    /// The copy's path inside `arca-conflicts/`, with `/`. Opaque to the caller: it only hands it back to `arca_clear_losers`.
    pub id: String,
    pub class: Class,
    /// The file that was in conflict (the login's file name). Escaped for display (`display_name`): not a key, use `id`.
    pub path: String,
    /// The device whose version lost.
    pub device: String,
    /// The first 8 bytes of the text's sha256, in hex, as in the copy's name.
    pub sha_prefix: String,
    /// The person edited the copy: it is never deleted.
    pub edited: bool,
    pub size_bytes: Option<u64>,
    pub modified_at_ms: Option<u64>,
}

impl std::fmt::Debug for LoserItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // sem `..`: um campo novo na struct é erro de compilação aqui, não omissão calada
        let LoserItem { id, class, path, device, sha_prefix, edited, size_bytes, modified_at_ms } = self;
        let secret = *class == Class::Secret;
        let id: &dyn std::fmt::Debug = if secret { &REDACTED } else { id };
        let path: &dyn std::fmt::Debug = if secret { &REDACTED } else { path };
        let sha_prefix: &dyn std::fmt::Debug = if secret { &REDACTED } else { sha_prefix };
        f.debug_struct("LoserItem")
            .field("id", id)
            .field("class", class)
            .field("path", path)
            .field("device", device)
            .field("sha_prefix", sha_prefix)
            .field("edited", edited)
            .field("size_bytes", size_bytes)
            .field("modified_at_ms", modified_at_ms)
            .finish()
    }
}

/// Why a copy was not deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotCleared {
    Edited,
    NotACopy,
    Gone,
    Failed,
}

/// What deleting conflict copies or kept files did. It carries no class field and serves both `config`/`secret` conflict copies
/// and kept files of any class; in the `Gone` branch the id is whatever the caller asked for. So the `Debug` hides every id in
/// `not_removed` (it may be a login's path; P197) and keeps the counts and the reasons.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct LosersCleared {
    pub removed: usize,
    /// Each id asked for that was not deleted, with why. An id that is not in the list is `Gone`.
    pub not_removed: Vec<(String, NotCleared)>,
    /// Work files (`.tmp-*`) the arca could neither give back nor delete: they may hold a login and the list does not show them.
    pub kept_tmp: usize,
    /// P207 (1): how many of those `kept_tmp` work files could NOT be protected from the sweep of the cycle (`renew_modified` failed
    /// for them), so the next cycle may delete them at any moment. Always <= `kept_tmp`. `arca_clear_kept` does not compute it (it renews nothing, so it stays 0 there and the kept screen does not read it).
    pub kept_unprotected: usize,
}

impl std::fmt::Debug for LosersCleared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // without `..`: a new field in the struct is a compile error here, not a silent omission
        let LosersCleared { removed, not_removed, kept_tmp, kept_unprotected } = self;
        let not_removed: Vec<(&str, &NotCleared)> = not_removed.iter().map(|(_, why)| (REDACTED, why)).collect();
        f.debug_struct("LosersCleared")
            .field("removed", removed)
            .field("not_removed", &not_removed)
            .field("kept_tmp", kept_tmp)
            .field("kept_unprotected", kept_unprotected)
            .finish()
    }
}

/// A file the arca set aside when it could not give an original back (`.arca-kept-<hex>`), as the screen sees it. It is a file of
/// the person, not a copy the arca made, and its own name says nothing: only the folder tells what it is. Never the content (it may
/// be a login in clear text) and never an absolute path. The `Debug` hides `id`, `folder` and `sha_prefix` for a `secret` file (`id`
/// and `folder` carry the login's folder path, and `id` also the hash prefix in `.arca-kept-<hex>`; the last is 8 bytes of the
/// clear text's sha256; P192 g, arca#515).
#[derive(Clone, PartialEq, Eq)]
pub struct KeptItem {
    /// `<class>/<path inside that class's folder>`, with `/`. Opaque to the caller: it only hands it back to `arca_clear_kept`.
    pub id: String,
    pub class: Class,
    /// The folder the file is in, relative to the class's folder, with `/`; empty is the folder itself. Escaped for display
    /// (`display_name`): not a key, use `id`.
    pub folder: String,
    /// The first 8 bytes of the content's sha256, in hex, as in the file's name.
    pub sha_prefix: String,
    /// The person edited it: it is never deleted.
    pub edited: bool,
    pub size_bytes: Option<u64>,
    pub modified_at_ms: Option<u64>,
}

impl std::fmt::Debug for KeptItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // sem `..`: um campo novo na struct é erro de compilação aqui, não omissão calada
        let KeptItem { id, class, folder, sha_prefix, edited, size_bytes, modified_at_ms } = self;
        let secret = *class == Class::Secret;
        let id: &dyn std::fmt::Debug = if secret { &REDACTED } else { id };
        let folder: &dyn std::fmt::Debug = if secret { &REDACTED } else { folder };
        let sha_prefix: &dyn std::fmt::Debug = if secret { &REDACTED } else { sha_prefix };
        f.debug_struct("KeptItem")
            .field("id", id)
            .field("class", class)
            .field("folder", folder)
            .field("sha_prefix", sha_prefix)
            .field("edited", edited)
            .field("size_bytes", size_bytes)
            .field("modified_at_ms", modified_at_ms)
            .finish()
    }
}

/// The kept file as the screen sees it. The id is the class and the path inside that class's folder, with `/` (never absolute: when the
/// file is not under the folder the arca gave, only its name is used, and the lookup of `arca_clear_kept` then fails safe).
fn kept_item(roots: &Roots, original: &KeptOriginal) -> KeptItem {
    let (class, root) = match original.class {
        Class::Vault => ("vault", roots.vault.as_ref()),
        Class::Config => ("config", roots.config.as_ref()),
        Class::Secret => ("secret", roots.secret.as_ref()),
    };
    let relative = root
        .and_then(|root| original.file.strip_prefix(root).ok())
        .unwrap_or_else(|| original.file.file_name().map_or(Path::new(""), Path::new));
    let relative_text = relative.to_string_lossy().replace('\\', "/");
    let folder = relative.parent().map_or_else(String::new, |parent| parent.to_string_lossy().replace('\\', "/"));
    let meta = std::fs::symlink_metadata(&original.file).ok();
    let modified_at_ms = meta
        .as_ref()
        .and_then(|meta| meta.modified().ok())
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since_epoch| since_epoch.as_millis() as u64);
    KeptItem {
        id: format!("{class}/{relative_text}"),
        class: original.class,
        folder: display_name(&folder),
        sha_prefix: original.sha_prefix.iter().map(|byte| format!("{byte:02x}")).collect(),
        edited: original.edited,
        size_bytes: meta.as_ref().map(|meta| meta.len()),
        modified_at_ms,
    }
}

/// A copy's id: its path inside the conflicts folder, with `/`. Never an absolute path.
fn loser_id(dir: &Path, file: &Path) -> String {
    let relative = file.strip_prefix(dir).unwrap_or_else(|_| file.file_name().map_or(Path::new(""), Path::new));
    relative.to_string_lossy().replace('\\', "/")
}

fn loser_item(dir: &Path, copy: &LoserCopy) -> LoserItem {
    let meta = std::fs::symlink_metadata(&copy.file).ok();
    let modified_at_ms = meta
        .as_ref()
        .and_then(|meta| meta.modified().ok())
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since_epoch| since_epoch.as_millis() as u64);
    LoserItem {
        id: loser_id(dir, &copy.file),
        class: copy.class,
        path: display_name(&copy.path),
        device: copy.device.clone(),
        sha_prefix: copy.sha_prefix.iter().map(|byte| format!("{byte:02x}")).collect(),
        edited: copy.edited,
        size_bytes: meta.as_ref().map(|meta| meta.len()),
        modified_at_ms,
    }
}

fn not_cleared(skip: Skip) -> NotCleared {
    match skip {
        Skip::Edited => NotCleared::Edited,
        Skip::NotACopy => NotCleared::NotACopy,
        Skip::Gone => NotCleared::Gone,
        Skip::Failed(_) => NotCleared::Failed,
    }
}

impl SyncEngine {
    /// Turns the arca mode on for this vault: the first manifest is written from the vault as it is now (`base_version` none,
    /// key epoch 0), then the switch file. The caller must have done the Pull through `warden-sync` first (ADR 0012, step a) and
    /// says whether a Send is waiting for the phone (`pending_push`), because that one cannot be undone once the switch is on.
    ///
    /// The switch is written last: if anything before it fails, the mode is still off and the vault is untouched.
    ///
    /// This one turns it on WITHOUT the MCP logins (class `secret`): they only travel after the person accepted, see
    /// `arca_enable_with` and `arca_accept_logins` (P-36, 1 and 8).
    pub async fn arca_enable(&self, pending_push: bool, now_ms: u64) -> anyhow::Result<()> {
        self.arca_enable_with(pending_push, false, now_ms).await
    }

    /// `arca_enable`, saying whether the person accepted the MCP logins in the same step. With `sync_logins` the logins folder is
    /// guarded and read for the first manifest and the acceptance is written with the switch; if the guard refuses, nothing is
    /// written and the mode stays off. Without it the folder is neither touched nor created.
    pub async fn arca_enable_with(&self, pending_push: bool, sync_logins: bool, now_ms: u64) -> anyhow::Result<()> {
        if pending_push {
            anyhow::bail!("a Send is waiting for the phone: finish or cancel it before turning the arca mode on");
        }
        let _one_sync_at_a_time = self.sync_lock().await?;
        if crate::arca_mode::repair_mark_exists(&self.manifest_path) {
            anyhow::bail!("{}", AnchorError::BrokenRecord);
        }
        if load_mode(&mode_path_for(&self.manifest_path))?.is_some() {
            anyhow::bail!("this vault is already in arca mode");
        }
        let (engine, roots) = self.arca_engine(sync_logins, true)?;
        let folder = match engine.snapshot(&roots, now_ms).await.map_err(|e| engine_failure(e, "writing the first arca manifest"))? {
            Snapshot::Created { id, .. } => id,
            Snapshot::Unchanged { head, .. } => head,
        };
        save_folder(&folder_path_for(&self.manifest_path), &folder)?;
        save_mode(&mode_path_for(&self.manifest_path), &ArcaMode { version: 1, enabled_at_ms: now_ms, hub_id: None, secret_accepted: sync_logins })?;
        if let Some(logins) = &roots.secret {
            mark_logins_synced(logins);
        }
        Ok(())
    }

    /// Rotates the vault to `new_key` (arca ADR 0018, warden ADR 0002). Called only by `PendingRotation::confirm`, which has already
    /// checked the declaration and the words: nothing here asks the person anything.
    ///
    /// Under the sync lock, in this order (the person already holds the phrase of `new_key`, so a stop between two steps loses
    /// nothing, and repeating it with the same key finishes it). Before the first of them, a first attempt is refused when the vault
    /// folder has no file and the head of the current epoch lists some (`refuse_if_the_vault_was_emptied`): nothing is written.
    /// 1. `begin_epoch` on the local store with the **current** secrets: a full snapshot of the live folder at epoch + 1, and the
    ///    arca state moves to the new epoch. It adopts a manifest of the new epoch that an earlier try already published.
    /// 2. `arca_folder.txt` points at that manifest: the cycle keeps which manifest the folder reflects, and an old id would be read
    ///    with a key that cannot open it.
    /// 3. `sync_secrets.json` gets the new key and epoch in one atomic save: they are a pair.
    ///
    /// On a first attempt, before all of that, the manifests without their parents are set aside (P218), so a refusal after it may
    /// have moved some; nothing is lost by that.
    ///
    /// `typed` is whether the whole phrase was typed (a resume, `PendingRotation::from_phrase`) and not generated by this attempt: a
    /// typed phrase is refused (`Remedy::NothingToResume`) when no manifest of the new epoch is in the local store, or when it is
    /// the key of a swap between devices that did not finish (the mark `arca_replace_key` leaves).
    pub(crate) async fn arca_rotate_to(&self, new_key: &VaultKey, typed: bool, now_ms: u64) -> Result<(), crate::arca_rotation::RotationFailure> {
        use crate::arca_rotation::{Remedy, RotationError, RotationFailure};
        let failed = |error: anyhow::Error| RotationFailure::stopped(None, format!("{error:#}"));
        // Until `begin_epoch` writes, nothing is on disk: what goes wrong here is a refusal, not a stop half way. `sync_lock` waits
        // `LOCK_WAIT` and then fails because another Warden process is still syncing: that one is `Busy` (close it, try again). The
        // mode file and `arca_engine` (unreadable secrets, a logins folder that is a link or overlaps the vault, a store that cannot
        // be opened) are not cured by closing a program: `NeedsRepair`, with the real error as the text.
        let _one_sync_at_a_time = self.sync_lock().await.map_err(lock_refusal)?;
        if crate::arca_mode::repair_mark_exists(&self.manifest_path) {
            return Err(RotationFailure::refused(Remedy::SyncFirst, AnchorError::BrokenRecord.to_string()));
        }
        let Some(mode) = load_mode(&mode_path_for(&self.manifest_path)).map_err(open_refusal)? else {
            return Err(RotationError::NotInArcaMode.into());
        };
        self.ensure_no_pending_anchor().map_err(|why| RotationFailure::refused(Remedy::SyncFirst, why.to_string()))?;
        // The engine is opened WITHOUT creating the vault folder: `arca_engine_with` would turn "folder gone" into "folder empty"
        // before the check below, and a refusal would leave a folder the person never had here.
        let secrets = self.load_secrets().map_err(open_refusal)?;
        let current_epoch = secrets.key_epoch;
        let current_key = secrets.vault_key;
        // A swap between devices that did not finish left its mark (P220 9b). Words that open the manifest it confirmed are the
        // other device's key: finishing them here would skip the head code. Only for typed words: a generated key opens nothing.
        if typed {
            let sealed = load_swap_mark(&swap_mark_path_for(&self.manifest_path)).map_err(|why| RotationFailure::refused(Remedy::NeedsRepair, format!("{why:#}")))?;
            let next_epoch = current_epoch.saturating_add(1);
            if sealed.is_some_and(|sealed| Manifest::open(&EpochKeys::derive(new_key, next_epoch), &sealed).is_ok()) {
                return Err(RotationFailure::refused(Remedy::NothingToResume, "these 24 words are the key of a key swap from another device, not of a key change made on this device"));
            }
        }
        // Whether a manifest of the new epoch is already in the store (a resume). It tells `rotation_error_of` whether a class emptied (or
        // a blob that fails) is a refusal (a first attempt published nothing) or a stop (the manifest of the new epoch is out).
        let first_attempt = no_manifest_of_the_next_epoch(store_path_for(&self.manifest_path), current_epoch).await;
        // A resume by a typed phrase with no manifest of the new epoch out has nothing to finish (warden ADR 0004, option 3): the words
        // were never the key of this vault, and rotating to them would be a rotation to a phrase nobody published. Before the engine
        // opens and before the vault folder could be created, so nothing is written. The key already in use is let through: it is
        // `begin_epoch`'s `KeyNotRotated` (`Remedy::SameKey`), "that change is already done", which is the better answer for it.
        if typed && first_attempt && *new_key.export_bytes() != current_key {
            return Err(RotationFailure::refused(Remedy::NothingToResume, "this is a resume, but no manifest of the next key epoch is in this device's local store"));
        }
        let (engine, mut roots) = self.arca_engine_open(secrets, mode.secret_accepted, false).map_err(open_refusal)?;
        // P216: a logins folder that was deleted and put back holds only what was signed in since. Without a root the new epoch
        // carries the group's logins as they are. A resume may find the folder pointer already at the new epoch: both keys are tried.
        if let Some(logins) = roots.secret.clone() {
            let keys = [
                EpochKeys::derive(&VaultKey::from_bytes(current_key), current_epoch),
                EpochKeys::derive(new_key, current_epoch.saturating_add(1)),
            ];
            let store = DiskStore::open(store_path_for(&self.manifest_path)).map_err(|e| open_refusal(e.into()))?;
            let folder = load_folder(&folder_path_for(&self.manifest_path)).map_err(open_refusal)?;
            // An emptied folder keeps its root: the arca's floor refuses it with its own text.
            if let LoginsFolder::Recreated = check_logins_folder(&store, &keys, &folder, &logins).await.map_err(open_refusal)? {
                roots.secret = None;
            }
        }
        // P218: a leftover without its parents would be a second tip, and `begin_epoch` refuses that (`Diverged`). Only on a first
        // attempt: a resume does not look at the old tips, and an error here would be told as "nothing was written".
        if first_attempt {
            self.drop_incomplete_manifests(&EpochKeys::derive(&VaultKey::from_bytes(current_key), current_epoch)).await.map_err(open_refusal)?;
        }
        self.refuse_if_the_vault_was_emptied(&engine).await?;
        // Past the check, a folder that is gone is a vault that never had a file: it is created empty, as every other entry point does.
        std::fs::create_dir_all(self.vault.root()).map_err(|error| open_refusal(error.into()))?;
        let (_next, snapshot) = match engine.begin_epoch(new_key, &roots, now_ms).await {
            Ok(done) => done,
            Err(error) => {
                let failure = rotation_error_of(error, first_attempt);
                // A first attempt that stopped (`Failed`) before its manifest was out (a vault folder the scan cannot read, a blob that
                // cannot be written) left nothing to finish: its text would send the person to a resume that this function refuses
                // (`NothingToResume`) just above. Read the store again: if there is still no manifest of the new epoch, it is a refusal.
                let nothing_published = first_attempt && matches!(failure.error, RotationError::Failed(_)) && no_manifest_of_the_next_epoch(store_path_for(&self.manifest_path), current_epoch).await;
                return Err(a_stop_that_published_nothing_is_a_refusal(failure, nothing_published));
            }
        };
        let published = match snapshot {
            Snapshot::Created { id, .. } => id,
            Snapshot::Unchanged { head, .. } => head,
        };
        save_folder(&folder_path_for(&self.manifest_path), &published).map_err(failed)?;

        let mut secrets = self.load_secrets().map_err(failed)?;
        secrets.vault_key = *new_key.export_bytes();
        secrets.key_epoch = secrets.key_epoch.checked_add(1).ok_or_else(|| RotationFailure::from(RotationError::Failed("there is no next key epoch".into())))?;
        crate::manifest::save_secrets(&self.secrets_path, &secrets).map_err(failed)
    }

    /// Defence in depth for the first attempt. Before arca-core `499628b` `begin_epoch` had no floor there: it built the new epoch's
    /// full snapshot on `prev = None`, the refusal of an emptied class (`ClassEmptied`) compared the folder with that empty `prev`, and
    /// the new epoch was published with no file at all, which is what the other devices would take as the vault when they pair again.
    /// From `499628b` the engine takes the old head as the base of the floor, so `begin_epoch` refuses this case too (`ClassEmptied`,
    /// read as a refusal by `rotation_error_of` on a first attempt), and from arca#208 (`c8e0941`) it does so BEFORE any blob of the
    /// candidates is sent. This check stays because it refuses before the engine runs at all, which also covers the engine's second
    /// floor (a file that vanishes between its two passes, after some blobs were sent). So here: the vault folder has no file the
    /// snapshot would list (it is gone, or empty, or holds only what the scan skips) AND a tip of this device's store lists vault files:
    /// refused. (`heads` gives the tips of the store, not "the manifest this device accepted": after a pull that was not applied yet
    /// they differ, which the text of the refusal says.) A vault whose tips never listed a file still rotates. A folder that cannot be
    /// read is also a refusal, with the real error: `begin_epoch` would meet it in its own scan and stop with `Failed`, which tells the
    /// person to resume with the same 24 words after nothing was written. "Gone" is only a root path that itself does not exist (a link
    /// at the root counts as existing while the link exists; a link above the root that does not resolve counts as gone): the scan
    /// returns `NotFound` also when a link at the root points nowhere or an ancestor changes mid-walk, and those are unreadable.
    ///
    /// Meant for the first attempt. A resume has a manifest of the new epoch in the store, which the engine of the current epoch sees as
    /// a newer epoch it has not acknowledged (`NeedsNewKey`), so `heads` fails and this check steps aside: `begin_epoch` runs, and its
    /// own floor (`ClassEmptied`) covers the resume. (If the person acknowledged that epoch, `heads` steps over it and this check can
    /// run on a resume: it still refuses before writing anything.) Any other failure of `heads` is also left to `begin_epoch`, which reads the same
    /// storage and reports it with its own words. The refusal text says nothing about the phrase: the screens decide that (on a resume
    /// none was shown).
    async fn refuse_if_the_vault_was_emptied(&self, engine: &Engine<DiskStore>) -> Result<(), crate::arca_rotation::RotationFailure> {
        use crate::arca_rotation::RotationError;
        let Ok(heads) = engine.heads().await else { return Ok(()) };
        let head_lists_files = heads.tips.iter().any(|tip| manifest_lists_a_file_of(&tip.manifest.files, Class::Vault));
        if !head_lists_files {
            return Ok(());
        }
        // The scan walks the whole folder with blocking calls, so it runs off the async thread, as the engine does with its own.
        let root = self.vault.root().clone();
        let scan_root = root.clone();
        let scanned = tokio::task::spawn_blocking(move || arca_core::scan::scan_class_with(Class::Vault, &scan_root, None)).await;
        let folder_has_files = match scanned {
            Ok(Ok(scan)) => !scan.candidates.is_empty(),
            // The scan also returns `NotFound` when the root path still exists but leads nowhere (a link to a folder that is
            // not there, like an unmounted disk) or when an ancestor changes in the middle of the walk. Only a root that is
            // really gone (the lstat of the root says `NotFound`) takes the emptied-folder refusal; the others are unreadable
            // folders, as any other lstat error is.
            Ok(Err(error))
                if error.kind() == std::io::ErrorKind::NotFound
                    && matches!(std::fs::symlink_metadata(&root), Err(e) if e.kind() == std::io::ErrorKind::NotFound) =>
            {
                false
            }
            Ok(Err(error)) => return Err(RotationError::Refused(format!("{VAULT_UNREADABLE_REFUSAL}{error}")).into()),
            Err(error) => return Err(RotationError::Refused(format!("{VAULT_UNREADABLE_REFUSAL}{error}")).into()),
        };
        if folder_has_files {
            return Ok(());
        }
        Err(RotationError::Refused(VAULT_EMPTIED_REFUSAL.to_string()).into())
    }

    /// The last manifest this device accepted (the head of its arca state), for the head code the old device shows when it hands
    /// the new key over (`arca_key_swap`). Errors without the mode on or without a state.
    pub async fn arca_head_id(&self) -> Result<ObjectId, KeySwapError> {
        let failed = |error: anyhow::Error| KeySwapError::Failed(format!("{error:#}"));
        let _one_sync_at_a_time = self.sync_lock().await.map_err(failed)?;
        if load_mode(&mode_path_for(&self.manifest_path)).map_err(failed)?.is_none() {
            return Err(KeySwapError::NotInArcaMode);
        }
        self.ensure_no_pending_anchor().map_err(|why| KeySwapError::NoKey(why.to_string()))?;
        let secrets = self.load_secrets().map_err(failed)?;
        match DeviceState::load(&state_path_for(&self.manifest_path)) {
            // A head of an earlier epoch than the key being handed over would be refused by the device that takes it.
            Ok(Some(state)) if state.key_epoch != secrets.key_epoch => Err(KeySwapError::NoKey("the accepted manifest is not of this key's epoch yet: run a cycle first".into())),
            Ok(Some(state)) => Ok(ObjectId { kind: ObjectKind::Manifest, hash: state.last_accepted.0 }),
            Ok(None) => Err(KeySwapError::NoKey("this device has not accepted any manifest yet".into())),
            Err(error) => Err(failed(engine_failure(error, "reading the accepted manifest"))),
        }
    }

    /// What a swap needs before it may write anything: the mode on and a newer key epoch pending (the sign that a rotation happened).
    /// Caller holds the sync lock. Returns the mode and the secrets as they are now.
    async fn swap_precondition(&self) -> Result<(ArcaMode, crate::manifest::SyncSecrets), KeySwapError> {
        let failed = |error: anyhow::Error| KeySwapError::Failed(format!("{error:#}"));
        let Some(mode) = load_mode(&mode_path_for(&self.manifest_path)).map_err(failed)? else {
            return Err(KeySwapError::NotInArcaMode);
        };
        let secrets = self.load_secrets().map_err(failed)?;
        let (engine, _roots) = self.arca_engine_with(secrets.clone(), mode.secret_accepted, false).map_err(failed)?;
        let pending = engine.foreign_epochs().await.map_err(|e| failed(engine_failure(e, "listing the newer key epochs")))?;
        if pending.is_empty() {
            return Err(KeySwapError::NothingNewer);
        }
        Ok((mode, secrets))
    }

    /// `swap_precondition` under the sync lock, for the conversation to call before it publishes an offer.
    pub(crate) async fn arca_swap_precheck(&self) -> Result<(), KeySwapError> {
        let _one_sync_at_a_time = self.sync_lock().await.map_err(|error| KeySwapError::Failed(format!("{error:#}")))?;
        self.swap_precondition().await.map(|_| ())
    }

    /// Swaps this device's key for `vault_key` at `key_epoch` (warden ADR 0002, item 4; `arca_key_swap` is the conversation that
    /// gets the key and the person's confirmations; this method does not ask anybody anything, so nothing but that conversation
    /// should call it with a key that came over the network). `seed` is the manifest the person confirmed by the head code.
    /// Under the sync lock. **Nothing is written** unless the mode is on, a newer epoch is pending, the key is newer than this
    /// device's (another key, and a higher epoch), and `seed` is a manifest `hub` holds that `vault_key` opens **at `key_epoch`**:
    /// a head of an earlier epoch, or one the key cannot open, would leave the device refusing every manifest for good.
    ///
    /// Then the new copy is built **aside** (`arca-swap`, `build_swap_copy`), and nothing of the device changes until it is whole
    /// (P230): a failure up to there removes `arca-swap` and leaves the key, the replica, the state and the mark as they were.
    ///
    /// Only then (`put_swap_in_place`), in this order: a mark with the confirmed manifest is written (`arca_swap_pending`, removed
    /// once the key is saved), so that `rotate resume` does not finish with that key while the swap is half done; the new replica
    /// takes the place of the old one; the state is seeded with `seed`; and **last** the key and the epoch are saved together. An
    /// error there puts back what was written; a process killed there leaves the old key and the mark, and running the swap again
    /// finishes it.
    ///
    /// A history with a manifest missing is refused (`HistoryGap`, T15): the whole swap, where the ordinary cycle only leaves out
    /// what is incomplete (P218). The hub is pulled in as many rounds as the arca's per-round limit needs, up to
    /// `MAX_SWAP_PULL_ROUNDS` (`pull_to_the_end`), but only inside this call: a second call copies from nothing, and while it runs
    /// the disk holds the old copy and the new one.
    pub async fn arca_replace_key(&self, hub: &HubStore, vault_key: [u8; 32], key_epoch: u32, seed: ObjectId, now_ms: u64) -> Result<(), KeySwapError> {
        let failed = |error: anyhow::Error| KeySwapError::Failed(format!("{error:#}"));
        let _one_sync_at_a_time = self.sync_lock().await.map_err(failed)?;
        let (mode, old) = self.swap_precondition().await?;
        if vault_key == old.vault_key || key_epoch <= old.key_epoch {
            return Err(KeySwapError::NotNewer);
        }
        // The head the person confirmed has to be a manifest the hub really holds (its bytes hash to its id) and that the new key
        // opens at the new epoch: `Manifest::open` refuses another epoch, another key and garbage. Before the first write.
        if seed.kind != ObjectKind::Manifest {
            return Err(KeySwapError::HashMismatch);
        }
        let sealed = match verified_get(hub, &seed).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) | Err(StoreError::Corrupt) => return Err(KeySwapError::HashMismatch),
            Err(error) => return Err(KeySwapError::Failed(format!("reading the hub: {error:?}"))),
        };
        if Manifest::open(&EpochKeys::derive(&VaultKey::from_bytes(vault_key), key_epoch), &sealed).is_err() {
            return Err(KeySwapError::HashMismatch);
        }

        let new = crate::manifest::SyncSecrets { vault_key, key_epoch, ..old };
        let swap = swap_dir_for(&self.manifest_path);
        let done = match self.build_swap_copy(hub, &swap, &new, mode.secret_accepted, seed, now_ms).await {
            Ok(first) => self.put_swap_in_place(&swap, &new, &seed, &sealed, &first).map_err(failed),
            Err(error) => Err(error),
        };
        // The old replica still inside `swap` means it could not be moved back: then it is not removed here (the next cycle or swap
        // does it).
        if done.is_ok() || std::fs::symlink_metadata(swap.join(PREVIOUS_STORE)).is_err() {
            // Best effort: the failure that stopped the swap is the one to tell.
            let _ = clear_swap_dir(&swap);
        }
        done?;
        // The swap is done at this point, so a failure from here on is not one. P215: the head the person just confirmed takes the
        // place of the one from the pairing (an anchor of the old key is removed by the next cycle). A mark left behind is of a key
        // that is now in use: no later change can type its words at a new epoch. What the old key set aside (P218) belonged to the
        // replica that left; left there, it is of an older epoch and never becomes a tip.
        let _ = remove_if_there(&anchor_path_for(&self.manifest_path), false);
        let _ = remove_if_there(&swap_mark_path_for(&self.manifest_path), false);
        let _ = remove_if_there(&incomplete_path_for(&self.manifest_path), true);
        Ok(())
    }

    /// The new replica of a key swap, built in `swap` while the device's own stays untouched (P230): the folder as it is as the base
    /// of the next merge, then the hub, then the checks of what arrived. Returns that first manifest.
    async fn build_swap_copy(&self, hub: &HubStore, swap: &Path, new: &crate::manifest::SyncSecrets, secret_accepted: bool, seed: ObjectId, now_ms: u64) -> Result<ObjectId, KeySwapError> {
        let failed = |error: anyhow::Error| KeySwapError::Failed(format!("{error:#}"));
        let beside = self.beside_in(swap);
        clear_swap_dir(swap).map_err(failed)?;
        create_private_dir(swap).map_err(|error| failed(anyhow::Error::from(error).context(format!("creating {}", swap.display()))))?;
        let real_state = state_path_for(&self.manifest_path);
        // What the arca noted beside the real state goes along, so that a swap that goes through leaves the same notes as before.
        // What a failed one notes is thrown away with the folder. `.foreign` blocks writing, so it is copied or the swap stops;
        // `.seen` is a cache, so it is copied only when it is a plain file and a failure is ignored, as the arca does.
        copy_if_there(&beside_state(&real_state, FOREIGN), &beside_state(&state_path_for(&beside), FOREIGN)).map_err(failed)?;
        let seen = beside_state(&real_state, SEEN);
        if std::fs::symlink_metadata(&seen).is_ok_and(|meta| meta.is_file()) {
            let _ = copy_if_there(&seen, &beside_state(&state_path_for(&beside), SEEN));
        }
        let (engine, roots) = self.arca_engine_at(&beside, new.clone(), secret_accepted, false).map_err(failed)?;
        // The base of the next merge, as `arca_enable` makes it: the folder as it is, at the new epoch. The state does not exist yet,
        // so this snapshot is not judged against the old history.
        let first = match engine.snapshot(&roots, now_ms).await.map_err(|e| failed(engine_failure(e, "writing the first manifest of the new epoch")))? {
            Snapshot::Created { id, .. } => id,
            Snapshot::Unchanged { head, .. } => head,
        };
        let pulled = pull_to_the_end(&engine, hub, MAX_SWAP_PULL_ROUNDS).await.map_err(|e| failed(engine_failure(e, "pulling from the hub")))?;
        // A repeat of the whole swap copies from nothing: only the rounds above can finish a big hub.
        ensure_pulled(&pulled, false).map_err(failed)?;
        let pulled = pulled.report;
        drop(engine);
        // The head has to be in the local replica now: a state that names a manifest that never arrives refuses every cycle.
        let local = DiskStore::open(store_path_for(&beside)).map_err(|error| failed(error.into()))?;
        if !matches!(local.has(&seed).await, Ok(true)) {
            return Err(KeySwapError::Failed("the head did not reach the local replica with the pull; nothing was saved, run a cycle and try again".into()));
        }
        // Before anything of the device changes: a history with a manifest missing is refused (T15).
        let keys = EpochKeys::derive(&VaultKey::from_bytes(new.vault_key), new.key_epoch);
        let missing = missing_parents(&local, &keys).await.map_err(|error| failed(error.into()))?;
        if !missing.is_empty() {
            // Only when every missing manifest is one the hub lists and could not give whole: syncing another device does not put
            // those back. A damaged manifest that nothing misses must not take the place of the warning about a hidden one.
            let damaged: std::collections::HashSet<[u8; 32]> = pulled.corrupt.iter().chain(&pulled.unreadable).map(|id| id.hash).collect();
            if missing.iter().all(|parent| damaged.contains(parent)) {
                return Err(KeySwapError::Failed("the history is incomplete: manifests on the hub are damaged or could not be read".into()));
            }
            return Err(KeySwapError::HistoryGap);
        }
        Ok(first)
    }

    /// The path that stands for the manifest inside `swap`: the store and the state of a swap are named beside it as the real ones
    /// are beside the real manifest.
    fn beside_in(&self, swap: &Path) -> std::path::PathBuf {
        swap.join(self.manifest_path.file_name().unwrap_or_else(|| "sync_manifest.json".as_ref()))
    }

    /// The last step of a key swap, with no `.await`: the replica built in `swap` takes the place of the device's, and the state,
    /// the arca's notes, the folder record and last the key are written. **All or nothing on an error**: the files it writes are
    /// copied into `swap` first and the old replica is moved there instead of deleted, so undoing is renames, which need no space.
    /// A process killed in the middle leaves the old key and the mark, and running the swap again finishes it.
    fn put_swap_in_place(&self, swap: &Path, new: &crate::manifest::SyncSecrets, seed: &ObjectId, sealed: &[u8], first: &ObjectId) -> anyhow::Result<()> {
        let state = state_path_for(&self.manifest_path);
        let mark = swap_mark_path_for(&self.manifest_path);
        let foreign = beside_state(&state, FOREIGN);
        let folder = folder_path_for(&self.manifest_path);
        let keep = |path: &Path, name: &str| -> anyhow::Result<Kept> {
            let copy = swap.join(name);
            let was_there = copy_if_there(path, &copy)?;
            Ok((path.to_path_buf(), was_there.then_some(copy)))
        };
        let kept_mark = keep(&mark, "previous-mark")?;
        // In the order step by step they are written.
        let kept = [keep(&state, "previous-state")?, keep(&foreign, "previous-foreign")?, keep(&folder, "previous-folder")?];
        let store = store_path_for(&self.manifest_path);
        let built = self.beside_in(swap);
        let old = swap.join(PREVIOUS_STORE);
        let written = (|| -> anyhow::Result<()> {
            // The mark first (P220 9b): from the moment the new replica is in place, `rotate resume` with the other device's words
            // would otherwise save its key without the head code, should the process die before the key is saved.
            save_swap_mark(&mark, seed, sealed)?;
            match std::fs::rename(&store, &old) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).with_context(|| format!("moving {} aside", store.display())),
            }
            std::fs::rename(store_path_for(&built), &store).with_context(|| format!("putting the new copy at {}", store.display()))?;
            // Seeded with the head the person confirmed, not with what the state beside the new copy holds (the swap's own
            // snapshot): a hub that hides the head leaves the device refusing (Rollback) instead of accepting an older manifest.
            DeviceState { key_epoch: new.key_epoch, last_accepted: Hash32(seed.hash) }.save(&state).map_err(|e| engine_failure(e, "seeding the device state"))?;
            self.take_swap_notes(swap)?;
            save_folder(&folder, first)?;
            crate::manifest::save_secrets(&self.secrets_path, new)
        })();
        if written.is_err() {
            undo_swap(&store, &store_path_for(&built), &old, &kept, &kept_mark);
        }
        written
    }

    /// The arca's notes of the swap (`<state>.foreign` and `.seen`) take the place of the real ones: a newer epoch that the pull of
    /// the swap saw keeps blocking afterwards, as it did when the pull wrote beside the real state.
    fn take_swap_notes(&self, swap: &Path) -> anyhow::Result<()> {
        let real = state_path_for(&self.manifest_path);
        let built = state_path_for(&self.beside_in(swap));
        let foreign = beside_state(&real, FOREIGN);
        if !copy_if_there(&beside_state(&built, FOREIGN), &foreign)? {
            remove_if_there(&foreign, false)?;
        }
        let _ = copy_if_there(&beside_state(&built, SEEN), &beside_state(&real, SEEN));
        Ok(())
    }

    /// What every entry point does to turn the mode on (ADR 0012, step a): needs the vault key and no Send waiting for the phone,
    /// does the Pull through `warden-sync` first when the vault is paired on Arweave (so the first arca manifest is not made from a
    /// vault that is behind), and stops without turning it on if that Pull fails. Returns whether the Pull brought a new
    /// `config.toml` or login, so the caller has to reload. A vault paired only through git gets no Pull here.
    pub async fn arca_enable_after_pull(&self, pending_send: bool, sync_logins: bool, now_ms: u64) -> anyhow::Result<bool> {
        anyhow::ensure!(self.is_initialized(), "this computer has no vault key yet: set up sync or pair this computer first");
        if pending_send {
            anyhow::bail!("a Send is waiting for the phone: finish or cancel it before turning the arca mode on");
        }
        // Before the legacy Pull: a paired vault that points into the Warden folder must not have a bundle applied to it before the
        // guard (which `arca_enable_with` would only reach after the Pull) refuses it (P189).
        self.vault_root_for_roots()?;
        let mut needs_reload = false;
        if self.status()?.paired {
            let pulled = self
                .pull()
                .await
                .map_err(|e| anyhow::anyhow!("the Pull before turning the arca mode on failed, so it was not turned on: {e:#}"))?;
            needs_reload = pulled.needs_reload();
        }
        // The Send was already refused above, so the switch itself is told there is none.
        self.arca_enable_with(false, sync_logins, now_ms).await?;
        Ok(needs_reload)
    }

    /// The person accepts that the MCP logins travel (P-36, 1 and 8). Needs the mode on, keeps the rest of the switch and takes the
    /// sync lock, like `arca_set_hub`. The logins folder goes through the same guard first, so a folder that cannot be a root is
    /// refused here and nothing is recorded. From the next cycle the class is sent and applied.
    ///
    /// Before recording, the logins the group already has (the tip of the arca's store) are brought to the folder (P-37). While the
    /// class had no root the cycles moved the folder's manifest forward without writing these logins, so the first snapshot with a
    /// root would read the folder as the truth of the class and publish the missing ones as removed. The apply only creates what
    /// is missing: a login here that differs from the group's refuses the acceptance and nothing is written, so neither version is
    /// lost. Several tips (not merged yet) refuse it too: the merge is the cycle's job, and the truth is not known before it.
    pub async fn arca_accept_logins(&self) -> anyhow::Result<()> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        if crate::arca_mode::repair_mark_exists(&self.manifest_path) {
            return Err(AnchorError::BrokenRecord.into());
        }
        let path = mode_path_for(&self.manifest_path);
        let Some(mode) = load_mode(&path)? else {
            anyhow::bail!("this vault is not in arca mode: turn it on first");
        };
        anyhow::ensure!(self.oauth_dir.is_some(), "this computer has no MCP logins folder to sync");
        self.ensure_no_pending_anchor()?;
        let (engine, roots) = self.arca_engine(true, true)?;
        // P218: before the tips are read, so a leftover without its parents is neither applied nor counted as a second version.
        self.drop_incomplete_manifests(&epoch_keys(&self.load_secrets()?)).await?;
        let heads = engine.heads().await.map_err(heads_failure)?;
        match heads.tips.as_slice() {
            [] => {}
            [tip] => {
                let logins_only = Roots { vault: None, config: None, secret: roots.secret.clone() };
                if let Err(error) = engine.apply(None, &tip.id, &logins_only).await {
                    return Err(match error {
                        EngineError::LocalChanges => self.login_refusal(&tip.id, roots.secret.as_deref()).await,
                        other => engine_failure(other, "bringing the group's MCP logins to this computer"),
                    });
                }
            }
            tips => anyhow::bail!("this device has {} versions that are not merged yet: sync first, then accept the logins", tips.len()),
        }
        save_mode(&path, &ArcaMode { secret_accepted: true, ..mode })?;
        if let Some(logins) = &roots.secret {
            mark_logins_synced(logins);
        }
        Ok(())
    }

    /// The refusal of `arca_accept_logins` when a local login is in the way, naming the ones that are (P220, 8). The arca decided
    /// already; this second read only explains, so when it fails or finds no name the text stays general.
    async fn login_refusal(&self, tip: &ObjectId, dir: Option<&Path>) -> anyhow::Error {
        let names = match dir {
            Some(dir) => self.differing_logins(tip, dir).await.unwrap_or_default(),
            None => Vec::new(),
        };
        match names.as_slice() {
            [] => anyhow::anyhow!(
                "a login in this computer's MCP logins folder differs from the one the group has, so nothing was changed: \
                 move or delete the local one and accept again"
            ),
            [name] => anyhow::anyhow!(
                "this login differs from the one the group has: {name}. Nothing was changed: disconnect it in Settings, or delete \
                 its .json file from the mcp_oauth folder, and sync the MCP logins again"
            ),
            names => anyhow::anyhow!(
                "these logins differ from the ones the group has: {}. Nothing was changed: disconnect them in Settings, or delete \
                 their .json files from the mcp_oauth folder, and sync the MCP logins again",
                names.join(", ")
            ),
        }
    }

    /// The file names, without `.json`, of the logins of `tip` whose place in `dir` holds something else: not a plain file, or
    /// other contents. What cannot be looked at or read is not called different: it is left out unless its type or size tells.
    async fn differing_logins(&self, tip: &ObjectId, dir: &Path) -> anyhow::Result<Vec<String>> {
        use sha2::Digest as _;
        let store = DiskStore::open(store_path_for(&self.manifest_path))?;
        let bytes = verified_get(&store, tip).await?.context("the group's manifest is not in the local storage")?;
        let manifest = Manifest::open(&epoch_keys(&self.load_secrets()?), &bytes)?;
        let mut names = Vec::new();
        for entry in manifest.files.iter().filter(|f| f.class == Class::Secret && is_login_entry(f)) {
            let path = dir.join(&entry.path);
            let Ok(found) = std::fs::symlink_metadata(&path) else { continue };
            // The size first: only a file as small as the group's is read.
            let differs = !found.is_file()
                || found.len() != entry.size
                || std::fs::read(&path).is_ok_and(|bytes| sha2::Sha256::digest(bytes).as_slice() != entry.sha256.0);
            if differs {
                names.push(display_name(entry.path.strip_suffix(".json").unwrap_or(&entry.path)));
            }
        }
        Ok(names)
    }

    /// The person stops syncing the MCP logins (the inverse of `arca_accept_logins`). Needs the mode on and keeps the rest of the
    /// switch. From the next cycle the `secret` class has no root: the folder is neither read nor written, and the arca carries the
    /// class's entries from the tip as they are, so nothing is removed for the group. Nothing is deleted here: not the logins folder,
    /// not the arca's store, not the conflict copies, and what is already on the hub and on the other devices stays there.
    /// Already stopped is not an error.
    pub async fn arca_revoke_logins(&self) -> anyhow::Result<()> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        let path = mode_path_for(&self.manifest_path);
        let Some(mode) = load_mode(&path)? else {
            anyhow::bail!("this vault is not in arca mode: turn it on first");
        };
        if !mode.secret_accepted {
            return Ok(());
        }
        save_mode(&path, &ArcaMode { secret_accepted: false, ..mode })
    }

    /// Records which saved hub the automatic loop syncs with. Needs the mode on (it never turns it on) and keeps the rest of the
    /// switch. Takes the sync lock, like `arca_enable`, so it cannot interleave with it.
    pub async fn arca_set_hub(&self, hub_id: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!hub_id.trim().is_empty(), "the hub id is empty");
        let _one_sync_at_a_time = self.sync_lock().await?;
        let path = mode_path_for(&self.manifest_path);
        let Some(mode) = load_mode(&path)? else {
            anyhow::bail!("this vault is not in arca mode: turn it on first");
        };
        save_mode(&path, &ArcaMode { hub_id: Some(hub_id.to_string()), ..mode })
    }

    /// The manifests of a newer key epoch that stop this vault until the person decides (arca ADR 0018): another device switched the
    /// group to a new key, or someone who holds the old key forged an object to say so (the epoch in an object is not authenticated).
    /// The pull never writes such an object; it only notes it, and every snapshot, merge and apply refuses until it is acknowledged
    /// or this device is paired again. The caller shows the list to the person BEFORE `arca_acknowledge_epochs`. With the mode off
    /// there is none. Under the sync lock.
    pub async fn arca_pending_epochs(&self) -> anyhow::Result<Vec<PendingEpoch>> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        let Some(mode) = load_mode(&mode_path_for(&self.manifest_path))? else {
            return Ok(Vec::new());
        };
        let (engine, _roots) = self.arca_engine(mode.secret_accepted, false)?;
        engine.foreign_epochs().await.map_err(|e| engine_failure(e, "listing the newer key epochs"))
    }

    /// Acknowledges `seen`, the list the person was shown by `arca_pending_epochs`: each `(epoch, id)` pair, never the epoch alone
    /// (the next epoch is predictable, so acknowledging "epoch 2" would hide the real rotation, whose objects have other ids). It
    /// deletes nothing. Needs the mode on, and the sync lock.
    pub async fn arca_acknowledge_epochs(&self, seen: &[PendingEpoch]) -> anyhow::Result<()> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        let Some(mode) = load_mode(&mode_path_for(&self.manifest_path))? else {
            anyhow::bail!("this vault is not in arca mode: turn it on first");
        };
        let (engine, _roots) = self.arca_engine(mode.secret_accepted, false)?;
        engine.acknowledge_foreign(seen).await.map_err(|e| engine_failure(e, "acknowledging the newer key epochs"))
    }

    /// P215: the rotation screens ask this before making and showing the 24 words. With a pairing anchor still pending the account of
    /// the rotation would be refused anyway (`ensure_no_pending_anchor`); the person should know before any phrase is made.
    pub fn arca_rotation_pairing_check(&self) -> Result<(), crate::arca_rotation::RotationFailure> {
        use crate::arca_rotation::{Remedy, RotationFailure};
        self.ensure_no_pending_anchor().map_err(|why| RotationFailure::refused(Remedy::SyncFirst, why.to_string()))
    }

    /// The 24 words of the key this device uses (warden ADR 0007, P225), refused when they are not, or may not be, the key in use.
    ///
    /// Under the sync lock, held once for the checks and for reading the key, so no rotation or swap runs between them. It changes no
    /// key, state or vault file and creates neither the vault nor the logins folder (the lock file and the store folders can be
    /// created, and the permissions of the secrets file tightened). **What it cannot see:** a change made on another device that no cycle has
    /// brought the news of, and an epoch of another device that the person acknowledged (this device's key is then the one in use
    /// here).
    pub async fn arca_recovery_phrase(&self) -> Result<RecoveryPhrase, PhraseRefusal> {
        let failed = |error: anyhow::Error| PhraseRefusal::Failed(format!("{error:#}"));
        let lock = crate::lock::lock_path_for(&self.manifest_path);
        let _one_sync_at_a_time = crate::lock::SyncLock::acquire_with_timeout(&lock, PHRASE_LOCK_WAIT).await.map_err(failed)?;
        if load_mode(&mode_path_for(&self.manifest_path)).map_err(failed)?.is_none() {
            return Err(PhraseRefusal::NotInArcaMode);
        }
        self.ensure_no_pending_anchor().map_err(|_| PhraseRefusal::PairingPending)?;
        let secrets = self.load_secrets().map_err(failed)?;

        // A swap that stopped: its mark is of a later epoch than the key saved here. One left by a swap that finished is not (it is
        // of this epoch, or of an earlier one after another change), so the epochs are compared and nothing is opened.
        let mark = swap_mark_path_for(&self.manifest_path);
        match load_swap_mark(&mark).map(|sealed| sealed.map(|sealed| arca_core::envelope::Header::decode(&sealed).map(|(header, _)| header.key_epoch))) {
            Ok(None) => {}
            Ok(Some(Ok(epoch))) if epoch <= secrets.key_epoch => {}
            Ok(Some(Ok(_))) => return Err(PhraseRefusal::ChangedElsewhere),
            Ok(Some(Err(_))) | Err(_) => return Err(PhraseRefusal::MarkUnreadable(mark)),
        }
        // A change that published the new epoch and did not save the key (a rotation of this device, or a swap that left no mark),
        // acknowledged or not. A store that cannot be read refuses with its own cause: it is not a key change.
        if manifest_of_the_next_epoch(store_path_for(&self.manifest_path), secrets.key_epoch).await.map_err(failed)? {
            return Err(PhraseRefusal::ChangeUnfinished);
        }
        let (engine, _roots) = self.arca_engine_open(secrets.clone(), false, false).map_err(failed)?;
        let pending = engine.foreign_epochs().await.map_err(|e| failed(engine_failure(e, "listing the newer key epochs")))?;
        if !pending.is_empty() {
            return Err(PhraseRefusal::ChangedElsewhere);
        }
        VaultKey::from_bytes(secrets.vault_key).to_phrase().map_err(|_| PhraseRefusal::Failed("the words of the key could not be made".into()))
    }

    /// The copies of the losers of conflicts (the version that lost, in clear text) the arca kept in `arca-conflicts/`, for the screen.
    /// With the mode off there are none. Under the sync lock, so it never reads while a cycle is writing a copy.
    pub async fn arca_list_losers(&self) -> anyhow::Result<Vec<LoserItem>> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        let Some(mode) = load_mode(&mode_path_for(&self.manifest_path))? else {
            return Ok(Vec::new());
        };
        let (engine, roots) = self.arca_engine(mode.secret_accepted, false)?;
        let dir = conflicts_dir_for(&self.manifest_path);
        let copies = engine.list_conflict_losers(&dir, &roots).await.context("listing the copies of the conflict losers")?;
        Ok(copies.iter().map(|copy| loser_item(&dir, copy)).collect())
    }

    /// Deletes the copies whose `id` (as `arca_list_losers` gave it) is in `ids`. The ids are only looked up in a fresh list: nothing
    /// a caller sends is ever used as a path. A copy the person edited is kept (the arca refuses it). Needs the mode on.
    pub async fn arca_clear_losers(&self, ids: &[String]) -> anyhow::Result<LosersCleared> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        let Some(mode) = load_mode(&mode_path_for(&self.manifest_path))? else {
            anyhow::bail!("this vault is not in arca mode: turn it on first");
        };
        let (engine, roots) = self.arca_engine(mode.secret_accepted, false)?;
        let dir = conflicts_dir_for(&self.manifest_path);
        let listed = engine.list_conflict_losers(&dir, &roots).await.context("listing the copies of the conflict losers")?;

        // An id is only a key into what the arca lists now: the arca is handed its own copies, never a path a caller wrote.
        let mut chosen: Vec<LoserCopy> = Vec::new();
        let mut cleared = LosersCleared::default();
        for id in ids {
            match listed.iter().find(|copy| loser_id(&dir, &copy.file) == *id) {
                // The same copy asked for twice is deleted once.
                Some(copy) if chosen.iter().any(|already| already.file == copy.file) => {}
                Some(copy) => chosen.push(copy.clone()),
                None => cleared.not_removed.push((id.clone(), NotCleared::Gone)),
            }
        }
        if chosen.is_empty() {
            return Ok(cleared);
        }
        let report = engine.clear_conflict_losers(&dir, &roots, &chosen).await.context("deleting the copies of the conflict losers")?;
        Ok(finish_losers_clear(&dir, report, cleared))
    }

    /// The originals the arca could not give back after an interrupted apply (`.arca-kept-*`), for the screen. With the mode off
    /// there are none. Under the sync lock, like `arca_list_losers`.
    pub async fn arca_list_kept(&self) -> anyhow::Result<Vec<KeptItem>> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        let Some(mode) = load_mode(&mode_path_for(&self.manifest_path))? else {
            return Ok(Vec::new());
        };
        let (engine, roots) = self.arca_engine(mode.secret_accepted, false)?;
        let kept = engine.list_kept(&roots).await.map_err(|e| engine_failure(e, "listing the files the arca set aside"))?;
        Ok(kept.iter().map(|original| kept_item(&roots, original)).collect())
    }

    /// Deletes the kept files whose `id` (as `arca_list_kept` gave it) is in `ids`. Same promise as `arca_clear_losers`: an id is only
    /// looked up in a fresh list, never used as a path; a file the person edited is kept. Needs the mode on.
    pub async fn arca_clear_kept(&self, ids: &[String]) -> anyhow::Result<LosersCleared> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        let Some(mode) = load_mode(&mode_path_for(&self.manifest_path))? else {
            anyhow::bail!("this vault is not in arca mode: turn it on first");
        };
        let (engine, roots) = self.arca_engine(mode.secret_accepted, false)?;
        let listed = engine.list_kept(&roots).await.map_err(|e| engine_failure(e, "listing the files the arca set aside"))?;

        // An id is only a key into what the arca lists now: the arca is handed its own `KeptOriginal`s, never a path a caller wrote.
        let mut chosen: Vec<KeptOriginal> = Vec::new();
        let mut cleared = LosersCleared::default();
        for id in ids {
            match listed.iter().find(|original| kept_item(&roots, original).id == *id) {
                // The same file asked for twice is deleted once.
                Some(original) if chosen.iter().any(|already| already.file == original.file) => {}
                Some(original) => chosen.push(original.clone()),
                None => cleared.not_removed.push((id.clone(), NotCleared::Gone)),
            }
        }
        if chosen.is_empty() {
            return Ok(cleared);
        }
        let report = engine.clear_kept(&roots, &chosen).await.map_err(|e| engine_failure(e, "deleting the files the arca set aside"))?;
        cleared.removed = report.removed;
        cleared.not_removed.extend(report.skipped.into_iter().map(|(file, skip)| {
            let id = chosen.iter().find(|original| original.file == file).map_or_else(|| file.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned()), |original| kept_item(&roots, original).id);
            (id, not_cleared(skip))
        }));
        cleared.kept_tmp = report.kept.len();
        Ok(cleared)
    }

    /// P-25 (arca): removes the `.tmp-<16 hex>` of this device's own store that are `ORPHAN_MIN_AGE` old or older. Called by the cycle
    /// with the `sync_lock` held, which is what keeps another cycle or command of this device from writing to the store meanwhile; the
    /// age (`ORPHAN_MIN_AGE`) is what protects a `put` of another process on the same folder. A failure is a 0 (`swept_or_zero`).
    async fn sweep_store_orphans(&self) -> usize {
        let result = match DiskStore::open(store_path_for(&self.manifest_path)) {
            Ok(store) => store.sweep_orphans(ORPHAN_MIN_AGE).await,
            Err(error) => Err(error),
        };
        swept_or_zero(result)
    }

    /// The pairing anchor still to be checked, if any (P215). One of an earlier key has nothing left to say and is removed; one of a
    /// later key, or one that cannot be read, is refused.
    fn pairing_anchor(&self) -> anyhow::Result<Option<DeviceState>> {
        if crate::arca_mode::repair_mark_exists(&self.manifest_path) {
            return Err(AnchorError::BrokenRecord.into());
        }
        let key_epoch = self.load_secrets()?.key_epoch;
        let path = anchor_path_for(&self.manifest_path);
        let anchor = match crate::arca_pairing::anchor_record_status(&path) {
            crate::arca_pairing::AnchorRecordStatus::Whole(anchor) => anchor,
            crate::arca_pairing::AnchorRecordStatus::Missing => return Ok(None),
            crate::arca_pairing::AnchorRecordStatus::Broken => return Err(AnchorError::BrokenRecord.into()),
            // A read that fails now may work later: the cycle stops, but the person is not told to pair again.
            crate::arca_pairing::AnchorRecordStatus::Unreadable(error) => return Err(engine_failure(error, "reading the pairing record")),
        };
        if anchor.key_epoch > key_epoch {
            return Err(AnchorError::BrokenRecord.into());
        }
        if anchor.key_epoch < key_epoch {
            remove_if_there(&path, false)?;
            return Ok(None);
        }
        Ok(Some(anchor))
    }

    /// The anchored history is whole: it becomes this device's anti-rollback state, unless that is already past it, and the anchor
    /// goes. Both before the merge, so that a failure here leaves nothing merged.
    async fn take_the_anchor(&self, store: &DiskStore, keys: &EpochKeys, anchor: DeviceState) -> anyhow::Result<()> {
        let path = state_path_for(&self.manifest_path);
        let failed = |e| engine_failure(e, "keeping the version from the pairing");
        let past = match DeviceState::load(&path).map_err(failed)? {
            Some(state) if state.key_epoch == anchor.key_epoch => history_of(store, keys, state.last_accepted.0).await?.reached.contains(&anchor.last_accepted.0),
            _ => false,
        };
        if !past {
            anchor.save(&path).map_err(failed)?;
        }
        remove_if_there(&anchor_path_for(&self.manifest_path), false)
    }

    /// P215: moves out of the replica what is not under this device's own history (what the folder reflects and the anti-rollback
    /// head), so that a snapshot can still be taken. Call it with the `sync_lock` held and only while the anchor is pending.
    async fn keep_only_own_history(&self, keys: &EpochKeys, folder: &ObjectId) -> anyhow::Result<()> {
        let mut own = vec![folder.hash];
        if let Some(state) = DeviceState::load(&state_path_for(&self.manifest_path)).map_err(|e| engine_failure(e, "reading this device's sync state"))? {
            own.push(state.last_accepted.0);
        }
        let store = DiskStore::open(store_path_for(&self.manifest_path))?;
        set_aside_all_but(&store, &incomplete_path_for(&self.manifest_path), keys, &own).await.context("setting aside what the hub delivered")
    }

    /// `drop_incomplete` on this device's replica, with what the folder reflects and the anti-rollback head as what was accepted. Call
    /// it with the `sync_lock` held. Without a readable folder pointer nothing is moved: what was accepted cannot be told.
    async fn drop_incomplete_manifests(&self, keys: &EpochKeys) -> anyhow::Result<Vec<[u8; 32]>> {
        let Ok(folder) = load_folder(&folder_path_for(&self.manifest_path)) else { return Ok(Vec::new()) };
        let mut accepted = vec![folder.hash];
        if let Some(state) = DeviceState::load(&state_path_for(&self.manifest_path)).map_err(|e| engine_failure(e, "reading this device's sync state"))? {
            accepted.push(state.last_accepted.0);
        }
        let store = DiskStore::open(store_path_for(&self.manifest_path))?;
        drop_incomplete(&store, &incomplete_path_for(&self.manifest_path), keys, &accepted).await.context("setting the incomplete manifests aside")
    }

    /// P207 (1): removes the `.tmp-<16 hex>` of `arca-conflicts/` that are `ORPHAN_MIN_AGE` old or older. Called by the cycle with the
    /// `sync_lock` held (it must not take it again): the arca needs this sweep serialized with `list`, `clear` and the save of the
    /// copies, and all of them run under that lock. A failure is a 0 (`conflict_sweep_or_zero`).
    async fn sweep_conflict_temporaries(&self, engine: &Engine<DiskStore>, roots: &Roots) -> usize {
        let dir = conflicts_dir_for(&self.manifest_path);
        conflict_sweep_or_zero(engine.sweep_conflict_orphans(&dir, roots, ORPHAN_MIN_AGE).await)
    }

    /// One full cycle against `hub`. Refuses unless the mode is on.
    pub async fn arca_sync(&self, hub: &HubStore, now_ms: u64) -> anyhow::Result<ArcaSyncReport> {
        self.arca_sync_allowing_empty(hub, now_ms, &[]).await
    }

    /// `arca_sync`, where the person confirmed that the classes in `allow_empty` may end up with no file: for those the snapshot
    /// does not refuse an emptied class (arca#80), so the removal reaches the group (unless ANOTHER class is still emptied and not
    /// confirmed, or the accepted logins folder is missing or lacks synced logins: either ends the whole cycle before the push, P206/P209). When the tip is ahead of the folder or there are several tips no
    /// snapshot is taken before the pull (P208), so when a confirmed class was emptied the snapshot is taken after the apply, in
    /// the same cycle (P213): without it the removal would wait for a cycle that runs without the confirmation and the floor
    /// would ask again. Only the caller that asked the person passes a class here; the automatic loop never does, and the
    /// permission is for this one cycle (nothing is saved).
    pub async fn arca_sync_allowing_empty(&self, hub: &HubStore, now_ms: u64, allow_empty: &[Class]) -> anyhow::Result<ArcaSyncReport> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        if crate::arca_mode::repair_mark_exists(&self.manifest_path) {
            return Err(AnchorError::BrokenRecord.into());
        }
        let Some(mode) = load_mode(&mode_path_for(&self.manifest_path))? else {
            anyhow::bail!("this vault is not in arca mode: turn it on first");
        };
        // P230: under the lock, so anything a swap put there is what one that was killed or failed left. It may be as big as the
        // whole history. After the guard: a vault folder that is `arca-swap` itself is refused before anything is removed. Failing
        // to remove it does not stop the cycle: the next swap clears it, or says why it cannot.
        self.vault_root_for_roots()?;
        if let Err(error) = clear_swap_dir(&swap_dir_for(&self.manifest_path)) {
            tracing::warn!("removing what a key swap left behind: {error:#}");
        }
        // P215: the version confirmed at pairing. Read before anything: a record that cannot be trusted stops the cycle.
        let anchor = self.pairing_anchor()?;
        let (engine, mut roots) = self.arca_engine(mode.secret_accepted, false)?;
        let folder_path = folder_path_for(&self.manifest_path);
        let mut report = ArcaSyncReport { secret_folder_missing: mode.secret_accepted && self.oauth_dir.is_some() && roots.secret.is_none(), ..Default::default() };

        let recovered = engine.recover(&roots).await.map_err(|e| engine_failure(e, "finishing an interrupted apply"))?;
        // Two originals with the same content become one `.arca-kept-<hash>` file, and the arca lists its path once per original
        // in `Recovered.kept` (`journal.rs` `keep`): count the distinct paths it reported, not its entries.
        let mut kept_files = recovered.kept;
        kept_files.sort();
        kept_files.dedup();
        report.recovered_kept = kept_files.len();
        report.orphans_swept = self.sweep_store_orphans().await;
        report.conflict_orphans_swept = self.sweep_conflict_temporaries(&engine, &roots).await;
        let mut folder = load_folder(&folder_path)?;
        // P213: a class the person confirmed was emptied while the tip was ahead of the folder (no snapshot before the pull).
        let mut confirmed_emptied = false;
        // P218: a pull that failed, or a cycle that stopped right after one, may have left a manifest without its parents. It is
        // removed before anything reads the tips.
        let keys = epoch_keys(&self.load_secrets()?);
        // P215: a cycle held by the anchor leaves what the hub delivered in the replica. It is put away here, before the tips are
        // read, or an edit made meanwhile would not be part of any snapshot.
        if anchor.is_some() {
            self.keep_only_own_history(&keys, &folder).await?;
        }
        self.drop_incomplete_manifests(&keys).await?;

        // A snapshot builds on the tip. Only take one when the tip is what the folder reflects.
        let heads = engine.heads().await.map_err(|error| if anchor.is_some() { heads_failure_at_first_cycle(error) } else { heads_failure(error) })?;
        if !heads.rejected.is_empty() {
            anyhow::bail!("{} manifests in the local arca storage cannot be read; refusing to build on them", heads.rejected.len());
        }
        // P216: after the recovery above, which may be what puts a login back, and after `heads`, so that a newer key epoch is what
        // the cycle stops on. With no tip at all there is nothing to check against, and the folder is not marked either.
        let logins_checked = !heads.tips.is_empty();
        let mut left_out_with_the_logins = Vec::new();
        if let (true, Some(logins)) = (logins_checked, roots.secret.clone()) {
            let store = DiskStore::open(store_path_for(&self.manifest_path))?;
            match check_logins_folder(&store, &[epoch_keys(&self.load_secrets()?)], &folder, &logins).await? {
                LoginsFolder::Trusted => {}
                // Like the folder that is gone (P209): no root, and the gate below holds the cycle.
                LoginsFolder::Recreated => {
                    report.secret_folder_missing = true;
                    roots.secret = None;
                }
                // Decided here, on one reading: left to the arca's floor, a login signed in before the scan would hide that the
                // others are gone.
                LoginsFolder::Emptied if !allow_empty.contains(&Class::Secret) => {
                    report.secret_emptied = true;
                    if let Some(root) = roots.secret.take() {
                        left_out_with_the_logins = skipped_in_secret_folder(root).await;
                    }
                }
                LoginsFolder::Emptied => {}
            }
        }
        if heads.tips.len() == 1 && heads.tips[0].id == folder {
            // The arca refuses a snapshot that would leave a whole class with no entry (arca#80): a folder emptied by hand would
            // otherwise tell every device "everything was removed". The class is left out of the snapshot, the report says so, and the
            // cycle ends right after it (P206, below). Each retry drops one root, so this ends.
            let mut left_out_with_the_vault = Vec::new();
            let snapshot = loop {
                match engine.snapshot_allowing_empty(&roots, now_ms, allow_empty).await {
                    Ok(snapshot) => break snapshot,
                    Err(EngineError::ClassEmptied { class: Class::Vault, .. }) if roots.vault.is_some() => {
                        report.vault_emptied = true;
                        // The vault leaves the cycle, so the snapshot will not scan it: if every file was skipped (the only note
                        // became a symlink) the person would read "emptied" with no reason. Scan it here, only to list them.
                        if let Some(root) = roots.vault.clone() {
                            left_out_with_the_vault = skipped_in_vault_folder(root).await;
                        }
                        roots.vault = None;
                    }
                    Err(EngineError::ClassEmptied { class: Class::Secret, .. }) if roots.secret.is_some() => {
                        report.secret_emptied = true;
                        if let Some(root) = roots.secret.take() {
                            left_out_with_the_logins = skipped_in_secret_folder(root).await;
                        }
                    }
                    Err(error) => return Err(engine_failure(error, "taking a snapshot of the vault")),
                }
            };
            let (created, skipped) = match snapshot {
                Snapshot::Created { id, skipped, .. } => (Some(id), skipped),
                Snapshot::Unchanged { skipped, .. } => (None, skipped),
            };
            report.vault_skipped = skipped_vault_files(&skipped);
            report.vault_skipped.extend(left_out_with_the_vault);
            report.secret_skipped = skipped_logins(skipped);
            if let Some(id) = created {
                folder = id;
                save_folder(&folder_path, &folder)?;
                report.snapshot_created = true;
            }
        } else if !heads.tips.is_empty() {
            // P208: the tip is ahead of the folder, or there is more than one tip (a cycle stopped between the pull and the apply, or
            // between the pull and the merge), so no snapshot was taken and the arca's floor did not look at the folders. Look at
            // them here, against what the folder reflected, before anything moves. (No tip at all: nothing was ever stored, nothing to check.)
            let store = DiskStore::open(store_path_for(&self.manifest_path))?;
            let keys = epoch_keys(&self.load_secrets()?);
            for class in classes_emptied_since(&store, &keys, &folder, &roots, &heads.tips).await? {
                // The person confirmed this class: the cycle goes on with its root, and takes the snapshot after the apply (P213).
                if allow_empty.contains(&class) {
                    confirmed_emptied = true;
                    continue;
                }
                match class {
                    Class::Secret => {
                        report.secret_emptied = true;
                        if let Some(root) = roots.secret.take() {
                            left_out_with_the_logins = skipped_in_secret_folder(root).await;
                        }
                    }
                    // `config` has no root in this cycle, so `classes_emptied_since` never returns it: if it ever does, stop, never ignore it.
                    Class::Config => anyhow::bail!("the check of the emptied classes reported the config class, which this cycle does not sync"),
                    Class::Vault => {
                        report.vault_emptied = true;
                        if let Some(root) = roots.vault.take() {
                            report.vault_skipped = skipped_in_vault_folder(root).await;
                        }
                    }
                }
            }
        }

        // P214 (4): the snapshot assignment above does not erase the scan of a logins class that left the cycle as emptied.
        report.secret_skipped.extend(left_out_with_the_logins);

        // P206: a class the arca's floor left out ends the WHOLE cycle here (no pull, merge, apply or push). Pulling a new tip and
        // applying it without that class would still move `folder` to it, and the files that come back later would read as an edit of
        // the person and overwrite what another device changed. The arca's `apply` cannot do the class either: it refuses
        // (`LocalChanges`) a file that is gone from the folder. So nothing moves until the files are back or the removal is confirmed.
        // P209: a logins folder that is gone (or, P216, put back without the synced logins) is the same hole. Its class has no root, so the apply would skip the logins and still move
        // `folder`, and old files put back later would undo what another device changed. Nothing moves until the folder is back or the
        // person stops syncing the logins.
        if report.vault_emptied || report.secret_emptied || report.secret_folder_missing {
            // P216: an emptied folder stops being trusted, so one login signed in afterwards does not remove the others.
            if let (true, Some(logins)) = (report.secret_emptied, &self.oauth_dir) {
                let _ = std::fs::remove_file(logins.join(SYNCED_MARK));
            }
            report.cycle_skipped = true;
            return Ok(report);
        }
        if let (true, Some(logins)) = (logins_checked, &roots.secret) {
            mark_logins_synced(logins);
        }

        // P218: what was set aside goes back before the pull, so what was already downloaded is not asked for again.
        let store = DiskStore::open(store_path_for(&self.manifest_path))?;
        restore_incomplete(&store, &incomplete_path_for(&self.manifest_path)).await.context("bringing back the manifests that waited for their parents")?;
        // Every round in this call (P218): a pull cut at the byte or object limit leaves children without parents, and the person would be told of
        // a gap that the next round fills.
        let pulled = pull_to_the_end(&engine, hub, MAX_PULL_ROUNDS).await.map_err(|e| engine_failure(e, "pulling from the hub"))?;
        let unserved = deferred_incompleteness(&pulled)?;
        let pulled = pulled.report;
        report.pulled = pulled.copied;
        report.forged = pulled.forged.len();
        // P215: the anchored history is judged on what the pull brought, before the cleanup moves anything, and acted on before any
        // merge. A gap here stops the cycle: merging an older version with this device's files would bring back what was removed.
        let anchored = match anchor {
            Some(anchor) => {
                let history = history_of(&store, &keys, anchor.last_accepted.0).await?;
                Some((anchor, anchor_verdict(&history, anchor.last_accepted.0, &pulled)))
            }
            None => None,
        };
        // P218: what the hub delivered with a parent missing is left out, and the cycle goes on with the rest. It ends in the error
        // below only after the push, so a gap never holds back what this device has to send.
        let absent = self.drop_incomplete_manifests(&keys).await?;
        if let Some((anchor, why)) = anchored {
            if why.is_none() {
                self.take_the_anchor(&store, &keys, anchor).await?;
            }
            // A newer key is told first: it is what has to be done before anything else. Left to the merge below, it would get the
            // wording of a failed cycle (`engine_failure`), not the one for a device that cannot sync at all.
            if let Err(error @ EngineError::NeedsNewKey { .. }) = engine.heads().await {
                return Err(heads_failure_at_first_cycle(error));
            }
            if let Some(why) = why {
                return Err(why.into());
            }
        }

        // The folder has to exist (and be private) before the first merge: the arca saves the losers of config and secret conflicts
        // BEFORE it stores the merge manifest, so a refused folder stops the merge and the next cycle still sees the conflict (M-1).
        let conflicts_dir = conflicts_dir_for(&self.manifest_path);
        create_private_dir(&conflicts_dir)?;
        loop {
            let (outcome, saved) = engine.merge_with_losers(now_ms, &conflicts_dir, &roots).await.map_err(merge_failure)?;
            match outcome {
                MergeOutcome::Nothing { .. } => break,
                MergeOutcome::Merged { conflicts, tips_after, .. } => {
                    report.merges += 1;
                    report.conflicts += conflicts.len();
                    report.secret_losers_saved += saved.saved;
                    if tips_after <= 1 {
                        break;
                    }
                    if report.merges >= MAX_MERGES_PER_CYCLE {
                        anyhow::bail!("{} merges and the storage still has more than one tip", report.merges);
                    }
                }
            }
        }

        let heads = engine.heads().await?;
        let [tip] = heads.tips.as_slice() else {
            anyhow::bail!("after merging the storage has {} tips; expected one", heads.tips.len());
        };
        if tip.id != folder {
            if roots.secret.is_some() {
                // The engine skips these in `apply` (the filter in `arca_engine`); here they are only counted, never named.
                report.secret_ignored = tip.manifest.files.iter().filter(|f| f.class == Class::Secret && !is_login_entry(f)).count();
            }
            // The merges this device did not make: if it lost a config or secret conflict there, the apply below overwrites its file, so its
            // text is saved first, derived from the merge manifest (M-1 b). Idempotent: the merging device's copy has the same name.
            let derived = engine.conflicts_between(Some(&folder), &tip.id).await.context("finding the conflicts other devices settled")?;
            let saved = engine.save_conflict_losers(&derived, &conflicts_dir, &roots).await.context("keeping the losers of conflicts other devices settled")?;
            report.secret_losers_saved += saved.saved;
            let applied = engine.apply(Some(&folder), &tip.id, &roots).await.map_err(|e| engine_failure(e, "applying what other devices changed to the vault"))?;
            folder = tip.id;
            save_folder(&folder_path, &folder)?;
            report.files_changed = applied.created + applied.updated + applied.removed;
            report.entries_skipped = applied.skipped;
        }

        // P213: the person confirmed the removal of a class that was emptied while the tip was ahead of the folder. No snapshot was
        // taken before the pull, and the apply only plays folder -> tip, so without this one the removal would wait for the next cycle,
        // which runs without the confirmation and trips the arca's floor again. The tip is what the folder reflects now. If the apply
        // brought the removal of every file of ANOTHER class, the arca counts against that tip and does not refuse (nothing is left to
        // remove). What it can refuse here is a class that was not confirmed and got emptied on disk between the scan above and this
        // snapshot (a race): the cycle ends with that error and the next one takes the snapshot with its own floor (P206).
        if confirmed_emptied {
            let snapshot = engine.snapshot_allowing_empty(&roots, now_ms, allow_empty).await.map_err(|e| engine_failure(e, "taking a snapshot of the vault after applying what other devices changed"))?;
            let skipped = match snapshot {
                Snapshot::Created { id, skipped, .. } => {
                    folder = id;
                    save_folder(&folder_path, &folder)?;
                    report.snapshot_created = true;
                    skipped
                }
                Snapshot::Unchanged { skipped, .. } => skipped,
            };
            report.vault_skipped = skipped_vault_files(&skipped);
            report.secret_skipped = skipped_logins(skipped);
        }

        let pushed = engine.push(hub).await.context("pushing to the hub")?;
        ensure_complete(&pushed, "push", true)?;
        report.pushed = pushed.copied;
        if !absent.is_empty() {
            // As in the key change: "damaged" only when every absent parent is one the hub lists and could not give whole, since
            // syncing another device does not put those back.
            let damaged: HashSet<[u8; 32]> = pulled.corrupt.iter().chain(&pulled.unreadable).map(|id| id.hash).collect();
            if absent.iter().all(|parent| damaged.contains(parent)) {
                anyhow::bail!(HISTORY_DAMAGED);
            }
            anyhow::bail!(HISTORY_WITH_PARTS_MISSING);
        }
        if let Some(error) = unserved {
            return Err(error);
        }
        Ok(report)
    }

    /// One integrity round of the copy the hub holds (arca `Engine::verify`): every blob a readable manifest cites exists there
    /// and a window of them has the bytes its id says. Read-only. Refuses unless the mode is on. The window starts where the
    /// last finished round stopped (`arca_verify.json`), so repeated rounds read the whole copy.
    pub async fn arca_verify(&self, hub: &HubStore, now_ms: u64) -> anyhow::Result<ArcaVerifyReport> {
        self.arca_verify_with(hub, VERIFY_SAMPLE_BLOBS, now_ms).await
    }

    /// `arca_verify` with the window size given (the tests use a small one to see the rounds chain).
    ///
    /// The engine here is built on the **hub** as its store (`arca_engine` builds one on the local disk): `verify` only looks at the
    /// store of the engine it is called on. It needs the key to open the manifests, and no anti-rollback state (it reads, never
    /// accepts). One call does the presence of every cited blob and reads one window of them whole. The place of the next window
    /// is saved only when the round finished: a failure (hub down, token refused) leaves the state as it was.
    pub async fn arca_verify_with(&self, hub: &HubStore, sample_blobs: usize, now_ms: u64) -> anyhow::Result<ArcaVerifyReport> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        if load_mode(&mode_path_for(&self.manifest_path))?.is_none() {
            anyhow::bail!("this vault is not in arca mode: turn it on first");
        }
        let secrets = self.load_secrets()?;
        let keys = epoch_keys(&secrets);
        let engine = Engine::new(hub.clone(), keys, secrets.device_id)?;
        let state_path = verify_state_path_for(&self.manifest_path);
        let state = load_verify_state(&state_path);

        let found = engine
            .verify(VerifyMode::Sample { max_blobs: sample_blobs, offset: state.next_offset })
            .await
            .map_err(|e| engine_failure(e, "checking the copy the hub holds"))?;
        save_verify_state(&state_path, &ArcaVerifyState { next_offset: found.next_offset, last_at_ms: now_ms, last_clean: found.clean })?;

        let ids = |ids: &[ObjectId]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
        Ok(ArcaVerifyReport {
            manifests_ok: found.manifests_ok,
            rejected: ids(&found.rejected),
            referenced_blobs: found.referenced_blobs,
            missing: ids(&found.missing),
            corrupt: ids(&found.corrupt),
            unreadable: ids(&found.unreadable),
            sampled: found.sampled,
            next_offset: found.next_offset,
            clean: found.clean,
        })
    }

    /// The arca engine of this vault: storage, anti-rollback state and the vault folder as the only root, with the key this device
    /// already has for the `warden-sync` (ADR 0012: same key, separate HKDF domains) at epoch 0.
    ///
    /// The `secret` class (the MCP logins) is a root only when `secret_accepted`: the person said yes (P-36, 1 and 8). Otherwise it
    /// has no root, so the arca neither sends nor applies it, never removes a login because of it, and the logins folder is not
    /// even guarded or created.
    ///
    /// `create_logins` is true only where the person is turning the logins on (`arca_enable_with`): the logins folder is created
    /// there if it is not. In a normal cycle it is false, and a folder that is gone gives no root (P-36, 9f); the cycle then ends
    /// before the pull (P209).
    fn arca_engine(&self, secret_accepted: bool, create_logins: bool) -> anyhow::Result<(Engine<DiskStore>, Roots)> {
        let secrets = self.load_secrets()?;
        self.arca_engine_with(secrets, secret_accepted, create_logins)
    }

    /// `arca_engine` for secrets that are not (yet) the ones in the file: the key swap builds the engine of the new key before
    /// it saves the key.
    fn arca_engine_with(&self, secrets: crate::manifest::SyncSecrets, secret_accepted: bool, create_logins: bool) -> anyhow::Result<(Engine<DiskStore>, Roots)> {
        self.arca_engine_at(&self.manifest_path, secrets, secret_accepted, create_logins)
    }

    /// `arca_engine_with` with the store and the state named beside `beside` instead of the manifest: the key swap builds its new
    /// copy aside (`build_swap_copy`).
    fn arca_engine_at(&self, beside: &Path, secrets: crate::manifest::SyncSecrets, secret_accepted: bool, create_logins: bool) -> anyhow::Result<(Engine<DiskStore>, Roots)> {
        // The guard runs before the folder is created here, so a refused path (for example an existing file) gets the guard's message
        // and this function writes nothing. (`Vault::new` may have created the folder empty when the engine was built; P189.)
        self.vault_root_for_roots()?;
        std::fs::create_dir_all(self.vault.root())?;
        self.arca_engine_open_at(beside, secrets, secret_accepted, create_logins)
    }

    /// `arca_engine_with` without creating the vault folder: only the rotation needs to look at it before it exists (`arca_rotate_to`).
    fn arca_engine_open(&self, secrets: crate::manifest::SyncSecrets, secret_accepted: bool, create_logins: bool) -> anyhow::Result<(Engine<DiskStore>, Roots)> {
        self.arca_engine_open_at(&self.manifest_path, secrets, secret_accepted, create_logins)
    }

    fn arca_engine_open_at(&self, beside: &Path, secrets: crate::manifest::SyncSecrets, secret_accepted: bool, create_logins: bool) -> anyhow::Result<(Engine<DiskStore>, Roots)> {
        // First, before the logins folder and the store: a vault that is refused here must leave nothing behind.
        let vault_root = self.vault_root_for_roots()?;
        let secret_root = if secret_accepted { self.prepare_logins_root(create_logins)? } else { None };
        let store = DiskStore::open(store_path_for(beside))?;
        let keys = epoch_keys(&secrets);
        let engine = Engine::new(store, keys, secrets.device_id)?
            .with_state(state_path_for(beside))
            .with_entry_filter(Class::Secret, is_login_entry)
            .with_scan_filter(Class::Secret, is_login_file_name);
        let roots = Roots { vault: Some(vault_root), config: None, secret: secret_root };
        Ok((engine, roots))
    }

    /// The vault folder as the arca is given it. Both refusal checks below run on where the folder really leads (`resolve_for_guard`),
    /// for every vault, with or without a `..`. A vault is refused in two cases. One: it holds the sync key, the manifest, the config
    /// or the arca's store and state, which would go to the hub as files. Two: it is, holds or sits inside the logins folder or the
    /// conflicts folder, which keep clear-text files that must not go to the group as notes (a vault inside one is refused as a
    /// precaution, even where the file is outside it). This used to check only paths with a `..`; a path with no `..` that pointed
    /// there was accepted and sent those files as notes (P189).
    ///
    /// The arca refuses a `..` in a root because it compares the paths as written, and taking the `..` off the text would be wrong
    /// when a folder before it is a link (`link/..` is the parent of where the link points, not the folder that holds the link). So
    /// the path given to the arca is where it really leads when there is a `..`, and as written when there is not (a root that is
    /// itself a link keeps working, P187, item 2). A vault inside `arca-store` is not refused by these checks: it holds only
    /// encrypted files.
    fn vault_root_for_roots(&self) -> anyhow::Result<std::path::PathBuf> {
        let root = self.vault.root();
        let has_parent_dir = root.components().any(|part| part == std::path::Component::ParentDir);
        let real = resolve_for_guard(root)?;
        let (store, state) = (store_path_for(&self.manifest_path), state_path_for(&self.manifest_path));
        let swap = swap_dir_for(&self.manifest_path);
        for kept_elsewhere in [&self.secrets_path, &self.manifest_path, &self.config_path, &store, &state, &swap] {
            if resolve_for_guard(kept_elsewhere)?.starts_with(&real) {
                anyhow::bail!(
                    "the vault folder {} holds {}: it cannot be synced as the vault, because the sync key and the arca's own files would go to the hub with it; point the vault path at the folder of the notes",
                    root.display(),
                    kept_elsewhere.display()
                );
            }
        }
        let conflicts = conflicts_dir_for(&self.manifest_path);
        for folder in self.oauth_dir.iter().chain(std::iter::once(&conflicts)) {
            let folder_real = resolve_for_guard(folder).with_context(|| format!("checking the vault folder {} against {}", root.display(), folder.display()))?;
            if real.starts_with(&folder_real) || folder_real.starts_with(&real) {
                anyhow::bail!(
                    "the vault folder {} overlaps {}, where the Warden keeps clear-text files (logins, copies of conflicts) that must not go to the group as notes; point the vault path at the folder of the notes",
                    root.display(),
                    folder.display()
                );
            }
        }
        Ok(if has_parent_dir { real } else { root.clone() })
    }

    /// The `secret` root: the MCP logins folder, when the host wired one in. The arca takes every file of a root, so this refuses
    /// a folder that holds the sync key, the manifest or the config, which would send them to the hub as a class.
    /// A file that `oauth.rs` would not have carried (a name other than `[A-Za-z0-9_-]+.json`, a file in a subfolder, a link, a
    /// `.bak`) does NOT stop the cycle: `arca_engine` gives the engine `is_login_file_name` as a scan filter, so the arca leaves it
    /// out of the snapshot (never read, never sent, never removed) and the report lists it in `secret_skipped` (P-36, 4). That
    /// only holds because of the filter: loosening this guard without it would send a forgotten `.bak` to the hub.
    /// The arca's own work files (the apply journal, the files it sets aside, a half-written `.tmp-*`) keep their own reason in
    /// the arca and are not listed; a name that only looks like them, such as `.tmp-notes`, is the person's file and is.
    /// A missing folder is created empty and private only when `create` (the person is turning the logins on): the arca reads a
    /// missing root as an error, not as empty, on purpose, so in a normal cycle a missing folder means no root (`None`).
    /// Paths are compared by where they really lead (`resolve_for_guard`), not by their text, so a link or a `..` cannot hide
    /// the key (P-36, B-1). The folder itself cannot be a link, and it cannot overlap the vault, which is another class.
    fn prepare_logins_root(&self, create: bool) -> anyhow::Result<Option<std::path::PathBuf>> {
        let Some(dir) = self.oauth_dir.as_deref() else { return Ok(None) };
        if std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
            anyhow::bail!("the logins folder {} is a link; point the host at the real folder", dir.display());
        }
        let real_dir = resolve_for_guard(dir)?;
        for kept_elsewhere in [&self.secrets_path, &self.manifest_path, &self.config_path] {
            if resolve_for_guard(kept_elsewhere)?.starts_with(&real_dir) {
                anyhow::bail!("the logins folder {} holds {}: it cannot be synced as the logins class", dir.display(), kept_elsewhere.display());
            }
        }
        let real_vault = resolve_for_guard(self.vault.root())?;
        if real_vault.starts_with(&real_dir) || real_dir.starts_with(&real_vault) {
            anyhow::bail!("the logins folder {} overlaps the vault {}: the two are different classes", dir.display(), self.vault.root().display());
        }
        // The only folder that can be the logins class: `mcp_oauth` beside the manifest. A leaf folder with that fixed place cannot
        // hold `hubs.json` (tokens), the arca's storage, its state or its conflicts folder, which live next to the manifest, so no
        // list of what it must not contain has to be kept (P-36, 3).
        let expected = self.manifest_path.with_file_name("mcp_oauth");
        if resolve_for_guard(&expected)? != real_dir {
            anyhow::bail!("the logins folder {} is not the folder `mcp_oauth` next to the manifest ({}): only that one can be synced as the logins class", dir.display(), expected.display());
        }
        if !create && !dir.exists() {
            // Gone after the person accepted: no root, so the arca neither sends, applies nor removes the class. Recreating it
            // empty here would turn "folder deleted" into "every login removed" for the whole group (P-36, 9f).
            return Ok(None);
        }
        create_private_dir(dir)?;
        let mut logins = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            // Anything else (a `.bak`, a folder, a link) stays where it is: the engine's scan filter keeps it out of the snapshot.
            if is_login_file_name(&name) && entry.file_type()?.is_file() {
                logins.push(entry.path());
            }
        }
        // A login written before `FileCredentialStore` created them `0600` has the umask's mode (P-36, 9b). Only after the folder
        // passed the guards above. The folder itself is left as it is: it may be the operator's.
        for login in logins {
            close_to_owner(&login)?;
        }
        Ok(Some(dir.to_path_buf()))
    }
}



/// The largest login this device applies from another one. A real login is a few KiB; the cap stops a peer from filling the disk.
const MAX_LOGIN_BYTES: u64 = 1 << 20;

/// Whether a `secret` entry from the tip is something this device would write itself: a login name (`oauth.rs`) up to
/// `MAX_LOGIN_BYTES`. The engine skips the others in `apply` and `restore` without touching the local file of that name.
fn is_login_entry(entry: &FileEntry) -> bool {
    is_login_file_name(&entry.path) && entry.size <= MAX_LOGIN_BYTES
}

/// The files of the `secret` class the snapshot left out, for the report. The arca's work files are dropped: they are its own
/// leftovers, not something the person has to look at.
fn skipped_logins(skipped: Vec<Skipped>) -> Vec<SkippedLogin> {
    skipped
        .into_iter()
        .filter(|s| s.class == Class::Secret)
        .filter(|s| !arca_core::is_reserved_name(s.path.rsplit('/').next().unwrap_or(&s.path)))
        .filter(|s| s.path != SYNCED_MARK)
        .map(|s| SkippedLogin { path: display_name(&s.path), reason: s.reason })
        .collect()
}

/// P216: the empty file that says "trust what is missing from this logins folder as removed". It is not a login name, so the arca
/// neither sends, applies nor removes it. A folder that was deleted and put back by a sign-in does not have it. A copy of an old
/// folder that brings it along is trusted too (a known limit).
const SYNCED_MARK: &str = ".warden-synced";

/// Best effort (the next cycle tries again). `create_new`: it never writes through what is already there, and never creates the folder.
fn mark_logins_synced(dir: &Path) {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let _ = options.open(dir.join(SYNCED_MARK));
}

/// What `check_logins_folder` found (P216).
enum LoginsFolder {
    /// It has the mark, or it holds every login of the manifest it reflects (or that manifest lists none).
    Trusted,
    /// No mark, some login in it, and a login of the manifest is not.
    Recreated,
    /// No mark, no login in it, and the manifest lists some.
    Emptied,
}

/// P216: whether the logins folder `dir` can be believed about what is not in it. Without the mark the test is its content against
/// the manifest the folder reflects (`folder`), so whoever synced logins before the mark existed and still has all of them, and
/// whoever puts all the files back, goes on. A folder or a manifest that cannot be read is an error.
async fn check_logins_folder(store: &DiskStore, keys: &[EpochKeys], folder: &ObjectId, dir: &Path) -> anyhow::Result<LoginsFolder> {
    if std::fs::symlink_metadata(dir.join(SYNCED_MARK)).is_ok_and(|m| m.is_file()) {
        return Ok(LoginsFolder::Trusted);
    }
    let mut holds_a_login = false;
    for entry in std::fs::read_dir(dir).with_context(|| format!("looking at {}", dir.display()))? {
        let entry = entry?;
        holds_a_login |= is_login_file_name(&entry.file_name().to_string_lossy()) && entry.file_type()?.is_file();
    }
    let bytes = verified_get(store, folder)
        .await
        .context("reading the manifest the vault folder reflects")?
        .ok_or_else(|| anyhow::anyhow!("the manifest the vault folder reflects is not in the local storage"))?;
    let manifest = keys
        .iter()
        .find_map(|keys| Manifest::open(keys, &bytes).ok())
        .ok_or_else(|| anyhow::anyhow!("the manifest the vault folder reflects does not open with this device's keys"))?;
    let mut synced = manifest.files.iter().filter(|f| f.class == Class::Secret && is_login_entry(f)).peekable();
    if synced.peek().is_none() {
        return Ok(LoginsFolder::Trusted);
    }
    if !holds_a_login {
        return Ok(LoginsFolder::Emptied);
    }
    let missing = synced.any(|f| !std::fs::symlink_metadata(dir.join(&f.path)).is_ok_and(|m| m.is_file()));
    Ok(if missing { LoginsFolder::Recreated } else { LoginsFolder::Trusted })
}

/// The files of the `vault` class the snapshot left out, for the report. The arca's work files are dropped, as for the logins.
fn skipped_vault_files(skipped: &[Skipped]) -> Vec<SkippedVaultFile> {
    skipped
        .iter()
        .filter(|s| s.class == Class::Vault)
        .filter(|s| !arca_core::is_reserved_name(s.path.rsplit('/').next().unwrap_or(&s.path)))
        .map(|s| SkippedVaultFile { path: display_name(&s.path), reason: s.reason })
        .collect()
}

/// Whether `files` lists an entry of `class` that this device counts: the `secret` class only counts valid login entries, the
/// same rule as the count of what the folder reflected (`classes_emptied_since`).
fn manifest_lists_a_file_of(files: &[FileEntry], class: Class) -> bool {
    files.iter().any(|entry| entry.class == class && (class != Class::Secret || is_login_entry(entry)))
}

/// P208: the classes whose folder has no file left although the manifest the folder reflects (`folder`) had some. The caller decides
/// which of them the person confirmed (`allow_empty`, P213): the ones that were not hold the cycle back. The arca's floor
/// (`ClassEmptied`) only runs inside a snapshot, and a cycle whose tip is ahead of the folder takes none, so this repeats its test
/// for that cycle. It reads the manifest of the FOLDER, not the tip: a vault
/// that was empty in the folder is not emptied by anyone, and the new files of another device must still be applied to it. P214 (1):
/// a class that no tip lists any more was already emptied in the group (another device confirmed the removal), and the folder pointer
/// is only behind an apply that finished; it is not reported here, so the cycle finishes the apply and converges.
///
/// Fail-closed for the classes some tip lists: a manifest that is not in the local storage or does not open with this device's keys
/// (the apply that follows needs it too), or a folder the scan cannot read, is an error of the cycle, never "nothing emptied". A
/// class no tip lists is skipped before the scan (P214 (1)), so an unreadable folder of such a class is not seen here, and a file
/// the scan would leave out (a link) is not listed in `vault_skipped`; the apply that follows meets it as `LocalChanges` (limit
/// registered in P214). The count is wider than the arca's (it does not leave out the old names with a misleading character that the
/// arca skips), so it can refuse where the arca would not, never the contrary.
async fn classes_emptied_since(store: &DiskStore, keys: &EpochKeys, folder: &ObjectId, roots: &Roots, tips: &[Head]) -> anyhow::Result<Vec<Class>> {
    let bytes = verified_get(store, folder)
        .await
        .context("reading the manifest the vault folder reflects")?
        .ok_or_else(|| anyhow::anyhow!("the manifest the vault folder reflects is not in the local storage"))?;
    let manifest = Manifest::open(keys, &bytes).map_err(|e| anyhow::anyhow!("the manifest the vault folder reflects does not open with this device's keys ({e:?})"))?;
    let mut emptied = Vec::new();
    let classes: [(Class, Option<&std::path::PathBuf>, Option<arca_core::scan::ScanFilter>); 2] =
        [(Class::Vault, roots.vault.as_ref(), None), (Class::Secret, roots.secret.as_ref(), Some(is_login_file_name))];
    for (class, root, filter) in classes {
        let Some(root) = root else { continue };
        if !manifest_lists_a_file_of(&manifest.files, class) {
            continue;
        }
        // P214 (1): when no tip lists the class any more, the group already removed it (another device confirmed the empty class);
        // the folder pointer is only behind an apply that finished. There is nothing to warn about or ask the person: finish the
        // apply and converge.
        if !tips.iter().any(|tip| manifest_lists_a_file_of(&tip.manifest.files, class)) {
            continue;
        }
        let scan_root = root.clone();
        let scanned = tokio::task::spawn_blocking(move || arca_core::scan::scan_class_with(class, &scan_root, filter))
            .await
            .context("looking at the vault folder")?
            .with_context(|| format!("looking at {}", root.display()))?;
        if scanned.candidates.is_empty() {
            emptied.push(class);
        }
    }
    Ok(emptied)
}

/// What the arca's scan leaves out of a folder the cycle left out as "emptied". Best effort: a folder that cannot be read lists
/// nothing (the cycle already says the class is out). Blocking walk, so off the async thread.
async fn scan_skipped(class: Class, root: std::path::PathBuf, filter: Option<arca_core::scan::ScanFilter>) -> Vec<Skipped> {
    let scanned = tokio::task::spawn_blocking(move || arca_core::scan::scan_class_with(class, &root, filter)).await;
    match scanned {
        Ok(Ok(scan)) => scan.skipped,
        _ => Vec::new(),
    }
}

/// What the arca's scan leaves out of the vault folder, for the report when the vault left the cycle as "emptied".
async fn skipped_in_vault_folder(root: std::path::PathBuf) -> Vec<SkippedVaultFile> {
    skipped_vault_files(&scan_skipped(Class::Vault, root, None).await)
}

/// What the arca's scan leaves out of the logins folder, for the report when the logins left the cycle as "emptied" (P214 (4)):
/// the same `is_login_file_name` filter the snapshot scan uses, so a link and a file outside the format are both named.
async fn skipped_in_secret_folder(root: std::path::PathBuf) -> Vec<SkippedLogin> {
    skipped_logins(scan_skipped(Class::Secret, root, Some(is_login_file_name)).await)
}

// The mark (`swap_mark_path_for`) holds the id of the manifest the person confirmed by the head code, a newline, and its sealed
// bytes, the same ones the hub holds. The replica cannot answer for it: the swap replaces it.
fn save_swap_mark(path: &Path, seed: &ObjectId, sealed: &[u8]) -> anyhow::Result<()> {
    let mut content = format!("{seed}\n").into_bytes();
    content.extend_from_slice(sealed);
    write_atomic(path, &content, true).with_context(|| format!("writing {}", path.display()))
}

/// When a mark that cannot be used may be deleted: it is the only way out for a key change of this device that stopped half way.
const DELETE_THE_MARK_WHEN: &str = "If you started making a new key on this device and these are its 24 words, delete only that file and try again";

/// The sealed manifest of a swap that did not finish, if there is a mark. A mark that cannot be read, or whose bytes are not the
/// ones of its id, is an error: it cannot be told apart from the mark of the words being typed.
fn load_swap_mark(path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    let content = match std::fs::read(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => anyhow::bail!("reading the mark of a key swap, {}: {error}. {DELETE_THE_MARK_WHEN}", path.display()),
    };
    let damaged = || anyhow::anyhow!("the mark of a key swap is damaged: {}. {DELETE_THE_MARK_WHEN}", path.display());
    let end = content.iter().position(|byte| *byte == b'\n').ok_or_else(damaged)?;
    let id = std::str::from_utf8(&content[..end]).ok().and_then(|line| line.parse::<ObjectId>().ok()).ok_or_else(damaged)?;
    let sealed = content[end + 1..].to_vec();
    if ObjectId::of(id.kind, &sealed) != id {
        return Err(damaged());
    }
    Ok(Some(sealed))
}

/// The names the arca gives to what it keeps beside its state: the newer epochs it noted, and the ids of the old ones.
const FOREIGN: &str = ".foreign";
const SEEN: &str = ".seen";

fn beside_state(state: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = state.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

/// Copies `from` over `to`. `false` when there is no `from`.
fn copy_if_there(from: &Path, to: &Path) -> anyhow::Result<bool> {
    let bytes = match std::fs::read(from) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("reading {}", from.display())),
    };
    write_atomic(to, &bytes, true).with_context(|| format!("writing {}", to.display()))?;
    Ok(true)
}

/// Where the last step of a swap keeps the old replica while it can still be put back.
const PREVIOUS_STORE: &str = "previous-store";

/// A file the last step of a swap writes, and the copy of what was there before (`None`: there was nothing).
type Kept = (std::path::PathBuf, Option<std::path::PathBuf>);

/// Best effort: what cannot be put back stays as the last step left it, and running the swap again finishes it.
fn put_back((path, copy): &Kept) {
    let _ = match copy {
        Some(copy) => std::fs::rename(copy, path).map_err(anyhow::Error::from),
        None => remove_if_there(path, false),
    };
}

/// Undoes the last step of a swap in the reverse of its order, so that stopping anywhere in here leaves what a stop on the way
/// there would, which running the swap again resolves: the files, then the replicas (the new one back to `built`, the old one back
/// from `old`), and the mark last. The mark stays unless the replica is the old one again: with the new one in place it is what
/// keeps `rotate resume` from saving the other device's key without the head code (P220 9b).
fn undo_swap(store: &Path, built: &Path, old: &Path, files: &[Kept], mark: &Kept) {
    let there = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    files.iter().rev().for_each(put_back);
    if !there(built) {
        let _ = std::fs::rename(store, built);
    }
    if there(old) && std::fs::rename(old, store).is_err() {
        // The old one does not come back: the new one goes in again, so that the device has a replica.
        if there(built) {
            let _ = std::fs::rename(built, store);
        }
        return;
    }
    if there(built) {
        put_back(mark);
    }
}

/// Removes what a key swap puts at `swap` (its two replicas and its files, which is every loose file there), and the folder if
/// nothing else is left in it. A folder of another name, such as a vault someone pointed there, is left alone. A file or a link in
/// the place of the folder is removed.
fn clear_swap_dir(swap: &Path) -> anyhow::Result<()> {
    match std::fs::symlink_metadata(swap) {
        Ok(meta) if meta.is_dir() => {}
        _ => return remove_if_there(swap, false),
    }
    for entry in std::fs::read_dir(swap).with_context(|| format!("reading {}", swap.display()))? {
        let entry = entry.with_context(|| format!("reading {}", swap.display()))?;
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let name = entry.file_name();
        if !is_dir || name == "arca-store" || name == PREVIOUS_STORE {
            remove_if_there(&entry.path(), is_dir)?;
        }
    }
    let _ = std::fs::remove_dir(swap);
    Ok(())
}

/// Removes `path` (a folder when `dir`) if it is there. A link is removed as a link, never followed.
fn remove_if_there(path: &Path, dir: bool) -> anyhow::Result<()> {
    let is_link = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink());
    let removed = if dir && !is_link { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
    match removed {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("removing {}", path.display())),
    }
}

/// `Ok` from a replication with `manifests_withheld`, `byte_limit_reached` or `object_limit_reached` is not a success (arca-core `ReplicateReport`): the
/// round is incomplete. A manifest the source listed and did not hand over (arca#405) is in `missing` with no flag and also fails the
/// round (limit: a source that lists and never serves it fails every time, and only whoever runs the hub fixes that; the sync cycle
/// keeps that error for after the merge and the push, `deferred_incompleteness`). The manifests are held back when a blob could not be read, and also when the round hit the arca's byte
/// or object limit, and the limit is said first because it is what the arca asks the caller to go on from (an object counted as `unreadable`
/// can even be a manifest, which holds nothing back).
///
/// This one is for a push (and for a report that did not come from `pull_to_the_end`); a pull goes through `ensure_pulled`.
fn ensure_complete(report: &ReplicateReport, what: &str, resumes: bool) -> anyhow::Result<()> {
    ensure_round(report, what, resumes, Stop::Other)
}

/// `ensure_complete` for a pull, which also knows why the rounds ended. Whether repeating goes on from where it stopped depends on
/// the caller: `resumes` is true when the local copy is kept between tries (the sync cycle, every few minutes, while the app is open
/// and the hub answers), false in the key change, which builds its copy from nothing each time. Both already repeated the pull by itself
/// (`pull_to_the_end`, P218), so reaching this with the limit means it stopped there for one of three reasons: the rounds ran out
/// (`MAX_SWAP_PULL_ROUNDS`), a round copied nothing and read nothing new (`Stop::Stalled`), or objects are damaged. Repeating the
/// whole swap rebuilds the copy from nothing again. The next cycle goes on from the replica it kept, except when the pull is
/// `Stalled`, and except for objects not kept that only the `Engine` remembered (forged, malformed): a new cycle reads them again,
/// so rounds that ran out on more than 64 GiB of them say it goes on and may stop at the same place.
fn ensure_pulled(pulled: &Pulled, resumes: bool) -> anyhow::Result<()> {
    ensure_round(&pulled.report, "pull", resumes, pulled.stop)
}

/// A blob of the round that is corrupt, missing or could not be read: what holds every manifest back. A damaged manifest holds
/// nothing back.
fn has_damaged_blob(report: &ReplicateReport) -> bool {
    report.corrupt.iter().chain(&report.missing).chain(&report.unreadable).any(|id| id.kind == ObjectKind::Blob)
}

fn ensure_round(report: &ReplicateReport, what: &str, resumes: bool, stop: Stop) -> anyhow::Result<()> {
    if !report.manifests_withheld && !report.byte_limit_reached && !report.object_limit_reached {
        // A manifest the source listed and did not hand over (arca#405) is in `missing` with no flag: it holds nothing back, so the
        // round does not look incomplete by itself, but it is one: the key change would turn the key without seeing it, and the sync
        // cycle goes on without it and says so at its end. The cause is not known here: a race between the list and the read, or a source that
        // lists and never serves (for a push, the source is the local disk).
        let manifests = report.missing.iter().filter(|id| id.kind == ObjectKind::Manifest).count();
        if manifests > 0 {
            let then = if resumes { "the next try reads the source again (a sync cycle repeats it by itself); if every try fails the same way, the source lists it and does not serve it, and only whoever runs it can fix that" } else { "repeating the key change reads the hub again, from nothing" };
            anyhow::bail!("the {what} was incomplete: the source listed {manifests} manifest(s) it did not hand over (gone between the list and the read, or listed and never served): {then}");
        }
        return Ok(());
    }
    // A missing MANIFEST holds nothing back (the branch above names it when nothing else did), so it is not "damage" in the limit text:
    // with it alone, repeating does copy more.
    let missing = report.missing.iter().filter(|id| id.kind == ObjectKind::Blob).count();
    let (corrupt, unreadable) = (report.corrupt.len(), report.unreadable.len());
    if report.byte_limit_reached || report.object_limit_reached {
        // A damaged blob stays damaged: with one, repeating may never complete. It may also copy nothing more: a corrupt blob larger than
        // the byte limit (or corrupt blobs that add up to more) ends every round at the same place (arca#392; the test
        // `a_corrupt_blob_over_the_limit_...`). A missing object and an unreadable one do not end the round. A corrupt manifest
        // counts in the byte limit, so enough of them end every round at the same place too: that is `Stop::Stalled`, not damage
        // that holds manifests back. In the key change the limit may come from the read budget of the classification (which only
        // runs with a damaged blob), not from the size of the hub. With both limits the byte one is named.
        let limit = if report.byte_limit_reached { "byte" } else { "object" };
        let counted = corrupt + missing + unreadable > 0;
        // A push reads this device's own store, where a damaged manifest is damage too.
        let damaged = if what == "push" { counted } else { has_damaged_blob(report) };
        let then = match (damaged, resumes) {
            (true, true) if report.byte_limit_reached => "repeating it may copy nothing more (a corrupt blob larger than the round's limit ends every round at the same place), and the damaged objects counted next may keep holding the manifests back",
            (true, true) => "repeating it may copy nothing more, and the damaged objects counted next may keep holding the manifests back",
            (true, false) => "the local copy is rebuilt from nothing every time, and the damaged objects counted next may hold the manifests back",
            (false, true) if stop == Stop::Stalled => "nothing was lost, but the last round copied nothing new, so repeating it may stop at the same place (objects on the hub that are read and not kept, such as damaged or forged manifests, use up the limit): if it keeps happening, tell whoever runs the hub",
            (false, false) if stop == Stop::Stalled => "the local copy is rebuilt from nothing every time, and the last round copied nothing new, so repeating it may stop at the same place (objects on the hub that are read and not kept use up the limit)",
            (false, true) => "nothing was lost, and repeating it goes on from where it stopped (a sync cycle repeats it by itself)",
            (false, false) => "the local copy is rebuilt from nothing every time, so repeating it does not go on from where it stopped: the hub holds more than this key change can copy",
        };
        let also = if counted { format!(" (found: {corrupt} corrupt, {missing} missing and {unreadable} unreadable objects)") } else { String::new() };
        anyhow::bail!("the {what} stopped at the arca's per-round {limit} limit before it was complete: {then}{also}");
    }
    anyhow::bail!("the {what} was incomplete: {corrupt} corrupt, {missing} missing and {unreadable} unreadable objects held the manifests back");
}

/// The two ends of a cycle that left something out because a manifest it builds on did not arrive (P218).
const HISTORY_WITH_PARTS_MISSING: &str = "the hub is delivering the vault history with parts missing. The incomplete part was left out and the rest was synced. Sync the other devices with this hub; if it keeps happening, do not trust this hub, or switch to a new key from a device that is up to date (files deleted on other devices may come back).";
const HISTORY_DAMAGED: &str = "manifests on the hub are damaged or could not be read. What depends on them was left out and the rest was synced. If it keeps happening, tell whoever runs the hub, or switch to a new key from a device that is up to date (files deleted on other devices may come back).";

/// The pull of the cycle: a round in which only manifests were listed and not handed over (arca#405) holds nothing back, so its
/// error waits for the end of the cycle, after the merge and the push (P218). Any other incomplete round is an error now.
///
/// Limit: the epoch of a manifest that was not handed over is not known. If it is the first of a newer key, this cycle does not see
/// it and sends with the old key, as it already did for one that fails to be read.
fn deferred_incompleteness(pulled: &Pulled) -> anyhow::Result<Option<anyhow::Error>> {
    let report = &pulled.report;
    match ensure_pulled(pulled, true) {
        Ok(()) => Ok(None),
        Err(error) if !report.manifests_withheld && !report.byte_limit_reached && !report.object_limit_reached => Ok(Some(error)),
        Err(error) => Err(error),
    }
}

/// Why `pull_to_the_end` returned, for the text of a round cut at a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The last round was cut at a limit, copied nothing and listed no old, newer, forged or malformed id that this call had not
    /// seen (a corrupt one never counts: it is read again), with no damaged blob.
    /// Repeating may stop at the same place: corrupt manifests over the limit, more objects not kept than the arca remembers
    /// (65 536 rejected, the old history of a full `<state>.seen`), or more newer keys than it keeps pending (256).
    Stalled,
    /// Anything else: a whole pull, damage that says its own text, or rounds that ran out while still going on.
    Other,
}

/// What `pull_to_the_end` returns.
#[derive(Debug)]
struct Pulled {
    report: ReplicateReport,
    stop: Stop,
}

/// The most rounds the cycle pulls, the same bound as the key change. What it costs here: all of them run under the `sync_lock`, so
/// on a very big or a hostile hub one cycle can copy up to about 64 GiB and keep other commands waiting until they give up. Before,
/// a cycle copied about 1 GiB and the next one went on; the disk it ends up filling is the same, since the replica is kept.
const MAX_PULL_ROUNDS: usize = MAX_SWAP_PULL_ROUNDS;

/// The most rounds the key change pulls (64 GiB at the arca's default limit of 1 GiB a round, or 6.4 million objects at its limit of
/// 100 000 a round). A guess, not measured: without a bound a
/// hub that lists blobs without end would keep an interactive call running and fill the disk.
///
/// What it costs: the worst case of the key change goes from about 1 GiB to about 64 GiB of disk, and the network can be more than
/// twice that: the classification of a damaged round has a budget of its own, and unreadable objects count in none. Objects read and
/// thrown away count in the arca's limit; the write phase reads a forged or malformed one once per call (up to the 65 536 the arca
/// remembers) and a corrupt one in every round. It lasts as long as
/// the hub takes, all under the `sync_lock` (a cycle or command that waits for it gives up after the lock's own wait). A failure in
/// round N throws away what the earlier rounds copied: the swap builds its copy from nothing, so it cannot be resumed. The old copy
/// stays until the new one is whole (P230), so the disk holds both.
const MAX_SWAP_PULL_ROUNDS: usize = 64;

/// Pulls again on the same `Engine` while the round stopped at the arca's byte or object limit and still went on, at most
/// `max_rounds` rounds (and always the first one), and returns the report of the last one and why it ended (the caller still runs
/// `ensure_pulled` on it). The arca documents that repeating the `pull` on the same `Engine` goes on from where the round stopped:
/// it writes only what the destination lacks, and does not read again what it remembers it does not keep.
///
/// A round goes on if it copied something, or if it listed an object it does not keep (old or newer key, forged, malformed) that
/// no round of this call had listed: what the arca read once no longer takes the limit of the next round (P228). The second does
/// not count while a blob is damaged (the manifests stay held back, and the classification would find new ids for many rounds).
/// A round that did neither ends the loop: one more would read the same.
///
/// It also stops when a round found a missing or a corrupt BLOB (the hub lists a blob and
/// does not have it, or hands out bytes that do not match its id): either holds every manifest back, so the swap cannot finish and
/// going on would only copy up to 64 GiB before failing (a blob deleted by another device between the `list` and the `get` stops it
/// too, as it fails a one-round swap). The kind comes from the `ObjectId` in the report (`holds_the_manifests_back`). It does NOT
/// stop for a corrupt MANIFEST, which holds nothing back (`ensure_complete` accepts it when the hub fits in one round, and stopping
/// would fail a big hub that a small one finishes), nor for a MISSING manifest (arca#405), which `ensure_complete` fails at the end:
/// a transient absence (another device deleted it between the `list` and the `get`) is read again next round, but a hub that lists a
/// manifest and never serves it makes the swap copy up to 64 GiB and then fail, throwing the copy away; nor for an `unreadable`
/// object, which can be a hiccup. An `Err` of any round is returned as it came:
/// nothing is swallowed. The sync cycle uses it too (P218), so that a pull cut in the middle of the manifests does not stay cut.
///
/// `copied` and `forged` are those of every round (a forged object is listed again by each one, so it is counted once);
/// the rest is the last round's.
async fn pull_to_the_end<S: BlobStore, R: BlobStore>(engine: &Engine<S>, remote: &R, max_rounds: usize) -> Result<Pulled, EngineError> {
    let mut report = engine.pull(remote).await?;
    let mut rounds = 1;
    let mut copied = report.copied;
    let mut not_kept = HashSet::new();
    let mut forged = Vec::new();
    let mut new = note_not_kept(&report, &mut not_kept, &mut forged);
    while (report.byte_limit_reached || report.object_limit_reached)
        && (report.copied > 0 || (new && !has_damaged_blob(&report)))
        && !holds_the_manifests_back(&report)
        && rounds < max_rounds
    {
        report = engine.pull(remote).await?;
        rounds += 1;
        copied += report.copied;
        new = note_not_kept(&report, &mut not_kept, &mut forged);
    }
    let cut = report.byte_limit_reached || report.object_limit_reached;
    let stop = if cut && report.copied == 0 && !new && !has_damaged_blob(&report) { Stop::Stalled } else { Stop::Other };
    report.copied = copied;
    report.forged = forged;
    Ok(Pulled { report, stop })
}

/// Adds what a round did not keep to `not_kept`, and each forged one, once, to `forged`. `true` if any of them was not there.
fn note_not_kept(report: &ReplicateReport, not_kept: &mut HashSet<ObjectId>, forged: &mut Vec<ObjectId>) -> bool {
    let before = not_kept.len();
    for id in &report.forged {
        if not_kept.insert(*id) {
            forged.push(*id);
        }
    }
    not_kept.extend(report.malformed.iter().copied());
    not_kept.extend(report.foreign_epochs.iter().map(|foreign| foreign.id));
    not_kept.len() > before
}

/// Whether the round found damage that holds every manifest back, so that going on would only copy more before failing: a missing
/// or a corrupt BLOB. A missing or a corrupt MANIFEST holds nothing back, and `pull_to_the_end` does not stop for it. An unreadable
/// blob also holds them back (`has_damaged_blob`) and is left out here on purpose: it can be a hiccup that the next round reads.
fn holds_the_manifests_back(report: &ReplicateReport) -> bool {
    report.missing.iter().chain(&report.corrupt).any(|id| id.kind == ObjectKind::Blob)
}

/// The manifests that one in `store` opened by `keys` names, in `base_version` or `merged_from`, and that the store does not have
/// (T15). Empty is a whole history. A hub that hides a manifest in the middle leaves an old one that nothing present cites: it counts as a tip and the
/// next merge brings back what had been removed. Only presence counts. The pull never stores a manifest of another epoch, so this
/// relies on the first manifest of a new epoch naming no parent (arca `begin_epoch`): if it did, every swap would be refused.
async fn missing_parents(store: &DiskStore, keys: &EpochKeys) -> Result<Vec<[u8; 32]>, StoreError> {
    let listed = store.list(ObjectKind::Manifest).await?;
    let present: std::collections::HashSet<[u8; 32]> = listed.iter().map(|id| id.hash).collect();
    let mut missing = Vec::new();
    for id in &listed {
        let Some(bytes) = verified_get(store, id).await? else { continue };
        let Ok(manifest) = Manifest::open(keys, &bytes) else { continue };
        missing.extend(manifest.base_version.iter().chain(&manifest.merged_from).map(|parent| parent.0).filter(|parent| !present.contains(parent)));
    }
    Ok(missing)
}

/// P218: moves out of the replica, into `aside`, every manifest opened by `keys` whose history is not whole (a parent that is absent,
/// or itself moved), and returns the absent parents that caused it. Empty means nothing was moved: the history is whole, or it could
/// not be judged.
///
/// What is reached from `accepted` (the manifests this device already took) is never moved, whatever it lacks: a gap inside it was
/// accepted before. It cannot be judged, and nothing is moved, while one of `accepted` is not in the store or does not open with
/// `keys`, or while a manifest of the store is damaged: what hangs from it cannot be told. A damaged one is then refused by `heads`
/// and `merge`. An absent ancestor of an accepted one is refused by nobody: that is the limit P221 (1) in `project/PENDING.md`.
///
/// Why move and not only refuse: a hub that hides a manifest leaves its child citing nothing present, so the older one stays a tip
/// and the next merge brings back what had been removed (T15). Keeping the child in the store, unmerged, would leave a second tip,
/// which refuses the key change. To this device a manifest without its parents is one that has not been delivered yet. It waits in
/// `aside`, and `restore_incomplete` brings it back before the next pull, so that what one pull got is not asked for again.
async fn drop_incomplete(store: &DiskStore, aside: &Path, keys: &EpochKeys, accepted: &[[u8; 32]]) -> Result<Vec<[u8; 32]>, StoreError> {
    let listed = store.list(ObjectKind::Manifest).await?;
    let present: HashSet<[u8; 32]> = listed.iter().map(|id| id.hash).collect();
    let mut parents: HashMap<[u8; 32], Vec<[u8; 32]>> = HashMap::new();
    for id in &listed {
        let bytes = match verified_get(store, id).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(StoreError::Corrupt | StoreError::Unavailable(std::io::ErrorKind::InvalidData)) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let Ok(manifest) = Manifest::open(keys, &bytes) else { continue };
        parents.insert(id.hash, manifest.base_version.iter().chain(&manifest.merged_from).map(|parent| parent.0).collect());
    }
    if !accepted.iter().all(|hash| parents.contains_key(hash)) {
        return Ok(Vec::new());
    }
    let mut protected = HashSet::new();
    let mut next = accepted.to_vec();
    while let Some(hash) = next.pop() {
        if protected.insert(hash) {
            next.extend(parents.get(&hash).into_iter().flatten());
        }
    }
    // Who names each manifest, and, to start from, those that name one that is not here.
    let mut children: HashMap<[u8; 32], Vec<[u8; 32]>> = HashMap::new();
    let mut waiting = Vec::new();
    for (hash, of) in &parents {
        for parent in of {
            children.entry(*parent).or_default().push(*hash);
        }
        if of.iter().any(|parent| !present.contains(parent)) {
            waiting.push(*hash);
        }
    }
    let mut dropped: HashSet<[u8; 32]> = HashSet::new();
    while let Some(hash) = waiting.pop() {
        if !protected.contains(&hash) && dropped.insert(hash) {
            waiting.extend(children.get(&hash).into_iter().flatten());
        }
    }
    let mut absent = Vec::new();
    if dropped.is_empty() {
        return Ok(absent);
    }
    let aside = DiskStore::open(aside.to_path_buf())?;
    for hash in &dropped {
        absent.extend(parents.get(hash).into_iter().flatten().filter(|parent| !present.contains(*parent)));
        let id = ObjectId { kind: ObjectKind::Manifest, hash: *hash };
        // The copy first: a stop between the two leaves it in both, and the next cleanup moves it again.
        if let Some(bytes) = verified_get(store, &id).await? {
            aside.put(&id, &bytes).await?;
        }
        store.delete(&id).await?;
    }
    absent.sort_unstable();
    absent.dedup();
    Ok(absent)
}


/// Why the anchored history cannot be taken, or `None` when it is whole. "Damaged" only when nothing is missing for another reason:
/// the hub lists every absent one and could not give it whole.
fn anchor_verdict(history: &History, anchor: [u8; 32], pulled: &ReplicateReport) -> Option<AnchorError> {
    if history.absent.is_empty() && !history.unopened {
        return None;
    }
    let damaged: HashSet<[u8; 32]> = [&pulled.missing, &pulled.corrupt, &pulled.unreadable, &pulled.malformed].into_iter().flatten().map(|id| id.hash).collect();
    Some(if history.absent.iter().all(|hash| damaged.contains(hash)) {
        AnchorError::Damaged
    } else if history.absent.contains(&anchor) {
        AnchorError::VersionMissing
    } else {
        AnchorError::PartsMissing
    })
}

/// P215: moves out of the replica what is not under any of `own` (this device's own history), so that this cycle can still take
/// a snapshot of the folder. `restore_incomplete` brings it back before the next pull.
async fn set_aside_all_but(store: &DiskStore, aside: &Path, keys: &EpochKeys, own: &[[u8; 32]]) -> Result<(), StoreError> {
    let mut keep = HashSet::new();
    for hash in own {
        keep.extend(history_of(store, keys, *hash).await?.reached);
    }
    let aside = DiskStore::open(aside.to_path_buf())?;
    for id in store.list(ObjectKind::Manifest).await? {
        if keep.contains(&id.hash) {
            continue;
        }
        match verified_get(store, &id).await {
            Ok(Some(bytes)) => aside.put(&id, &bytes).await?,
            // Damaged: the pull brings a good copy, if the hub has one.
            Ok(None) | Err(StoreError::Corrupt | StoreError::Unavailable(std::io::ErrorKind::InvalidData)) => {}
            // Anything else may pass: nothing is deleted without its copy.
            Err(error) => return Err(error),
        }
        store.delete(&id).await?;
    }
    Ok(())
}

/// P218: puts back into the store what `drop_incomplete` set aside. What cannot be read there is thrown away: the hub delivered it once.
async fn restore_incomplete(store: &DiskStore, aside: &Path) -> Result<(), StoreError> {
    if !aside.exists() {
        return Ok(());
    }
    let aside = DiskStore::open(aside.to_path_buf())?;
    for id in aside.list(ObjectKind::Manifest).await? {
        match verified_get(&aside, &id).await {
            Ok(Some(bytes)) => store.put(&id, &bytes).await?,
            Ok(None) | Err(StoreError::Corrupt | StoreError::Unavailable(std::io::ErrorKind::InvalidData)) => {}
            Err(error) => return Err(error),
        }
        aside.delete(&id).await?;
    }
    Ok(())
}

/// An engine call that failed, as an error the person can read: `what` is what the cycle was doing.
///
/// A few failures get their own words, because the arca's are about its internals and the person has to know what to do next:
/// - `Busy`: another program holds the vault's folder or the arca's device state. Warden's own cycles never get here (the
///   `sync_lock` makes them wait), so it is something else touching the same files. Nothing was read or written; the loop tries
///   again on its next tick, so there is no retry here (it would hide that something else is at work).
/// - `StateNotSaved`: the change *was* made, only the anti-rollback record behind it was not written. Saying so keeps the
///   person from thinking work was lost, and repeating the cycle is safe.
/// - `HeadNotAccepted`: only `begin_epoch` returns it, on the first attempt. The way out is a sync, but a sync accepts the newest
///   manifest as it is, even one that the lost device forged with its token. Revoking the token only stops NEW publications: a
///   manifest already pulled stays in the store, so a person who does not recognise the change must not sync.
/// - `CleanupBlocked` (P-44): only the `recover` at the start of a cycle returns it, when the old copy of a file the arca replaced
///   cannot be checked or removed (usually a folder without write permission). The arca keeps its journal, so every cycle stops here
///   until the cause is gone, and the person is told so: before the arca kept the journal this was silent. The error carries only
///   the `kind` (never a path), so the folder is not named. The text does not say to delete the leftover by hand: if the file beside
///   it was edited, the recovery sets the old copy aside by itself and a hand would not.
/// - `FolderBlocked` (arca#523): the same `recover`, in the phase after the swap, could not even open the folder of an entry (usually a
///   folder without permission). The journal is kept and the cycle stops, as with `CleanupBlocked`; the text does not send the person
///   to look for `.arca-old-<number>`, because whether a leftover copy exists there is not known. The error carries only the `kind`.
///   The same stop with a generic text remains for the `recover` of an apply cut BEFORE the swap finished (the phase that puts the
///   folder back): there an `Io` of opening a folder is still returned as `Io`. In the phase after the swap, an `Io` that is not
///   the opening of an entry's folder (the root itself, reading the file, the journal) stays generic too. LIMIT: the error has no path,
///   and the folder that fails can be a parent without search permission, so the text cannot say which one to fix.
fn engine_failure(error: EngineError, what: &str) -> anyhow::Error {
    match error {
        EngineError::Busy => anyhow::anyhow!("{what}: another program is using this vault or Warden's sync state, so this cycle did nothing; the next one tries again"),
        EngineError::StateNotSaved => anyhow::anyhow!("{what}: the change was made, but this device's sync state could not be saved; the next cycle repeats it safely"),
        EngineError::NeedsNewKey { have, found } => anyhow::anyhow!(
            "{what}: a newer key is announced for this vault (epoch {found}; this device has {have}), so this cycle did nothing. If this device started making a new key and the change stopped half way, do not replace the key and do not acknowledge the epoch: finish it with the same 24 words (`/arca rotate resume` in the CLI; \"Resume an interrupted change…\" in the desktop). If another device of yours or one you trust changed the key, replace this device's key to get the new one (`/arca swap offer`; desktop: \"Replace this device's key with the newer one\"), and on the device that changed the key hand it over (`/arca swap grant`; desktop: \"Hand the new key to a device on the old key\"). If you do not recognise it, look at the pending epochs first and only then acknowledge them: the epoch of an object is not authenticated, so anyone who holds the old key can forge one."
        ),
        EngineError::HeadNotAccepted { class } => anyhow::anyhow!(
            "{what}: the newest manifest in this device's store lists entries of class {class:?} that this device has no folder for, and it is not the manifest this device accepted, so nothing was published. If you do not recognise a change made by another device, do not sync: revoke the lost device's token on the hub (that only stops new publications, a manifest already pulled stays in this device's store) and look at the newest manifest on the hub first. A sync accepts the newest manifest as it is, even a forged one, and the new key epoch would carry what it lists"
        ),
        EngineError::CleanupBlocked(kind) => anyhow::anyhow!(
            "{what}: a leftover copy of an old file cannot be checked or removed ({kind}), so the interrupted apply was not finished. It is in the vault folder or in the MCP logins folder: look for a file named `.arca-old-<number>` and fix the permissions of the folder that holds it (or the disk problem). Nothing was lost, and this device does not sync until it is fixed; the next cycle finishes it by itself"
        ),
        EngineError::FolderBlocked(kind) => anyhow::anyhow!(
            "{what}: a folder the interrupted apply touched cannot be opened ({kind}), so it was not finished. It is in the vault folder or in the MCP logins folder: fix the permissions of that folder (or the disk problem). Nothing was lost, and this device does not sync until it is fixed; the next cycle finishes it by itself"
        ),
        // The arca's own text ("take a snapshot first") is false here: the cycle takes a snapshot only when the tip is what the folder
        // reflects (`arca_sync` before the pull), so after an `apply` that failed here the next cycle takes none, and an edit made while
        // this one ran is NOT picked up: it stops every cycle until the person puts the file back or moves it out. The same for a link or
        // a folder where the group has a file (or the reverse) and for a file over the arca's size limit (the snapshot skips it, the apply
        // still compares it). The arca's temporary file replaced between its two steps is the one passing cause. In `recover` the error
        // can also come from the path of a folder in the journal, after earlier entries were recovered, so the text claims no state.
        // The error carries no path, so none is named. Not reproduced by a test of the cycle (no test builds this state).
        EngineError::LocalChanges => anyhow::anyhow!(
            "{what}: this step stopped because a file or folder on this computer differs from what the sync expected (a file edited or removed while the cycle ran, a very large file, or a link, a file or a folder in the place of one of another kind). The next cycle tries again; if it stops here every time, copy any edit you made to that file somewhere else first (it is lost when the file goes back), then put the file back as it was or move it out of the vault, and this device does not sync until then"
        ),
        // The arca's own text ("this needs a smaller vault on one of the devices") is right only when some device still publishes: the
        // cycle takes a snapshot only when there is one tip and it is what the folder reflects, so a device that keeps syncing (its new
        // version covers the old tip) can shrink the vault, and a later merge can take that newer version (with 3+ tips the merge takes
        // the first two by `(counter, hash)`). When every device is stuck with two tips (they pushed before pulling each other) nobody
        // snapshots and it does not clear by itself. The text says both. LIMIT, read not run: when the two versions have no common
        // ancestor (the first merge between two devices, root against root) the merge is the union, so removing a file that the stuck
        // device also has, with the same content, does not shrink it and the file comes back, which is what the parenthesis of the text
        // says (with different content the `vault` class keeps a winner plus a `.conflito-` copy, 2 entries, and removing the file does
        // shrink, so the parenthesis is the negative form and never says "only"; `secret` and `config` keep no copy in the manifest).
        // "Never merged before" is a simplification of "no common ancestor": two devices that never merged each other can still share
        // one (A merged with B, then C merged with A), and after a key rotation (`begin_epoch` publishes with no base) devices that did
        // merge could have none; that was not run. With a common ancestor (every merge after the first) the merge is three-way, so
        // removing a file of the base that the other device did not change shrinks it (an edit on the other side keeps the file), and the
        // text says "removing files on it" for that case. The arm is generic, but only the merge reaches it at this `rev`
        // (`MergedManifestTooLarge` is born in `merge_inner`, whose one caller here is `arca_sync.rs:772` through `merge_failure`); the
        // rotation test builds it by hand, and a `rev` bump that makes it reachable there would say "this cycle" with no cycle. With 3+ tips
        // the merges of the same cycle that succeeded were stored locally and advanced the state (nothing sent or applied from them).
        // The error comes from sealing the merge manifest, AFTER the losers of `config` and `secret` conflicts were saved and BEFORE
        // the manifest was stored, and the `?` leaves the cycle before the apply and the push, so it claims nothing was sent or applied,
        // never that nothing changed. "This cycle sent nothing" is literal (nothing before the `?` sends: `recover`, the snapshot and the
        // pull are local or inbound). "This step applied nothing" says the merge named in the prefix: the `recover` at the start of the
        // cycle can finish an interrupted apply before it (`arca` `engine.rs` `recover`), so "this cycle applied nothing" would not be literal. That is
        // read in the code, not reproduced by a test of the cycle. Whether pairing again or swapping
        // sides cures it was not read. The `ManifestTooLarge` of a snapshot keeps the arca's text: there removing files helps. The count over `MAX_FILES` also gets here, as `merge_failure` swaps it for this variant (only the merge: the snapshot keeps the arca's text).
        EngineError::Object(arca_core::Error::MergedManifestTooLarge) => anyhow::anyhow!(
            "{what}: two versions in the store list, together, more files (or longer paths) than one manifest can hold, so they could not be merged; this cycle sent nothing and this step applied nothing. If another device is still syncing, removing files on it can let a later cycle merge its newer version (if the two devices never merged before, removing a file the other device also has with the same content does not help); if every device shows this, none can publish a smaller version and it does not clear by itself."
        ),
        other => anyhow::Error::from(other).context(what.to_string()),
    }
}

/// What a failed `heads` says (the start of a cycle and of `arca_accept_logins`, and the cycle that checks the pairing anchor).
/// Its `NeedsNewKey` has two origins the error does not tell apart: a manifest of a newer key in this device's store (a change of
/// key started here, or a key swap, that stopped before the key was saved), or only an epoch the pull noted when another device
/// changed the key (`<state>.foreign`, the object is not stored), which is what a device left behind reads from its second cycle
/// on (a newly paired one already at its first). So the one text holds for both, and says the notice is not authenticated. Every
/// other error goes through as it was.
fn heads_failure(error: EngineError) -> anyhow::Error {
    match error {
        EngineError::NeedsNewKey { have, found } => anyhow::anyhow!(
            "a newer key is announced for this vault (epoch {found}; this device has {have}), so it cannot sync. If this device started making a new key and the change stopped half way, finish it with the same 24 words (`/arca rotate resume`; desktop: \"Resume an interrupted change…\") and do not acknowledge the epoch. If another device changed the key, replace this device's key (`/arca swap offer`; desktop: \"Replace this device's key with the newer one\"), and on the device that changed it hand it over (`/arca swap grant`; desktop: \"Hand the new key to a device on the old key\"). If you recognise neither, do not trust it: the epoch is not authenticated, so anyone with the old key can forge one."
        ),
        other => anyhow::Error::from(other),
    }
}

/// The first cycle after pairing (`arca_anchor.json` present): that device cannot have started a rotation of its own, and
/// `/arca rotate resume` is refused while the anchor is pending; the message says only what applies.
fn heads_failure_at_first_cycle(error: EngineError) -> anyhow::Error {
    match error {
        EngineError::NeedsNewKey { have, found } => anyhow::anyhow!(
            "a newer key is announced for this vault (epoch {found}; this device has {have}), so it cannot sync. If another device changed the key, replace this device's key (`/arca swap offer`; desktop: \"Replace this device's key with the newer one\"), and on the device that changed it hand it over (`/arca swap grant`; desktop: \"Hand the new key to a device on the old key\"). If you do not recognise it, do not trust it: the epoch is not authenticated, so anyone with the old key can forge one."
        ),
        other => anyhow::Error::from(other),
    }
}

/// `engine_failure` for the merge of the cycle (the one caller of `merge_with_losers`).
///
/// A merge that goes over `MAX_FILES` reaches here as `InvalidManifest("too many files")`, not as `MergedManifestTooLarge`: the arca
/// only converts the byte ceiling (`ManifestTooLarge`) when it seals the merged manifest, and `seal` checks the count first, so with
/// both caps over this is the error the person gets. The count is the likely overflow of a merge (the JSON only passes 64 MiB first
/// with paths averaging ~480 bytes, an estimate, not measured), so it reads as the same merge text (`engine_failure` has it, "more
/// files (or longer paths)"). The swap lives here and not in `engine_failure` because the snapshot and the rotation also return
/// this error, and there the arca's text is true (the person can remove files). It matches the arca's text at the pinned `rev`: the
/// test makes the error with the arca's own `validate`, so a bump that changes the text breaks it.
fn merge_failure(error: EngineError) -> anyhow::Error {
    let error = match error {
        EngineError::Object(arca_core::Error::InvalidManifest("too many files")) => EngineError::Object(arca_core::Error::MergedManifestTooLarge),
        other => other,
    };
    engine_failure(error, "merging, and keeping the losers of config and secret conflicts")
}

/// The sync lock could not be taken (another Warden process kept it for the whole wait): nothing was written, and closing that
/// program and trying again is what resolves it.
fn lock_refusal(error: anyhow::Error) -> crate::arca_rotation::RotationFailure {
    crate::arca_rotation::RotationFailure::refused(crate::arca_rotation::Remedy::Busy, format!("{error:#}"))
}

/// The vault could not be opened before `begin_epoch` (the mode file, the secrets, the logins folder, the store): nothing was
/// written, and neither another key nor closing a program cures it.
fn open_refusal(error: anyhow::Error) -> crate::arca_rotation::RotationFailure {
    crate::arca_rotation::RotationFailure::refused(crate::arca_rotation::Remedy::NeedsRepair, format!("{error:#}"))
}

/// How a `begin_epoch` error reaches the person. Only the errors `begin_epoch` returns **before it publishes a manifest of the new
/// epoch** are refusals (read in `Engine::begin_epoch` and `build_snapshot`, arca-core `499628b`, still true at `c8e0941`; its tests prove the store is
/// unchanged for `KeyNotRotated`, `EpochOverflow`, `Diverged`, `Interrupted`, `Rollback` and `NeedsNewKey`, the rest is by reading the
/// code); any other one (a store error, `StateNotSaved`) may come after the new manifest went out, so it stays `Failed`, which tells
/// the person to resume with the same 24 words. Do not widen the refusal list without that proof: a wrong "nothing was changed"
/// makes the person throw away a key that was already published.
///
/// `first_attempt` is whether no manifest of the new epoch is in the store yet (`no_manifest_of_the_next_epoch`, read from the headers,
/// and `false` at any doubt: a stop is the harmless reading). On a first attempt `begin_epoch`
/// takes the old head as the base of the floor `ClassEmptied` and of the entries of the classes this device has no folder for, which
/// it re-encrypts (arca#198). What it can then return, with the manifest written last in every case:
/// - `HeadNotAccepted`: before `build_snapshot` runs. Only born on a first attempt.
/// - `Integrity`, `MissingObject`, `Store(Corrupt)`: reading a blob of an entry it re-encrypts, first in `verify_carried` (before any
///   write) and again in `reseal_carried`, after the blobs of the folders and before the manifest. Nothing reads a blob on a resume
///   (it carries nothing), so these are refusals only when `first_attempt`. A blob that passes `verify_carried` and then goes missing
///   or is spoiled before `reseal_carried` (rare) is also a refusal, but the blobs of the folders and the carried ones already
///   re-sealed stay in the store with no manifest to cite them (inert).
/// - `ClassEmptied`: since arca#208 (`c8e0941`) the floor is decided on the first pass over the candidates, before any blob of theirs
///   is sent, so a first attempt that is refused here wrote nothing. The exception is the second floor (a file that vanishes
///   between the two passes), which can leave blobs that no manifest cites (inert: a retry seals others, since the nonce is random),
///   never a manifest. The re-seal of the carried entries can also leave such blobs when it fails (see the previous item).
///
/// Each refusal carries the `Remedy` that resolves it, because a new key cures only the first (`KeyNotRotated`): the others are
/// about the folder, the storage or the arca's files, and the same trouble meets the next key too. `ClassEmptied` is a refusal with
/// no remedy on a first attempt (nothing was published: put the files of the class back and try again), and a **stop** on a resume:
/// a manifest of the new epoch is already published, so a new key would meet that epoch (`NewerEpoch`); the way out is the same
/// phrase, files back.
fn rotation_error_of(error: EngineError, first_attempt: bool) -> crate::arca_rotation::RotationFailure {
    use crate::arca_rotation::{Remedy, RotationError, RotationFailure};
    if matches!(error, EngineError::NeedsNewKey { .. }) {
        return RotationError::NewerEpoch.into();
    }
    if let (true, EngineError::ClassEmptied { class, had }) = (first_attempt, &error) {
        return RotationError::Refused(class_emptied_refusal(*class, *had)).into();
    }
    let (wrote_nothing, remedy) = match &error {
        EngineError::Object(arca_core::Error::KeyNotRotated) => (true, Some(Remedy::SameKey)),
        EngineError::Object(arca_core::Error::EpochOverflow) | EngineError::CorruptJournal | EngineError::CorruptState => (true, Some(Remedy::NeedsRepair)),
        // An unreadable manifest is not joined by a sync: the cycle refuses to build on it ("cannot be read; refusing to build on
        // them") and `merge` too. Only diverging tips are.
        EngineError::Diverged { rejected, .. } if *rejected > 0 => (true, Some(Remedy::NeedsRepair)),
        EngineError::Diverged { .. } | EngineError::Interrupted | EngineError::IncompleteApply | EngineError::HeadNotAccepted { .. } => (true, Some(Remedy::SyncFirst)),
        // A blob the rotation would re-encrypt is not what its manifest says, or is not there (damaged local storage), or the sizes the
        // manifest declares for those entries are over the ceiling `verify_carried` allows (`Integrity` as well, before any blob is read:
        // a manifest that lies, not a damaged disk). Either way a new key meets the same entries.
        EngineError::Integrity | EngineError::MissingObject | EngineError::Store(StoreError::Corrupt) if first_attempt => (true, Some(Remedy::NeedsRepair)),
        EngineError::Rollback => (true, Some(Remedy::StorageChanged)),
        EngineError::Busy => (true, Some(Remedy::Busy)),
        // `check_disjoint` is the first thing `begin_epoch` does (arca-core `engine.rs`), before the state lock, the disk or the network:
        // this call wrote nothing. On a resume an earlier attempt may have published the new epoch (the folder was edited in between),
        // so there it stays a stop (`Failed`, which the screens answer with "resume with the same 24 words"), with the remedy kept.
        EngineError::OverlappingRoots { .. } | EngineError::ParentDirInRoot { .. } => (first_attempt, Some(Remedy::NeedsRepair)),
        EngineError::ClassEmptied { .. } => (false, Some(Remedy::ClassEmptied)),
        _ => (false, None),
    };
    // `engine_failure` says "this cycle did nothing; the next one tries again" for `Busy`: true for the sync loop, false here, where
    // one call by the person is all there is and nobody tries again.
    let text = if matches!(error, EngineError::Busy) {
        "starting the new key epoch: another operation is using the vault's folder or the sync state".to_string()
    } else {
        format!("{:#}", engine_failure(error, "starting the new key epoch"))
    };
    match (wrote_nothing, remedy) {
        (true, Some(remedy)) => RotationFailure::refused(remedy, text),
        (_, remedy) => RotationFailure::stopped(remedy, text),
    }
}

/// A stop (`Failed`) of an attempt that published nothing is a refusal with `Remedy::NothingToResume` (warden ADR 0004): the text
/// keeps the real cause, and the way out is a new key, not a resume. Anything else (a refusal, `NewerEpoch`, a stop after a manifest
/// is out) is returned as it came.
fn a_stop_that_published_nothing_is_a_refusal(failure: crate::arca_rotation::RotationFailure, nothing_published: bool) -> crate::arca_rotation::RotationFailure {
    use crate::arca_rotation::{Remedy, RotationError, RotationFailure};
    if nothing_published {
        if let RotationError::Failed(why) = &failure.error {
            return RotationFailure::refused(Remedy::NothingToResume, why);
        }
    }
    failure
}

/// Whether the arca's local store holds no manifest of the epoch after `current_epoch`: the rotation has not published anything yet
/// (a first attempt). Read from the clear header of every manifest, so it holds whatever key made it and whether or not the person
/// acknowledged that epoch (`heads` would step over an acknowledged one and read a resume as a first attempt).
///
/// Any doubt answers `false` (a manifest that cannot be listed, read or decoded, no next epoch to publish): `false` makes the error a
/// stop (`Failed`: resume with the same 24 words), the reading that cannot make anyone throw away a key that was already published.
async fn no_manifest_of_the_next_epoch(store_path: std::path::PathBuf, current_epoch: u32) -> bool {
    matches!(manifest_of_the_next_epoch(store_path, current_epoch).await, Ok(false))
}

/// Whether the store holds a manifest of the epoch after `current_epoch`; an error when it cannot be told.
async fn manifest_of_the_next_epoch(store_path: std::path::PathBuf, current_epoch: u32) -> anyhow::Result<bool> {
    let next_epoch = current_epoch.checked_add(1).context("there is no key epoch after this one")?;
    let store = DiskStore::open(store_path)?;
    for id in store.list(ObjectKind::Manifest).await? {
        let bytes = store.get(&id).await?.context("a listed manifest is not in the local store")?;
        let (header, _) = arca_core::envelope::Header::decode(&bytes).map_err(|_| anyhow::anyhow!("a manifest in the local store is damaged"))?;
        if header.key_epoch == next_epoch {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The refusal of a first attempt whose folder of `class` has no file the snapshot would list while the head lists `had` entries of
/// it (`ClassEmptied`): publishing would send an empty class to every device. Nothing about the phrase or the key: nothing was
/// published, and each screen says what to do with the phrase it showed. No path and no name of a file.
///
/// Up to arca-core `499628b` the arca's floor came after the blobs of the other folders were sent, so blobs of the vault folder could
/// already be in the local store with no manifest citing them, and the next sync could send them to the hub: the text says so.
/// Since arca#208 (`c8e0941`) the floor comes before any blob of the candidates, so that sentence only holds for the second floor
/// (a file that vanishes between the engine's two passes). The text was kept as it is (decision of 2026-11-28: nothing the person
/// reads changes); it is the careful side of a rare case.
///
/// For the logins class the file that unlocks the floor has to be one the arca counts (`is_login_entry`: a login name,
/// `[A-Za-z0-9_-]+.json`, up to `MAX_LOGIN_BYTES`).
fn class_emptied_refusal(class: Class, had: usize) -> String {
    let unlocking_file = if class == Class::Secret { "a file with a valid login name (letters, digits, `_` or `-`, then `.json`)" } else { "any one file" };
    format!(
        "starting the new key epoch: the folder of class {class:?} has no file that this device would publish, but the newest manifest in this device's store lists {had} entries of that class, so no new key epoch was published. \
         Files of the vault folder may already be in this device's local store (no manifest cites them), and the next sync may send them to the hub. \
         First check that the disk or mount point the folder lives on is mounted. \
         If this device pulled changes that it has not applied yet, sync first. \
         Otherwise put back ALL the {class:?} files that you did not mean to delete, only files that were there before (for example from the trash) and NEVER an old backup as a whole, because files deleted on purpose would come back and be published to every device. \
         If you emptied it on purpose: put {unlocking_file} in that folder, change the key, and only then delete it and sync"
    )
}

/// The manifest the vault folder reflects. A missing or unreadable file with the mode on is an error: guessing would bring back
/// the deletion described in the module docs.
fn load_folder(path: &Path) -> anyhow::Result<ObjectId> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    text.trim().parse::<ObjectId>().map_err(|err| anyhow::anyhow!("{} is not a manifest id ({err:?})", path.display()))
}

fn save_folder(path: &Path, id: &ObjectId) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    write_atomic(path, id.to_string().as_bytes(), true)
}

/// A character that makes a file name read as something it is not, or hides in it (P-42b in the arca): the bidi controls (a name
/// ending in `.exe` shown as `.pdf`), the invisible ones and the tags (invisible ASCII). This list is wider than the one the arca
/// refuses (`is_spoofing_format_char`, arca-core `manifest.rs`): the arca accepts U+00AD, U+2028, U+2029, U+3164, U+FFA0,
/// U+FFF9..=U+FFFB and the tags even in a new name, and still reads a name written before its rule, so the screen and the CLI have to
/// show all of these without being fooled. Do not "align" it to the arca's: the extras are only about display. LRM, RLM, ALM, ZWJ and
/// ZWNJ are not here: they appear in legitimate Hebrew, Arabic, Persian and emoji names (the arca keeps accepting them). The tags are
/// shown too, so an England, Scotland or Wales flag emoji (which uses them) shows as escapes: accepted, it is only the display. Not
/// covered, on purpose or not yet decided: U+E0100..=U+E01EF (variation selectors), U+034F, U+17B4/17B5, U+180B..=U+180F, lookalike
/// spaces.
fn is_misleading_char(c: char) -> bool {
    matches!(
        c,
        '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200B}'
            | '\u{2060}'..='\u{2064}'
            | '\u{206A}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{00AD}'
            | '\u{115F}'..='\u{1160}'
            | '\u{3164}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// A file name as the person sees it: each misleading character, and each control character (the CLI prints to a terminal, where an
/// `ESC` in a name is an instruction), shown as `<U+XXXX>`. It is for display only: it is not a key, so a copy's `id` keeps the real
/// name (it goes back to `arca_clear_losers` and has to match the disk). A name that already contains a literal `<U+202E>` looks the
/// same as an escaped one (accepted limit).
fn display_name(name: &str) -> String {
    use std::fmt::Write;
    let mut shown = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_control() || is_misleading_char(c) {
            let _ = write!(shown, "<U+{:04X}>", c as u32);
        } else {
            shown.push(c);
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;
    // (`Capabilities` and `PathBuf` are imported further down, in this same module.)
    use std::sync::atomic::{AtomicUsize, Ordering};

    // ---------- `undo_swap` (P230) ----------

    /// `store` holds the new replica (moved in) and `old` the one it replaced; the mark was written by this swap (there was none).
    fn half_swapped(name: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf, Kept) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let base = std::env::temp_dir().join(format!(
            "warden-sync-undo-swap-{name}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let (store, built, old) = (base.join("store"), base.join("built"), base.join("old"));
        for (dir, content) in [(&store, "new"), (&old, "old")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("which"), content).unwrap();
        }
        let mark = base.join("mark");
        std::fs::write(&mark, "mark").unwrap();
        (store, built, old, (mark, None))
    }

    fn which(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("which")).unwrap_or_default()
    }

    #[test]
    fn undoing_a_swap_puts_the_old_replica_back_and_takes_the_mark_out() {
        let (store, built, old, mark) = half_swapped("back");

        undo_swap(&store, &built, &old, &[], &mark);

        assert_eq!((which(&store), which(&built)), ("old".to_string(), "new".to_string()));
        assert!(!mark.0.exists());
    }

    #[test]
    fn an_undo_that_cannot_bring_the_old_replica_back_keeps_the_mark() {
        let (store, built, old, mark) = half_swapped("stuck");
        // Something already where the new replica was built reads as "never moved in", and the old one cannot take the place of a
        // folder with content.
        std::fs::write(&built, "in the way").unwrap();

        undo_swap(&store, &built, &old, &[], &mark);

        assert_eq!(which(&store), "new");
        assert!(mark.0.exists(), "the new replica is in place, so its mark stays");
    }

    #[test]
    fn an_undo_that_cannot_move_the_new_replica_out_keeps_the_mark() {
        let (store, built, old, mark) = half_swapped("no-way-out");
        // The folder it would go back to is gone, so the rename fails.
        let built = built.join("gone").join("built");

        undo_swap(&store, &built, &old, &[], &mark);

        assert_eq!(which(&store), "new");
        assert!(mark.0.exists(), "the new replica is in place, so its mark stays");
    }

    fn said(error: EngineError, what: &str) -> String {
        format!("{:#}", engine_failure(error, what))
    }

    #[test]
    fn a_secret_entry_that_is_not_a_login_does_not_count_as_a_file_of_the_secret_class() {
        let entry = |class: Class, path: &str| FileEntry {
            path: path.to_string(),
            class,
            blob: Hash32([0xAA; 32]),
            size: 1,
            sha256: Hash32([0xBB; 32]),
        };
        let files = vec![entry(Class::Vault, "note.md"), entry(Class::Secret, "notes.txt")];
        assert!(manifest_lists_a_file_of(&files, Class::Vault));
        assert!(!manifest_lists_a_file_of(&files, Class::Secret), "a non-login in secret is ignored by the cycle");
        assert!(manifest_lists_a_file_of(&[entry(Class::Secret, "github.json")], Class::Secret));
    }

    // ---------- `anchor_verdict` (P215) ----------

    #[test]
    fn the_anchor_verdict_tells_the_four_cases_apart() {
        const ANCHOR: [u8; 32] = [1; 32];
        const UNDER: [u8; 32] = [2; 32];
        const OTHER: [u8; 32] = [3; 32];
        let id = |hash| ObjectId { kind: ObjectKind::Manifest, hash };
        let history = |absent: &[[u8; 32]], unopened| History { reached: HashSet::new(), absent: absent.to_vec(), unopened };
        let nothing = ReplicateReport::default();
        let under = vec![id(UNDER)];
        let cases = [
            ("whole", history(&[], false), nothing.clone(), None),
            ("one does not open", history(&[], true), nothing.clone(), Some(AnchorError::Damaged)),
            ("the anchor is absent", history(&[ANCHOR], false), nothing.clone(), Some(AnchorError::VersionMissing)),
            ("one under it is absent", history(&[UNDER], false), nothing.clone(), Some(AnchorError::PartsMissing)),
            ("listed and not served", history(&[UNDER], false), ReplicateReport { missing: under.clone(), ..nothing.clone() }, Some(AnchorError::Damaged)),
            ("served with other bytes", history(&[UNDER], false), ReplicateReport { corrupt: under.clone(), ..nothing.clone() }, Some(AnchorError::Damaged)),
            ("could not be read", history(&[UNDER], false), ReplicateReport { unreadable: under.clone(), ..nothing.clone() }, Some(AnchorError::Damaged)),
            ("not an envelope", history(&[UNDER], false), ReplicateReport { malformed: under.clone(), ..nothing.clone() }, Some(AnchorError::Damaged)),
            ("one damaged, another absent", history(&[UNDER, OTHER], false), ReplicateReport { corrupt: under, ..nothing.clone() }, Some(AnchorError::PartsMissing)),
            ("the anchor itself is damaged", history(&[ANCHOR], false), ReplicateReport { corrupt: vec![id(ANCHOR)], ..nothing }, Some(AnchorError::Damaged)),
        ];

        let wrong: Vec<String> = cases
            .into_iter()
            .filter_map(|(name, history, pulled, expected)| {
                let got = anchor_verdict(&history, ANCHOR, &pulled);
                (got != expected).then(|| format!("{name}: {got:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// P220 (9): `heads` fails with `NeedsNewKey` both when this device stopped its own change of key half way and when it only noted
    /// that another device changed the key, so one text serves both. The whole text is fixed here.
    #[test]
    fn heads_failure_says_the_way_out_of_a_newer_key() {
        assert_eq!(
            format!("{:#}", heads_failure(EngineError::NeedsNewKey { have: 1, found: 2 })),
            "a newer key is announced for this vault (epoch 2; this device has 1), so it cannot sync. If this device started making a new key and the change stopped half way, finish it with the same 24 words (`/arca rotate resume`; desktop: \"Resume an interrupted change…\") and do not acknowledge the epoch. If another device changed the key, replace this device's key (`/arca swap offer`; desktop: \"Replace this device's key with the newer one\"), and on the device that changed it hand it over (`/arca swap grant`; desktop: \"Hand the new key to a device on the old key\"). If you recognise neither, do not trust it: the epoch is not authenticated, so anyone with the old key can forge one."
        );
    }

    #[test]
    fn heads_failure_leaves_every_other_error_as_it_was() {
        assert_eq!(format!("{:#}", heads_failure(EngineError::Busy)), EngineError::Busy.to_string());
    }

    // ---------- `missing_parents` (T15) ----------

    /// Seals a manifest with these parents at `epoch`, puts it in `store` when `keep`, and returns its hash.
    async fn sealed_child(store: &DiskStore, epoch: u32, base: Option<Hash32>, merged: &[Hash32], counter: u64, keep: bool) -> Hash32 {
        let manifest = Manifest {
            format_version: arca_core::FORMAT_VERSION as u16,
            key_epoch: epoch,
            base_version: base,
            merged_from: merged.to_vec(),
            counter,
            device: "d".to_string(),
            created_at: 0,
            files: vec![],
        };
        let sealed = manifest.seal(&EpochKeys::derive(&VaultKey::from_bytes([3u8; 32]), epoch)).unwrap();
        if keep {
            store.put(&sealed.id, &sealed.bytes).await.unwrap();
        }
        Hash32(sealed.id.hash)
    }

    async fn gap_of(store: &DiskStore) -> bool {
        !missing_parents(store, &EpochKeys::derive(&VaultKey::from_bytes([3u8; 32]), 1)).await.unwrap().is_empty()
    }

    fn gap_store(name: &str) -> DiskStore {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("warden-history-gap-{name}-{}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        DiskStore::open(dir).unwrap()
    }

    // ---------- `history_of` and `set_aside_all_but` (P215) ----------

    #[tokio::test]
    async fn a_manifest_that_is_there_and_does_not_open_counts_against_the_history() {
        let keys = EpochKeys::derive(&VaultKey::from_bytes([3u8; 32]), 1);
        let dir = scratch_dir("history-unopened");
        let store = DiskStore::open(dir.clone()).unwrap();
        // Sealed at another epoch: it is there, its hash is right and these keys do not open it.
        let foreign = sealed_child(&store, 2, None, &[], 1, true).await;
        let child = sealed_child(&store, 1, Some(foreign), &[], 2, true).await;

        let history = history_of(&store, &keys, child.0).await.unwrap();
        assert!(history.unopened && history.absent.is_empty(), "does not open");

        std::fs::write(dir.join(ObjectId { kind: ObjectKind::Manifest, hash: child.0 }.to_string()), b"other bytes").unwrap();
        let history = history_of(&store, &keys, child.0).await.unwrap();
        assert!(history.unopened && history.absent.is_empty(), "other bytes than the id says");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn setting_aside_deletes_only_what_it_copied_or_found_damaged() {
        use std::os::unix::fs::PermissionsExt;
        let keys = EpochKeys::derive(&VaultKey::from_bytes([3u8; 32]), 1);
        let dir = scratch_dir("set-aside");
        let aside = dir.join("aside");
        let store = DiskStore::open(dir.join("store")).unwrap();
        let own = sealed_child(&store, 1, None, &[], 1, true).await;
        let other = sealed_child(&store, 1, None, &[], 2, true).await;
        let file = dir.join("store").join(ObjectId { kind: ObjectKind::Manifest, hash: other.0 }.to_string());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(std::fs::read(&file).is_err(), "premise: not run as root");

        let unread = set_aside_all_but(&store, &aside, &keys, &[own.0]).await;

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(unread.is_err() && file.is_file(), "not deleted without its copy");
        let whole = std::fs::read(&file).unwrap();
        set_aside_all_but(&store, &aside, &keys, &[own.0]).await.unwrap();
        let copy = aside.join(ObjectId { kind: ObjectKind::Manifest, hash: other.0 }.to_string());
        assert!(!file.exists() && std::fs::read(&copy).unwrap() == whole, "a sound one is kept aside");
        restore_incomplete(&store, &aside).await.unwrap();
        std::fs::write(&file, b"other bytes").unwrap();
        set_aside_all_but(&store, &aside, &keys, &[own.0]).await.unwrap();
        assert!(!file.exists(), "a damaged one is deleted");
        assert!(dir.join("store").join(ObjectId { kind: ObjectKind::Manifest, hash: own.0 }.to_string()).is_file(), "this device's own stays");
    }

    #[tokio::test]
    async fn a_base_version_that_is_not_in_the_store_is_a_gap() {
        let store = gap_store("base");
        let first = sealed_child(&store, 1, None, &[], 1, true).await;
        let hidden = sealed_child(&store, 1, Some(first), &[], 2, false).await;
        sealed_child(&store, 1, Some(hidden), &[], 3, true).await;
        assert!(gap_of(&store).await);
    }

    #[tokio::test]
    async fn a_merged_from_that_is_not_in_the_store_is_a_gap() {
        let store = gap_store("merged");
        let first = sealed_child(&store, 1, None, &[], 1, true).await;
        let hidden = sealed_child(&store, 1, Some(first), &[], 2, false).await;
        sealed_child(&store, 1, Some(first), &[hidden], 3, true).await;
        assert!(gap_of(&store).await);
    }

    #[tokio::test]
    async fn a_whole_history_is_no_gap_even_over_an_older_epoch() {
        let store = gap_store("whole");
        // The old epoch's manifest is present and these keys do not open it: its own missing parent does not count.
        let lost = sealed_child(&store, 0, None, &[], 1, false).await;
        let old = sealed_child(&store, 0, Some(lost), &[], 2, true).await;
        let first = sealed_child(&store, 1, Some(old), &[], 3, true).await;
        let left = sealed_child(&store, 1, Some(first), &[], 4, true).await;
        let right = sealed_child(&store, 1, Some(first), &[], 5, true).await;
        sealed_child(&store, 1, Some(left), &[right], 6, true).await;
        sealed_child(&store, 1, None, &[], 1, true).await;
        assert!(!gap_of(&store).await);
    }

    // ---------- `drop_incomplete` (P218) ----------

    fn aside_of(store: &DiskStore) -> std::path::PathBuf {
        store.root().with_extension("aside")
    }

    /// Runs the cleanup with `accepted` as the manifests this device already took, and returns what it named as missing.
    async fn dropped_for(store: &DiskStore, accepted: &[Hash32]) -> Vec<[u8; 32]> {
        let accepted: Vec<[u8; 32]> = accepted.iter().map(|hash| hash.0).collect();
        drop_incomplete(store, &aside_of(store), &EpochKeys::derive(&VaultKey::from_bytes([3u8; 32]), 1), &accepted).await.unwrap()
    }

    async fn kept(store: &DiskStore, hash: Hash32) -> bool {
        store.has(&ObjectId { kind: ObjectKind::Manifest, hash: hash.0 }).await.unwrap()
    }

    #[tokio::test]
    async fn a_child_of_a_missing_manifest_and_its_descendants_are_dropped() {
        let store = gap_store("drop-chain");
        let first = sealed_child(&store, 1, None, &[], 1, true).await;
        let hidden = sealed_child(&store, 1, Some(first), &[], 2, false).await;
        let child = sealed_child(&store, 1, Some(hidden), &[], 3, true).await;
        let grandchild = sealed_child(&store, 1, Some(child), &[], 4, true).await;

        assert_eq!(dropped_for(&store, &[first]).await, vec![hidden.0]);

        assert!(kept(&store, first).await);
        assert!(!kept(&store, child).await && !kept(&store, grandchild).await);
    }

    #[tokio::test]
    async fn a_missing_merged_from_drops_the_merge() {
        let store = gap_store("drop-merged");
        let first = sealed_child(&store, 1, None, &[], 1, true).await;
        let hidden = sealed_child(&store, 1, Some(first), &[], 2, false).await;
        let merge = sealed_child(&store, 1, Some(first), &[hidden], 3, true).await;

        assert_eq!(dropped_for(&store, &[first]).await, vec![hidden.0]);

        assert!(kept(&store, first).await && !kept(&store, merge).await);
    }

    #[tokio::test]
    async fn what_was_accepted_stays_with_its_gap_and_a_new_child_of_the_same_missing_one_is_dropped() {
        let store = gap_store("drop-accepted");
        let hidden = sealed_child(&store, 1, None, &[], 1, false).await;
        let old = sealed_child(&store, 1, Some(hidden), &[], 2, true).await;
        let tip = sealed_child(&store, 1, Some(old), &[], 3, true).await;
        let other = sealed_child(&store, 1, Some(hidden), &[], 4, true).await;

        assert_eq!(dropped_for(&store, &[tip]).await, vec![hidden.0]);

        assert!(kept(&store, old).await && kept(&store, tip).await, "what was accepted stays");
        assert!(!kept(&store, other).await);
    }

    #[tokio::test]
    async fn nothing_is_dropped_while_an_accepted_manifest_is_not_in_the_store() {
        let store = gap_store("drop-no-accepted");
        let lost = sealed_child(&store, 1, None, &[], 1, false).await;
        let child = sealed_child(&store, 1, Some(lost), &[], 2, true).await;

        assert_eq!(dropped_for(&store, &[lost]).await, Vec::<[u8; 32]>::new());

        assert!(kept(&store, child).await);
    }

    #[tokio::test]
    async fn a_whole_history_has_nothing_dropped() {
        let store = gap_store("drop-whole");
        let first = sealed_child(&store, 1, None, &[], 1, true).await;
        let left = sealed_child(&store, 1, Some(first), &[], 2, true).await;
        let right = sealed_child(&store, 1, Some(first), &[], 3, true).await;
        let merge = sealed_child(&store, 1, Some(left), &[right], 4, true).await;

        assert_eq!(dropped_for(&store, &[first]).await, Vec::<[u8; 32]>::new());

        for hash in [first, left, right, merge] {
            assert!(kept(&store, hash).await);
        }
    }

    #[tokio::test]
    async fn what_is_set_aside_comes_back_whole() {
        let store = gap_store("drop-restore");
        let first = sealed_child(&store, 1, None, &[], 1, true).await;
        let hidden = sealed_child(&store, 1, Some(first), &[], 2, false).await;
        let child = sealed_child(&store, 1, Some(hidden), &[], 3, true).await;
        assert_eq!(dropped_for(&store, &[first]).await, vec![hidden.0]);
        assert!(!kept(&store, child).await, "premise: it is out of the store");

        restore_incomplete(&store, &aside_of(&store)).await.unwrap();

        assert!(kept(&store, child).await);
        let aside = DiskStore::open(aside_of(&store)).unwrap();
        assert_eq!(aside.list(ObjectKind::Manifest).await.unwrap(), vec![], "nothing is left waiting");
    }

    #[tokio::test]
    async fn nothing_is_dropped_while_a_manifest_of_the_store_is_damaged() {
        let store = gap_store("drop-damaged");
        let first = sealed_child(&store, 1, None, &[], 1, true).await;
        let hidden = sealed_child(&store, 1, Some(first), &[], 2, false).await;
        let child = sealed_child(&store, 1, Some(hidden), &[], 3, true).await;
        let damaged = ObjectId { kind: ObjectKind::Manifest, hash: [0xaau8; 32] };
        std::fs::write(store.root().join(damaged.to_string()), b"not what the id says").unwrap();
        assert!(store.list(ObjectKind::Manifest).await.unwrap().contains(&damaged), "premise: the store lists it");

        assert_eq!(dropped_for(&store, &[first]).await, Vec::<[u8; 32]>::new());

        assert!(kept(&store, child).await);
    }

    #[test]
    fn only_a_manifest_the_hub_does_not_hand_over_waits_for_the_end_of_the_cycle() {
        let manifest = ObjectId { kind: ObjectKind::Manifest, hash: [1u8; 32] };
        let blob = ObjectId { kind: ObjectKind::Blob, hash: [2u8; 32] };

        let deferred = |report: ReplicateReport| deferred_incompleteness(&Pulled { report, stop: Stop::Other });
        assert!(deferred(ReplicateReport::default()).unwrap().is_none(), "a whole round");
        let unserved = ReplicateReport { missing: vec![manifest], ..Default::default() };
        let later = deferred(unserved).unwrap().expect("kept for the end");
        assert!(format!("{later:#}").contains("did not hand over"), "{later:#}");
        let held = ReplicateReport { missing: vec![manifest, blob], manifests_withheld: true, ..Default::default() };
        assert!(deferred(held).is_err(), "with the manifests held back the cycle stops now");
        let cut = ReplicateReport { missing: vec![manifest], byte_limit_reached: true, ..Default::default() };
        assert!(deferred(cut).is_err(), "and so does a round cut at the limit");
        let counted = ReplicateReport { missing: vec![manifest], object_limit_reached: true, ..Default::default() };
        assert!(deferred(counted).is_err(), "and one cut at the object limit");
    }

    // ---------- `pull_to_the_end` (P187): the key change repeats the pull until the hub is copied ----------


    /// A hub (a `DiskStore`) that counts its `list` calls, which is how many rounds of `pull` ran (each round lists the same kinds), and
    /// that can fail from the Nth `list` on.
    struct CountingHub<'a> {
        inner: &'a DiskStore,
        lists: AtomicUsize,
        fail_from_list: Option<usize>,
        /// A blob whose bytes this hub hands out with the first byte flipped (the hash no longer matches: a corrupt object).
        corrupt: Option<ObjectId>,
        /// A blob that this hub lists but does not have (`get` answers `None`): a `missing` object.
        listed_but_gone: Option<ObjectId>,
        /// Ids listed before all the others of their kind, in this order (a `DiskStore` lists in the order of the folder, which the
        /// random nonce of every object changes from run to run).
        first: Vec<ObjectId>,
        /// Objects handed out with the first byte flipped, like `corrupt`, as many as wanted.
        broken: HashSet<ObjectId>,
        /// Objects whose `get` fails with an error of that object alone: `unreadable` ones.
        unreadable: HashSet<ObjectId>,
        /// How many `get` calls each id had.
        gets: std::sync::Mutex<HashMap<ObjectId, usize>>,
    }

    impl<'a> CountingHub<'a> {
        fn new(inner: &'a DiskStore) -> Self {
            CountingHub {
                inner,
                lists: AtomicUsize::new(0),
                fail_from_list: None,
                corrupt: None,
                listed_but_gone: None,
                first: Vec::new(),
                broken: HashSet::new(),
                unreadable: HashSet::new(),
                gets: Default::default(),
            }
        }

        fn gets_of(&self, id: &ObjectId) -> usize {
            self.gets.lock().unwrap().get(id).copied().unwrap_or(0)
        }
    }

    impl BlobStore for CountingHub<'_> {
        async fn put(&self, id: &ObjectId, bytes: &[u8]) -> Result<(), StoreError> {
            self.inner.put(id, bytes).await
        }
        async fn get(&self, id: &ObjectId) -> Result<Option<Vec<u8>>, StoreError> {
            *self.gets.lock().unwrap().entry(*id).or_insert(0) += 1;
            if self.listed_but_gone == Some(*id) {
                return Ok(None);
            }
            if self.unreadable.contains(id) {
                return Err(StoreError::Unavailable(std::io::ErrorKind::Other));
            }
            let mut bytes = self.inner.get(id).await?;
            if self.corrupt == Some(*id) || self.broken.contains(id) {
                if let Some(first) = bytes.as_mut().and_then(|b| b.first_mut()) {
                    *first ^= 0xff;
                }
            }
            Ok(bytes)
        }
        async fn has(&self, id: &ObjectId) -> Result<bool, StoreError> {
            self.inner.has(id).await
        }
        async fn list(&self, kind: ObjectKind) -> Result<Vec<ObjectId>, StoreError> {
            let call = self.lists.fetch_add(1, Ordering::SeqCst) + 1;
            if self.fail_from_list.is_some_and(|from| call >= from) {
                return Err(StoreError::Unavailable(std::io::ErrorKind::TimedOut));
            }
            let mut ids: Vec<ObjectId> = self.first.iter().filter(|id| id.kind == kind).copied().collect();
            ids.extend(self.inner.list(kind).await?.into_iter().filter(|id| !self.first.contains(id)));
            Ok(ids)
        }
        async fn delete(&self, id: &ObjectId) -> Result<(), StoreError> {
            self.inner.delete(id).await
        }
        fn capabilities(&self) -> Capabilities {
            self.inner.capabilities()
        }
    }

    /// P-25 (arca): the store sweep is housekeeping. A count is kept as it is, and a sweep that fails (a `blob/` it cannot write to)
    /// is a 0, never an error that stops the cycle. Proves only this mapping: that the cycle calls the sweep with `ORPHAN_MIN_AGE` is
    /// proved by the tests of `warden-server/tests/arca_mode.rs`. A sweep that fails inside a real cycle has no test, and the cycle
    /// does NOT fail on its own first (by reading): the sweep runs before `heads()`, which only reads, so a cycle with nothing new ends `Ok`.
    /// That the warning is logged is not proved either (no test reads the log).
    #[test]
    fn a_store_sweep_that_fails_is_a_zero_and_a_count_is_kept() {
        assert_eq!(swept_or_zero(Ok(3)), 3);
        assert_eq!(swept_or_zero(Ok(0)), 0);
        assert_eq!(swept_or_zero(Err(StoreError::Unavailable(std::io::ErrorKind::PermissionDenied))), 0);
    }

    /// P207 (1): the sweep of `arca-conflicts/` answers like the store's: the count, or 0 when the arca refused or failed. The
    /// engine's error (`EngineError`) is another type than the store's, so this is its own function. What a cycle does with it is
    /// proved by `warden-server/tests/arca_mode.rs`; a sweep that fails inside a real cycle has no test, and the warning is not
    /// read by any test.
    #[test]
    fn a_conflicts_sweep_that_fails_is_a_zero_and_a_count_is_kept() {
        assert_eq!(conflict_sweep_or_zero(Ok(3)), 3);
        assert_eq!(conflict_sweep_or_zero(Ok(0)), 0);
        assert_eq!(conflict_sweep_or_zero(Err(EngineError::Io(std::io::ErrorKind::PermissionDenied))), 0);
        assert_eq!(conflict_sweep_or_zero(Err(EngineError::UnsafeConflictsDir)), 0);
    }

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "warden-sync-p207-{label}-{nanos}-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A file with the person's edit whose modification time is `age` ago (opened for write: setting a time needs it on Windows).
    fn aged_file(path: &Path, age: Duration) {
        std::fs::write(path, b"the person's edit").unwrap();
        std::fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(std::time::SystemTime::now() - age).unwrap();
    }

    /// How old the file's modification time is. A time in the FUTURE fails the test (beyond the 2 s a file system may round up): a
    /// renewal to ten years ahead would pass every "younger than a minute" check, and the sweep would never remove that file.
    fn age_of(path: &Path) -> Duration {
        let modified = std::fs::metadata(path).unwrap().modified().unwrap();
        match std::time::SystemTime::now().duration_since(modified) {
            Ok(age) => age,
            Err(ahead) if ahead.duration() < Duration::from_secs(2) => Duration::ZERO,
            Err(ahead) => panic!("the modification time is {:?} in the future", ahead.duration()),
        }
    }

    /// P207 (1): the work file `clear` leaves keeps the modification time of the person's edit (a `rename` does not change it), which
    /// is usually days old, so the sweep of the next cycle would remove it before the person read the banner. `renew_modified` makes
    /// it new. A path that is gone is not counted and does not stop the others.
    #[test]
    fn renewing_the_modification_time_makes_an_old_file_new_and_counts_only_the_ones_it_renewed() {
        let dir = scratch_dir("renew");
        let (old, other) = (dir.join(".tmp-0123456789abcdef"), dir.join(".tmp-fedcba9876543210"));
        let (three_days, gone) = (Duration::from_secs(3 * 24 * 3600), dir.join(".tmp-1111111111111111"));
        aged_file(&old, three_days);
        aged_file(&other, three_days);
        assert!(age_of(&old) >= three_days && age_of(&other) >= three_days, "premise: both are three days old");
        assert!(!gone.exists(), "premise: one of the paths is gone");

        let renewed = renew_modified(&[old.clone(), gone, other.clone()]);

        assert_eq!(renewed, 2, "the two that exist, not the one that is gone");
        assert!(age_of(&old) < Duration::from_secs(60) && age_of(&other) < Duration::from_secs(60), "{:?} {:?}", age_of(&old), age_of(&other));
        assert_eq!(std::fs::read(&old).unwrap(), b"the person's edit", "only the time changes, never the content");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P207 (1): a work file kept read-only (`0400`, the person protected the copy) is renewed too: on Unix a time given by value needs
    /// the owner, not write access. Before, the file was opened for write, failed with `PermissionDenied`, and the next cycle removed
    /// the edit while the banner promised 24 hours. (Not run by the CI for Windows, where it is opened for write: see `renew_modified`.)
    #[cfg(unix)]
    #[test]
    fn a_read_only_work_file_is_renewed_too() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("renew-read-only");
        let file = dir.join(".tmp-0123456789abcdef");
        aged_file(&file, Duration::from_secs(3 * 24 * 3600));
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(std::fs::OpenOptions::new().write(true).open(&file).is_err(), "premise: the file cannot be opened for write by this user");
        assert!(age_of(&file) >= Duration::from_secs(3 * 24 * 3600), "premise: it is three days old");

        assert_eq!(renew_modified(std::slice::from_ref(&file)), 1);

        assert!(age_of(&file) < Duration::from_secs(60), "{:?}", age_of(&file));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P207 (1): the link that a work file may have been swapped for is not followed: the time of its target does not change.
    #[cfg(unix)]
    #[test]
    fn renewing_the_modification_time_does_not_follow_a_link() {
        let dir = scratch_dir("renew-link");
        let (target, link) = (dir.join("target.txt"), dir.join(".tmp-0123456789abcdef"));
        aged_file(&target, Duration::from_secs(3 * 24 * 3600));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "premise: it is a link");

        let renewed = renew_modified(std::slice::from_ref(&link));

        assert_eq!(renewed, 0, "a link is not a work file of the arca");
        assert!(age_of(&target) >= Duration::from_secs(3 * 24 * 3600), "the target of the link was touched: {:?}", age_of(&target));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P207 (1): what `arca_clear_losers` does with the arca's report (wiring after the engine call, which a test cannot drive: the
    /// arca leaves a work file only when it cannot give a copy back, which needs a race or a file system with no hard link). The
    /// counts and ids are those of before, added to the ids the caller already had (the ones asked for that were not in the list); the
    /// work files are counted and renewed, and the ones that could not be renewed are counted apart (`kept_unprotected`, which the
    /// screen turns into a text with no promise of time). The count is `kept_tmp - renewed`, and not `renewed`: the next test tells them
    /// apart, because here one file is renewed and one is gone, which both formulas answer with 1.
    #[test]
    fn finishing_a_clear_counts_the_kept_files_renews_their_time_and_counts_the_ones_it_could_not() {
        let dir = scratch_dir("finish");
        let kept = dir.join("secret").join(".tmp-0123456789abcdef");
        let vanished = dir.join("secret").join(".tmp-fedcba9876543210");
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        aged_file(&kept, Duration::from_secs(3 * 24 * 3600));
        let report = ClearReport {
            removed: 2,
            skipped: vec![(dir.join("secret").join("a.json.conflito-d-0123456789abcdef"), Skip::Edited)],
            kept: vec![kept.clone(), vanished.clone()],
        };
        assert!(age_of(&kept) >= Duration::from_secs(3 * 24 * 3600), "premise: the work file is old");
        assert!(!vanished.exists(), "premise: the second work file is gone, so it cannot be renewed");
        let asked_but_gone = LosersCleared { not_removed: vec![("secret/unknown.json".to_string(), NotCleared::Gone)], ..LosersCleared::default() };

        let cleared = finish_losers_clear(&dir, report, asked_but_gone);

        assert_eq!((cleared.removed, cleared.kept_tmp, cleared.kept_unprotected), (2, 2, 1), "{cleared:?}");
        assert_eq!(
            cleared.not_removed,
            vec![("secret/unknown.json".to_string(), NotCleared::Gone), ("secret/a.json.conflito-d-0123456789abcdef".to_string(), NotCleared::Edited)],
            "what the caller already had stays, and the arca's skipped ones come after"
        );
        assert!(age_of(&kept) < Duration::from_secs(60), "the work file is new again: {:?}", age_of(&kept));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P207 (1): the number the screen reads to choose its text is the files NOT renewed. With 3 work files, 1 renewed and 2 gone it is
    /// 2 (and `renewed` would say 1); with 1 gone and none renewed it is 1 (and `renewed` would say 0, which brings back the promise of
    /// 24 hours for a file that was not protected).
    #[test]
    fn the_files_not_protected_are_the_kept_ones_minus_the_renewed_ones() {
        let dir = scratch_dir("unprotected");
        let alive = dir.join(".tmp-0123456789abcdef");
        aged_file(&alive, Duration::from_secs(3 * 24 * 3600));
        let (gone_a, gone_b) = (dir.join(".tmp-1111111111111111"), dir.join(".tmp-2222222222222222"));
        assert!(!gone_a.exists() && !gone_b.exists(), "premise: two of the three are gone");

        let mixed = finish_losers_clear(&dir, ClearReport { kept: vec![alive.clone(), gone_a.clone(), gone_b], ..ClearReport::default() }, LosersCleared::default());
        let none = finish_losers_clear(&dir, ClearReport { kept: vec![gone_a], ..ClearReport::default() }, LosersCleared::default());

        assert_eq!((mixed.kept_tmp, mixed.kept_unprotected), (3, 2), "{mixed:?}");
        assert_eq!((none.kept_tmp, none.kept_unprotected), (1, 1), "{none:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P207 (1): the file at the path is not the one that was looked at (swapped between the `symlink_metadata` and the open): nothing
    /// is renewed, and the time of the file that is there stays. `renew_one` takes the metadata of the first look, which is the seam.
    #[cfg(unix)]
    #[test]
    fn a_file_that_is_not_the_one_that_was_looked_at_is_not_renewed() {
        let dir = scratch_dir("renew-swapped");
        let (looked_at, there) = (dir.join("looked-at.txt"), dir.join(".tmp-0123456789abcdef"));
        aged_file(&looked_at, Duration::from_secs(3 * 24 * 3600));
        aged_file(&there, Duration::from_secs(3 * 24 * 3600));
        let before = std::fs::symlink_metadata(&looked_at).unwrap();

        let result = renew_one(&there, &before, std::time::SystemTime::now());

        assert!(result.is_err(), "{result:?}");
        assert!(age_of(&there) >= Duration::from_secs(3 * 24 * 3600), "the file that is there was touched: {:?}", age_of(&there));
        // The same call with the metadata of the file itself renews it: the refusal above is the identity check, not the path.
        let own = std::fs::symlink_metadata(&there).unwrap();
        renew_one(&there, &own, std::time::SystemTime::now()).unwrap();
        assert!(age_of(&there) < Duration::from_secs(60), "{:?}", age_of(&there));
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct TestHub {
        base: PathBuf,
        remote: DiskStore,
        head: ObjectId,
    }

    impl Drop for TestHub {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn engine_in(base: &Path, name: &str) -> Engine<DiskStore> {
        let keys = EpochKeys::derive(&VaultKey::from_bytes([3u8; 32]), 1);
        Engine::new(DiskStore::open(base.join(format!("{name}-store"))).unwrap(), keys, name).unwrap()
    }

    /// P198 (2): the `recover` of the pinned arca sweeps a `.tmp-<16 hex>` it finds in a linked root (P-44 (5), arca#685, not in
    /// `rev` `2db0b11`). The `FileCredentialStore` writes a login to exactly such a name before the `rename`
    /// (`write_login_atomically_with`), so this is the arca behaviour its retry is written for: the test shows the real sweep, the
    /// retry's own test only simulates it with a hook. A login next to it, with another name, stays.
    #[tokio::test]
    async fn recover_removes_a_login_temporary_left_in_a_linked_root() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("warden-sync-recover-login-tmp-{nanos}"));
        let logins = base.join("logins");
        std::fs::create_dir_all(&logins).unwrap();
        std::fs::write(logins.join("github.json"), b"login").unwrap();
        let temporary = logins.join(".tmp-0123456789abcdef");
        std::fs::write(&temporary, b"half written").unwrap();
        assert!(temporary.is_file(), "premise: the temporary exists before the recover");

        let roots = Roots { vault: None, config: None, secret: Some(logins.clone()) };
        let result = engine_in(&base, "a").recover(&roots).await;

        assert!(result.is_ok(), "{result:?}");
        assert!(!temporary.exists(), "the arca's recover removes a .tmp-<16 hex> in a linked root");
        assert_eq!(std::fs::read_to_string(logins.join("github.json")).unwrap(), "login", "a login with another name stays");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A hub holding the manifest of one device whose vault has a file of each size in `sizes` (one blob each).
    async fn hub_with_files(name: &str, sizes: &[usize]) -> TestHub {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("warden-sync-pull-to-the-end-{name}-{nanos}-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let vault = base.join("a-vault");
        std::fs::create_dir_all(&vault).unwrap();
        for (n, size) in sizes.iter().enumerate() {
            std::fs::write(vault.join(format!("file-{n}.md")), vec![b'a' + n as u8; *size]).unwrap();
        }
        let remote = DiskStore::open(base.join("hub")).unwrap();
        let a = engine_in(&base, "a");
        let roots = Roots { vault: Some(vault), config: None, secret: None };
        let head = match a.snapshot(&roots, 1).await.unwrap() {
            Snapshot::Created { id, .. } => id,
            other => panic!("expected Created, got {other:?}"),
        };
        a.push(&remote).await.unwrap();
        TestHub { base, remote, head }
    }

    /// The size of the biggest object the hub holds, as `pull` counts it.
    async fn biggest_object(remote: &DiskStore) -> u64 {
        let mut biggest = 0;
        for kind in [ObjectKind::Blob, ObjectKind::Manifest] {
            for id in remote.list(kind).await.unwrap() {
                biggest = biggest.max(remote.get(&id).await.unwrap().unwrap().len() as u64);
            }
        }
        biggest
    }

    async fn tips_of(engine: &Engine<DiskStore>) -> Vec<ObjectId> {
        engine.heads().await.unwrap().tips.iter().map(|tip| tip.id).collect()
    }

    /// How many rounds a plain `pull` loop needs to finish this hub with `limit`, counted on a replica of its own (the premise of the
    /// tests below: one round alone does not finish it).
    async fn rounds_needed(hub: &TestHub, limit: u64) -> usize {
        let probe = engine_in(&hub.base, "probe").with_pull_limit(limit);
        let mut rounds = 1;
        while probe.pull(&hub.remote).await.unwrap().byte_limit_reached {
            rounds += 1;
            assert!(rounds < 30, "the probe does not finish");
        }
        rounds
    }

    #[tokio::test]
    async fn a_hub_bigger_than_one_round_is_pulled_to_the_end() {
        let hub = hub_with_files("to-the-end", &[1000; 4]).await;
        let limit = 2 * biggest_object(&hub.remote).await;
        assert!(rounds_needed(&hub, limit).await >= 3, "the premise: one round does not finish this hub");

        let replica = engine_in(&hub.base, "b").with_pull_limit(limit);
        let report = pull_to_the_end(&replica, &hub.remote, 64).await.unwrap().report;

        assert!(!report.byte_limit_reached && !report.manifests_withheld, "{report:?}");
        assert_eq!(tips_of(&replica).await, vec![hub.head], "the head of the hub is in the replica");
        let objects = hub.remote.list(ObjectKind::Blob).await.unwrap().len() + hub.remote.list(ObjectKind::Manifest).await.unwrap().len();
        assert_eq!(report.copied, objects, "what every round copied, not only the last one");
    }

    #[tokio::test]
    async fn the_rounds_are_bounded_by_the_caller() {
        let hub = hub_with_files("bounded", &[1000; 4]).await;
        let limit = 2 * biggest_object(&hub.remote).await;
        let needed = rounds_needed(&hub, limit).await;
        assert!(needed >= 3, "{needed}");

        let one_short = engine_in(&hub.base, "short").with_pull_limit(limit);
        let pulled = pull_to_the_end(&one_short, &hub.remote, needed - 1).await.unwrap();
        assert_eq!(pulled.stop, Stop::Other, "the last round still copied: it was going on");
        let report = pulled.report;
        assert!(report.byte_limit_reached && report.manifests_withheld, "{report:?}");
        assert!(tips_of(&one_short).await.is_empty(), "no manifest before the blobs are all there");

        let exact = engine_in(&hub.base, "exact").with_pull_limit(limit);
        let report = pull_to_the_end(&exact, &hub.remote, needed).await.unwrap().report;
        assert!(!report.byte_limit_reached && !report.manifests_withheld, "{report:?}");
        assert_eq!(tips_of(&exact).await, vec![hub.head]);
    }

    #[tokio::test]
    async fn a_hub_with_more_objects_than_one_round_is_pulled_to_the_end() {
        let hub = hub_with_files("objects-to-the-end", &[1000; 4]).await;
        let replica = engine_in(&hub.base, "b").with_pull_object_limit(2);

        let report = pull_to_the_end(&replica, &hub.remote, 64).await.unwrap().report;

        assert!(!report.object_limit_reached && !report.manifests_withheld, "{report:?}");
        assert_eq!(tips_of(&replica).await, vec![hub.head], "the head of the hub is in the replica");
        let objects = hub.remote.list(ObjectKind::Blob).await.unwrap().len() + hub.remote.list(ObjectKind::Manifest).await.unwrap().len();
        assert!(objects > 4, "the premise: more than two rounds of two objects: {objects}");
        assert_eq!(report.copied, objects, "what every round copied, not only the last one");
    }

    #[tokio::test]
    async fn the_rounds_of_the_object_limit_are_bounded_by_the_caller() {
        let hub = hub_with_files("objects-bounded", &[1000; 4]).await;
        let probe = engine_in(&hub.base, "probe").with_pull_object_limit(2);
        let mut needed = 1;
        while probe.pull(&hub.remote).await.unwrap().object_limit_reached {
            needed += 1;
            assert!(needed < 30, "the probe does not finish");
        }
        assert!(needed >= 3, "the premise: one round does not finish this hub: {needed}");

        let one_short = engine_in(&hub.base, "short").with_pull_object_limit(2);
        let pulled = pull_to_the_end(&one_short, &hub.remote, needed - 1).await.unwrap();
        assert_eq!(pulled.stop, Stop::Other, "the last round still copied: it was going on");
        let report = pulled.report;
        assert!(report.object_limit_reached && report.manifests_withheld, "{report:?}");
        assert!(tips_of(&one_short).await.is_empty(), "the manifest did not fit in the rounds given");

        let exact = engine_in(&hub.base, "exact").with_pull_object_limit(2);
        let report = pull_to_the_end(&exact, &hub.remote, needed).await.unwrap().report;
        assert!(!report.object_limit_reached && !report.manifests_withheld, "{report:?}");
        assert_eq!(tips_of(&exact).await, vec![hub.head]);
    }

    /// The arca also bounds a `push` by bytes. The cycle does not repeat it: it ends in this error and the next one goes on.
    #[tokio::test]
    async fn a_push_cut_at_the_byte_limit_says_nothing_was_lost_and_the_next_ones_finish_it() {
        let hub = hub_with_files("push-cut", &[1000; 4]).await;
        let limit = 2 * biggest_object(&hub.remote).await;
        let device = engine_in(&hub.base, "a").with_push_limit(limit);
        let other_hub = DiskStore::open(hub.base.join("other-hub")).unwrap();

        let mut report = device.push(&other_hub).await.unwrap();
        assert!(report.byte_limit_reached && report.copied > 0, "the premise: one push does not send it all: {report:?}");
        let shown = format!("{:#}", ensure_complete(&report, "push", true).unwrap_err());
        assert!(shown.starts_with("the push stopped at the arca's per-round byte limit before it was complete: nothing was lost"), "{shown}");

        let mut pushes = 1;
        while report.byte_limit_reached {
            report = device.push(&other_hub).await.unwrap();
            pushes += 1;
            assert!(pushes < 30, "the pushes do not finish");
        }
        ensure_complete(&report, "push", true).unwrap();
        assert_eq!(other_hub.list(ObjectKind::Manifest).await.unwrap().len(), hub.remote.list(ObjectKind::Manifest).await.unwrap().len());
    }

    #[tokio::test]
    async fn a_round_that_copies_nothing_ends_the_loop_instead_of_spinning() {
        // The big blob never fits the limit, so every round after the small ones are in copies nothing: that is no progress, and
        // `byte_limit_reached` with `copied == 0` and no new id is not a reason to go on.
        let hub = hub_with_files("stuck", &[200, 200, 200, 3000]).await;
        let limit = 1500;
        assert!(biggest_object(&hub.remote).await > limit, "the premise: the big blob does not fit");
        let per_pull = {
            let counted = CountingHub::new(&hub.remote);
            engine_in(&hub.base, "probe").with_pull_limit(limit).pull(&counted).await.unwrap();
            counted.lists.load(Ordering::SeqCst)
        };
        assert!(per_pull > 0);

        let counted = CountingHub::new(&hub.remote);
        let replica = engine_in(&hub.base, "b").with_pull_limit(limit);
        let report = pull_to_the_end(&replica, &counted, 64).await.unwrap().report;

        let rounds = counted.lists.load(Ordering::SeqCst) / per_pull;
        assert!(rounds <= 2, "{rounds} rounds: the loop spun");
        assert!(report.byte_limit_reached && report.manifests_withheld, "{report:?}");
        assert!(tips_of(&replica).await.is_empty());
    }

    #[tokio::test]
    async fn a_hub_that_fits_one_round_takes_one_round() {
        let hub = hub_with_files("one-round", &[200; 3]).await;
        let per_pull = {
            let counted = CountingHub::new(&hub.remote);
            engine_in(&hub.base, "probe").pull(&counted).await.unwrap();
            counted.lists.load(Ordering::SeqCst)
        };

        let counted = CountingHub::new(&hub.remote);
        let replica = engine_in(&hub.base, "b");
        let report = pull_to_the_end(&replica, &counted, 64).await.unwrap().report;

        assert_eq!(counted.lists.load(Ordering::SeqCst), per_pull, "one round");
        assert!(!report.byte_limit_reached && !report.manifests_withheld, "{report:?}");
        assert_eq!(tips_of(&replica).await, vec![hub.head]);
    }

    #[tokio::test]
    async fn an_error_from_the_hub_in_a_later_round_is_not_swallowed() {
        let hub = hub_with_files("error", &[1000; 4]).await;
        let limit = 2 * biggest_object(&hub.remote).await;
        assert!(rounds_needed(&hub, limit).await >= 3, "the premise: there is a later round to fail in");
        let per_pull = {
            let counted = CountingHub::new(&hub.remote);
            engine_in(&hub.base, "probe").with_pull_limit(limit).pull(&counted).await.unwrap();
            counted.lists.load(Ordering::SeqCst)
        };
        let mut failing = CountingHub::new(&hub.remote);
        failing.fail_from_list = Some(per_pull + 1);
        let replica = engine_in(&hub.base, "b").with_pull_limit(limit);

        let result = pull_to_the_end(&replica, &failing, 64).await;

        assert!(matches!(result, Err(EngineError::Store(StoreError::Unavailable(std::io::ErrorKind::TimedOut)))), "{result:?}");
    }

    #[tokio::test]
    async fn an_error_from_the_hub_in_the_first_round_is_not_swallowed() {
        let hub = hub_with_files("error-first", &[1000; 4]).await;
        let limit = 2 * biggest_object(&hub.remote).await;
        let mut failing = CountingHub::new(&hub.remote);
        failing.fail_from_list = Some(1);
        let replica = engine_in(&hub.base, "b").with_pull_limit(limit);

        let result = pull_to_the_end(&replica, &failing, 64).await;

        assert!(matches!(result, Err(EngineError::Store(StoreError::Unavailable(std::io::ErrorKind::TimedOut)))), "{result:?}");
    }

    /// A hub of 4 blobs where one is damaged (`corrupt`: its bytes do not match its id; otherwise the hub lists it and does not
    /// have it, a `missing` one), pulled with a limit of 2 objects a round: the first round copies 2 of the 3 good blobs and stops
    /// at the limit with something copied. Returns the `list` calls of the loop and of one plain `pull` (equal when the loop took
    /// one round).
    async fn list_calls_in_a_damaged_hub(name: &str, corrupt: bool) -> (usize, usize) {
        let hub = hub_with_files(name, &[1000; 4]).await;
        let limit = 2 * biggest_object(&hub.remote).await;
        let victim = hub.remote.list(ObjectKind::Blob).await.unwrap().remove(0);
        let hub_of = || {
            let mut counted = CountingHub::new(&hub.remote);
            counted.corrupt = corrupt.then_some(victim);
            counted.listed_but_gone = (!corrupt).then_some(victim);
            counted
        };

        let single = hub_of();
        let premise = engine_in(&hub.base, "probe").with_pull_limit(limit).pull(&single).await.unwrap();
        assert!(premise.byte_limit_reached && premise.copied > 0, "the premise: the round stops at the limit with something copied: {premise:?}");
        assert_eq!((premise.corrupt.len(), premise.missing.len()), if corrupt { (1, 0) } else { (0, 1) }, "the premise: the damage: {premise:?}");

        let looped = hub_of();
        let replica = engine_in(&hub.base, "b").with_pull_limit(limit);
        let report = pull_to_the_end(&replica, &looped, 64).await.unwrap().report;

        assert_eq!(report.corrupt.len() + report.missing.len(), 1, "the damage is still reported by the loop: {report:?}");
        (looped.lists.load(Ordering::SeqCst), single.lists.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn a_corrupt_blob_ends_the_loop_after_the_round_that_found_it() {
        // A corrupt MANIFEST going on is in `corrupt_manifests_over_the_limit_end_in_the_stalled_texts`.
        let (looped, single) = list_calls_in_a_damaged_hub("corrupt-stops", true).await;
        assert_eq!(looped, single, "one round only: {looped} list calls in the loop, {single} in one round");
    }

    #[tokio::test]
    async fn a_missing_object_ends_the_loop_after_the_round_that_found_it() {
        let (looped, single) = list_calls_in_a_damaged_hub("missing-stops", false).await;
        assert_eq!(looped, single, "one round only: {looped} list calls in the loop, {single} in one round");
    }

    /// P-46 (1), arca#405, end to end with the real `arca-core` (the unit cases of `ensure_complete` use a report written by hand): a
    /// hub that lists the manifest and does not hand it over puts it in `missing` with no flag, and a complete-looking round must
    /// still fail, in a pull and in the key change's loop (`pull_to_the_end`), which does not stop early for it.
    #[tokio::test]
    async fn a_hub_that_lists_a_manifest_and_does_not_hand_it_over_fails_the_round() {
        let hub = hub_with_files("manifest-gone", &[1000, 1000]).await;
        let manifest = hub.remote.list(ObjectKind::Manifest).await.unwrap().remove(0);
        let mut counted = CountingHub::new(&hub.remote);
        counted.listed_but_gone = Some(manifest);

        let report = engine_in(&hub.base, "b").pull(&counted).await.unwrap();
        assert_eq!(report.missing, vec![manifest], "the premise: the manifest is reported missing: {report:?}");
        assert!(!report.manifests_withheld && !report.byte_limit_reached, "the premise: no flag says the round is incomplete: {report:?}");
        let shown = format!("{:#}", ensure_complete(&report, "pull", true).unwrap_err());
        assert!(shown.contains("the source listed 1 manifest(s) it did not hand over"), "{shown}");

        // the loop of the key change: a round that stops at the limit goes on past the missing manifest, and the end fails the same way
        let limit = biggest_object(&hub.remote).await;
        let before = counted.lists.load(Ordering::SeqCst);
        let probe = engine_in(&hub.base, "probe").with_pull_limit(limit).pull(&counted).await.unwrap();
        assert!(probe.byte_limit_reached && probe.copied > 0, "the premise: one round stops at the limit with something copied: {probe:?}");
        assert!(probe.missing.is_empty(), "the premise: the manifests are only read in the last round, so the missing one is not reported yet: {probe:?}");
        let after_probe = counted.lists.load(Ordering::SeqCst);
        let single = after_probe - before;
        let replica = engine_in(&hub.base, "c").with_pull_limit(limit);
        let report = pull_to_the_end(&replica, &counted, 64).await.unwrap().report;
        let looped = counted.lists.load(Ordering::SeqCst) - after_probe;
        assert!(looped > single, "the loop went on past the missing manifest: {looped} list calls against {single} for one round");
        assert_eq!(report.missing, vec![manifest], "{report:?}");
        let shown = format!("{:#}", ensure_complete(&report, "pull", false).unwrap_err());
        assert!(shown.contains("repeating the key change reads the hub again, from nothing"), "{shown}");
    }

    /// The arca's limit counts the bytes of a corrupt blob, and a corrupt blob that does not fit ends the round (`replicate.rs`, arca#392):
    /// the sync cycle, which keeps the local copy and pulls again by itself, then copies nothing in every round that follows. This is the
    /// case the damaged-and-resumes text of `ensure_complete` must not call "goes on copying". The blobs are one small and one large (the
    /// large one corrupt, the limit just under it), so whichever the hub lists first, the second and third rounds find the same state.
    #[tokio::test]
    async fn a_corrupt_blob_over_the_limit_leaves_every_following_round_copying_nothing() {
        let hub = hub_with_files("corrupt-over-the-limit", &[100, 3000]).await;
        let mut sizes = Vec::new();
        for id in hub.remote.list(ObjectKind::Blob).await.unwrap() {
            sizes.push((hub.remote.get(&id).await.unwrap().unwrap().len() as u64, id));
        }
        assert_eq!(sizes.len(), 2, "the premise: one blob a file, two files: {sizes:?}");
        sizes.sort_by_key(|(len, _)| *len);
        let ((small, _), (large, victim)) = (sizes[0], sizes[1]);
        assert!(small > 0 && small <= large - 1, "the premise: the small blob fits under the limit (large - 1), the large one does not: {sizes:?}");
        let mut counted = CountingHub::new(&hub.remote);
        counted.corrupt = Some(victim);

        let replica = engine_in(&hub.base, "b").with_pull_limit(large - 1);
        let mut rounds = Vec::new();
        let mut last = None;
        for _ in 0..3 {
            let report = replica.pull(&counted).await.unwrap();
            rounds.push((report.copied, report.byte_limit_reached, report.manifests_withheld, report.corrupt.clone()));
            last = Some(report);
        }
        let bad: Vec<_> = rounds.iter().filter(|(_, limit, withheld, corrupt)| !(*limit && *withheld && *corrupt == vec![victim])).collect();
        assert!(bad.is_empty(), "every round stops at the limit with the large blob counted corrupt and the manifests held back: {rounds:?}");
        assert_eq!((rounds[1].0, rounds[2].0), (0, 0), "the rounds after the first copy nothing: {rounds:?}");
        // The text the sync cycle shows for exactly this report (it keeps the local copy, `resumes`): it must not promise more copying.
        let shown = format!("{:#}", ensure_complete(&last.unwrap(), "pull", true).unwrap_err());
        assert!(shown.contains("may copy nothing more") && !shown.contains("goes on copying"), "{shown}");
    }

    // ---------- P228: a round that only read objects it does not keep still went on ----------

    /// The size of every junk object below as `pull` counts it: 1000 bytes of plaintext, the header and the tag.
    const JUNK: u64 = 1052;
    /// The round limit of the tests below: the good blob and two junk objects fit, a third one does not.
    const JUNK_LIMIT: u64 = 2700;

    /// Manifests with a good envelope that the device of `engine_in` (key 3, epoch 1) does not keep: `key` 3 and `epoch` 0 is its
    /// old history, `key` 9 and `epoch` 1 is forged, `key` 9 and `epoch` 2 is of a newer key.
    fn junk_manifests(key: u8, epoch: u32, count: usize) -> Vec<(ObjectId, Vec<u8>)> {
        let keys = EpochKeys::derive(&VaultKey::from_bytes([key; 32]), epoch);
        (0..count)
            .map(|_| {
                let sealed = arca_core::crypto::seal(&keys, ObjectKind::Manifest, &[b'x'; 1000]).unwrap();
                assert_eq!(sealed.bytes.len() as u64, JUNK, "premise: the size the limits are built on");
                (sealed.id, sealed.bytes)
            })
            .collect()
    }

    /// Bytes that are no envelope, under the id of their own hash: `malformed`.
    fn junk_bytes(kind: ObjectKind, count: usize) -> Vec<(ObjectId, Vec<u8>)> {
        (0..count)
            .map(|n| {
                let bytes = vec![n as u8; JUNK as usize];
                (ObjectId::of(kind, &bytes), bytes)
            })
            .collect()
    }

    async fn plant(hub: &TestHub, objects: &[(ObjectId, Vec<u8>)]) -> Vec<ObjectId> {
        for (id, bytes) in objects {
            hub.remote.put(id, bytes).await.unwrap();
        }
        objects.iter().map(|(id, _)| *id).collect()
    }

    /// A hub with one file of 200 bytes (one blob, one manifest) and, ahead of them in the list, `junk`.
    async fn hub_behind(name: &str, junk: &[(ObjectId, Vec<u8>)]) -> (TestHub, Vec<ObjectId>) {
        let hub = hub_with_files(name, &[200]).await;
        assert!(biggest_object(&hub.remote).await < JUNK_LIMIT - JUNK, "premise: every good object fits beside one junk object");
        let ids = plant(&hub, junk).await;
        (hub, ids)
    }

    fn hub_first<'a>(hub: &'a TestHub, first: &[ObjectId]) -> CountingHub<'a> {
        let mut counted = CountingHub::new(&hub.remote);
        counted.first = first.to_vec();
        counted
    }

    /// The `list` calls of one `pull` of a hub of this shape (every round makes the same ones).
    async fn lists_per_round(hub: &TestHub, counted: CountingHub<'_>) -> usize {
        engine_in(&hub.base, "lists").with_pull_limit(JUNK_LIMIT).pull(&counted).await.unwrap();
        counted.lists.load(Ordering::SeqCst)
    }

    /// Premise of the tests below, on a replica of its own: a plain `pull` loop finishes, needs at least 3 rounds, and one of them
    /// stops at the limit having copied nothing (where the loop used to give up).
    async fn assert_a_round_copies_nothing_on_the_way(hub: &TestHub, counted: CountingHub<'_>) {
        let probe = engine_in(&hub.base, "probe").with_pull_limit(JUNK_LIMIT);
        let mut copied = Vec::new();
        loop {
            let report = probe.pull(&counted).await.unwrap();
            copied.push((report.copied, report.byte_limit_reached));
            if !report.byte_limit_reached {
                break;
            }
            assert!(copied.len() < 30, "the probe does not finish: {copied:?}");
        }
        assert!(copied.len() >= 3 && copied.contains(&(0, true)), "premise: {copied:?}");
    }

    async fn assert_the_loop_reaches_the_head(hub: &TestHub, junk: &[ObjectId]) -> Pulled {
        assert_a_round_copies_nothing_on_the_way(hub, hub_first(hub, junk)).await;
        let replica = engine_in(&hub.base, "b").with_pull_limit(JUNK_LIMIT);
        let pulled = pull_to_the_end(&replica, &hub_first(hub, junk), 64).await.unwrap();
        let report = &pulled.report;
        assert!(!report.byte_limit_reached && !report.manifests_withheld, "{report:?}");
        assert_eq!(tips_of(&replica).await, vec![hub.head], "the head of the hub is in the replica");
        assert_eq!(pulled.stop, Stop::Other);
        pulled
    }

    #[tokio::test]
    async fn old_history_over_the_limit_ahead_of_the_head_does_not_stop_the_loop() {
        let (hub, junk) = hub_behind("old-ahead", &junk_manifests(3, 0, 10)).await;
        assert_the_loop_reaches_the_head(&hub, &junk).await;
    }

    #[tokio::test]
    async fn forged_manifests_over_the_limit_ahead_of_the_head_do_not_stop_the_loop() {
        let (hub, junk) = hub_behind("forged-ahead", &junk_manifests(9, 1, 10)).await;
        let pulled = assert_the_loop_reaches_the_head(&hub, &junk).await;
        let forged: HashSet<ObjectId> = pulled.report.forged.iter().copied().collect();
        assert_eq!((pulled.report.forged.len(), forged), (10, junk.into_iter().collect()), "each forged object once, from every round");
    }

    #[tokio::test]
    async fn malformed_manifests_over_the_limit_ahead_of_the_head_do_not_stop_the_loop() {
        let (hub, junk) = hub_behind("malformed-ahead", &junk_bytes(ObjectKind::Manifest, 10)).await;
        assert_the_loop_reaches_the_head(&hub, &junk).await;
    }

    /// The blob phase: the manifests are all held back while the junk blobs fill the round.
    #[tokio::test]
    async fn malformed_blobs_over_the_limit_ahead_of_the_good_one_do_not_stop_the_loop() {
        let (hub, junk) = hub_behind("malformed-blobs", &junk_bytes(ObjectKind::Blob, 10)).await;
        assert_the_loop_reaches_the_head(&hub, &junk).await;
    }

    /// The `<state>.seen` keeps the old history between engines, so a call cut by its rounds is finished by the next one.
    #[tokio::test]
    async fn a_call_cut_short_is_finished_by_a_new_engine_without_reading_the_old_history_again() {
        let (hub, junk) = hub_behind("seen-again", &junk_manifests(3, 0, 10)).await;
        let state = hub.base.join("b-state.json");
        let first = hub_first(&hub, &junk);
        let replica = engine_in(&hub.base, "b").with_pull_limit(JUNK_LIMIT).with_state(&state);
        let cut = pull_to_the_end(&replica, &first, 2).await.unwrap();
        assert!(cut.report.byte_limit_reached, "premise: two rounds do not finish this hub: {:?}", cut.report);
        let noted: Vec<ObjectId> = junk.iter().filter(|id| first.gets_of(id) > 0).copied().collect();
        assert!(!noted.is_empty() && noted.len() < junk.len(), "premise: part of the old history was read: {}", noted.len());
        drop(replica);

        let second = hub_first(&hub, &junk);
        let replica = engine_in(&hub.base, "b").with_pull_limit(JUNK_LIMIT).with_state(&state);
        let pulled = pull_to_the_end(&replica, &second, 64).await.unwrap();

        assert!(!pulled.report.byte_limit_reached && !pulled.report.manifests_withheld, "{:?}", pulled.report);
        let again: Vec<&ObjectId> = noted.iter().filter(|id| second.gets_of(id) > 0).collect();
        assert!(again.is_empty(), "read again: {again:?}");
    }

    /// Past the 256 pending newer epochs the arca reads the same ids again in every round: an id seen twice is not progress.
    #[tokio::test]
    async fn newer_keys_past_the_pending_cap_stop_the_loop_as_stalled() {
        let (hub, junk) = hub_behind("newer-over-cap", &junk_manifests(9, 2, 300)).await;
        let limit = 31 * JUNK;
        assert!((300 - 256) * JUNK > limit, "premise: what does not fit the pending list does not fit a round either");
        let per_round = {
            let counted = hub_first(&hub, &junk);
            engine_in(&hub.base, "lists").with_pull_limit(limit).pull(&counted).await.unwrap();
            counted.lists.load(Ordering::SeqCst)
        };
        let counted = hub_first(&hub, &junk);
        let replica = engine_in(&hub.base, "b").with_pull_limit(limit);

        let pulled = pull_to_the_end(&replica, &counted, 64).await.unwrap();

        let rounds = counted.lists.load(Ordering::SeqCst) / per_round;
        assert!((9..=15).contains(&rounds), "{rounds} rounds");
        assert!(pulled.report.byte_limit_reached && pulled.report.copied > 0, "{:?}", pulled.report);
        assert_eq!(pulled.stop, Stop::Stalled);
    }

    /// One forged manifest and then corrupt ones over the limit: the arca lists the forged one again in every round without reading
    /// it, and reads the corrupt ones again. Nothing new after the first round.
    async fn stuck_on_corrupt_manifests(name: &str) -> (TestHub, Vec<ObjectId>, HashSet<ObjectId>) {
        let mut junk = junk_manifests(9, 1, 1);
        junk.extend(junk_manifests(9, 1, 4));
        let (hub, ids) = hub_behind(name, &junk).await;
        let broken = ids[1..].iter().copied().collect();
        (hub, ids, broken)
    }

    fn corrupting<'a>(hub: &'a TestHub, first: &[ObjectId], broken: &HashSet<ObjectId>) -> CountingHub<'a> {
        let mut counted = hub_first(hub, first);
        counted.broken = broken.clone();
        counted
    }

    #[tokio::test]
    async fn corrupt_manifests_over_the_limit_end_in_the_stalled_texts() {
        let (hub, junk, broken) = stuck_on_corrupt_manifests("corrupt-stalled").await;
        let per_round = lists_per_round(&hub, corrupting(&hub, &junk, &broken)).await;
        let counted = corrupting(&hub, &junk, &broken);
        let replica = engine_in(&hub.base, "b").with_pull_limit(JUNK_LIMIT);

        let pulled = pull_to_the_end(&replica, &counted, 64).await.unwrap();

        let rounds = counted.lists.load(Ordering::SeqCst) / per_round;
        assert_eq!(rounds, 2, "a listed again or a corrupt object counted as new");
        assert!(pulled.report.byte_limit_reached, "{:?}", pulled.report);
        assert_eq!(pulled.report.corrupt.len(), 3, "premise: two corrupt manifests fit a round, the third ends it");
        assert_eq!(pulled.stop, Stop::Stalled);
        let found = " (found: 3 corrupt, 0 missing and 0 unreadable objects)";
        let cycle = deferred_incompleteness(&pulled).err().map(|e| format!("{e:#}"));
        assert_eq!(cycle, Some(format!("{STALLED_CYCLE}{found}")));
        let swap = ensure_pulled(&pulled, false).err().map(|e| format!("{e:#}"));
        assert_eq!(swap, Some(format!("{STALLED_SWAP}{found}")));
    }

    /// A manifest the hub cannot read (what a damaged file in the arca's hub gives) holds nothing back: not the damage text.
    #[tokio::test]
    async fn an_unreadable_manifest_does_not_turn_the_stalled_text_into_the_damage_one() {
        let (hub, junk, broken) = stuck_on_corrupt_manifests("unreadable-manifest").await;
        let bad = plant(&hub, &junk_manifests(9, 1, 1)).await;
        let mut first = bad.clone();
        first.extend(&junk);
        let mut counted = corrupting(&hub, &first, &broken);
        counted.unreadable = bad.iter().copied().collect();
        let replica = engine_in(&hub.base, "b").with_pull_limit(JUNK_LIMIT);

        let pulled = pull_to_the_end(&replica, &counted, 64).await.unwrap();

        assert_eq!(pulled.report.unreadable, bad, "premise: it is reported unreadable");
        let shown = ensure_pulled(&pulled, true).err().map(|e| format!("{e:#}"));
        assert_eq!(shown, Some(format!("{STALLED_CYCLE} (found: 3 corrupt, 0 missing and 1 unreadable objects)")));
    }

    #[tokio::test]
    async fn the_last_allowed_round_with_nothing_new_is_stalled() {
        let (hub, junk, broken) = stuck_on_corrupt_manifests("corrupt-last-round").await;
        let replica = engine_in(&hub.base, "b").with_pull_limit(JUNK_LIMIT);

        let pulled = pull_to_the_end(&replica, &corrupting(&hub, &junk, &broken), 2).await.unwrap();

        assert_eq!(pulled.stop, Stop::Stalled);
    }

    /// The rounds run out on a round that copied nothing but read new junk: it was still going on, the text of today holds.
    #[tokio::test]
    async fn rounds_that_run_out_on_new_junk_are_not_stalled() {
        let (hub, junk) = hub_behind("out-of-rounds", &junk_manifests(9, 1, 10)).await;
        let counted = hub_first(&hub, &junk);
        let replica = engine_in(&hub.base, "b").with_pull_limit(JUNK_LIMIT);

        let pulled = pull_to_the_end(&replica, &counted, 2).await.unwrap();

        assert!(pulled.report.byte_limit_reached, "{:?}", pulled.report);
        assert_eq!(pulled.report.copied, 1, "premise: only the blob, in the first round, so the second copied nothing");
        assert_eq!(pulled.stop, Stop::Other);
    }

    /// With a blob the hub cannot read the manifests stay held back and the classification finds new old ids in every round: going on
    /// for those would only spin, up to the rounds, and end in the same error.
    #[tokio::test]
    async fn an_unreadable_blob_does_not_keep_the_loop_going_for_new_ids() {
        let (hub, junk) = hub_behind("unreadable-blob", &junk_manifests(3, 0, 16)).await;
        let bad = plant(&hub, &junk_bytes(ObjectKind::Blob, 1)).await;
        let mut first = bad.clone();
        first.extend(&junk);
        let hub_of = || {
            let mut counted = hub_first(&hub, &first);
            counted.unreadable = bad.iter().copied().collect();
            counted
        };
        let per_round = lists_per_round(&hub, hub_of()).await;
        let counted = hub_of();
        let replica = engine_in(&hub.base, "b").with_pull_limit(JUNK_LIMIT);

        let pulled = pull_to_the_end(&replica, &counted, 64).await.unwrap();

        assert_eq!(counted.lists.load(Ordering::SeqCst) / per_round, 2, "one round that copied the good blob, one that did not");
        assert!(pulled.report.byte_limit_reached && !pulled.report.foreign_epochs.is_empty(), "premise: the last round found ids: {:?}", pulled.report);
        assert_eq!(pulled.stop, Stop::Other);
        let shown = ensure_pulled(&pulled, true).err().map(|e| format!("{e:#}")).unwrap();
        assert!(shown.contains("the damaged objects counted next") && shown.ends_with("1 unreadable objects)"), "{shown}");
    }

    const STALLED_CYCLE: &str = "the pull stopped at the arca's per-round byte limit before it was complete: nothing was lost, but the last round copied nothing new, so repeating it may stop at the same place (objects on the hub that are read and not kept, such as damaged or forged manifests, use up the limit): if it keeps happening, tell whoever runs the hub";
    const STALLED_SWAP: &str = "the pull stopped at the arca's per-round byte limit before it was complete: the local copy is rebuilt from nothing every time, and the last round copied nothing new, so repeating it may stop at the same place (objects on the hub that are read and not kept use up the limit)";

    /// The texts of a pull cut at the limit, by why it stopped and by what is damaged: only a damaged BLOB is "damage"; a damaged
    /// manifest holds nothing back and is only counted. A push keeps counting every damaged object as damage.
    #[test]
    fn the_texts_of_a_cut_pull_follow_why_it_stopped_and_what_is_damaged() {
        let manifest = ObjectId::of(ObjectKind::Manifest, b"m");
        let cut = ReplicateReport { byte_limit_reached: true, manifests_withheld: true, ..Default::default() };
        let corrupt = ReplicateReport { corrupt: vec![manifest], ..cut.clone() };
        let unreadable = ReplicateReport { unreadable: vec![manifest], ..cut.clone() };
        let pulled = |report: &ReplicateReport, stop| Pulled { report: report.clone(), stop };
        let start = "the pull stopped at the arca's per-round byte limit before it was complete: ";
        let cycle = "nothing was lost, and repeating it goes on from where it stopped (a sync cycle repeats it by itself)";
        let swap = "the local copy is rebuilt from nothing every time, so repeating it does not go on from where it stopped: the hub holds more than this key change can copy";
        let one_corrupt = " (found: 1 corrupt, 0 missing and 0 unreadable objects)";
        let one_unreadable = " (found: 0 corrupt, 0 missing and 1 unreadable objects)";
        let cases = [
            ("stalled, the cycle", pulled(&cut, Stop::Stalled), true, STALLED_CYCLE.to_string()),
            ("stalled, the key change", pulled(&cut, Stop::Stalled), false, STALLED_SWAP.to_string()),
            ("a corrupt manifest, the cycle", pulled(&corrupt, Stop::Other), true, format!("{start}{cycle}{one_corrupt}")),
            ("a corrupt manifest, the key change", pulled(&corrupt, Stop::Other), false, format!("{start}{swap}{one_corrupt}")),
            ("an unreadable manifest, the cycle", pulled(&unreadable, Stop::Other), true, format!("{start}{cycle}{one_unreadable}")),
        ];
        let mut wrong: Vec<String> = cases
            .iter()
            .filter_map(|(name, pulled, resumes, want)| {
                let got = ensure_pulled(pulled, *resumes).err().map(|e| format!("{e:#}"));
                (got.as_ref() != Some(want)).then(|| format!("{name}: got {got:?}, want {want:?}"))
            })
            .collect();
        let pushed = ensure_complete(&corrupt, "push", true).err().map(|e| format!("{e:#}"));
        let damage = format!("the push stopped at the arca's per-round byte limit before it was complete: repeating it may copy nothing more (a corrupt blob larger than the round's limit ends every round at the same place), and the damaged objects counted next may keep holding the manifests back{one_corrupt}");
        if pushed.as_ref() != Some(&damage) {
            wrong.push(format!("a push with a corrupt manifest: got {pushed:?}"));
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_round_that_stopped_at_the_byte_limit_says_so_and_a_damaged_one_keeps_its_counts() {
        // `ReplicateReport` says `Ok` with `byte_limit_reached` or `manifests_withheld` is an incomplete round. The byte limit alone
        // (no object is damaged) must not read as "0 corrupt, 0 missing and 0 unreadable", which looks permanent.
        // Distinct counts (1, 2, 3), so each number has to come from its own field. The limit with nothing held back is not reachable
        // today (the arca sets it together with `manifests_withheld`), but `ReplicateReport` documents it as incomplete on its own.
        let ids = |n: u8| (0..n).map(|i| ObjectId::of(ObjectKind::Blob, &[i])).collect::<Vec<_>>();
        let limit = |what: &str, then: &str, also: &str| format!("the {what} stopped at the arca's per-round byte limit before it was complete: {then}{also}");
        let cycle = "nothing was lost, and repeating it goes on from where it stopped (a sync cycle repeats it by itself)";
        let swap = "the local copy is rebuilt from nothing every time, so repeating it does not go on from where it stopped: the hub holds more than this key change can copy";
        let damage = "repeating it may copy nothing more (a corrupt blob larger than the round's limit ends every round at the same place), and the damaged objects counted next may keep holding the manifests back";
        let damage_swap = "the local copy is rebuilt from nothing every time, and the damaged objects counted next may hold the manifests back";
        let counts = |report: ReplicateReport| ReplicateReport { corrupt: ids(1), missing: ids(2), unreadable: ids(3), ..report };
        let cases: Vec<(&str, ReplicateReport, &str, bool, Option<String>)> = vec![
            ("nothing wrong", ReplicateReport::default(), "pull", true, None),
            ("limit only, no manifest held back", ReplicateReport { byte_limit_reached: true, ..Default::default() }, "pull", true, Some(limit("pull", cycle, ""))),
            ("limit, manifests held back, nothing damaged", ReplicateReport { byte_limit_reached: true, manifests_withheld: true, ..Default::default() }, "pull", true, Some(limit("pull", cycle, ""))),
            ("the word is the one the caller passes", ReplicateReport { byte_limit_reached: true, manifests_withheld: true, ..Default::default() }, "push", true, Some(limit("push", cycle, ""))),
            (
                "damaged and the limit, in the key change: it says the copy starts again, never 'goes on copying'",
                counts(ReplicateReport { manifests_withheld: true, byte_limit_reached: true, ..Default::default() }),
                "pull",
                false,
                Some(limit("pull", damage_swap, " (found: 1 corrupt, 2 missing and 3 unreadable objects)")),
            ),
            ("the key change does not promise to go on",ReplicateReport { byte_limit_reached: true, manifests_withheld: true, ..Default::default() }, "pull", false, Some(limit("pull", swap, ""))),
            (
                "damaged, no limit: the counts, each from its own field",
                counts(ReplicateReport { manifests_withheld: true, ..Default::default() }),
                "pull",
                true,
                Some("the pull was incomplete: 1 corrupt, 2 missing and 3 unreadable objects held the manifests back".to_string()),
            ),
            ("damaged, no limit: the key change has the same text", counts(ReplicateReport { manifests_withheld: true, ..Default::default() }), "pull", false, Some("the pull was incomplete: 1 corrupt, 2 missing and 3 unreadable objects held the manifests back".to_string())),
            ("damaged, no limit: a push says push", counts(ReplicateReport { manifests_withheld: true, ..Default::default() }), "push", true, Some("the push was incomplete: 1 corrupt, 2 missing and 3 unreadable objects held the manifests back".to_string())),
            // not reachable today (a withheld manifest always has a damaged object or the limit behind it); fixed as it is
            ("held back with no cause at all", ReplicateReport { manifests_withheld: true, ..Default::default() }, "pull", true, Some("the pull was incomplete: 0 corrupt, 0 missing and 0 unreadable objects held the manifests back".to_string())),
            (
                "damaged and the limit too: the limit first, no promise that it ends, the counts after",
                counts(ReplicateReport { manifests_withheld: true, byte_limit_reached: true, ..Default::default() }),
                "pull",
                true,
                Some(limit("pull", damage, " (found: 1 corrupt, 2 missing and 3 unreadable objects)")),
            ),
            // one kind at a time, so each of the three has to make a blob count as damaged and be in the counts
            ("limit and only a corrupt object", ReplicateReport { manifests_withheld: true, byte_limit_reached: true, corrupt: ids(1), ..Default::default() }, "pull", true, Some(limit("pull", damage, " (found: 1 corrupt, 0 missing and 0 unreadable objects)"))),
            ("limit and only missing objects", ReplicateReport { manifests_withheld: true, byte_limit_reached: true, missing: ids(2), ..Default::default() }, "pull", true, Some(limit("pull", damage, " (found: 0 corrupt, 2 missing and 0 unreadable objects)"))),
            ("limit and only an unreadable object", ReplicateReport { manifests_withheld: true, byte_limit_reached: true, unreadable: ids(1), ..Default::default() }, "pull", true, Some(limit("pull", damage, " (found: 0 corrupt, 0 missing and 1 unreadable objects)"))),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(name, report, what, resumes, want)| {
                let got = ensure_complete(report, what, *resumes).err().map(|e| format!("{e:#}"));
                (got != *want).then(|| format!("{name}: got {got:?}, want {want:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The arca's other limit of a round, the number of objects written: the same four ways to say it, naming that limit. With
    /// both flags the byte text is the one shown.
    #[test]
    fn a_round_that_stopped_at_the_object_limit_names_that_limit() {
        let ids = |n: u8| (0..n).map(|i| ObjectId::of(ObjectKind::Blob, &[i])).collect::<Vec<_>>();
        let cut = ReplicateReport { object_limit_reached: true, manifests_withheld: true, ..Default::default() };
        let damaged = ReplicateReport { corrupt: ids(1), missing: ids(2), unreadable: ids(3), ..cut.clone() };
        let found = " (found: 1 corrupt, 2 missing and 3 unreadable objects)";
        let said = |then: &str, also: &str| format!("the pull stopped at the arca's per-round object limit before it was complete: {then}{also}");
        let cycle = "nothing was lost, and repeating it goes on from where it stopped (a sync cycle repeats it by itself)";
        let swap = "the local copy is rebuilt from nothing every time, so repeating it does not go on from where it stopped: the hub holds more than this key change can copy";
        let damage = "repeating it may copy nothing more, and the damaged objects counted next may keep holding the manifests back";
        let damage_swap = "the local copy is rebuilt from nothing every time, and the damaged objects counted next may hold the manifests back";
        let cases: Vec<(&str, ReplicateReport, bool, String)> = vec![
            ("the cycle", cut.clone(), true, said(cycle, "")),
            ("the key change", cut.clone(), false, said(swap, "")),
            ("the cycle, damaged", damaged.clone(), true, said(damage, found)),
            ("the key change, damaged", damaged, false, said(damage_swap, found)),
            ("no manifest held back", ReplicateReport { object_limit_reached: true, ..Default::default() }, true, said(cycle, "")),
            (
                "both limits: the byte one",
                ReplicateReport { byte_limit_reached: true, ..cut.clone() },
                true,
                format!("the pull stopped at the arca's per-round byte limit before it was complete: {cycle}"),
            ),
            (
                "both limits, damaged: the whole byte text",
                ReplicateReport { byte_limit_reached: true, corrupt: ids(1), ..cut },
                true,
                "the pull stopped at the arca's per-round byte limit before it was complete: repeating it may copy nothing more (a corrupt blob larger than the round's limit ends every round at the same place), and the damaged objects counted next may keep holding the manifests back (found: 1 corrupt, 0 missing and 0 unreadable objects)".to_string(),
            ),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(name, report, resumes, want)| {
                let got = ensure_complete(report, "pull", *resumes).err().map(|e| format!("{e:#}"));
                (got.as_ref() != Some(want)).then(|| format!("{name}: got {got:?}, want {want:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// P-46 (1), arca#405: a manifest the source lists and does not hand over is in `missing` with NO flag (it holds nothing back, so
    /// the round does not look incomplete by itself). `ensure_complete` must not read that as a complete round: the cycle would go on
    /// without the manifest and the key change would turn the key without seeing it. The text says only what holds in every cause
    /// (a race between the list and the read, a source that lists and never serves; for a push the source is the local disk).
    #[test]
    fn a_manifest_the_source_listed_and_did_not_hand_over_is_not_a_complete_round() {
        let blobs = |n: u8| (0..n).map(|i| ObjectId::of(ObjectKind::Blob, &[i])).collect::<Vec<_>>();
        let manifests = |n: u8| (0..n).map(|i| ObjectId::of(ObjectKind::Manifest, &[i])).collect::<Vec<_>>();
        let said = |what: &str, then: &str| {
            format!("the {what} was incomplete: the source listed 2 manifest(s) it did not hand over (gone between the list and the read, or listed and never served): {then}")
        };
        let said1 = |what: &str, then: &str| said(what, then).replace("listed 2 manifest", "listed 1 manifest");
        let cycle = "the next try reads the source again (a sync cycle repeats it by itself); if every try fails the same way, the source lists it and does not serve it, and only whoever runs it can fix that";
        let swap = "repeating the key change reads the hub again, from nothing";
        let cases: Vec<(&str, ReplicateReport, &str, bool, Option<String>)> = vec![
            ("two manifests, a pull in the sync cycle", ReplicateReport { missing: manifests(2), ..Default::default() }, "pull", true, Some(said("pull", cycle))),
            ("two manifests, a push says push", ReplicateReport { missing: manifests(2), ..Default::default() }, "push", true, Some(said("push", cycle))),
            ("two manifests, the key change does not promise to go on", ReplicateReport { missing: manifests(2), ..Default::default() }, "pull", false, Some(said("pull", swap))),
            // defensive: the arca never reports this (a missing blob always sets `manifests_withheld`); it only pins the filter by kind,
            // and the number counts the manifests only: the blob is not one of the 2
            ("manifests and a blob in `missing`, no flag: only the manifests are counted", ReplicateReport { missing: [manifests(2), blobs(1)].concat(), ..Default::default() }, "pull", true, Some(said("pull", cycle))),
            // a round that was already incomplete keeps its own text, with the missing objects counted as before (a manifest included)
            // with the limit, the limit text comes first, and a missing manifest is not "damage" in it (it holds nothing back)
            (
                "with the limit and only missing manifests: the limit text, no damage",
                ReplicateReport { byte_limit_reached: true, manifests_withheld: true, missing: manifests(2), ..Default::default() },
                "pull",
                true,
                Some("the pull stopped at the arca's per-round byte limit before it was complete: nothing was lost, and repeating it goes on from where it stopped (a sync cycle repeats it by itself)".to_string()),
            ),
            (
                "with the limit, a missing blob and a missing manifest: only the blob is counted",
                ReplicateReport { byte_limit_reached: true, manifests_withheld: true, missing: [manifests(1), blobs(1)].concat(), ..Default::default() },
                "pull",
                true,
                Some("the pull stopped at the arca's per-round byte limit before it was complete: repeating it may copy nothing more (a corrupt blob larger than the round's limit ends every round at the same place), and the damaged objects counted next may keep holding the manifests back (found: 0 corrupt, 1 missing and 0 unreadable objects)".to_string()),
            ),
            ("one manifest, in the singular count", ReplicateReport { missing: manifests(1), ..Default::default() }, "pull", true, Some(said1("pull", cycle))),
            ("a round with nothing missing is complete", ReplicateReport::default(), "pull", true, None),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(name, report, what, resumes, want)| {
                let got = ensure_complete(report, what, *resumes).err().map(|e| format!("{e:#}"));
                (got != *want).then(|| format!("{name}: got {got:?}, want {want:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// `pull_to_the_end` goes on while the round only stopped at the limit; damage that holds every manifest back stops it. A missing
    /// or a corrupt MANIFEST holds nothing back, so it must not stop the loop (it would fail a big hub that a small one finishes).
    #[test]
    fn only_a_missing_or_corrupt_blob_holds_the_manifests_back() {
        let blob = ObjectId::of(ObjectKind::Blob, &[1]);
        let manifest = ObjectId::of(ObjectKind::Manifest, &[2]);
        let cases: Vec<(&str, ReplicateReport, bool)> = vec![
            ("nothing wrong", ReplicateReport::default(), false),
            ("a missing blob", ReplicateReport { missing: vec![blob], ..Default::default() }, true),
            ("a missing manifest", ReplicateReport { missing: vec![manifest], ..Default::default() }, false),
            ("a corrupt blob", ReplicateReport { corrupt: vec![blob], ..Default::default() }, true),
            ("a corrupt manifest", ReplicateReport { corrupt: vec![manifest], ..Default::default() }, false),
            ("a missing manifest and a corrupt blob", ReplicateReport { missing: vec![manifest], corrupt: vec![blob], ..Default::default() }, true),
            ("a missing blob and a missing manifest", ReplicateReport { missing: vec![manifest, blob], ..Default::default() }, true),
            ("only an unreadable object", ReplicateReport { unreadable: vec![blob], ..Default::default() }, false),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(name, report, want)| {
                let got = holds_the_manifests_back(report);
                (got != *want).then(|| format!("{name}: got {got}, want {want}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_name_that_misleads_the_reader_is_shown_with_a_visible_escape() {
        // P-42b (arca): a name written before the arca refused these characters can still be on disk or in a manifest, and the screen
        // and the CLI show it. Each character becomes `<U+XXXX>`, so the person sees that something is there (a name that already
        // has a literal `<U+202E>` looks the same: a limit accepted for now).
        let cases: [(&str, &str); 15] = [
            ("fatura\u{202E}fdp.exe", "fatura<U+202E>fdp.exe"),
            ("a\u{202A}b\u{2066}c\u{2069}d", "a<U+202A>b<U+2066>c<U+2069>d"),
            ("a\u{200B}b.toml", "a<U+200B>b.toml"),
            ("\u{FEFF}x", "<U+FEFF>x"),
            ("x\u{2060}y", "x<U+2060>y"),
            ("x\u{2061}y\u{2064}", "x<U+2061>y<U+2064>"),
            ("x\u{206A}y\u{206F}", "x<U+206A>y<U+206F>"),
            ("x\u{00AD}y", "x<U+00AD>y"),
            ("x\u{115F}y\u{1160}", "x<U+115F>y<U+1160>"),
            ("x\u{3164}y\u{FFA0}", "x<U+3164>y<U+FFA0>"),
            ("x\u{FFF9}y\u{FFFB}", "x<U+FFF9>y<U+FFFB>"),
            ("x\u{2028}y\u{2029}", "x<U+2028>y<U+2029>"),
            // the tags (`U+E0000..=U+E007F`) are invisible ASCII, so they are shown too
            ("x\u{E0001}y\u{E0067}z\u{E007F}", "x<U+E0001>y<U+E0067>z<U+E007F>"),
            // a control character is not "misleading", it is an instruction to the terminal the CLI prints to
            ("a\u{1b}[31mb", "a<U+001B>[31mb"),
            ("a\nb\u{7f}c\u{85}d", "a<U+000A>b<U+007F>c<U+0085>d"),
        ];
        // every case is checked before failing, so a log names each one that broke (a loop that stops at the first hides the rest)
        let wrong: Vec<String> = cases
            .iter()
            .filter(|(name, shown)| display_name(name) != *shown)
            .map(|(name, shown)| format!("{name:?} should show {shown:?} but shows {:?}", display_name(name)))
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_legitimate_name_is_shown_as_it_is() {
        // the marks the arca keeps accepting (LRM, RLM, ALM, ZWJ, ZWNJ), composed text and other scripts stay, and so does what sits
        // right beside each escaped range (U+FFFD, which a non-UTF-8 name becomes, and U+202F, U+FFFC, U+E0080, U+FFA1, U+3165,
        // U+00AE, U+2065, U+1161, U+114F), so widening a range by one is caught. A literal `<U+202E>` stays too.
        let names = [
            "\u{FFFD}",
            "a\u{202F}b",
            "a\u{FFFC}b",
            "a\u{E0080}b",
            "a\u{FFA1}b",
            "a\u{3165}b",
            "a\u{00AE}b",
            "a\u{2065}b",
            "a\u{1161}b",
            "a\u{114F}b",
            "x<U+202E>y",
            "nota.toml",
            "日本語.md",
            "e\u{0301}.md",
            "\u{1F468}\u{200D}\u{1F469}.md",
            "\u{05D0}\u{200F}x",
            "x\u{200E}y\u{061C}z",
            "a\u{200C}b",
            "oauth/slack.json",
            "",
        ];
        let changed: Vec<String> = names.iter().filter(|name| display_name(name) != **name).map(|name| format!("{name:?} shows {:?}", display_name(name))).collect();
        assert!(changed.is_empty(), "{changed:#?}");
    }

    #[test]
    fn the_loser_copy_is_listed_by_its_shown_name_and_the_id_still_matches_the_disk() {
        // `path` is for the person; `id` goes back to `arca_clear_losers` and has to match the file on disk, so it is not touched
        let dir = Path::new("/conflicts");
        let file = dir.join("config").join("fatura\u{202E}fdp.toml.conflito-pa-0011223344556677");
        let copy = LoserCopy { class: Class::Config, path: "fatura\u{202E}fdp.toml".into(), device: "pa".into(), sha_prefix: [0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77], file, edited: false };
        let item = loser_item(dir, &copy);
        assert_eq!(item.path, "fatura<U+202E>fdp.toml");
        assert_eq!(item.id, "config/fatura\u{202E}fdp.toml.conflito-pa-0011223344556677", "the id is the real name on disk");
        assert_eq!(item.device, "pa");
        assert_eq!(item.sha_prefix, "0011223344556677");
    }

    #[test]
    fn a_skipped_login_is_listed_by_its_shown_name() {
        let skipped = vec![
            Skipped { class: Class::Secret, path: "oauth/ok\u{200B}.json".into(), reason: "format character" },
            Skipped { class: Class::Secret, path: "plain.json".into(), reason: "too big" },
            // a vault file is not a login: it stays out of this list whatever its name
            Skipped { class: Class::Vault, path: "v\u{200B}.md".into(), reason: "format character" },
        ];
        let logins = skipped_logins(skipped);
        assert_eq!(
            logins,
            vec![
                SkippedLogin { path: "oauth/ok<U+200B>.json".into(), reason: "format character" },
                SkippedLogin { path: "plain.json".into(), reason: "too big" },
            ]
        );
    }

    #[test]
    fn a_skipped_vault_file_is_listed_by_its_shown_name_with_the_reason_of_the_arca() {
        let skipped = vec![
            Skipped { class: Class::Vault, path: "notas/link.md".into(), reason: "symlink" },
            Skipped { class: Class::Vault, path: "video\u{202E}.mp4".into(), reason: "file too large" },
            // the arca gives "reserved name" to a Windows device name too (manifest.rs, `validate_component`): the filter must go by
            // the name of the arca's work files, not by this reason, or the person's `nul` and a folder named like a work file vanish
            Skipped { class: Class::Vault, path: "nul".into(), reason: "reserved name" },
            Skipped { class: Class::Vault, path: ".arca-new-1/x.md".into(), reason: "reserved name" },
        ];
        assert_eq!(
            skipped_vault_files(&skipped),
            vec![
                SkippedVaultFile { path: "notas/link.md".into(), reason: "symlink" },
                SkippedVaultFile { path: "video<U+202E>.mp4".into(), reason: "file too large" },
                SkippedVaultFile { path: "nul".into(), reason: "reserved name" },
                SkippedVaultFile { path: ".arca-new-1/x.md".into(), reason: "reserved name" },
            ]
        );
    }

    #[test]
    fn the_vault_list_leaves_out_other_classes_and_the_work_files_of_the_arca_and_the_logins_list_leaves_out_the_vault() {
        let skipped = vec![
            Skipped { class: Class::Secret, path: "github.bak".into(), reason: "not accepted by this device" },
            Skipped { class: Class::Config, path: "settings.toml".into(), reason: "file too large" },
            // the arca's own leftovers are not something the person has to look at (same rule as the logins)
            Skipped { class: Class::Vault, path: "notas/.arca-new-12".into(), reason: "reserved name" },
            Skipped { class: Class::Vault, path: "real.md".into(), reason: "symlink" },
        ];
        assert_eq!(skipped_vault_files(&skipped), vec![SkippedVaultFile { path: "real.md".into(), reason: "symlink" }]);
        assert_eq!(skipped_logins(skipped), vec![SkippedLogin { path: "github.bak".into(), reason: "not accepted by this device" }], "no file is in both lists");
        assert!(skipped_vault_files(&[]).is_empty(), "nothing skipped, nothing listed");
    }

    #[test]
    fn the_vault_list_shown_is_cut_at_the_cap_and_says_how_many_more_there_are() {
        assert_eq!(VAULT_SKIPPED_SHOWN, 20, "the cap the owner chose");
        let wrong: Vec<String> = [0usize, 1, 19, 20, 21, 25]
            .into_iter()
            .filter_map(|n| {
                let report = ArcaSyncReport { vault_skipped: (0..n).map(|i| SkippedVaultFile { path: format!("f{i}"), reason: "symlink" }).collect(), ..Default::default() };
                let (shown, more) = report.vault_skipped_shown();
                let expected = (n.min(20), n.saturating_sub(20));
                let first_ok = shown.first().is_none_or(|f| f.path == "f0") && shown.last().is_none_or(|f| f.path == format!("f{}", shown.len() - 1));
                (((shown.len(), more) != expected) || !first_ok).then(|| format!("n={n}: got ({}, {more}), expected {expected:?}", shown.len()))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn the_folder_of_a_kept_original_is_shown_escaped_and_the_id_still_matches_the_disk() {
        // `folder` is for the person (the confirm dialog and the result), `id` goes back to `arca_clear_kept`: it keeps the real name
        let root = Path::new("/home/p/logins");
        let roots = Roots { vault: None, config: None, secret: Some(root.to_path_buf()) };
        let file = root.join("fatura\u{202E}fdp").join(".arca-kept-0011223344556677");
        let original = KeptOriginal { class: Class::Secret, file, sha_prefix: [0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77], edited: false };
        let item = kept_item(&roots, &original);
        assert_eq!(item.folder, "fatura<U+202E>fdp");
        assert_eq!(item.id, "secret/fatura\u{202E}fdp/.arca-kept-0011223344556677", "the id is the real name on disk");
        assert_eq!(item.sha_prefix, "0011223344556677");
        // the class's own folder has no name: it stays empty, not an escape of nothing
        let top = KeptOriginal { class: Class::Secret, file: root.join(".arca-kept-0011223344556677"), sha_prefix: [0; 8], edited: false };
        assert_eq!(kept_item(&roots, &top).folder, "");
    }

    /// P192 (g), arca#515: o `Debug` de uma cópia de conflito `secret` não mostra `id`, `path` nem `sha_prefix` (os dois
    /// primeiros levam o nome do arquivo secreto; o último são 8 bytes do `sha256` do texto claro); `config` e `vault` os mostram.
    #[test]
    fn debug_of_a_loser_item_hides_the_path_and_hash_only_for_the_secret_class() {
        let dir = Path::new("/conflicts");
        let prefix = [0u8, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77];
        let mut wrong: Vec<String> = Vec::new();
        for (class, hidden) in [(Class::Secret, true), (Class::Config, false), (Class::Vault, false)] {
            let file = dir.join("oauth").join("token-github.json.conflito-pa-0011223344556677");
            let copy = LoserCopy { class, path: "token-github.json".into(), device: "pa".into(), sha_prefix: prefix, file, edited: false };
            let item = loser_item(dir, &copy);
            let text = format!("{item:?}");
            for (what, shown) in [
                ("id", format!("id: {:?}", item.id)),
                ("path", format!("path: {:?}", item.path)),
                ("sha_prefix", "sha_prefix: \"0011223344556677\"".to_string()),
            ] {
                if text.contains(&shown) == hidden {
                    wrong.push(format!("{class:?}: {what} {}: {text}", !hidden));
                }
            }
            if hidden {
                for must in ["id: \"<redacted>\"", "path: \"<redacted>\"", "sha_prefix: \"<redacted>\""] {
                    if !text.contains(must) {
                        wrong.push(format!("{class:?}: falta {must:?}: {text}"));
                    }
                }
            }
            if !text.contains(&format!("class: {class:?}")) || !text.contains("device: \"pa\"") || !text.contains("edited: false") {
                wrong.push(format!("{class:?}: falta class/device/edited: {text}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// P192 (g), arca#515: o `Debug` de um arquivo guardado `secret` não mostra `id`, `folder` nem `sha_prefix`; `config` e `vault` os mostram.
    #[test]
    fn debug_of_a_kept_item_hides_the_folder_and_hash_only_for_the_secret_class() {
        let prefix = [0u8, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77];
        let secret_root = Path::new("/home/p/logins");
        let config_root = Path::new("/home/p/config");
        let vault_root = Path::new("/home/p/vault");
        let mut wrong: Vec<String> = Vec::new();
        for (class, root, folder, hidden) in [
            (Class::Secret, secret_root, "token-github", true),
            (Class::Config, config_root, "settings", false),
            (Class::Vault, vault_root, "notes", false),
        ] {
            let roots = Roots {
                vault: Some(vault_root.to_path_buf()),
                config: Some(config_root.to_path_buf()),
                secret: Some(secret_root.to_path_buf()),
            };
            let file = root.join(folder).join(".arca-kept-0011223344556677");
            let original = KeptOriginal { class, file, sha_prefix: prefix, edited: false };
            let item = kept_item(&roots, &original);
            let text = format!("{item:?}");
            for (what, shown) in [
                ("id", format!("id: {:?}", item.id)),
                ("folder", format!("folder: {:?}", item.folder)),
                ("sha_prefix", "sha_prefix: \"0011223344556677\"".to_string()),
            ] {
                if text.contains(&shown) == hidden {
                    wrong.push(format!("{class:?}: {what} {}: {text}", !hidden));
                }
            }
            if hidden {
                for must in ["id: \"<redacted>\"", "folder: \"<redacted>\"", "sha_prefix: \"<redacted>\""] {
                    if !text.contains(must) {
                        wrong.push(format!("{class:?}: falta {must:?}: {text}"));
                    }
                }
            }
            if !text.contains(&format!("class: {class:?}")) || !text.contains("edited: false") {
                wrong.push(format!("{class:?}: falta class/edited: {text}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// P197: the path of a skipped login is a login's file name (the screen shows it on purpose); a stray `{:?}` must not
    /// print it, in `SkippedLogin` nor through `ArcaSyncReport`, while the reason and the report's counts stay.
    #[test]
    fn debug_of_a_skipped_login_hides_the_path_always_and_the_report_hides_its_paths() {
        let mut wrong: Vec<String> = Vec::new();
        for (path, needle) in [("oauth/token-github.json", "token-github"), ("plain.json", "plain.json")] {
            let login = SkippedLogin { path: path.into(), reason: "not a login" };
            let text = format!("{login:?}");
            if text.contains(needle) {
                wrong.push(format!("SkippedLogin: path {path:?} printed: {text}"));
            }
            for must in ["path: \"<redacted>\"", "reason: \"not a login\""] {
                if !text.contains(must) {
                    wrong.push(format!("SkippedLogin: missing {must:?}: {text}"));
                }
            }
            let report = ArcaSyncReport { secret_skipped: vec![login], pulled: 2, ..Default::default() };
            let text = format!("{report:?}");
            if text.contains(needle) {
                wrong.push(format!("ArcaSyncReport: path {path:?} printed: {text}"));
            }
            for must in ["pulled: 2", "reason: \"not a login\""] {
                if !text.contains(must) {
                    wrong.push(format!("ArcaSyncReport: missing {must:?}: {text}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// P197: `LosersCleared` has no class field and comes from clearing conflict copies (`config`/`secret`) and kept files
    /// (any class); in the `Gone` branch the id is whatever the caller asked for. So `Debug` hides every id and keeps the
    /// counts and the reasons.
    #[test]
    fn debug_of_losers_cleared_hides_every_id_and_keeps_the_counts_and_reasons() {
        let cleared = LosersCleared {
            removed: 2,
            not_removed: vec![
                ("secret/github.json.conflito-dev-a-0011223344556677".into(), NotCleared::Edited),
                ("config/settings.toml.conflito-dev-b-0011223344556677".into(), NotCleared::Gone),
                ("token-slack.json".into(), NotCleared::Failed),
            ],
            kept_tmp: 3,
            kept_unprotected: 1,
        };
        let text = format!("{cleared:?}");
        let mut wrong: Vec<String> = Vec::new();
        for leaked in ["github.json", "settings.toml", "secret/", "config/", "token-slack.json"] {
            if text.contains(leaked) {
                wrong.push(format!("LosersCleared: {leaked:?} printed: {text}"));
            }
        }
        for must in ["removed: 2", "kept_tmp: 3", "kept_unprotected: 1", "(\"<redacted>\", Edited)", "(\"<redacted>\", Gone)", "(\"<redacted>\", Failed)"] {
            if !text.contains(must) {
                wrong.push(format!("LosersCleared: missing {must:?}: {text}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_leftover_old_file_that_cannot_be_removed_says_the_cause_that_nothing_was_lost_and_how_it_ends() {
        // P-44 (arca `CleanupBlocked`): the recovery at the start of the cycle could not remove or check the old copy the arca set
        // aside, so the journal stays and every cycle stops here until the cause is gone. The text names the cause (the `kind`), says
        // nothing was lost and that this device does not sync meanwhile, and gives the way out in the words of a cycle, not of the
        // arca's `recover`. It does not tell the person to delete the leftover by hand: if the file beside it was edited, the
        // recovery sets the old copy aside by itself and a hand would not.
        for kind in [std::io::ErrorKind::PermissionDenied, std::io::ErrorKind::ReadOnlyFilesystem] {
            let text = said(EngineError::CleanupBlocked(kind), "finishing an interrupted apply");
            assert!(text.starts_with("finishing an interrupted apply: "), "{text}");
            assert!(text.contains(&kind.to_string()), "the cause is named: {text}");
            assert!(text.contains("Nothing was lost"), "{text}");
            assert!(text.contains("this device does not sync until it is fixed"), "{text}");
            assert!(text.contains("the next cycle finishes it"), "{text}");
            assert!(text.contains("the vault folder or in the MCP logins folder"), "both roots the cycle recovers: {text}");
            assert!(text.contains("`.arca-old-<number>`"), "a way to find the folder, since the error carries no path: {text}");
            assert!(!text.contains("recover"), "the arca's word, not the person's: {text}");
            assert!(!text.to_lowercase().contains("delete"), "no hand deletion: {text}");
        }
    }

    #[test]
    fn a_folder_the_recovery_cannot_open_says_the_cause_that_nothing_was_lost_and_how_it_ends() {
        // arca P-44 (`FolderBlocked`, arca#523): the recovery at the start of the cycle could not open the folder of an entry of the
        // interrupted apply, so the journal stays and every cycle stops here until the cause is gone. The text names the cause (the
        // `kind`), says nothing was lost and that this device does not sync meanwhile, and gives the way out in the words of a cycle,
        // not of the arca's `recover`. Unlike `CleanupBlocked` it does not send the person to look for `.arca-old-<number>`: whether
        // a leftover copy exists in that folder is not known. The error carries no path, so no folder is named.
        for kind in [std::io::ErrorKind::PermissionDenied, std::io::ErrorKind::ReadOnlyFilesystem] {
            let text = said(EngineError::FolderBlocked(kind), "finishing an interrupted apply");
            assert!(text.starts_with("finishing an interrupted apply: "), "{text}");
            assert!(text.contains("a folder the interrupted apply touched cannot be opened"), "{text}");
            assert!(text.contains("so it was not finished"), "{text}");
            assert!(text.contains("fix the permissions of that folder (or the disk problem)"), "the way out: {text}");
            assert!(text.contains(&kind.to_string()), "the cause is named: {text}");
            assert!(text.contains("Nothing was lost"), "{text}");
            assert!(text.contains("this device does not sync until it is fixed"), "{text}");
            assert!(text.contains("the next cycle finishes it"), "{text}");
            assert!(text.contains("the vault folder or in the MCP logins folder"), "both roots the cycle recovers: {text}");
            assert!(!text.contains("recover"), "the arca's word, not the person's: {text}");
            assert!(!text.contains(".arca-old"), "no leftover copy is known to exist: {text}");
        }
    }

    #[test]
    fn only_the_errors_begin_epoch_returns_before_its_first_write_are_refusals() {
        use crate::arca_rotation::{Remedy, RotationError};
        // The refusals: arca-core `begin_epoch` returns each of them before `build_snapshot` puts anything (read in the code; its
        // tests cover `KeyNotRotated`, `EpochOverflow`, `Diverged`, `Interrupted`, `Rollback` and `NeedsNewKey`, not the others).
        // Each one comes with what resolves it, because only the first is cured by another key. They are refusals on a first attempt
        // and on a resume alike.
        for (before_any_write, remedy) in [
            (EngineError::Object(arca_core::Error::KeyNotRotated), Remedy::SameKey),
            (EngineError::Object(arca_core::Error::EpochOverflow), Remedy::NeedsRepair),
            // Only diverging tips are joined by a sync (`merge`); an unreadable manifest blocks the merge and the snapshot alike
            // (`arca_sync.rs`: "cannot be read; refusing to build on them"), so syncing cannot cure it.
            (EngineError::Diverged { tips: 2, rejected: 0 }, Remedy::SyncFirst),
            (EngineError::Diverged { tips: 3, rejected: 0 }, Remedy::SyncFirst),
            (EngineError::Diverged { tips: 1, rejected: 3 }, Remedy::NeedsRepair),
            (EngineError::Diverged { tips: 2, rejected: 1 }, Remedy::NeedsRepair),
            (EngineError::Rollback, Remedy::StorageChanged),
            (EngineError::Interrupted, Remedy::SyncFirst),
            (EngineError::IncompleteApply, Remedy::SyncFirst),
            (EngineError::CorruptJournal, Remedy::NeedsRepair),
            (EngineError::CorruptState, Remedy::NeedsRepair),
            (EngineError::Busy, Remedy::Busy),
            // before `build_snapshot` runs, and only on a first attempt
            (EngineError::HeadNotAccepted { class: Class::Secret }, Remedy::SyncFirst),
        ] {
            for first_attempt in [true, false] {
                let failure = rotation_error_of(before_any_write.clone(), first_attempt);
                assert!(matches!(failure.error, RotationError::Refused(_)), "{before_any_write:?} (first attempt: {first_attempt})");
                assert_eq!(failure.remedy, Some(remedy), "{before_any_write:?} (first attempt: {first_attempt})");
                assert!(failure.error.to_string().contains(remedy.hint()), "the person is told what resolves it: {}", failure.error);
            }
        }
        for first_attempt in [true, false] {
            assert_eq!(rotation_error_of(EngineError::NeedsNewKey { have: 1, found: 2 }, first_attempt), RotationError::NewerEpoch.into());
        }
        // Anything else can come from inside `build_snapshot`, after the blobs or the manifest went out: the person must resume with
        // the same 24 words, so none of these may read as "nothing was changed", on a first attempt or on a resume.
        for may_have_written in [
            EngineError::Store(StoreError::Unavailable(std::io::ErrorKind::TimedOut)),
            EngineError::StateNotSaved,
            EngineError::Io(std::io::ErrorKind::PermissionDenied),
            EngineError::JournalTooLarge,
            // only the `recover` of a cycle returns it (`begin_epoch` never runs it), so it is not a refusal here either
            EngineError::CleanupBlocked(std::io::ErrorKind::PermissionDenied),
            // the same for `FolderBlocked`: it comes from the same `recover`, which `begin_epoch` never runs
            EngineError::FolderBlocked(std::io::ErrorKind::PermissionDenied),
            // an object error that is not one of the two refusals comes from inside `build_snapshot` (sealing, a manifest that does
            // not fit the rules), after the blobs may be out
            EngineError::Object(arca_core::Error::Decrypt),
            EngineError::Object(arca_core::Error::Encrypt),
            EngineError::Object(arca_core::Error::WrongKeyEpoch { found: 2, expected: 1 }),
            EngineError::Object(arca_core::Error::InvalidManifest("too many files")),
            // The arca raises `ManifestTooLarge` from its precheck (before any blob) and, when the projection and the final list
            // differ, from the final `seal` (after the blobs): the two are not told apart here, so it stays a stop. The merge variant
            // is the same error with the text of a merge; nothing here may read either as "nothing was changed".
            EngineError::Object(arca_core::Error::ManifestTooLarge),
            EngineError::Object(arca_core::Error::MergedManifestTooLarge),
        ] {
            for first_attempt in [true, false] {
                let failure = rotation_error_of(may_have_written.clone(), first_attempt);
                assert!(matches!(failure.error, RotationError::Failed(_)), "{may_have_written:?} (first attempt: {first_attempt})");
                assert_eq!(failure.remedy, None, "{may_have_written:?} (first attempt: {first_attempt})");
            }
        }
    }

    #[test]
    fn folders_that_overlap_or_hold_a_parent_dir_are_a_refusal_on_a_first_attempt_and_a_stop_on_a_resume() {
        use crate::arca_rotation::{Remedy, RotationError};
        // `check_disjoint` (arca-core) is the first thing `begin_epoch` does, before the state lock, the disk or the network, so this
        // call wrote nothing and "resume with the same 24 words" would send the person to finish a change that never began. On a resume
        // an earlier attempt may have published the new epoch (the folder was edited in between), so there the person must still keep
        // the phrase: a stop. What to fix is said by the arca's own text (checked below), not by the hint of `NeedsRepair`.
        let errors = [EngineError::OverlappingRoots { first: Class::Vault, second: Class::Secret }, EngineError::ParentDirInRoot { class: Class::Vault }];
        let wrong: Vec<String> = errors
            .iter()
            .flat_map(|error| {
                let first = rotation_error_of(error.clone(), true);
                let resume = rotation_error_of(error.clone(), false);
                let mut wrong = Vec::new();
                if !matches!(first.error, RotationError::Refused(_)) || first.remedy != Some(Remedy::NeedsRepair) {
                    wrong.push(format!("{error:?}, first attempt: {first:?}"));
                }
                if !matches!(resume.error, RotationError::Failed(_)) || resume.remedy != Some(Remedy::NeedsRepair) {
                    wrong.push(format!("{error:?}, resume: {resume:?}"));
                }
                // the text is the arca's own, so the person learns what to change
                if !first.error.to_string().contains(&format!("{error}")) || !resume.error.to_string().contains(&format!("{error}")) {
                    wrong.push(format!("{error:?}: the text does not carry the arca's: {} / {}", first.error, resume.error));
                }
                wrong
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_blob_that_the_rotation_would_re_encrypt_and_cannot_read_is_a_refusal_only_on_a_first_attempt() {
        use crate::arca_rotation::{Remedy, RotationError};
        // Only a first attempt reads blobs (`verify_carried` before any write, `reseal_carried` before the manifest). On a resume nothing
        // does, so one of these errors there is not something this module has proof of, and stays a stop.
        for blob_error in [EngineError::Integrity, EngineError::MissingObject, EngineError::Store(StoreError::Corrupt)] {
            let refused = rotation_error_of(blob_error.clone(), true);
            assert!(matches!(refused.error, RotationError::Refused(_)), "{blob_error:?}: {refused:?}");
            assert_eq!(refused.remedy, Some(Remedy::NeedsRepair), "{blob_error:?}");
            assert!(refused.error.to_string().contains(Remedy::NeedsRepair.hint()), "{}", refused.error);
            let stopped = rotation_error_of(blob_error.clone(), false);
            assert!(matches!(stopped.error, RotationError::Failed(_)), "{blob_error:?}: {stopped:?}");
            assert_eq!(stopped.remedy, None, "{blob_error:?}");
        }
    }

    #[test]
    fn a_busy_engine_in_a_rotation_does_not_promise_a_next_cycle_that_nobody_runs() {
        use crate::arca_rotation::Remedy;
        // `engine_failure` says "this cycle did nothing; the next one tries again", true for the sync loop. A rotation is one call by
        // the person: nobody tries again, so the text must not say so.
        let text = rotation_error_of(EngineError::Busy, true).error.to_string();
        assert!(!text.contains("next one tries again"), "{text}");
        assert!(!text.contains("this cycle did nothing"), "{text}");
        assert!(text.contains(Remedy::Busy.hint()), "{text}");
    }

    #[test]
    fn a_head_this_device_did_not_accept_is_a_refusal_that_says_not_to_sync_what_the_person_does_not_recognise() {
        use crate::arca_rotation::{Remedy, RotationError};
        // `Engine::begin_epoch` returns `HeadNotAccepted` before `build_snapshot` runs (arca-core `499628b`, still true at `c8e0941`), on the first attempt only,
        // so nothing was published: the way out is a sync, but a sync accepts the head as it is, and revoking the lost device's token
        // only stops new publications (a manifest already pulled stays in the store), so who does not recognise the change must not sync.
        for class in [Class::Config, Class::Secret] {
            let failure = rotation_error_of(EngineError::HeadNotAccepted { class }, true);
            assert!(matches!(failure.error, RotationError::Refused(_)), "{failure:?}");
            assert_eq!(failure.remedy, Some(Remedy::SyncFirst), "{failure:?}");
            let text = failure.error.to_string();
            assert!(text.contains(&format!("class {class:?}")), "the class that has no folder is named: {text}");
            assert!(text.contains("If you do not recognise a change made by another device, do not sync"), "{text}");
            assert!(text.contains("revoke the lost device's token on the hub (that only stops new publications"), "{text}");
            assert!(text.contains("look at the newest manifest on the hub first"), "{text}");
            assert!(!text.contains("BEFORE you sync"), "the old advice (revoke, then sync) is gone: {text}");
            assert!(text.contains("nothing was published"), "{text}");
            assert!(!text.contains("24 words"), "no phrase to resume with: {text}");
            assert!(text.contains(Remedy::SyncFirst.hint()), "{text}");
        }
    }

    #[test]
    fn a_class_emptied_by_a_resume_is_a_stop_not_a_refusal_and_does_not_send_to_a_new_key() {
        use crate::arca_rotation::{Remedy, RotationError};
        // On a resume a manifest of the new epoch is already published (`first_attempt` is false), so the stop is real, and the way out
        // is the same phrase with the files back. (The first attempt is the next test.)
        let failure = rotation_error_of(EngineError::ClassEmptied { class: Class::Vault, had: 3 }, false);
        assert!(matches!(failure.error, RotationError::Failed(_)), "{failure:?}");
        assert_eq!(failure.remedy, Some(Remedy::ClassEmptied));
        assert!(failure.error.to_string().contains("SAME 24 words"), "{}", failure.error);
    }

    #[test]
    fn a_class_emptied_on_a_first_attempt_is_a_refusal_with_no_remedy_that_says_nothing_was_published() {
        use crate::arca_rotation::RotationError;
        // Since arca#198 `begin_epoch` has the old head as the base of the floor on a first attempt, so `ClassEmptied` can come before
        // any manifest of the new epoch exists. Not a stop: there is nothing to resume, and the phrase is not mentioned (the screens say
        // what to do with the one they showed). Two classes and two counts, so the text is not one fixed sentence.
        for (class, had) in [(Class::Secret, 2), (Class::Vault, 3)] {
            let failure = rotation_error_of(EngineError::ClassEmptied { class, had }, true);
            let RotationError::Refused(text) = &failure.error else { panic!("a refusal was expected: {failure:?}") };
            assert_eq!(failure.remedy, None, "{failure:?}");
            assert!(text.contains(&format!("class {class:?}")) && text.contains(&format!("lists {had} entries")), "{text}");
            assert!(text.contains(&format!("put back ALL the {class:?} files")), "{text}");
            assert!(text.contains("no new key epoch was published"), "{text}");
            assert!(!text.contains("24 words") && !text.contains("SAME"), "{text}");
            // the blobs the engine's floor leaves behind, and what the sync may do with them
            assert!(text.contains("may already be in this device's local store (no manifest cites them), and the next sync may send them to the hub"), "{text}");
            // the file that unlocks the floor: for the logins it has to be a login name, or the arca does not count it
            assert_eq!(text.contains("a file with a valid login name (letters, digits, `_` or `-`, then `.json`)"), class == Class::Secret, "{text}");
            assert_eq!(text.contains("put any one file in that folder"), class != Class::Secret, "{text}");
        }
    }

    /// Only a stop (`Failed`) with nothing of the new epoch in the store becomes the refusal that says to make a new key (warden ADR
    /// 0004); the other failures, and a stop with a manifest out, are returned as they came.
    #[test]
    fn only_a_stop_with_nothing_published_becomes_the_refusal_to_make_a_new_key() {
        use crate::arca_rotation::{Remedy, RotationError, RotationFailure};
        let stop = || RotationFailure::stopped(None, "the folder cannot be read");
        // The case: a stop and nothing of the new epoch in the store. The real cause stays in the text, the remedy is the new key.
        let refused = a_stop_that_published_nothing_is_a_refusal(stop(), true);
        assert!(matches!(&refused.error, RotationError::Refused(text) if text.contains("the folder cannot be read") && text.contains(Remedy::NothingToResume.hint())), "{refused:?}");
        assert_eq!(refused.remedy, Some(Remedy::NothingToResume));
        // A stop with a manifest out is still a stop: the way out is the same phrase.
        assert_eq!(a_stop_that_published_nothing_is_a_refusal(stop(), false), stop());
        // A refusal, a newer epoch and a stop with its own remedy are not touched, whatever the store says.
        for other in [RotationFailure::refused(Remedy::Busy, "busy"), RotationFailure::from(RotationError::NewerEpoch), RotationFailure::from(RotationError::WordMismatch)] {
            assert_eq!(a_stop_that_published_nothing_is_a_refusal(other.clone(), true), other);
        }
    }

    /// The sign that tells a first attempt from a resume reads the headers of the store, so it does not depend on the key that made a
    /// manifest or on whether the person acknowledged its epoch (`heads` does), and a doubt reads as a resume (a stop).
    #[tokio::test]
    async fn a_rotation_is_a_first_attempt_only_if_no_manifest_of_the_next_epoch_is_in_the_store() {
        use arca_core::crypto::seal;
        use arca_core::object::ObjectKind;
        use arca_core::store::BlobStore;
        fn fresh_store(name: &str) -> (PathBuf, DiskStore) {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "warden-sync-first-attempt-{name}-{}-{}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let store = DiskStore::open(&dir).unwrap();
            (dir, store)
        }
        // an object of kind manifest of that epoch: only its clear header is read, so the body does not have to be a manifest
        async fn put_manifest_of_epoch(store: &DiskStore, epoch: u32, key: u8) {
            let sealed = seal(&EpochKeys::derive(&VaultKey::from_bytes([key; 32]), epoch), ObjectKind::Manifest, b"only the header is read").unwrap();
            store.put(&sealed.id, &sealed.bytes).await.unwrap();
        }

        let (dir, _store) = fresh_store("empty");
        assert!(no_manifest_of_the_next_epoch(dir, 0).await, "an empty store: nothing was published");

        let (dir, store) = fresh_store("current");
        put_manifest_of_epoch(&store, 0, 1).await;
        assert!(no_manifest_of_the_next_epoch(dir, 0).await, "only the current epoch is there");

        // the next epoch, made with a key that is not the one being rotated to: still a manifest of the next epoch
        let (dir, store) = fresh_store("next");
        put_manifest_of_epoch(&store, 0, 1).await;
        put_manifest_of_epoch(&store, 1, 9).await;
        assert!(!no_manifest_of_the_next_epoch(dir.clone(), 0).await, "a manifest of epoch 1 is in the store");
        // the same store seen from a device that already is at epoch 1: epoch 2 is the next one, and none is there
        assert!(no_manifest_of_the_next_epoch(dir, 1).await);

        // a doubt (a manifest whose header does not decode) is the harmless reading: a stop
        let (dir, store) = fresh_store("doubt");
        store.put(&ObjectId::of(ObjectKind::Manifest, b"garbage"), b"garbage").await.unwrap();
        assert!(!no_manifest_of_the_next_epoch(dir, 0).await);
        // no next epoch to publish
        let (dir, _store) = fresh_store("overflow");
        assert!(!no_manifest_of_the_next_epoch(dir, u32::MAX).await);
    }

    #[test]
    fn a_busy_engine_says_another_program_has_the_vault_and_that_the_next_cycle_tries_again() {
        let message = said(EngineError::Busy, "merging");
        assert!(message.starts_with("merging: "), "{message}");
        assert!(message.contains("another program is using this vault or Warden's sync state"), "{message}");
        assert!(message.contains("this cycle did nothing"), "{message}");
        assert!(message.contains("the next one tries again"), "{message}");
    }

    /// The error cannot tell its causes apart, so the whole text is the advice and its ORDER matters: the person whose own new key
    /// stopped half way reads first not to replace the key and not to acknowledge the epoch. It names MAKING a new key, so it does
    /// not catch a swap that stopped half way (that one is run again). The first sentence claims only that a newer key is announced.
    /// Right after the person's own change stopped, the cycle usually stops earlier, in `heads_failure`.
    #[test]
    fn a_newer_key_epoch_puts_the_resume_of_a_half_done_change_before_replacing_the_key() {
        assert_eq!(
            said(EngineError::NeedsNewKey { have: 1, found: 2 }, "merging"),
            "merging: a newer key is announced for this vault (epoch 2; this device has 1), so this cycle did nothing. If this device started making a new key and the change stopped half way, do not replace the key and do not acknowledge the epoch: finish it with the same 24 words (`/arca rotate resume` in the CLI; \"Resume an interrupted change…\" in the desktop). If another device of yours or one you trust changed the key, replace this device's key to get the new one (`/arca swap offer`; desktop: \"Replace this device's key with the newer one\"), and on the device that changed the key hand it over (`/arca swap grant`; desktop: \"Hand the new key to a device on the old key\"). If you do not recognise it, look at the pending epochs first and only then acknowledge them: the epoch of an object is not authenticated, so anyone who holds the old key can forge one."
        );
    }

    #[test]
    fn a_state_that_was_not_saved_says_the_change_was_made_and_that_repeating_it_is_safe() {
        let message = said(EngineError::StateNotSaved, "applying");
        assert!(message.starts_with("applying: "), "{message}");
        assert!(message.contains("the change was made"), "{message}");
        assert!(message.contains("sync state could not be saved"), "{message}");
        assert!(message.contains("repeats it safely"), "{message}");
    }

    /// Any other failure reads as it did before: what the cycle was doing, then the arca's own message.
    #[test]
    fn any_other_failure_keeps_what_the_cycle_was_doing_and_the_arcas_message() {
        let message = said(EngineError::Rollback, "applying");
        assert!(message.starts_with("applying: "), "{message}");
        assert!(message.ends_with(&EngineError::Rollback.to_string()), "{message}");
    }

    /// The arca's own text for `MergedManifestTooLarge` ("this needs a smaller vault on one of the devices") holds only while some
    /// device still publishes; with every device stuck on two tips nobody takes a snapshot. The text names the cause, says the cycle
    /// sent nothing and this step applied nothing (the error leaves the cycle before both; the losers of `config` and `secret` conflicts may already be
    /// saved, so it never says nothing changed), and gives the way out only as a condition. Read in the code, not run by a cycle test.
    #[test]
    fn a_merge_that_is_too_large_says_why_and_gives_the_way_out_only_as_a_condition() {
        let message = said(EngineError::Object(arca_core::Error::MergedManifestTooLarge), "merging");
        assert_eq!(
            message,
            "merging: two versions in the store list, together, more files (or longer paths) than one manifest can hold, so they could not be merged; this cycle sent nothing and this step applied nothing. If another device is still syncing, removing files on it can let a later cycle merge its newer version (if the two devices never merged before, removing a file the other device also has with the same content does not help); if every device shows this, none can publish a smaller version and it does not clear by itself."
        );
    }

    /// The snapshot's `ManifestTooLarge` keeps the arca's text: there the person can act (the snapshot is of this device's own folder).
    #[test]
    fn a_snapshot_that_is_too_large_keeps_the_arcas_text_that_says_to_remove_files() {
        let message = said(EngineError::Object(arca_core::Error::ManifestTooLarge), "writing the first manifest");
        assert!(message.starts_with("writing the first manifest: "), "{message}");
        assert!(message.contains(&EngineError::Object(arca_core::Error::ManifestTooLarge).to_string()), "{message}");
        assert!(message.contains("remove files or use shorter relative paths"), "{message}");
    }

    /// The error of a real manifest over `MAX_FILES`, made by the arca's own `validate` and not by a copied string: a `rev` bump that
    /// changes its text breaks the tests below instead of leaving the swap in `merge_failure` dead.
    fn too_many_files_error() -> arca_core::Error {
        use arca_core::manifest::{Class, MAX_FILES};
        let entry = |i: usize| FileEntry {
            path: format!("{i:06}.md"),
            class: Class::Vault,
            blob: Hash32([0xAA; 32]),
            size: 1,
            sha256: Hash32([0xBB; 32]),
        };
        let manifest = Manifest {
            format_version: arca_core::FORMAT_VERSION as u16,
            key_epoch: 1,
            base_version: None,
            merged_from: vec![],
            counter: 1,
            device: "disp-a".to_string(),
            created_at: 1_793_455_331_000,
            files: (0..=MAX_FILES).map(entry).collect(),
        };
        assert_eq!(manifest.files.len(), MAX_FILES + 1);
        let error = manifest.validate().unwrap_err();
        assert!(matches!(error, arca_core::Error::InvalidManifest(_)), "{error:?}");
        error
    }

    /// The count over `MAX_FILES` is the likely way a merge overflows (the 64 MiB of JSON only comes first with paths averaging
    /// ~480 bytes), and `seal` checks the count BEFORE the bytes, so with both caps over it is the one the person sees. It reads as the
    /// merge text of `MergedManifestTooLarge`, not as the arca's generic "invalid manifest: too many files" (twice, with the chain).
    #[test]
    fn a_merge_over_the_file_count_says_the_merge_text_and_not_the_generic_one() {
        let swapped = format!("{:#}", merge_failure(EngineError::Object(too_many_files_error())));
        let merged = said(EngineError::Object(arca_core::Error::MergedManifestTooLarge), "merging, and keeping the losers of config and secret conflicts");
        assert_eq!(swapped, merged);
        assert!(swapped.starts_with("merging, and keeping the losers of config and secret conflicts: "), "{swapped}");
        assert!(!swapped.contains("too many files"), "{swapped}");
    }

    /// Outside the merge (the snapshot, the rotation) the same count error keeps the arca's text: there the person can remove files.
    #[test]
    fn the_file_count_error_outside_a_merge_keeps_the_arcas_text() {
        let message = said(EngineError::Object(too_many_files_error()), "writing the first arca manifest");
        assert!(message.starts_with("writing the first arca manifest: "), "{message}");
        assert!(message.contains("too many files"), "{message}");
        assert!(!message.contains("could not be merged"), "{message}");
    }

    /// Only the count is swapped: another invalid manifest in the merge (here the case-fold collision) stays generic.
    #[test]
    fn another_invalid_manifest_in_a_merge_stays_generic() {
        let message = format!("{:#}", merge_failure(EngineError::Object(arca_core::Error::InvalidManifest("paths differ only by case"))));
        assert!(message.starts_with("merging, and keeping the losers of config and secret conflicts: "), "{message}");
        assert!(message.contains("paths differ only by case"), "{message}");
        assert!(!message.contains("could not be merged"), "{message}");
    }

    /// The error by bytes goes through `merge_failure` with the same merge text it has through `engine_failure` (the #496 test fixes
    /// the whole text).
    #[test]
    fn a_merge_over_the_json_ceiling_keeps_the_merge_text_through_merge_failure() {
        let through = format!("{:#}", merge_failure(EngineError::Object(arca_core::Error::MergedManifestTooLarge)));
        let direct = said(EngineError::Object(arca_core::Error::MergedManifestTooLarge), "merging, and keeping the losers of config and secret conflicts");
        assert_eq!(through, direct);
        assert!(through.contains("could not be merged"), "{through}");
    }

    /// The arca's own text for `LocalChanges` ("take a snapshot first") is false in the cycle, which takes the snapshot at its start
    /// (the apply and the `recover` of the cycle both read it). Causes that repeat every cycle: a file edited or removed while the
    /// cycle ran (no snapshot is taken while the tip is not what the folder reflects), a link or a folder in the place of a file, a file
    /// over the size limit; and the arca's own temporary file replaced (`apply.rs` `commit`), which passes. The error carries no path,
    /// so the text names none, and it claims no state of the folder (the `recover` may have finished earlier entries).
    #[test]
    fn local_changes_in_the_cycle_do_not_tell_the_person_to_take_a_snapshot() {
        let text = |what: &str| {
            format!("{what}: this step stopped because a file or folder on this computer differs from what the sync expected (a file edited or removed while the cycle ran, a very large file, or a link, a file or a folder in the place of one of another kind). The next cycle tries again; if it stops here every time, copy any edit you made to that file somewhere else first (it is lost when the file goes back), then put the file back as it was or move it out of the vault, and this device does not sync until then")
        };
        let wrong: Vec<String> = ["applying what other devices changed to the vault", "finishing an interrupted apply"]
            .iter()
            .filter_map(|what| {
                let got = said(EngineError::LocalChanges, what);
                (got != text(what)).then(|| format!("{what}: got {got:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(!said(EngineError::LocalChanges, "applying").contains("snapshot"), "no advice that the cycle already followed");
    }

    // ---------- turning the mode on after the Pull (`arca_enable_after_pull`) ----------

    use crate::arca_mode::{load_mode, mode_path_for};
    use crate::manifest::{save_manifest, SyncManifest};
    use crate::ArweaveClient;
    use std::path::PathBuf;

    struct Device {
        base: PathBuf,
        engine: SyncEngine,
    }

    fn device(name: &str) -> Device {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let base = std::env::temp_dir().join(format!(
            "warden-sync-enable-after-pull-{name}-{}-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(base.join("vault")).unwrap();
        // A gateway nobody listens on: a Pull that reaches for it fails at once instead of going to the real network.
        let dead = ArweaveClient::new("http://127.0.0.1:1/graphql", "http://127.0.0.1:1");
        let engine = SyncEngine::new(base.join("vault"), base.join("config.toml"), base.join("sync_secrets.json"), base.join("sync_manifest.json"))
            .with_arweave_client(dead)
            .with_oauth_dir(base.join("mcp_oauth"));
        Device { base, engine }
    }

    fn device_with_key(name: &str) -> Device {
        let device = device(name);
        device.engine.init_fresh().unwrap();
        device
    }

    // ---------- the key epoch saved with the key (warden ADR 0002) ----------

    /// The epoch every manifest in the arca's own store says in its header (the clear-text part, before the cipher text).
    async fn epochs_in_store(device: &Device) -> Vec<u32> {
        use arca_core::envelope::Header;
        use arca_core::object::ObjectKind;
        use arca_core::store::BlobStore;
        let store = DiskStore::open(store_path_for(&device.base.join("sync_manifest.json"))).unwrap();
        let mut epochs = Vec::new();
        for id in store.list(ObjectKind::Manifest).await.unwrap() {
            let bytes = store.get(&id).await.unwrap().expect("a listed manifest is there");
            epochs.push(Header::decode(&bytes).unwrap().0.key_epoch);
        }
        epochs
    }

    fn save_epoch(device: &Device, epoch: u32) {
        let path = device.base.join("sync_secrets.json");
        let mut secrets = crate::manifest::load_secrets(&path).unwrap().unwrap();
        secrets.key_epoch = epoch;
        crate::manifest::save_secrets(&path, &secrets).unwrap();
    }

    #[test]
    fn the_arca_subkeys_come_from_the_epoch_saved_with_the_key() {
        let mut secrets = crate::manifest::generate_secrets();
        assert_eq!(epoch_keys(&secrets).epoch(), 0);
        secrets.key_epoch = 2;
        assert_eq!(epoch_keys(&secrets).epoch(), 2);
    }

    #[tokio::test]
    async fn turning_the_mode_on_writes_the_first_manifest_at_the_saved_epoch() {
        let device = device_with_key("epoch-two");
        save_epoch(&device, 2);
        std::fs::write(device.base.join("vault/note.md"), b"hello").unwrap();
        device.engine.arca_enable_after_pull(false, false, 7).await.unwrap();
        assert_eq!(epochs_in_store(&device).await, vec![2]);
    }

    #[tokio::test]
    async fn a_vault_with_no_saved_epoch_still_writes_epoch_zero() {
        let device = device_with_key("epoch-zero");
        std::fs::write(device.base.join("vault/note.md"), b"hello").unwrap();
        device.engine.arca_enable_after_pull(false, false, 7).await.unwrap();
        assert_eq!(epochs_in_store(&device).await, vec![0]);
    }

    // ---------- rotating the key (warden ADR 0002, arca ADR 0018) ----------

    use crate::arca_rotation::{PendingRotation, RotationError};

    async fn device_in_arca_mode(name: &str) -> Device {
        let device = device_with_key(name);
        std::fs::write(device.base.join("vault/note.md"), b"hello").unwrap();
        device.engine.arca_enable_after_pull(false, false, 7).await.unwrap();
        device
    }

    fn secrets_path_of(device: &Device) -> PathBuf {
        device.base.join("sync_secrets.json")
    }

    fn secrets_of(device: &Device) -> crate::manifest::SyncSecrets {
        crate::manifest::load_secrets(&secrets_path_of(device)).unwrap().unwrap()
    }

    /// `(epoch, id)` of every manifest in the arca's own store, ascending.
    async fn manifests_in_store(device: &Device) -> Vec<(u32, ObjectId)> {
        use arca_core::envelope::Header;
        use arca_core::object::ObjectKind;
        use arca_core::store::BlobStore;
        let store = DiskStore::open(store_path_for(&device.base.join("sync_manifest.json"))).unwrap();
        let mut found = Vec::new();
        for id in store.list(ObjectKind::Manifest).await.unwrap() {
            let bytes = store.get(&id).await.unwrap().expect("a listed manifest is there");
            found.push((Header::decode(&bytes).unwrap().0.key_epoch, id));
        }
        found.sort_by_key(|(epoch, id)| (*epoch, id.hash));
        found
    }

    fn epochs_of(found: &[(u32, ObjectId)]) -> Vec<u32> {
        found.iter().map(|(epoch, _)| *epoch).collect()
    }

    /// The words the person is asked to type back, read off the phrase.
    fn asked_words(pending: &PendingRotation) -> Vec<String> {
        let phrase = pending.phrase().unwrap();
        let words: Vec<&str> = phrase.words().collect();
        pending.positions().iter().map(|position| words[position - 1].to_string()).collect()
    }

    async fn confirm_with(pending: PendingRotation, device: &Device, words: &[String], revoked: bool) -> Result<(), RotationError> {
        let refs: Vec<&str> = words.iter().map(String::as_str).collect();
        pending.confirm(&refs, revoked, &device.engine, 100).await
    }

    async fn rotate(device: &Device) -> Result<(), RotationError> {
        let pending = PendingRotation::generate().unwrap();
        let words = asked_words(&pending);
        confirm_with(pending, device, &words, true).await
    }

    // ---------- vault paths with and without `..`, plain or through a link (P187, item 2; P189) ----------

    /// A device whose vault folder is written as `vault_of(base)`: the person's `vault_path` can hold a `..`, be a plain path or
    /// be a link (P189). `vault_of` runs before the engine exists, so it is where a test makes the folders or links the path goes
    /// through: `Vault::new` creates its root (`create_dir_all`, which walks a `..`), so a folder the path names would be made as
    /// a plain one by the time the engine is built.
    fn device_with_vault_at(name: &str, vault_of: impl FnOnce(&Path) -> PathBuf) -> Device {
        device_with_vault_and_logins_at(name, vault_of, |base| base.join("mcp_oauth"))
    }

    /// Like `device_with_vault_at`, with the logins folder written as `logins_of(base)` (it is beside the manifest in production, and not in every host).
    fn device_with_vault_and_logins_at(name: &str, vault_of: impl FnOnce(&Path) -> PathBuf, logins_of: impl FnOnce(&Path) -> PathBuf) -> Device {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let base = std::env::temp_dir().join(format!(
            "warden-sync-vault-path-{name}-{}-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&base).unwrap();
        let dead = ArweaveClient::new("http://127.0.0.1:1/graphql", "http://127.0.0.1:1");
        let engine = SyncEngine::new(vault_of(&base), base.join("config.toml"), base.join("sync_secrets.json"), base.join("sync_manifest.json"))
            .with_arweave_client(dead)
            .with_oauth_dir(logins_of(&base));
        engine.init_fresh().unwrap();
        Device { base, engine }
    }

    /// How many file blobs the arca's own store holds (one per distinct file content the snapshot read).
    async fn blobs_in_store(device: &Device) -> usize {
        use arca_core::object::ObjectKind;
        use arca_core::store::BlobStore;
        DiskStore::open(store_path_for(&device.base.join("sync_manifest.json"))).unwrap().list(ObjectKind::Blob).await.unwrap().len()
    }

    #[tokio::test]
    async fn a_vault_path_with_a_parent_dir_is_synced_where_it_really_leads() {
        // `x/../vault` is the folder `vault` beside `x`. The arca refuses a `..` in a root (it compares the text), so the Warden hands it the real path.
        let device = device_with_vault_at("plain", |base| base.join("x").join("..").join("vault"));
        std::fs::create_dir_all(device.base.join("x")).unwrap();
        std::fs::create_dir_all(device.base.join("vault")).unwrap();
        std::fs::write(device.base.join("vault/note.md"), b"hello").unwrap();
        let enabled = device.engine.arca_enable_after_pull(false, false, 7).await;
        assert!(enabled.is_ok(), "{enabled:?}");
        assert_eq!(epochs_in_store(&device).await, vec![0]);
        assert_eq!(blobs_in_store(&device).await, 1, "the file under the vault was read");
        assert!(!device.base.join("x/vault").exists(), "nothing is made under `x`");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_parent_dir_after_a_link_goes_to_the_parent_of_the_real_folder_and_not_of_the_link() {
        // `link/..` is the parent of where `link` points (`real`), not the folder that holds `link` (`base`): taking the `..` off the text would sync `base/vault`.
        let device = device_with_vault_at("link", |base| {
            std::fs::create_dir_all(base.join("real/sub")).unwrap();
            std::os::unix::fs::symlink(base.join("real/sub"), base.join("link")).unwrap();
            base.join("link").join("..").join("vault")
        });
        std::fs::create_dir_all(device.base.join("real/vault")).unwrap();
        std::fs::write(device.base.join("real/vault/note.md"), b"right").unwrap();
        std::fs::create_dir_all(device.base.join("vault")).unwrap();
        std::fs::write(device.base.join("vault/wrong-1.md"), b"wrong one").unwrap();
        std::fs::write(device.base.join("vault/wrong-2.md"), b"wrong two").unwrap();
        let enabled = device.engine.arca_enable_after_pull(false, false, 7).await;
        assert!(enabled.is_ok(), "{enabled:?}");
        assert_eq!(blobs_in_store(&device).await, 1, "only the file of the real folder was read");
    }

    #[tokio::test]
    async fn a_parent_dir_that_makes_the_vault_hold_the_sync_key_is_refused_and_nothing_is_written() {
        // `vault/..` is the folder that holds `vault`, the sync key, the manifest and the arca's store: syncing it as the vault would send
        // the key to the hub as a file. The `..` was refused before only by accident, so a path that now goes through must not open this.
        let device = device_with_vault_at("holds-key", |base| base.join("vault").join(".."));
        let message = device.engine.arca_enable_after_pull(false, false, 7).await.expect_err("a vault that holds the sync key is refused").to_string();
        assert!(message.contains("sync_secrets.json") && message.contains("holds"), "{message}");
        assert!(!store_path_for(&device.base.join("sync_manifest.json")).exists(), "the arca's store was not opened");
        assert!(load_mode(&mode_path_for(&device.base.join("sync_manifest.json"))).unwrap().is_none(), "the mode was not turned on");
    }

    #[tokio::test]
    async fn a_parent_dir_that_leads_to_or_into_a_folder_of_clear_text_files_is_refused() {
        // The logins folder (the logins are not accepted here, so nothing else looks at it) and the conflicts folder hold clear text. The vault may be
        // the folder, inside it, or above it. "above" has its own case: with the logins folder beside the manifest (production) a vault above it holds the
        // manifest too and the first guard refuses it ("holds"), so only a logins folder somewhere else reaches the second half of the check.
        // (name, where the vault path goes from `base`, where the logins folder is, the folder the error must name)
        let cases: [(&str, &[&str], &str, &str); 4] = [
            ("logins", &["x", "..", "mcp_oauth"], "mcp_oauth", "mcp_oauth"),
            ("inside-logins", &["mcp_oauth", "sub", "..", "other"], "mcp_oauth", "mcp_oauth"),
            ("conflicts", &["x", "..", "arca-conflicts"], "mcp_oauth", "arca-conflicts"),
            ("above-logins-elsewhere", &["elsewhere", "x", ".."], "elsewhere/mcp_oauth", "elsewhere/mcp_oauth"),
        ];
        let mut wrong = Vec::new();
        for (name, parts, logins, named) in cases {
            let device = device_with_vault_and_logins_at(
                name,
                |base| {
                    std::fs::create_dir_all(base.join("x")).unwrap();
                    std::fs::create_dir_all(base.join("elsewhere/x")).unwrap();
                    std::fs::create_dir_all(base.join("mcp_oauth/sub")).unwrap();
                    std::fs::create_dir_all(base.join("arca-conflicts")).unwrap();
                    parts.iter().fold(base.to_path_buf(), |path, part| path.join(part))
                },
                |base| base.join(logins),
            );
            std::fs::create_dir_all(device.base.join(logins)).unwrap();
            std::fs::write(device.base.join(logins).join("token.json"), b"secret").unwrap();
            let result = device.engine.arca_enable_after_pull(false, false, 7).await;
            let manifest = device.base.join("sync_manifest.json");
            match result {
                Err(e) if e.to_string().contains(&format!("overlaps {}", device.base.join(named).display())) => {}
                other => wrong.push(format!("{name}: {other:?}")),
            }
            if store_path_for(&manifest).exists() {
                wrong.push(format!("{name}: the arca's store was opened"));
            }
            if load_mode(&mode_path_for(&manifest)).unwrap().is_some() {
                wrong.push(format!("{name}: the mode was turned on"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[tokio::test]
    async fn a_vault_path_without_a_parent_dir_that_holds_the_sync_key_is_refused_and_nothing_is_written() {
        let device = device_with_vault_at("plain-holds-key", |base| base.to_path_buf());
        let message = device.engine.arca_enable_after_pull(false, false, 7).await.expect_err("a vault that holds the sync key is refused").to_string();
        assert!(message.contains("sync_secrets.json") && message.contains("holds"), "{message}");
        assert!(!store_path_for(&device.base.join("sync_manifest.json")).exists(), "the arca's store was not opened");
        assert!(load_mode(&mode_path_for(&device.base.join("sync_manifest.json"))).unwrap().is_none(), "the mode was not turned on");
    }

    #[tokio::test]
    async fn a_vault_path_that_is_a_warden_file_is_refused_with_the_guard_message() {
        let base = std::env::temp_dir().join(format!(
            "warden-sync-file-as-vault-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let dead = ArweaveClient::new("http://127.0.0.1:1/graphql", "http://127.0.0.1:1");
        let (config, secrets, manifest) = (base.join("config.toml"), base.join("sync_secrets.json"), base.join("sync_manifest.json"));
        // Initialize first with a real folder: `Vault::new` creates its root, so the file has to exist before it becomes the root.
        SyncEngine::new(base.join("vault"), config.clone(), secrets.clone(), manifest.clone()).with_arweave_client(dead).init_fresh().unwrap();
        let engine = SyncEngine::new(secrets.clone(), config, secrets, manifest.clone());
        let error = engine.arca_enable_with(false, false, 7).await.expect_err("a file cannot be the vault folder").to_string();
        assert!(error.contains("sync_secrets.json") && error.contains("holds"), "{error}");
        assert!(!store_path_for(&manifest).exists(), "the arca's store was not opened");
        assert!(load_mode(&mode_path_for(&manifest)).unwrap().is_none(), "the mode was not turned on");
    }

    #[test]
    fn a_vault_holding_any_one_warden_file_is_refused() {
        // One folder per kept file (key, manifest, config), the other Warden paths outside the vault: each check has to catch its own.
        let mut wrong = Vec::new();
        for kept in ["sync_secrets.json", "sync_manifest.json", "config.toml"] {
            let base = std::env::temp_dir().join(format!(
                "warden-sync-kept-{kept}-{}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            let vault = base.join("vault");
            let outside = base.join("outside");
            std::fs::create_dir_all(&vault).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            let at = |name: &str| if name == kept { vault.join(name) } else { outside.join(name) };
            let engine = SyncEngine::new(vault.clone(), at("config.toml"), at("sync_secrets.json"), at("sync_manifest.json")).with_oauth_dir(base.join("mcp_oauth"));
            match engine.vault_root_for_roots() {
                Err(e) => {
                    let message = e.to_string();
                    if !(message.contains("holds") && message.contains(kept)) {
                        wrong.push(format!("{kept}: wrong message: {message}"));
                    }
                }
                Ok(_) => wrong.push(format!("{kept}: accepted")),
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_vault_holding_only_the_arca_store_or_state_of_a_symlinked_manifest_is_refused() {
        // `arca-store` and `arca_state.json` live beside the manifest, so a plain layout cannot put only one of them in the vault.
        // With the manifest (and the other one) linked outside, the kept entry being checked is the one that refuses.
        let mut wrong = Vec::new();
        for kept in ["arca-store", "arca_state.json"] {
            let base = std::env::temp_dir().join(format!(
                "warden-sync-kept-{kept}-{}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            let vault = base.join("vault");
            let outside = base.join("outside");
            std::fs::create_dir_all(&vault).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("sync_manifest.json"), b"{}").unwrap();
            std::os::unix::fs::symlink(outside.join("sync_manifest.json"), vault.join("sync_manifest.json")).unwrap();
            // The conflicts folder is the sibling of the manifest: link it outside too, so the overlap check cannot refuse instead.
            std::fs::create_dir_all(outside.join("arca-conflicts")).unwrap();
            std::os::unix::fs::symlink(outside.join("arca-conflicts"), vault.join("arca-conflicts")).unwrap();
            std::fs::create_dir_all(outside.join("arca-store")).unwrap();
            if kept == "arca-store" {
                std::fs::create_dir_all(vault.join("arca-store")).unwrap();
            } else {
                std::os::unix::fs::symlink(outside.join("arca-store"), vault.join("arca-store")).unwrap();
            }
            if kept == "arca_state.json" {
                std::fs::write(vault.join("arca_state.json"), b"{}").unwrap();
            } else {
                std::fs::write(outside.join("arca_state.json"), b"{}").unwrap();
                std::os::unix::fs::symlink(outside.join("arca_state.json"), vault.join("arca_state.json")).unwrap();
            }
            let engine = SyncEngine::new(vault.clone(), base.join("config.toml"), base.join("sync_secrets.json"), vault.join("sync_manifest.json")).with_oauth_dir(base.join("mcp_oauth"));
            match engine.vault_root_for_roots() {
                Err(e) => {
                    let message = e.to_string();
                    if !(message.contains("holds") && message.contains(kept)) {
                        wrong.push(format!("{kept}: wrong message: {message}"));
                    }
                }
                Ok(_) => wrong.push(format!("{kept}: accepted")),
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[tokio::test]
    async fn a_vault_path_without_a_parent_dir_that_leads_to_or_into_a_folder_of_clear_text_files_is_refused() {
        // The same four places as the `..` case, now with plain paths: with the logins not accepted, nothing else looks at them.
        let cases: [(&str, &[&str], &str, &str); 4] = [
            ("logins", &["mcp_oauth"], "mcp_oauth", "mcp_oauth"),
            ("inside-logins", &["mcp_oauth", "sub"], "mcp_oauth", "mcp_oauth"),
            ("conflicts", &["arca-conflicts"], "mcp_oauth", "arca-conflicts"),
            ("above-logins-elsewhere", &["elsewhere"], "elsewhere/mcp_oauth", "elsewhere/mcp_oauth"),
        ];
        let mut wrong = Vec::new();
        for (name, parts, logins, named) in cases {
            let device = device_with_vault_and_logins_at(
                name,
                |base| {
                    std::fs::create_dir_all(base.join("mcp_oauth/sub")).unwrap();
                    std::fs::create_dir_all(base.join("arca-conflicts")).unwrap();
                    std::fs::create_dir_all(base.join("elsewhere/mcp_oauth")).unwrap();
                    parts.iter().fold(base.to_path_buf(), |path, part| path.join(part))
                },
                |base| base.join(logins),
            );
            std::fs::create_dir_all(device.base.join(logins)).unwrap();
            std::fs::write(device.base.join(logins).join("token.json"), b"secret").unwrap();
            let result = device.engine.arca_enable_after_pull(false, false, 7).await;
            let manifest = device.base.join("sync_manifest.json");
            match result {
                Err(e) if e.to_string().contains(&format!("overlaps {}", device.base.join(named).display())) => {}
                other => wrong.push(format!("{name}: {other:?}")),
            }
            if store_path_for(&manifest).exists() {
                wrong.push(format!("{name}: the arca's store was opened"));
            }
            if load_mode(&mode_path_for(&manifest)).unwrap().is_some() {
                wrong.push(format!("{name}: the mode was turned on"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_vault_path_without_a_parent_dir_that_is_a_link_into_the_warden_folder_is_refused() {
        let mut wrong = Vec::new();
        // A link to the folder that holds the sync key, and a link to the logins folder: both have no `..` in the path as written.
        let holds = device_with_vault_at("plain-link-holds", |base| {
            std::os::unix::fs::symlink(base, base.join("link")).unwrap();
            base.join("link")
        });
        match holds.engine.arca_enable_after_pull(false, false, 7).await {
            Err(e) => {
                let message = e.to_string();
                if !(message.contains("sync_secrets.json") && message.contains("holds")) {
                    wrong.push(format!("link-holds: wrong message: {message}"));
                }
            }
            Ok(_) => wrong.push("link-holds: the mode was turned on".to_string()),
        }
        if store_path_for(&holds.base.join("sync_manifest.json")).exists() {
            wrong.push("link-holds: the arca's store was opened".to_string());
        }
        if load_mode(&mode_path_for(&holds.base.join("sync_manifest.json"))).unwrap().is_some() {
            wrong.push("link-holds: the mode was turned on".to_string());
        }
        let logins = device_with_vault_at("plain-link-logins", |base| {
            std::fs::create_dir_all(base.join("mcp_oauth")).unwrap();
            std::os::unix::fs::symlink(base.join("mcp_oauth"), base.join("link")).unwrap();
            base.join("link")
        });
        std::fs::write(logins.base.join("mcp_oauth/token.json"), b"secret").unwrap();
        match logins.engine.arca_enable_after_pull(false, false, 7).await {
            Err(e) if e.to_string().contains(&format!("overlaps {}", logins.base.join("mcp_oauth").display())) => {}
            other => wrong.push(format!("link-logins: {other:?}")),
        }
        if store_path_for(&logins.base.join("sync_manifest.json")).exists() {
            wrong.push("link-logins: the arca's store was opened".to_string());
        }
        if load_mode(&mode_path_for(&logins.base.join("sync_manifest.json"))).unwrap().is_some() {
            wrong.push("link-logins: the mode was turned on".to_string());
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_vault_path_without_a_parent_dir_that_is_a_link_to_a_safe_folder_keeps_the_raw_root_and_syncs() {
        let device = device_with_vault_at("plain-link-safe", |base| {
            std::fs::create_dir_all(base.join("real")).unwrap();
            std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
            base.join("link")
        });
        std::fs::write(device.base.join("real/note.md"), b"hello").unwrap();
        let enabled = device.engine.arca_enable_after_pull(false, false, 7).await;
        assert!(enabled.is_ok(), "{enabled:?}");
        assert_eq!(blobs_in_store(&device).await, 1, "the file under the link was read");
        let (_, roots) = device.engine.arca_engine(false, false).unwrap();
        assert_eq!(roots.vault, Some(device.base.join("link")), "the arca gets the raw root, the link included");
    }

    #[tokio::test]
    async fn a_vault_with_a_parent_dir_in_its_path_can_be_rotated() {
        let device = device_with_vault_at("rotate", |base| base.join("x").join("..").join("vault"));
        std::fs::create_dir_all(device.base.join("x")).unwrap();
        std::fs::create_dir_all(device.base.join("vault")).unwrap();
        std::fs::write(device.base.join("vault/note.md"), b"hello").unwrap();
        device.engine.arca_enable_after_pull(false, false, 7).await.expect("the mode turns on");
        let rotated = rotate(&device).await;
        assert!(rotated.is_ok(), "{rotated:?}");
        let mut epochs = epochs_in_store(&device).await;
        epochs.sort();
        assert_eq!(epochs, vec![0, 1]);
    }

    #[tokio::test]
    async fn a_confirmed_rotation_saves_the_new_key_and_epoch_and_publishes_the_new_manifest() {
        let device = device_in_arca_mode("rotate-ok").await;
        let old = secrets_of(&device);
        rotate(&device).await.unwrap();

        let new = secrets_of(&device);
        assert_ne!(new.vault_key, old.vault_key);
        assert_eq!(new.key_epoch, 1);
        assert_eq!(new.device_id, old.device_id);
        let found = manifests_in_store(&device).await;
        assert_eq!(epochs_of(&found), vec![0, 1]);
        // the folder reflects the new manifest, so the next cycle does not read the old id with the new key
        let folder = std::fs::read_to_string(device.base.join("arca_folder.txt")).unwrap();
        assert_eq!(folder.trim(), found[1].1.to_string());
    }

    #[tokio::test]
    async fn after_a_rotation_a_local_snapshot_has_nothing_to_write() {
        let device = device_in_arca_mode("rotate-unchanged").await;
        rotate(&device).await.unwrap();
        let (engine, roots) = device.engine.arca_engine(false, false).unwrap();
        let snapshot = engine.snapshot(&roots, 200).await.unwrap();
        assert!(matches!(snapshot, Snapshot::Unchanged { .. }), "a snapshot right after a rotation wrote a manifest");
    }

    // ---------- pairing into a vault that was already rotated (P-49 C1: the epoch is found, not assumed) ----------

    use crate::arca_pairing::{head_code, key_fingerprint, PairingError, Received};
    use arca_core::object::ObjectKind;
    use arca_core::store::{BlobStore, Capabilities, StoreError};
    use std::future::{ready, Future};

    /// The arca's own store of `device`, as a hub would serve it to a device that pairs.
    fn store_of(device: &Device) -> DiskStore {
        DiskStore::open(store_path_for(&device.base.join("sync_manifest.json"))).unwrap()
    }

    /// What B does after A granted `key` and the person typed A's fingerprint and the head code of a version that opens with the key
    /// at the epoch the store announces (or `none` for a store with no manifest).
    async fn pair_b_with<S: BlobStore>(b: &Device, key: [u8; 32], store: &S) -> Result<(), PairingError> {
        let ids = store.list(ObjectKind::Manifest).await.unwrap();
        let typed = if ids.is_empty() {
            format!("{} none", key_fingerprint(&key))
        } else {
            let epoch = match arca_core::discover::discover_epoch(store, &VaultKey::from_bytes(key)).await {
                Ok(found) => found.epoch,
                Err(_) => 0,
            };
            let keys = EpochKeys::derive(&VaultKey::from_bytes(key), epoch);
            let mut head = None;
            for id in ids {
                if let Ok(Some(bytes)) = verified_get(store, &id).await {
                    if Manifest::open(&keys, &bytes).is_ok() {
                        head = Some(head_code(&id));
                        break;
                    }
                }
            }
            let head = head.unwrap_or_else(|| "0000-0000-0000-0000-0000-0000-0000-0000".to_string());
            format!("{} {head}", key_fingerprint(&key))
        };
        Received::from_key_for_test(key).confirm(&typed, store, &b.engine).await
    }

    #[tokio::test]
    async fn pairing_into_a_rotated_vault_saves_the_epoch_found_in_the_store() {
        let a = device_in_arca_mode("pair-rotated-a").await;
        rotate(&a).await.unwrap();
        let key = secrets_of(&a).vault_key;
        let b = device("pair-rotated-b");

        pair_b_with(&b, key, &store_of(&a)).await.unwrap();

        let saved = secrets_of(&b);
        assert_eq!((saved.vault_key, saved.key_epoch), (key, 1));
    }

    #[tokio::test]
    async fn pairing_into_a_vault_that_never_rotated_saves_epoch_zero() {
        let a = device_in_arca_mode("pair-plain-a").await;
        let key = secrets_of(&a).vault_key;
        let b = device("pair-plain-b");

        pair_b_with(&b, key, &store_of(&a)).await.unwrap();

        assert_eq!(secrets_of(&b).key_epoch, 0);
    }

    #[tokio::test]
    async fn pairing_into_a_hub_with_no_manifest_yet_saves_epoch_zero() {
        let b = device("pair-empty-b");
        let empty = DiskStore::open(b.base.join("empty-store")).unwrap();

        pair_b_with(&b, [5u8; 32], &empty).await.unwrap();

        assert_eq!(secrets_of(&b).key_epoch, 0);
    }

    #[tokio::test]
    async fn a_key_that_opens_no_manifest_of_the_store_is_refused_and_nothing_is_written() {
        let a = device_in_arca_mode("pair-wrong-a").await;
        let b = device("pair-wrong-b");

        let result = pair_b_with(&b, [9u8; 32], &store_of(&a)).await;

        assert!(matches!(result, Err(PairingError::Adopt(_))), "{result:?}");
        assert!(!b.engine.is_initialized());
        assert!(!b.base.join("sync_secrets.json").exists(), "no key file was created");
    }

    /// A store that lists a manifest and cannot read it: the hub went away in the middle of the pairing.
    struct HubDown(DiskStore);

    impl HubDown {
        /// The inner store only lends its `Capabilities` (a `#[non_exhaustive]` struct, so it cannot be built here).
        fn of(device: &Device) -> Self {
            Self(DiskStore::open(device.base.join("down-store")).unwrap())
        }
    }

    impl BlobStore for HubDown {
        fn put(&self, _: &ObjectId, _: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
            ready(Err(StoreError::Unavailable(std::io::ErrorKind::TimedOut)))
        }
        fn get(&self, _: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
            ready(Err(StoreError::Unavailable(std::io::ErrorKind::TimedOut)))
        }
        fn has(&self, _: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
            ready(Err(StoreError::Unavailable(std::io::ErrorKind::TimedOut)))
        }
        fn list(&self, _: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
            ready(Ok(vec![ObjectId::of(ObjectKind::Manifest, b"x")]))
        }
        fn delete(&self, _: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
            ready(Err(StoreError::Unavailable(std::io::ErrorKind::TimedOut)))
        }
        fn capabilities(&self) -> Capabilities {
            self.0.capabilities()
        }
    }

    #[tokio::test]
    async fn a_hub_that_is_down_while_the_epoch_is_looked_up_is_an_error_and_nothing_is_written() {
        let b = device("pair-down-b");

        let result = pair_b_with(&b, [5u8; 32], &HubDown::of(&b)).await;

        assert!(matches!(result, Err(PairingError::Hub(_))), "{result:?}");
        assert!(!b.engine.is_initialized());
    }

    #[tokio::test]
    async fn a_wrong_fingerprint_is_refused_before_the_store_is_asked_anything() {
        let b = device("pair-print-b");

        // `HubDown` lists a manifest and then fails: if the store were asked, the answer would be `Hub`, not `FingerprintMismatch`.
        let result = Received::from_key_for_test([5u8; 32]).confirm("not the fingerprint", &HubDown::of(&b), &b.engine).await;

        assert!(matches!(result, Err(PairingError::FingerprintMismatch)), "{result:?}");
        assert!(!b.engine.is_initialized());
    }

    #[tokio::test]
    async fn the_old_key_does_not_follow_a_rotation() {
        let device = device_in_arca_mode("rotate-old-key").await;
        let old = secrets_of(&device);
        rotate(&device).await.unwrap();
        let store = DiskStore::open(store_path_for(&device.base.join("sync_manifest.json"))).unwrap();
        let keys = EpochKeys::derive(&VaultKey::from_bytes(old.vault_key), 0);
        let lost = Engine::new(store, keys, "the-lost-device".to_string()).unwrap();
        assert!(matches!(lost.heads().await, Err(EngineError::NeedsNewKey { have: 0, found: 1 })));
    }

    #[tokio::test]
    async fn a_wrong_word_writes_nothing() {
        let device = device_in_arca_mode("rotate-wrong-word").await;
        let before = std::fs::read(secrets_path_of(&device)).unwrap();
        let pending = PendingRotation::generate().unwrap();
        let mut words = asked_words(&pending);
        words[0] = if words[0] == "zoo" { "abandon".into() } else { "zoo".into() };
        assert_eq!(confirm_with(pending, &device, &words, true).await, Err(RotationError::WordMismatch));
        assert_eq!(std::fs::read(secrets_path_of(&device)).unwrap(), before);
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0]);
    }

    #[tokio::test]
    async fn fewer_words_than_asked_writes_nothing() {
        let device = device_in_arca_mode("rotate-few-words").await;
        let before = std::fs::read(secrets_path_of(&device)).unwrap();
        let pending = PendingRotation::generate().unwrap();
        assert_eq!(confirm_with(pending, &device, &[], true).await, Err(RotationError::WordMismatch));
        assert_eq!(std::fs::read(secrets_path_of(&device)).unwrap(), before);
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0]);
    }

    #[tokio::test]
    async fn without_saying_the_token_was_revoked_nothing_is_written() {
        let device = device_in_arca_mode("rotate-not-declared").await;
        let before = std::fs::read(secrets_path_of(&device)).unwrap();
        let pending = PendingRotation::generate().unwrap();
        let words = asked_words(&pending);
        assert_eq!(confirm_with(pending, &device, &words, false).await, Err(RotationError::NotDeclared));
        assert_eq!(std::fs::read(secrets_path_of(&device)).unwrap(), before);
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0]);
    }

    #[tokio::test]
    async fn a_vault_not_in_arca_mode_is_not_rotated() {
        let device = device_with_key("rotate-mode-off");
        let before = std::fs::read(secrets_path_of(&device)).unwrap();
        let pending = PendingRotation::generate().unwrap();
        let words = asked_words(&pending);
        assert_eq!(confirm_with(pending, &device, &words, true).await, Err(RotationError::NotInArcaMode));
        assert_eq!(std::fs::read(secrets_path_of(&device)).unwrap(), before);
    }

    #[tokio::test]
    async fn two_rotations_in_a_row_reach_epoch_two() {
        let device = device_in_arca_mode("rotate-twice").await;
        rotate(&device).await.unwrap();
        rotate(&device).await.unwrap();
        assert_eq!(secrets_of(&device).key_epoch, 2);
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0, 1, 2]);
    }

    #[tokio::test]
    async fn the_phrase_shown_is_the_phrase_of_the_key_that_was_saved() {
        let device = device_in_arca_mode("rotate-phrase").await;
        let pending = PendingRotation::generate().unwrap();
        let shown = pending.phrase().unwrap().expose().to_string();
        let words = asked_words(&pending);
        confirm_with(pending, &device, &words, true).await.unwrap();
        let saved = VaultKey::from_bytes(secrets_of(&device).vault_key);
        assert_eq!(saved.to_phrase().unwrap().expose(), shown);
    }

    #[tokio::test]
    async fn a_stop_between_publishing_and_saving_keeps_the_old_key_and_epoch() {
        let device = device_in_arca_mode("rotate-stop").await;
        let old = secrets_of(&device);
        // A folder where the temporary of the secrets file has to go makes the save fail, after the new manifest is out.
        std::fs::create_dir(device.base.join("sync_secrets.tmp")).unwrap();
        assert!(matches!(rotate(&device).await, Err(RotationError::Failed(_))));
        let after = secrets_of(&device);
        assert_eq!((after.vault_key, after.key_epoch), (old.vault_key, 0));
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0, 1]);
    }

    #[tokio::test]
    async fn resuming_with_the_same_phrase_after_a_stop_finishes_with_one_new_manifest() {
        let device = device_in_arca_mode("rotate-resume").await;
        let pending = PendingRotation::generate().unwrap();
        let shown = pending.phrase().unwrap().expose().to_string();
        let words = asked_words(&pending);
        std::fs::create_dir(device.base.join("sync_secrets.tmp")).unwrap();
        assert!(confirm_with(pending, &device, &words, true).await.is_err());
        std::fs::remove_dir(device.base.join("sync_secrets.tmp")).unwrap();

        let resumed = PendingRotation::from_phrase(&shown).unwrap();
        assert!(resumed.positions().is_empty());
        confirm_with(resumed, &device, &[], true).await.unwrap();

        let saved = secrets_of(&device);
        assert_eq!(saved.key_epoch, 1);
        assert_eq!(VaultKey::from_bytes(saved.vault_key).to_phrase().unwrap().expose(), shown);
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0, 1], "the manifest already published is adopted, not made twice");
    }

    #[tokio::test]
    async fn another_key_after_a_stop_is_refused_and_does_not_publish_over_the_first() {
        let device = device_in_arca_mode("rotate-other-key").await;
        let old = secrets_of(&device);
        std::fs::create_dir(device.base.join("sync_secrets.tmp")).unwrap();
        assert!(rotate(&device).await.is_err());
        std::fs::remove_dir(device.base.join("sync_secrets.tmp")).unwrap();

        // a half-finished rotation with the first key is in the store: a second key hits that epoch, and nothing is written
        assert_eq!(rotate(&device).await, Err(RotationError::NewerEpoch));
        let after = secrets_of(&device);
        assert_eq!((after.vault_key, after.key_epoch), (old.vault_key, 0));
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0, 1]);
    }

    #[tokio::test]
    async fn rotating_to_the_key_already_in_use_is_refused() {
        use crate::arca_rotation::Remedy;
        let device = device_in_arca_mode("rotate-same-key").await;
        let old = secrets_of(&device);
        let phrase = VaultKey::from_bytes(old.vault_key).to_phrase().unwrap();
        let same = PendingRotation::from_phrase(phrase.expose()).unwrap();
        // refused before the first write: the person can simply make another key, so it must not read as "stopped half way"
        let failure = confirm_detailed_with(same, &device, &[]).await.unwrap_err();
        assert!(matches!(failure.error, RotationError::Refused(_)), "{failure:?}");
        // the cause, not just "a refusal": any other refusal (busy, sync first...) would also be `Refused`
        assert_eq!(failure.remedy, Some(Remedy::SameKey), "{failure:?}");
        let after = secrets_of(&device);
        assert_eq!((after.vault_key, after.key_epoch), (old.vault_key, 0));
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0]);
    }

    async fn confirm_detailed_with(pending: PendingRotation, device: &Device, words: &[String]) -> Result<(), crate::arca_rotation::RotationFailure> {
        let refs: Vec<&str> = words.iter().map(String::as_str).collect();
        pending.confirm_detailed(&refs, true, &device.engine, 100).await
    }

    #[tokio::test]
    async fn resuming_a_change_that_already_finished_is_refused_as_the_key_in_use_and_writes_nothing() {
        use crate::arca_rotation::Remedy;
        let device = device_in_arca_mode("rotate-resume-finished").await;
        let pending = PendingRotation::generate().unwrap();
        let shown = pending.phrase().unwrap().expose().to_string();
        let words = asked_words(&pending);
        confirm_with(pending, &device, &words, true).await.unwrap();
        let finished = secrets_of(&device);

        // The person types the 24 words again (they were not sure it worked): the key is already the one in use.
        let again = PendingRotation::from_phrase(&shown).unwrap();
        let failure = confirm_detailed_with(again, &device, &[]).await.unwrap_err();
        assert!(matches!(failure.error, RotationError::Refused(_)), "{failure:?}");
        assert_eq!(failure.remedy, Some(Remedy::SameKey));
        let after = secrets_of(&device);
        assert_eq!((after.vault_key, after.key_epoch), (finished.vault_key, 1));
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0, 1]);
    }

    #[tokio::test]
    async fn a_sync_lock_that_another_process_keeps_is_a_busy_refusal_not_a_repair() {
        use crate::arca_rotation::{Remedy, RotationError};
        use crate::lock::SyncLock;
        let device = device_in_arca_mode("rotate-lock-held").await;
        let lock_path = crate::lock::lock_path_for(&device.base.join("sync_manifest.json"));
        let _held_by_the_other_program = SyncLock::acquire(&lock_path).await.unwrap();
        // `sync_lock` waits `LOCK_WAIT` (10 minutes) and then fails with this very error: here the wait is short, and the error is the
        // one `arca_rotate_to` turns into the refusal (it takes the failure of `sync_lock` through `lock_refusal`).
        let error = SyncLock::acquire_with_timeout(&lock_path, std::time::Duration::from_millis(300)).await.unwrap_err();
        assert!(error.to_string().contains("another Warden process is still syncing this vault"), "{error:#}");

        let failure = lock_refusal(error);

        assert!(matches!(failure.error, RotationError::Refused(_)), "{failure:?}");
        assert_eq!(failure.remedy, Some(Remedy::Busy), "{failure:?}");
        assert!(failure.error.to_string().contains(Remedy::Busy.hint()), "{}", failure.error);
        // and what is not the lock (the mode file, `arca_engine`) stays the repair kind
        assert_eq!(open_refusal(anyhow::anyhow!("secrets are not json")).remedy, Some(Remedy::NeedsRepair));
    }

    #[tokio::test]
    async fn a_vault_whose_secrets_cannot_be_read_is_refused_as_needing_repair_not_as_a_busy_program_and_writes_nothing() {
        use crate::arca_rotation::Remedy;
        let device = device_in_arca_mode("rotate-secrets-unreadable").await;
        // `arca_engine` cannot load the secrets: the closure before `begin_epoch` refuses, and nothing is on disk yet. Another
        // program holding the vault is not what is wrong, so "close it and try again" would be false.
        std::fs::write(secrets_path_of(&device), b"{ this is not json").unwrap();
        let before = std::fs::read(secrets_path_of(&device)).unwrap();
        let pending = PendingRotation::generate().unwrap();
        let words = asked_words(&pending);

        let failure = confirm_detailed_with(pending, &device, &words).await.unwrap_err();

        assert!(matches!(failure.error, RotationError::Refused(_)), "{failure:?}");
        assert_eq!(failure.remedy, Some(Remedy::NeedsRepair), "{failure:?}");
        let text = failure.error.to_string();
        assert!(text.contains(Remedy::NeedsRepair.hint()), "{text}");
        assert!(!text.contains("another program"), "{text}");
        assert_eq!(std::fs::read(secrets_path_of(&device)).unwrap(), before);
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0]);
    }

    #[tokio::test]
    async fn a_resume_over_an_emptied_class_stops_with_the_same_phrase_as_the_way_out_and_finishes_once_the_files_are_back() {
        use crate::arca_rotation::Remedy;
        let device = device_in_arca_mode("rotate-class-emptied").await;
        let pending = PendingRotation::generate().unwrap();
        let shown = pending.phrase().unwrap().expose().to_string();
        let words = asked_words(&pending);
        // The first try stops after publishing the new manifest (the secrets cannot be saved).
        std::fs::create_dir(device.base.join("sync_secrets.tmp")).unwrap();
        assert!(matches!(confirm_with(pending, &device, &words, true).await, Err(RotationError::Failed(_))));
        std::fs::remove_dir(device.base.join("sync_secrets.tmp")).unwrap();
        // Then the vault folder is recreated empty: the manifest already published has `note.md`, the folder does not.
        std::fs::remove_file(device.base.join("vault/note.md")).unwrap();

        // Another key does not cure it: it meets the epoch already published, and says nothing about the folder.
        assert_eq!(rotate(&device).await, Err(RotationError::NewerEpoch));

        let resumed = PendingRotation::from_phrase(&shown).unwrap();
        let failure = confirm_detailed_with(resumed, &device, &[]).await.unwrap_err();
        assert!(matches!(failure.error, RotationError::Failed(_)), "{failure:?}");
        assert_eq!(failure.remedy, Some(Remedy::ClassEmptied));
        assert_eq!(secrets_of(&device).key_epoch, 0, "nothing was saved");
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0, 1]);

        // The exit the text gives: put the files back and finish with the same 24 words.
        std::fs::write(device.base.join("vault/note.md"), b"hello").unwrap();
        confirm_with(PendingRotation::from_phrase(&shown).unwrap(), &device, &[], true).await.unwrap();
        let saved = secrets_of(&device);
        assert_eq!(saved.key_epoch, 1);
        assert_eq!(VaultKey::from_bytes(saved.vault_key).to_phrase().unwrap().expose(), shown);
        assert_eq!(epochs_of(&manifests_in_store(&device).await), vec![0, 1]);
    }

    #[test]
    fn the_words_asked_are_three_distinct_positions_in_order_and_change_between_rotations() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..40 {
            let positions = PendingRotation::generate().unwrap().positions();
            assert_eq!(positions.len(), 3);
            assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{positions:?}");
            assert!(positions.iter().all(|p| (1..=24).contains(p)), "{positions:?}");
            seen.insert(positions);
        }
        assert!(seen.len() > 1, "the positions are drawn for each rotation, not fixed");
    }

    #[test]
    fn a_phrase_that_is_not_24_valid_words_is_refused() {
        assert_eq!(PendingRotation::from_phrase("these are not twenty four words").unwrap_err(), RotationError::BadPhrase);
    }

    fn pair_on_arweave(device: &Device) {
        let manifest = SyncManifest { version: 1, owner_address: Some("some-owner".into()), ..Default::default() };
        save_manifest(&device.base.join("sync_manifest.json"), &manifest).unwrap();
    }

    fn mode_of(device: &Device) -> Option<crate::arca_mode::ArcaMode> {
        load_mode(&mode_path_for(&device.base.join("sync_manifest.json"))).unwrap()
    }

    #[tokio::test]
    async fn without_a_key_the_mode_is_not_turned_on() {
        let device = device("nokey");
        let error = format!("{:#}", device.engine.arca_enable_after_pull(false, false, 1).await.unwrap_err());
        assert!(error.contains("key"), "{error}");
        assert!(mode_of(&device).is_none());
    }

    #[tokio::test]
    async fn with_a_send_waiting_for_the_phone_the_mode_is_not_turned_on() {
        let device = device_with_key("pending");
        let error = format!("{:#}", device.engine.arca_enable_after_pull(true, false, 1).await.unwrap_err());
        assert!(error.contains("Send"), "{error}");
        assert!(mode_of(&device).is_none());
    }

    #[tokio::test]
    async fn a_vault_that_never_synced_through_arweave_turns_on_without_a_pull() {
        let device = device_with_key("fresh");
        std::fs::write(device.base.join("vault/note.md"), b"hello").unwrap();
        let needs_reload = device.engine.arca_enable_after_pull(false, false, 7).await.unwrap();
        assert!(!needs_reload);
        let mode = mode_of(&device).expect("the switch is on");
        assert_eq!((mode.enabled_at_ms, mode.secret_accepted), (7, false));
    }

    #[tokio::test]
    async fn a_paired_vault_whose_pull_fails_is_not_turned_on() {
        let device = device_with_key("pull-fails");
        pair_on_arweave(&device);
        let error = format!("{:#}", device.engine.arca_enable_after_pull(false, false, 1).await.unwrap_err());
        assert!(error.contains("Pull") && error.contains("not turned on"), "{error}");
        assert!(mode_of(&device).is_none(), "the first arca manifest must not be made from a vault that may be behind");
    }

    #[tokio::test]
    async fn a_paired_vault_pointing_into_the_warden_folder_is_refused_before_the_pull() {
        // The gateway is dead, so a Pull would fail with the Pull message: getting the guard message proves it ran before any Pull
        // attempt, and therefore no legacy bundle can be applied to the Warden folder (P189).
        let device = device_with_vault_at("paired-holds-key", |base| base.to_path_buf());
        pair_on_arweave(&device);
        let error = format!("{:#}", device.engine.arca_enable_after_pull(false, false, 1).await.unwrap_err());
        assert!(error.contains("sync_secrets.json") && error.contains("holds"), "{error}");
        assert!(!error.contains("Pull"), "the Pull was attempted before the guard: {error}");
        assert!(mode_of(&device).is_none(), "the mode was not turned on");
    }

    #[tokio::test]
    async fn the_logins_box_is_recorded_with_the_switch() {
        let on = device_with_key("logins-on");
        on.engine.arca_enable_after_pull(false, true, 1).await.unwrap();
        assert!(mode_of(&on).unwrap().secret_accepted);
        let off = device_with_key("logins-off");
        off.engine.arca_enable_after_pull(false, false, 1).await.unwrap();
        assert!(!mode_of(&off).unwrap().secret_accepted);
    }
}
