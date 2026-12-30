//! Decentralized vault + `config.toml` sync via Arweave, paid through the TruthID app's `pin()`
//! mechanism (P37) — manual "Send"/"Pull", incremental (hash-per-file diff), everything encrypted
//! client-side before it ever reaches TruthID/Arweave. See `project/ARCHITECTURE.md` ("Sync
//! descentralizado (Phase 4)") for the full design rationale.
//!
//! `SyncEngine` is the one surface callers (desktop, CLI) need for the Arweave backend —
//! everything else in this crate is internal plumbing it composes: `manifest` (on-disk secrets/
//! tracking state), `diff` (what changed), `bundle` (the encrypted envelope for one push),
//! `arweave` (GraphQL discovery + tx fetch), `push`/`pull` (the two directions), `pairing` (how
//! the vault key spreads to a new device without ever touching TruthID or Arweave).
//!
//! `git` (P63) is a sibling engine — `GitSyncEngine` — for whoever wants to sync via a
//! self-hosted/remote git repo instead of Arweave/TruthID. It reuses `manifest`/`bundle`/`diff`/
//! `pairing` exactly as `SyncEngine` does (init/pairing/status stay on `SyncEngine`, backend-
//! agnostic already); only the transport differs.

pub mod arca_mode;
pub mod arca_pairing;
pub mod arca_pairing_flow;
#[cfg(feature = "arca")]
pub mod arca_key_swap;
#[cfg(feature = "arca")]
pub mod arca_rotation;
#[cfg(feature = "arca")]
pub mod arca_sync;
pub mod arweave;
pub mod bundle;
pub mod diff;
pub mod git;
pub mod https_fetch;
pub mod lock;
pub mod manifest;
pub mod oauth;
pub mod pairing;
pub mod paths;
pub mod publish;
pub mod pull;
pub mod push;
pub mod syncignore;

use std::net::Ipv4Addr;
use std::path::PathBuf;

use arca_core::manifest::Hash32;
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::state::DeviceState;
use warden_core::memory::Vault;

pub use arweave::ArweaveClient;
pub use https_fetch::HttpsFetcher;
pub use git::{GitPullOutcome, GitPushOutcome, GitSyncEngine};
pub use manifest::{SyncManifest, SyncSecrets};
pub use pull::PullOutcome;
pub use push::PushOutcome;
pub use syncignore::SyncIgnore;

#[derive(Debug)]
pub struct SyncStatus {
    pub paired: bool,
    pub device_id: Option<String>,
    pub owner_address: Option<String>,
    pub last_tx_id: Option<String>,
    pub last_synced_at_ms: Option<i64>,
    pub pending_vault_changes: usize,
    pub pending_config_changed: bool,
    /// MCP OAuth logins (P54) that are new, changed or gone since the last sync — 0 when the engine has no `oauth_dir`.
    pub pending_oauth_changes: usize,
    /// How many patterns are active in `.syncignore` (P75) — 0 when the file doesn't exist. Just
    /// a count, not the patterns themselves; nothing here is secret, but there's no reader for it.
    pub syncignore_pattern_count: usize,
}

pub struct SyncEngine {
    vault: Vault,
    config_path: PathBuf,
    secrets_path: PathBuf,
    manifest_path: PathBuf,
    arweave: ArweaveClient,
    /// Where the MCP OAuth logins live (P54); `None` leaves them out of both directions.
    oauth_dir: Option<PathBuf>,
}

impl SyncEngine {
    pub fn new(vault_root: PathBuf, config_path: PathBuf, secrets_path: PathBuf, manifest_path: PathBuf) -> Self {
        Self { vault: Vault::new(vault_root), config_path, secrets_path, manifest_path, arweave: ArweaveClient::new_default(), oauth_dir: None }
    }

    /// Syncs the MCP OAuth logins in `dir` (one `<server>.json` each) along with the vault and `config.toml`, so a paired device
    /// arrives already connected. Off by default, so tests never touch the real config folder.
    pub fn with_oauth_dir(mut self, dir: PathBuf) -> Self {
        self.oauth_dir = Some(dir);
        self
    }

    /// Points this engine at a different Arweave gateway — used by tests to target a local fake
    /// gateway instead of the real network.
    pub fn with_arweave_client(mut self, arweave: ArweaveClient) -> Self {
        self.arweave = arweave;
        self
    }

    pub fn is_initialized(&self) -> bool {
        self.secrets_path.exists()
    }

    /// Whether this vault is in arca mode (see `arca_mode`). An unreadable switch is an error, never "off".
    pub fn arca_mode_on(&self) -> anyhow::Result<bool> {
        Ok(self.arca_mode()?.is_some())
    }

    /// The switch of the arca mode (see `arca_mode`): `None` when the mode is off. Same error rule as `arca_mode_on`.
    pub fn arca_mode(&self) -> anyhow::Result<Option<arca_mode::ArcaMode>> {
        arca_mode::load_mode(&arca_mode::mode_path_for(&self.manifest_path))
    }

    /// Generates a fresh vault key on this device — the very first device in a sync group calls
    /// this; every other device instead calls `pairing_join`/`pairing_join_with_hosts` to receive
    /// the same key from an already-initialized one.
    pub fn init_fresh(&self) -> anyhow::Result<()> {
        if self.is_initialized() {
            anyhow::bail!("sync was already initialized on this device ({})", self.secrets_path.display());
        }
        self.drop_leftover_anchor()?;
        manifest::save_secrets(&self.secrets_path, &manifest::generate_secrets())?;
        manifest::save_manifest(&self.manifest_path, &manifest::SyncManifest { version: 1, ..Default::default() })?;
        Ok(())
    }

    pub fn status(&self) -> anyhow::Result<SyncStatus> {
        let secrets = manifest::load_secrets(&self.secrets_path)?;
        let manifest = manifest::load_manifest(&self.manifest_path)?;

        let (pending_vault_changes, pending_config_changed, pending_oauth_changes) = if secrets.is_some() {
            let diff = diff::diff_vault(&self.vault, &manifest)?;
            let config_bytes = std::fs::read(&self.config_path).ok();
            let oauth = oauth::diff_oauth(self.oauth_dir.as_deref(), &manifest)?;
            (
                diff.added_or_modified.len() + diff.deleted.len(),
                diff::config_changed(config_bytes.as_deref(), &manifest),
                oauth.changed.len() + oauth.deleted.len(),
            )
        } else {
            (0, false, 0)
        };

        Ok(SyncStatus {
            paired: manifest.is_paired(),
            device_id: secrets.map(|s| s.device_id),
            owner_address: manifest.owner_address,
            last_tx_id: manifest.last_tx_id,
            last_synced_at_ms: manifest.last_synced_at_ms,
            pending_vault_changes,
            pending_config_changed,
            pending_oauth_changes,
            syncignore_pattern_count: syncignore::SyncIgnore::load(&self.vault)?.pattern_count(),
        })
    }

    /// Step 1 of Send: computes the diff, builds+encrypts the bundle, starts a `PendingPin`.
    /// `None` means nothing changed. The caller renders `begin.pending.qr_payload_json()` as a QR
    /// (or ASCII, on the CLI) *before* calling `finish_push` — showing the code and blocking on
    /// the phone are deliberately separate steps.
    pub fn begin_push(&self) -> anyhow::Result<Option<push::BeginPushResult>> {
        arca_mode::ensure_off(&self.manifest_path)?;
        let secrets = self.load_secrets()?;
        let manifest = manifest::load_manifest(&self.manifest_path)?;
        push::begin_push_with_oauth(&self.vault, &self.config_path, self.oauth_dir.as_deref(), &secrets, &manifest)
    }

    /// Between step 1 and the QR: refuses a Send when another device already sent something newer (P-14), so a device that is
    /// behind hears it before anyone reaches for the phone (P175e). Call it only when `begin_push` returned `Some`.
    ///
    /// Advisory: it does not take the sync lock and another device can still send afterwards. The check that decides is the one
    /// `finish_push` runs under the lock, right before the phone is asked to pin; this one only spares the QR.
    pub async fn check_remote_not_newer(&self) -> anyhow::Result<()> {
        let manifest = manifest::load_manifest(&self.manifest_path)?;
        self.ensure_remote_not_newer(&manifest).await
    }

    async fn ensure_remote_not_newer(&self, manifest: &manifest::SyncManifest) -> anyhow::Result<()> {
        push::ensure_remote_not_newer(&self.arweave, manifest, &self.load_secrets()?).await
    }

    /// Step 2 of Send: waits for the TruthID phone to pin the bundle, then persists the updated
    /// manifest.
    pub async fn finish_push(&self, begin: push::BeginPushResult) -> anyhow::Result<push::PushOutcome> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        arca_mode::ensure_off(&self.manifest_path)?;
        let manifest = manifest::load_manifest(&self.manifest_path)?;
        self.ensure_remote_not_newer(&manifest).await?;
        let (outcome, new_manifest) = push::run_push(begin, &self.arweave, manifest).await?;
        manifest::save_manifest(&self.manifest_path, &new_manifest)?;
        Ok(outcome)
    }

    /// Same as `finish_push`, but sweeps only `hosts` for the TruthID phone — used by tests to
    /// target a fake phone on `127.0.0.1` instead of the real LAN (see
    /// `push::run_push_with_hosts`).
    pub async fn finish_push_with_hosts(
        &self,
        begin: push::BeginPushResult,
        hosts: Vec<Ipv4Addr>,
    ) -> anyhow::Result<push::PushOutcome> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        arca_mode::ensure_off(&self.manifest_path)?;
        let manifest = manifest::load_manifest(&self.manifest_path)?;
        self.ensure_remote_not_newer(&manifest).await?;
        let (outcome, new_manifest) = push::run_push_with_hosts(begin, &self.arweave, manifest, hosts).await?;
        manifest::save_manifest(&self.manifest_path, &new_manifest)?;
        Ok(outcome)
    }

    pub async fn pull(&self) -> anyhow::Result<pull::PullOutcome> {
        let _one_sync_at_a_time = self.sync_lock().await?;
        arca_mode::ensure_off(&self.manifest_path)?;
        let secrets = self.load_secrets()?;
        let manifest = manifest::load_manifest(&self.manifest_path)?;
        let (outcome, new_manifest) =
            pull::pull_with_oauth(&self.arweave, &self.vault, &self.config_path, self.oauth_dir.as_deref(), &secrets, manifest).await?;
        manifest::save_manifest(&self.manifest_path, &new_manifest)?;
        Ok(outcome)
    }

    /// Starts showing a pairing code and listening for another device to join — call on the
    /// device that already has a vault key (`is_initialized() == true`).
    pub async fn pairing_host(&self) -> anyhow::Result<pairing::PairingHost> {
        self.ensure_no_pending_anchor()?;
        self.ensure_lan_pairing_allowed()?;
        let secrets = self.load_secrets()?;
        let manifest = manifest::load_manifest(&self.manifest_path)?;
        pairing::PairingHost::start(&secrets, &manifest).await
    }

    /// Sweeps the LAN for a `PairingHost` showing `code`, then adopts the vault key it hands
    /// over. Errors if this device already has one — pairing an already-initialized device would
    /// silently discard its existing key and orphan whatever it had already pushed.
    pub async fn pairing_join(&self, code: &str) -> anyhow::Result<()> {
        self.ensure_lan_pairing_allowed()?;
        // The LAN pairing is the Arweave/git motors', which know no key epoch.
        self.adopt_lan_material(pairing::join(code).await?)
    }

    /// Same as `pairing_join`, but sweeps only `hosts` — used by tests.
    pub async fn pairing_join_with_hosts(&self, code: &str, hosts: Vec<Ipv4Addr>) -> anyhow::Result<()> {
        self.ensure_lan_pairing_allowed()?;
        self.adopt_lan_material(pairing::join_with_hosts(code, hosts).await?)
    }

    fn adopt_lan_material(&self, material: pairing::JoinedKeyMaterial) -> anyhow::Result<()> {
        // The anchor of a device that already has a key is kept (`adopt_joined_material` refuses it before touching anything).
        self.adopt_joined_material(material, 0, None)
    }

    /// P215: the LAN pairing does not know the key epoch or the version to check, so it refuses a vault that is in arca mode.
    fn ensure_lan_pairing_allowed(&self) -> anyhow::Result<()> {
        match arca_mode::load_mode(&arca_mode::mode_path_for(&self.manifest_path))? {
            None => Ok(()),
            Some(_) => anyhow::bail!("this vault is in arca mode: the LAN pairing does not work with it; pair this device through the hub (arca pairing) instead"),
        }
    }

    /// P215: an anchor left by an earlier key says nothing about the one this device is getting.
    fn drop_leftover_anchor(&self) -> anyhow::Result<()> {
        match std::fs::remove_file(arca_mode::anchor_path_for(&self.manifest_path)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// P215: while the version confirmed at pairing is not checked, this device may hold an old vault, so it neither changes the key
    /// nor hands it over. A record that cannot be looked at counts as pending.
    fn ensure_no_pending_anchor(&self) -> Result<(), arca_mode::AnchorError> {
        match std::fs::symlink_metadata(arca_mode::anchor_path_for(&self.manifest_path)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(arca_mode::AnchorError::Pending),
        }
    }

    /// Waits out any other process syncing this vault (`lock`).
    async fn sync_lock(&self) -> anyhow::Result<lock::SyncLock> {
        lock::SyncLock::acquire(&lock::lock_path_for(&self.manifest_path)).await
    }

    fn load_secrets(&self) -> anyhow::Result<manifest::SyncSecrets> {
        manifest::load_secrets(&self.secrets_path)?
            .ok_or_else(|| anyhow::anyhow!("sync has not been initialized on this device yet — run init_fresh or pair with an existing device first"))
    }

    /// The vault key of this device, for handing it to another one (the arca pairing). A copy: whoever takes it owns what
    /// happens to it, and `SyncSecrets` itself does not zero its key either.
    pub fn export_vault_key(&self) -> anyhow::Result<[u8; 32]> {
        Ok(self.load_secrets()?.vault_key)
    }

    /// Makes `vault_key` this device's key, as `pairing_join` does with the one it receives: refuses when the device already
    /// has sync set up (it would orphan what it pushed), and starts from "nothing applied".
    ///
    /// **Never call this with a key that came over the network.** It does no check of its own; the arca pairing goes through
    /// `arca_pairing::Received::confirm`, which only calls it after the person typed the key's fingerprint.
    ///
    /// `key_epoch` is the epoch the key is saved with (warden ADR 0002): the caller finds it with
    /// `arca_core::discover::discover_epoch`, or passes 0 for a vault that never rotated.
    pub fn adopt_vault_key(&self, vault_key: [u8; 32], key_epoch: u32) -> anyhow::Result<()> {
        // No `owner_address` and no `last_tx_id`: nothing has been fetched or applied here yet.
        self.adopt_vault_key_anchored(vault_key, key_epoch, None)
    }

    /// P215: like `adopt_vault_key`, with an optional anchor to replace any leftover one with, before the key is saved. `None`
    /// removes a leftover anchor (the `none` typed at the pairing, or a caller with no version to check). A device that already
    /// has a key is refused without touching the anchor.
    pub(crate) fn adopt_vault_key_anchored(&self, vault_key: [u8; 32], key_epoch: u32, anchor: Option<ObjectId>) -> anyhow::Result<()> {
        self.adopt_joined_material(pairing::JoinedKeyMaterial { vault_key, owner_address: None }, key_epoch, anchor)
    }

    fn adopt_joined_material(&self, material: pairing::JoinedKeyMaterial, key_epoch: u32, anchor: Option<ObjectId>) -> anyhow::Result<()> {
        if self.is_initialized() {
            anyhow::bail!("this device already has sync set up — pairing now would overwrite the existing key");
        }
        match anchor {
            Some(id) => {
                // The pairing resolved and opened the manifest before calling this; a wrong kind here would be a caller bug, not a
                // reason to save a key without the anchor.
                anyhow::ensure!(id.kind == ObjectKind::Manifest, "the pairing anchor is not a manifest");
                DeviceState { key_epoch, last_accepted: Hash32(id.hash) }
                    .save(&arca_mode::anchor_path_for(&self.manifest_path))
                    .map_err(|e| anyhow::Error::from(e).context("writing the pairing anchor"))?;
            }
            None => self.drop_leftover_anchor()?,
        }
        let secrets = manifest::SyncSecrets { version: 1, device_id: manifest::generate_device_id(), vault_key: material.vault_key, key_epoch };
        manifest::save_secrets(&self.secrets_path, &secrets)?;

        let mut new_manifest = manifest::SyncManifest { version: 1, ..Default::default() };
        new_manifest.owner_address = material.owner_address;
        manifest::save_manifest(&self.manifest_path, &new_manifest)?;
        Ok(())
    }
}
