//! The per-vault switch of the arca mode (arca ADR 0012). Once it is on, the vault is written by the arca and by nothing else:
//! the `warden-sync` engines (Arweave and git) refuse to touch it, so there is never a second writer with no rule for who wins
//! (the silent divergence of P-14). There is no way back in this module: the cut is one-way, as the ADR decided.
//!
//! This file has no dependency on `arca-core` on purpose. A build without the `arca` feature (the Android bridge) must still
//! refuse to write a vault that another device put in arca mode, so the check lives here and the sync cycle lives in
//! `arca_sync.rs`, behind the feature.
//!
//! The switch is a file of its own next to `sync_manifest.json`: not in `config.toml` (it travels in the `warden-sync` bundle, so
//! the mode could leak to another device, and its struct is `deny_unknown_fields`) and not in the manifest (that one is the
//! Arweave tracking state, rewritten on every push and pull).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::manifest::{create_private_dir, write_atomic};

/// What the switch file says. Its existence is the switch; the fields are for the person and for later migrations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArcaMode {
    pub version: u8,
    /// When the mode was turned on (ms since the epoch), as given by the caller.
    pub enabled_at_ms: u64,
    /// The saved hub the automatic loop syncs with (its `hubs.json` id). `None` until the person picks one: a switch written before
    /// this field existed has none (serde reads a missing `Option` as `None`), and the loop then waits instead of guessing.
    pub hub_id: Option<String>,
    /// The person accepted that the MCP logins (class `secret`, the `mcp_oauth` folder) travel through the arca. Without it that class
    /// is neither sent nor applied (P-36, 1 and 8). A switch written before this field existed reads as `false`, so whoever turned the
    /// mode on earlier is asked instead of having their logins start moving by themselves.
    #[serde(default)]
    pub secret_accepted: bool,
}

/// The switch file of the vault whose tracking manifest is `manifest_path` (`sync_manifest.json` → `arca_mode.json`).
pub fn mode_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca_mode.json")
}

/// The arca's own local storage (blobs and manifests) for that vault.
pub fn store_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca-store")
}

/// Where the manifests that arrived without their parents wait, outside the store, until the parents arrive (P218). Sealed, like the store.
pub fn incomplete_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca-incomplete")
}

/// The arca's "last accepted manifest" file (the anti-rollback state of `Engine::with_state`).
pub fn state_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca_state.json")
}

/// The version this device confirmed when it was paired, until the first cycle has checked it (P215, T15). Same format as the
/// anti-rollback state, but a file of its own: the mode is still off at pairing time, and turning it on rewrites the state.
pub fn anchor_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca_anchor.json")
}

/// P215 PR 3: the mark of a re-pairing over a damaged pairing record. While it exists the device still needs the pairing (or a
/// retry of it), even if the old anchor was already removed; the cycle and the other engines refuse.
pub fn repair_mark_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca_repair_pending")
}

pub(crate) fn repair_mark_exists(manifest_path: &Path) -> bool {
    std::fs::symlink_metadata(repair_mark_path_for(manifest_path)).is_ok()
}

/// Why something was refused while the pairing anchor is pending, or could not be honoured (P215).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorError {
    /// The first cycle has not checked the anchored version yet.
    Pending,
    /// The anchor file is there and cannot be trusted.
    BrokenRecord,
    /// The hub does not show the anchored version.
    VersionMissing,
    /// The hub shows the anchored version, but not one under it.
    PartsMissing,
    /// What is missing under the anchored version is on the hub, damaged or unreadable.
    Damaged,
}

impl std::fmt::Display for AnchorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            AnchorError::Pending => "this device has not checked the version from the pairing yet: sync first, then try again",
            AnchorError::BrokenRecord => "the pairing record on this device is damaged; nothing was changed. Pair this device again",
            AnchorError::VersionMissing => "the hub does not show the version you confirmed when pairing. Nothing was changed. Sync the other device with this hub and try again",
            AnchorError::PartsMissing => "the hub is delivering the vault history with parts missing. Nothing was changed. Sync the other device with this hub and try again",
            AnchorError::Damaged => "the vault data on the hub is damaged or could not be read. Nothing was changed. If it continues, tell whoever runs the hub",
        })
    }
}

impl std::error::Error for AnchorError {}

/// Which arca manifest the vault folder reflects (see `arca_sync.rs` for why the arca's own state is not enough).
pub fn folder_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca_folder.txt")
}

/// The mark a key swap leaves until it saves the key (P220 9b), written and read by `arca_sync.rs`.
pub fn swap_mark_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca_swap_pending")
}

/// Where a key swap builds the new replica, its state and the arca's notes, before anything of the device changes (P230). What is
/// there outside a swap is what a process killed in the middle left, and the next cycle removes it.
pub fn swap_dir_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca-swap")
}

/// Where the cycle keeps the clear-text copy of the loser of a `config` or `secret` conflict (arca ADR 0010, 0014), as
/// `<dir>/<class>/<path>.conflito-*`. Next to the manifest, so it is never inside the vault or the logins folder.
pub fn conflicts_dir_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca-conflicts")
}

/// Where the integrity check of the hub copy (`arca_verify`) keeps its place. A file of its own, never part of the switch: an
/// unreadable switch makes every engine refuse the vault (`ensure_off`), and a lost counter must not be able to do that.
pub fn verify_state_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name("arca_verify.json")
}

/// Where the next sampled round of `arca_verify` starts, and what the last round found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ArcaVerifyState {
    pub next_offset: usize,
    /// When the last finished round ran (ms since the epoch, as given by the caller); 0 before any.
    pub last_at_ms: u64,
    pub last_clean: bool,
}

/// A missing or unreadable file is the start (`Default`), not an error: this state is only a place to resume from.
pub fn load_verify_state(path: &Path) -> ArcaVerifyState {
    std::fs::read_to_string(path).ok().and_then(|contents| serde_json::from_str(&contents).ok()).unwrap_or_default()
}

pub fn save_verify_state(path: &Path, state: &ArcaVerifyState) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    write_atomic(path, serde_json::to_string_pretty(state)?.as_bytes(), true)
}

/// `None` when the mode is off. A file that exists but cannot be read or parsed is an **error**, never "off": reading a broken
/// switch as off would let the other engines write the vault.
pub fn load_mode(path: &Path) -> anyhow::Result<Option<ArcaMode>> {
    match std::fs::read_to_string(path) {
        Ok(contents) => Ok(Some(serde_json::from_str(&contents)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// The check every `warden-sync` engine runs before it reads or writes the vault: an error when the vault is in arca mode, and
/// also when the switch cannot be read (see `load_mode`). Engines that take the sync lock call it right after taking it, so it
/// cannot race with `arca_enable`, which holds the same lock while it writes the switch.
pub fn ensure_off(manifest_path: &Path) -> anyhow::Result<()> {
    if repair_mark_exists(manifest_path) {
        anyhow::bail!("{}", AnchorError::BrokenRecord);
    }
    match load_mode(&mode_path_for(manifest_path)) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => anyhow::bail!("this vault is in arca mode: it is synced by the arca now, and the Arweave and git sync refuse to touch it"),
        Err(err) => anyhow::bail!("cannot tell whether this vault is in arca mode ({err}); refusing to touch it"),
    }
}

/// Where `path` really leads: the longest existing ancestor is canonicalized (links followed) and the part that does not exist
/// yet is appended as it is. `canonicalize` alone fails on a path that is not there, and the manifest, the config or the logins
/// folder itself may not exist yet. A `..` in the part that does not exist cannot be resolved without guessing, so it is refused.
pub(crate) fn resolve_for_guard(path: &Path) -> anyhow::Result<PathBuf> {
    use anyhow::Context as _;
    let absolute = std::path::absolute(path).with_context(|| format!("making {} absolute", path.display()))?;
    let mut missing = Vec::new();
    let mut head = absolute.as_path();
    let mut real = loop {
        match head.canonicalize() {
            Ok(real) => break real,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (head.parent(), head.file_name()) else {
                    anyhow::bail!("cannot tell where {} leads: it goes through a folder that is not there and a `..`", path.display());
                };
                missing.push(name);
                head = parent;
            }
            Err(err) => return Err(err).with_context(|| format!("resolving {}", head.display())),
        }
    };
    for name in missing.iter().rev() {
        real.push(name);
    }
    Ok(real)
}

pub fn save_mode(path: &Path, mode: &ArcaMode) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    write_atomic(path, serde_json::to_string_pretty(mode)?.as_bytes(), true)
}
