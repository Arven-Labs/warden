//! The arca mode of a vault (`warden_sync::arca_sync`) against the real hub: turning it on, one cycle, and two devices that
//! start apart and end with the same files. The refusals of the old engines are in `warden-sync/tests/arca_mode_guard.rs`.

mod support;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arca_core::backend::Backend;
use arca_core::crypto::{EpochKeys, VaultKey};
use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, Roots, Snapshot};
use arca_core::hub::HubStore;
use arca_core::manifest::Class;
use arca_core::manifest::Hash32;
use arca_core::manifest::{Manifest, MAX_FILES, MAX_MANIFEST_JSON_BYTES};
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::state::DeviceState;
use arca_core::store::{verified_get, BlobStore};
use warden_core::memory::Vault;
use warden_core::orchestrator::Orchestrator;
use warden_server::arca_api::ArcaLimits;
use warden_server::{PairingProof, PairingStore, Server};
use warden_sync::arca_key_swap::{head_code, run_grant_replacing, run_replace_key, KeySwapError};
use warden_sync::arca_mode::{
    anchor_path_for, conflicts_dir_for, ensure_off, folder_path_for, incomplete_path_for, load_mode, mode_path_for, state_path_for, store_path_for, swap_dir_for,
    swap_mark_path_for, verify_state_path_for, AnchorError,
};
use warden_sync::arca_pairing::{key_fingerprint, list_offers, HubAccess, Offer, PairingError, PendingOffer};
use warden_sync::arca_pairing_flow::{run_grant, run_offer, Ask, FlowError, PairingPrompts, Shown, Wait};
use warden_sync::arca_rotation::{PendingRotation, Remedy, RotationError, RotationFailure};
use warden_sync::arca_sync::{NotCleared, PendingEpoch, PhraseRefusal, ORPHAN_MIN_AGE};
use warden_sync::lock::{lock_path_for, SyncLock};
use warden_sync::SyncEngine;

struct Hub {
    addr: SocketAddr,
    devices: PairingStore,
    dir: PathBuf,
}

async fn hub() -> Hub {
    let dir = support::unique_temp_dir("warden-server-arca-mode");
    let orchestrator = Orchestrator::new(Arc::new(support::MockProvider::replying("hi")), Arc::new(Vault::new(dir.join("vault"))));
    let devices_path = dir.join("devices.json");
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), "test-key", "Test Hub", Arc::new(orchestrator), dir.join("conversations"), devices_path.clone())
        .await
        .unwrap()
        .with_arca_limits(dir.join("arca"), ArcaLimits::default());
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.serve());
    Hub { addr, devices: PairingStore::new(devices_path), dir }
}

impl Hub {
    /// A store for an approved device of the one owner every device here belongs to.
    fn store(&self, id: &str) -> HubStore {
        let proof = if self.devices.list().unwrap().is_empty() {
            PairingProof::PairingKey
        } else {
            PairingProof::Invite(self.devices.create_invite("test", Duration::from_secs(60)).unwrap())
        };
        let token = self.devices.authenticate_as(id, id, None, proof).unwrap().unwrap().issued_token.unwrap();
        self.devices.approve(id).unwrap();
        HubStore::new(&format!("http://{}", self.addr), &token).unwrap()
    }

    /// The same approved device seen by the cycle (`HubStore`) and by the pairing (`HubAccess`): one registration, one token.
    fn pair(&self, id: &str) -> (HubAccess, HubStore) {
        let proof = if self.devices.list().unwrap().is_empty() {
            PairingProof::PairingKey
        } else {
            PairingProof::Invite(self.devices.create_invite("test", Duration::from_secs(60)).unwrap())
        };
        let token = self.devices.authenticate_as(id, id, None, proof).unwrap().unwrap().issued_token.unwrap();
        self.devices.approve(id).unwrap();
        let url = format!("http://{}", self.addr);
        (HubAccess::new(&url, &token).unwrap(), HubStore::new(&url, &token).unwrap())
    }
}

/// The engine of a test device. `arca_enable` here turns the mode on WITH the logins accepted, which is what the tests of the logins
/// (written before the consent existed) were about; the real `arca_enable` (no logins) is `.0.arca_enable`, and the tests of the
/// consent call it that way. Everything else goes straight to the `SyncEngine`.
struct TestEngine(SyncEngine);

impl TestEngine {
    async fn arca_enable(&self, pending_push: bool, now_ms: u64) -> anyhow::Result<()> {
        self.0.arca_enable_with(pending_push, true, now_ms).await
    }
}

impl std::ops::Deref for TestEngine {
    type Target = SyncEngine;
    fn deref(&self) -> &SyncEngine {
        &self.0
    }
}

struct Device {
    engine: TestEngine,
    vault: PathBuf,
    manifest: PathBuf,
    /// The MCP OAuth logins folder (`mcp_oauth/`), a sibling of the manifest; the engine only knows it when `device` wired it in.
    oauth: PathBuf,
}

fn device(name: &str) -> Device {
    device_with(name, true)
}

/// `with_oauth` false is a device whose engine has no logins folder (a host that does not wire `with_oauth_dir`).
fn device_with(name: &str, with_oauth: bool) -> Device {
    let base = support::unique_temp_dir(&format!("warden-arca-mode-{name}"));
    std::fs::create_dir_all(base.join("vault")).unwrap();
    let manifest = base.join("sync_manifest.json");
    let mut engine = SyncEngine::new(base.join("vault"), base.join("config.toml"), base.join("sync_secrets.json"), manifest.clone());
    if with_oauth {
        engine = engine.with_oauth_dir(base.join("mcp_oauth"));
    }
    Device { engine: TestEngine(engine), vault: base.join("vault"), manifest, oauth: base.join("mcp_oauth") }
}

/// A device with a key of its own (the first device of a group).
fn first_device(name: &str) -> (Device, [u8; 32]) {
    let device = device(name);
    device.engine.init_fresh().unwrap();
    let key = device.engine.export_vault_key().unwrap();
    (device, key)
}

/// A device that got `key` (as the arca pairing would hand it over).
fn paired_device(name: &str, key: [u8; 32]) -> Device {
    let device = device(name);
    device.engine.adopt_vault_key(key, 0).unwrap();
    device
}

fn write(device: &Device, path: &str, contents: &str) {
    let full = device.vault.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, contents).unwrap();
}

/// Every file of the vault, relative path to contents.
fn files(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(path.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Every file and folder under `root` (folders as `name/` with empty bytes), to prove a refusal changes nothing.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(root, &path, out);
            } else {
                out.insert(rel, std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// The arca's own view of the storage `arca_enable` and `arca_sync` keep next to the manifest, with the group's key at epoch 0.
fn arca_view(device: &Device, key: [u8; 32]) -> Engine<DiskStore> {
    let store = DiskStore::open(store_path_for(&device.manifest)).unwrap();
    Engine::new(store, EpochKeys::derive(&VaultKey::from_bytes(key), 0), "inspector").unwrap()
}

/// A `.tmp-<16 hex>` an interrupted `put` would leave in the device's own store (`kind` is `blob` or `manifest`), `age` old.
fn plant_store_temporary(device: &Device, kind: &str, name: &str, age: Duration) -> PathBuf {
    let path = store_path_for(&device.manifest).join(kind).join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = std::fs::File::create(&path).unwrap();
    file.set_modified(std::time::SystemTime::now() - age).unwrap();
    path
}

/// P-25 (arca): the cycle removes the temporaries of its own store that are `ORPHAN_MIN_AGE` old (`blob/` and `manifest/`), keeps
/// the ones younger (a `put` may still be running), and says how many it removed. That it sweeps with the `sync_lock` held is by
/// reading (`arca_sync.rs`: the lock is taken first in `arca_sync_allowing_empty`), not proved by this test.
#[tokio::test]
async fn a_cycle_removes_the_old_temporaries_of_its_own_store_and_counts_them() {
    let hub = hub().await;
    let (a, _) = first_device("a-store-sweep");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let hour = Duration::from_secs(3600);
    let old_blob = plant_store_temporary(&a, "blob", ".tmp-0123456789abcdef", ORPHAN_MIN_AGE + hour);
    let old_manifest = plant_store_temporary(&a, "manifest", ".tmp-fedcba9876543210", ORPHAN_MIN_AGE + hour);
    let young = plant_store_temporary(&a, "blob", ".tmp-1111111111111111", ORPHAN_MIN_AGE - hour);
    let fresh = plant_store_temporary(&a, "manifest", ".tmp-2222222222222222", Duration::ZERO);
    assert!([&old_blob, &old_manifest, &young, &fresh].iter().all(|path| path.is_file()), "premise: the four temporaries exist before the cycle");

    let report = a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();
    assert_eq!(report.orphans_swept, 2, "the two old ones are counted");
    assert!(!old_blob.exists() && !old_manifest.exists(), "the old temporaries are gone");
    assert!(young.is_file() && fresh.is_file(), "the younger ones stay");

    let again = a.engine.arca_sync(&hub.store("dev-a"), 3).await.unwrap();
    assert_eq!(again.orphans_swept, 0, "a second cycle finds nothing more to remove");
    assert!(young.is_file() && fresh.is_file(), "and still leaves the younger ones");
}

/// The hub (`warden_server::arca_api::ORPHAN_MIN_AGE`) and the cycle (`warden_sync::arca_sync::ORPHAN_MIN_AGE`) are two constants
/// in two crates (the hub does not depend on `warden-sync` outside of tests): this test is what keeps one from moving without the other.
/// It also pins the floor the arca's auditor asked for: hours, because a `put` of 256 MiB on a slow disk keeps its temporary for minutes.
#[test]
fn the_hub_and_the_cycle_sweep_with_the_same_age_and_it_is_hours() {
    assert_eq!(warden_server::arca_api::ORPHAN_MIN_AGE, ORPHAN_MIN_AGE, "one age for the hub and the cycle");
    assert!(ORPHAN_MIN_AGE >= Duration::from_secs(6 * 3600), "the age is hours, not minutes: {ORPHAN_MIN_AGE:?}");
}

#[tokio::test]
async fn turning_the_mode_on_writes_the_first_manifest_and_the_switch() {
    let (a, key) = first_device("a-first");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1_000).await.unwrap();

    let mode = load_mode(&mode_path_for(&a.manifest)).unwrap().expect("the switch file exists");
    assert_eq!(mode.enabled_at_ms, 1_000);
    let heads = arca_view(&a, key).heads().await.unwrap();
    assert_eq!(heads.tips.len(), 1);
    let first = &heads.tips[0].manifest;
    assert!(first.base_version.is_none(), "the first manifest has no base");
    assert_eq!(first.key_epoch, 0);
    assert_eq!(first.files.len(), 1);
}

#[tokio::test]
async fn it_does_not_turn_on_without_a_key_and_leaves_nothing_behind() {
    let a = device("a-nokey");
    write(&a, "note.md", "hello");
    assert!(a.engine.arca_enable(false, 1).await.is_err());
    assert!(!mode_path_for(&a.manifest).exists());
    assert!(!store_path_for(&a.manifest).exists());
}

#[tokio::test]
async fn it_does_not_turn_on_while_a_send_waits_for_the_phone_and_leaves_nothing_behind() {
    let (a, _) = first_device("a-pending");
    write(&a, "note.md", "hello");
    assert!(a.engine.arca_enable(true, 1).await.is_err());
    assert!(!mode_path_for(&a.manifest).exists());
    assert!(!store_path_for(&a.manifest).exists());
}

#[tokio::test]
async fn it_cannot_be_turned_on_twice_and_the_first_manifest_is_not_written_again() {
    let (a, key) = first_device("a-twice");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    write(&a, "other.md", "more");
    assert!(a.engine.arca_enable(false, 2).await.is_err());
    assert_eq!(arca_view(&a, key).heads().await.unwrap().tips.len(), 1, "no second root");
}

#[tokio::test]
async fn a_cycle_needs_the_mode_on() {
    let (a, _) = first_device("a-off");
    let hub = hub().await;
    let err = a.engine.arca_sync(&hub.store("dev-a"), 1).await.unwrap_err().to_string();
    assert!(err.contains("arca mode"), "{err}");
    assert!(!store_path_for(&a.manifest).exists());
}

#[tokio::test]
async fn a_second_device_ends_with_the_files_of_the_first() {
    let hub = hub().await;
    let (a, key) = first_device("a-seed");
    write(&a, "note.md", "hello");
    write(&a, "deep/dir/idea.md", "an idea");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();

    let b = paired_device("b-seed", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b"), 4).await.unwrap();

    assert_eq!(files(&b.vault), files(&a.vault));
    assert_eq!(files(&b.vault).len(), 2);
}

#[tokio::test]
async fn edits_on_both_sides_meet_and_a_removal_travels() {
    let hub = hub().await;
    let (a, key) = first_device("a-edit");
    write(&a, "keep.md", "keep");
    write(&a, "gone.md", "to be removed");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-edit", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();

    write(&a, "only-a.md", "from a");
    std::fs::remove_file(a.vault.join("gone.md")).unwrap();
    write(&b, "only-b.md", "from b");
    a.engine.arca_sync(&store_a, 10).await.unwrap();
    b.engine.arca_sync(&store_b, 11).await.unwrap();
    a.engine.arca_sync(&store_a, 12).await.unwrap();

    let expected: BTreeMap<String, String> =
        [("keep.md", "keep"), ("only-a.md", "from a"), ("only-b.md", "from b")].into_iter().map(|(p, c)| (p.to_string(), c.to_string())).collect();
    assert_eq!(files(&a.vault), expected);
    assert_eq!(files(&b.vault), expected);
}

#[tokio::test]
async fn the_same_file_edited_on_both_sides_keeps_both_versions_on_both_devices() {
    let hub = hub().await;
    let (a, key) = first_device("a-conflict");
    write(&a, "shared.md", "start");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-conflict", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();

    write(&a, "shared.md", "edited by a");
    write(&b, "shared.md", "edited by b");
    a.engine.arca_sync(&store_a, 10).await.unwrap();
    let report = b.engine.arca_sync(&store_b, 11).await.unwrap();
    assert_eq!(report.conflicts, 1);
    a.engine.arca_sync(&store_a, 12).await.unwrap();

    let (fa, fb) = (files(&a.vault), files(&b.vault));
    assert_eq!(fa, fb);
    assert_eq!(fa.len(), 2, "the winner and one `.conflito-*` copy: {fa:?}");
    let mut texts: Vec<&str> = fa.values().map(String::as_str).collect();
    texts.sort();
    assert_eq!(texts, ["edited by a", "edited by b"]);
    assert!(fa.keys().any(|path| path.contains(".conflito-")));
}

#[tokio::test]
async fn a_cycle_with_nothing_new_changes_nothing() {
    let hub = hub().await;
    let (a, _) = first_device("a-idle");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let store = hub.store("dev-a");
    let first = a.engine.arca_sync(&store, 2).await.unwrap();
    assert!(first.pushed > 0);
    let second = a.engine.arca_sync(&store, 3).await.unwrap();
    assert!(!second.snapshot_created);
    assert_eq!((second.pulled, second.merges, second.conflicts, second.files_changed, second.pushed), (0, 0, 0, 0, 0));
}

/// The arca locks its device state while a snapshot, merge or apply runs (arca P-31 item 4), in `<state file>.lock` next to it.
/// Another program holding it is simulated here with the same OS lock the arca takes.
#[tokio::test]
async fn a_cycle_that_finds_the_device_state_busy_says_so_and_the_next_one_goes_through() {
    let hub = hub().await;
    let (a, _) = first_device("a-busy");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    write(&a, "later.md", "written after the first manifest");

    let state = state_path_for(&a.manifest);
    let mut lock_name = state.file_name().unwrap().to_os_string();
    lock_name.push(".lock");
    let other_program = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(state.with_file_name(lock_name)).unwrap();
    other_program.try_lock().unwrap();

    let store = hub.store("dev-a");
    let message = format!("{:#}", a.engine.arca_sync(&store, 2).await.unwrap_err());
    assert!(message.contains("another program is using this vault or Warden's sync state"), "{message}");
    assert!(message.contains("the next one tries again"), "{message}");
    assert_eq!(files(&a.vault).len(), 2, "nothing was lost or removed");

    // Released, the same cycle takes the snapshot it could not take: the failed one left nothing half done.
    drop(other_program);
    let report = a.engine.arca_sync(&store, 3).await.unwrap();
    assert!(report.snapshot_created);
}

#[tokio::test]
async fn a_hub_that_is_down_is_an_error_and_the_vault_stays_as_it_was() {
    let (a, _) = first_device("a-down");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    write(&a, "later.md", "written while offline");
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let store = HubStore::new(&format!("http://{dead}"), "token").unwrap();
    assert!(a.engine.arca_sync(&store, 2).await.is_err());
    assert!(load_mode(&mode_path_for(&a.manifest)).unwrap().is_some(), "the mode stays on");
    assert_eq!(files(&a.vault).len(), 2, "nothing was lost or removed");
}

#[tokio::test]
async fn the_state_file_of_the_engine_lives_next_to_the_manifest() {
    let hub = hub().await;
    let (a, _) = first_device("a-state");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();
    assert!(state_path_for(&a.manifest).exists(), "without it the engine cannot tell a storage that went back in time");
}

#[tokio::test]
async fn a_cycle_whose_apply_was_refused_never_turns_the_missing_files_into_deletions() {
    use arca_core::object::ObjectKind;
    use arca_core::store::BlobStore;

    let hub = hub().await;
    let (a, key) = first_device("a-stuck");
    write(&a, "x", "a plain file");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-stuck", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();

    // `x` becomes a folder on A. The arca's apply refuses to turn a file into a folder (arca P-29 (4)), so B cannot receive it.
    std::fs::remove_file(a.vault.join("x")).unwrap();
    write(&a, "x/y", "inside the folder");
    a.engine.arca_sync(&store_a, 10).await.unwrap();
    let manifests_on_the_hub = store_a.list(ObjectKind::Manifest).await.unwrap().len();

    for now in [11, 12] {
        assert!(b.engine.arca_sync(&store_b, now).await.is_err(), "B cannot apply the change");
        assert_eq!(files(&b.vault), BTreeMap::from([("x".to_string(), "a plain file".to_string())]));
        // The point: B's folder still lacks `x/y`, and a snapshot of it would say "`x/y` was deleted" to every device.
        assert_eq!(store_a.list(ObjectKind::Manifest).await.unwrap().len(), manifests_on_the_hub, "B must not publish anything new");
    }
    assert_eq!(files(&a.vault), BTreeMap::from([("x/y".to_string(), "inside the folder".to_string())]));
}

/// P187 (10), investigation: the cycle takes a snapshot only when the tip is what the folder reflects (`arca_sync.rs`, before the pull).
/// After an `apply` that failed, the tip is the group's and the folder is not, so no later cycle takes one: an edit the person makes
/// to a file the group also changed is never published, and the `apply` refuses it with `LocalChanges` in every cycle until the file
/// is put back. This builds the STATE that an edit made during the cycle's window leaves (there is no seam between the snapshot and the
/// `apply` to inject it): the first failure is the file-turned-folder refusal of the test above, then the cause is removed and a new
/// edit is made. If the second cycle passes, the hypothesis is false.
#[tokio::test]
async fn an_edit_made_after_a_failed_apply_is_never_published_and_blocks_the_cycle_until_it_is_undone() {
    use arca_core::store::BlobStore;

    let hub = hub().await;
    let (a, key) = first_device("a-stuck-edit");
    write(&a, "note.md", "v1");
    write(&a, "x", "plain");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-stuck-edit", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    assert_eq!(files(&b.vault), files(&a.vault), "the premise: both devices start equal");

    // A edits `note.md` and turns `x` into a folder; B cannot apply the second.
    write(&a, "note.md", "v2 from a");
    std::fs::remove_file(a.vault.join("x")).unwrap();
    write(&a, "x/y", "inside the folder");
    a.engine.arca_sync(&store_a, 10).await.unwrap();
    let manifests_on_the_hub = store_a.list(ObjectKind::Manifest).await.unwrap().len();

    let first = b.engine.arca_sync(&store_b, 11).await.expect_err("the premise: B cannot apply the change");
    let first = format!("{first:#}");
    assert_eq!(files(&b.vault).get("note.md").map(String::as_str), Some("v1"), "the premise: nothing was applied ({first})");

    // The person removes the obstacle and edits the file the group also changed.
    std::fs::remove_file(b.vault.join("x")).unwrap();
    write(&b, "note.md", "v2 from b");

    let mut seen = Vec::new();
    for now in [12, 13] {
        let error = b.engine.arca_sync(&store_b, now).await.map(|_| "the cycle passed".to_string()).unwrap_or_else(|e| format!("{e:#}"));
        seen.push(error);
    }
    assert!(
        seen.iter().all(|e| e.contains("this step stopped because a file or folder on this computer differs")),
        "the cycle is stuck in LocalChanges every time (first failure was: {first}); seen: {seen:#?}"
    );
    assert_eq!(files(&b.vault).get("note.md").map(String::as_str), Some("v2 from b"), "the edit is still there, unpublished");
    assert_eq!(store_a.list(ObjectKind::Manifest).await.unwrap().len(), manifests_on_the_hub, "B published nothing: the edit never reached the group");

    // The way out: put the file back as it was.
    write(&b, "note.md", "v1");
    b.engine.arca_sync(&store_b, 14).await.expect("the cycle goes through once the file is back");
    assert_eq!(files(&b.vault), files(&a.vault), "B ends equal to A; the edit 'v2 from b' is gone");
}

// ---- the hub the automatic loop talks to (arca_mode.json `hub_id`) ----

#[tokio::test]
async fn a_switch_written_before_the_hub_was_recorded_still_loads_with_no_hub() {
    let (a, _) = first_device("a-oldswitch");
    std::fs::write(mode_path_for(&a.manifest), r#"{ "version": 1, "enabled_at_ms": 5 }"#).unwrap();
    let mode = load_mode(&mode_path_for(&a.manifest)).unwrap().expect("the mode is on");
    assert_eq!((mode.enabled_at_ms, mode.hub_id), (5, None));
}

#[tokio::test]
async fn a_freshly_turned_on_mode_has_no_hub_yet() {
    let (a, _) = first_device("a-nohub");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    assert_eq!(load_mode(&mode_path_for(&a.manifest)).unwrap().unwrap().hub_id, None);
}

#[tokio::test]
async fn recording_the_hub_keeps_the_rest_of_the_switch() {
    let (a, _) = first_device("a-sethub");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1_000).await.unwrap();
    a.engine.arca_set_hub("hub-1").await.unwrap();
    let mode = load_mode(&mode_path_for(&a.manifest)).unwrap().unwrap();
    assert_eq!((mode.version, mode.enabled_at_ms, mode.hub_id.as_deref()), (1, 1_000, Some("hub-1")));
    a.engine.arca_set_hub("hub-2").await.unwrap();
    assert_eq!(load_mode(&mode_path_for(&a.manifest)).unwrap().unwrap().hub_id.as_deref(), Some("hub-2"), "the person can point it at another hub");
}

#[tokio::test]
async fn the_hub_cannot_be_recorded_while_the_mode_is_off_and_no_switch_appears() {
    let (a, _) = first_device("a-sethub-off");
    assert!(a.engine.arca_set_hub("hub-1").await.is_err());
    assert!(!mode_path_for(&a.manifest).exists(), "recording a hub must not turn the mode on");
}

#[tokio::test]
async fn an_unreadable_switch_is_an_error_and_is_not_overwritten() {
    let (a, _) = first_device("a-sethub-broken");
    std::fs::write(mode_path_for(&a.manifest), "not json").unwrap();
    assert!(a.engine.arca_set_hub("hub-1").await.is_err());
    assert_eq!(std::fs::read_to_string(mode_path_for(&a.manifest)).unwrap(), "not json");
}

#[tokio::test]
async fn an_empty_hub_id_is_refused() {
    let (a, _) = first_device("a-sethub-empty");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    assert!(a.engine.arca_set_hub("").await.is_err());
    assert_eq!(load_mode(&mode_path_for(&a.manifest)).unwrap().unwrap().hub_id, None);
}

// ---- telling "the hub does not accept this device" from "the hub is not there" (the loop stops on the first only) ----

#[tokio::test]
async fn a_token_the_hub_does_not_know_is_an_auth_rejection() {
    let (a, _) = first_device("a-unknown-token");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let hub = hub().await;
    let stranger = HubStore::new(&format!("http://{}", hub.addr), "a-token-nobody-issued").unwrap();
    let err = a.engine.arca_sync(&stranger, 2).await.unwrap_err();
    assert!(warden_sync::arca_sync::is_auth_rejected(&err), "{err:#}");
}

#[tokio::test]
async fn a_device_the_owner_has_not_approved_yet_is_an_auth_rejection() {
    let (a, _) = first_device("a-pending-device");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let hub = hub().await;
    let token = hub.devices.authenticate_as("dev-p", "dev-p", None, PairingProof::PairingKey).unwrap().unwrap().issued_token.unwrap();
    let pending = HubStore::new(&format!("http://{}", hub.addr), &token).unwrap();
    let err = a.engine.arca_sync(&pending, 2).await.unwrap_err();
    assert!(warden_sync::arca_sync::is_auth_rejected(&err), "{err:#}");
}

#[tokio::test]
async fn a_hub_that_is_down_is_not_an_auth_rejection() {
    let (a, _) = first_device("a-down-not-auth");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let store = HubStore::new(&format!("http://{dead}"), "any-token").unwrap();
    let err = a.engine.arca_sync(&store, 2).await.unwrap_err();
    assert!(!warden_sync::arca_sync::is_auth_rejected(&err), "{err:#}");
}

#[tokio::test]
async fn an_error_that_did_not_come_from_the_hub_is_not_an_auth_rejection() {
    assert!(!warden_sync::arca_sync::is_auth_rejected(&anyhow::anyhow!("applying what other devices changed to the vault")));
}

// ---- the `secret` class: the MCP OAuth logins in `mcp_oauth/` (arca ADR 0010) ----

fn write_login(device: &Device, name: &str, contents: &str) {
    std::fs::create_dir_all(&device.oauth).unwrap();
    std::fs::write(device.oauth.join(name), contents).unwrap();
}

/// The empty file that says the removals of a logins folder are real ones (P216). It is not a login.
const SYNCED_MARK: &str = ".warden-synced";

/// The logins folder, name to contents, without the mark; empty when the folder does not exist.
fn logins(device: &Device) -> BTreeMap<String, String> {
    if device.oauth.exists() {
        let mut found = files(&device.oauth);
        found.remove(SYNCED_MARK);
        found
    } else {
        BTreeMap::new()
    }
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[tokio::test]
async fn a_login_reaches_the_second_device_and_stays_private() {
    let hub = hub().await;
    let (a, key) = first_device("a-login");
    write_login(&a, "github.json", r#"{"token":"a-token"}"#);
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();

    let b = paired_device("b-login", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b"), 4).await.unwrap();

    assert_eq!(logins(&b), map(&[("github.json", r#"{"token":"a-token"}"#)]));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(b.oauth.join("github.json")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode & 0o077, 0, "a login file must not be readable by group or others, got {mode:o}");
    }
}

#[tokio::test]
async fn a_new_login_a_renewed_login_and_a_removed_login_all_travel() {
    let hub = hub().await;
    let (a, key) = first_device("a-login-edit");
    write_login(&a, "keep.json", "keep");
    write_login(&a, "renew.json", "old");
    write_login(&a, "gone.json", "bye");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-login-edit", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();

    write_login(&a, "renew.json", "new");
    write_login(&a, "added.json", "added");
    std::fs::remove_file(a.oauth.join("gone.json")).unwrap();
    a.engine.arca_sync(&store_a, 10).await.unwrap();
    b.engine.arca_sync(&store_b, 11).await.unwrap();

    let expected = map(&[("keep.json", "keep"), ("renew.json", "new"), ("added.json", "added")]);
    assert_eq!(logins(&a), expected);
    assert_eq!(logins(&b), expected);
}

#[tokio::test]
async fn the_same_login_changed_on_both_sides_keeps_the_winner_in_place_and_the_loser_outside_the_logins_folder() {
    let hub = hub().await;
    let (a, key) = first_device("a-login-conflict");
    write_login(&a, "github.json", "start");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-login-conflict", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();

    write_login(&a, "github.json", "token by a");
    write_login(&b, "github.json", "token by b");
    a.engine.arca_sync(&store_a, 10).await.unwrap();
    let report = b.engine.arca_sync(&store_b, 11).await.unwrap();
    a.engine.arca_sync(&store_a, 12).await.unwrap();

    // b's snapshot is the later one, so its version stays in place on both devices.
    assert_eq!(report.conflicts, 1);
    assert_eq!(report.secret_losers_saved, 1);
    assert_eq!(logins(&a), map(&[("github.json", "token by b")]));
    assert_eq!(logins(&b), map(&[("github.json", "token by b")]));

    // a's version survives on the device that settled the conflict, outside every live folder.
    let saved = files(&warden_sync::arca_mode::conflicts_dir_for(&b.manifest));
    assert_eq!(saved.len(), 1, "{saved:?}");
    let (path, text) = saved.iter().next().unwrap();
    assert!(path.starts_with("secret/github.json.conflito-"), "{path}");
    assert_eq!(text, "token by a");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = warden_sync::arca_mode::conflicts_dir_for(&b.manifest).join(path);
        assert_eq!(std::fs::metadata(file).unwrap().permissions().mode() & 0o077, 0);
    }
}

/// M-1 (b): the device that LOST a conflict without merging keeps its own text. b merges and publishes; a only pulls and applies, and the
/// apply overwrites a's login, so a's text has to be saved first, from the merge manifest.
#[tokio::test]
async fn the_device_that_lost_a_login_conflict_without_merging_keeps_its_own_version() {
    let hub = hub().await;
    let (a, key) = first_device("a-lost-without-merging");
    write_login(&a, "github.json", "start");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-lost-without-merging", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();

    write_login(&a, "github.json", "token by a");
    write_login(&b, "github.json", "token by b");
    a.engine.arca_sync(&store_a, 10).await.unwrap();
    b.engine.arca_sync(&store_b, 11).await.unwrap();
    let report = a.engine.arca_sync(&store_a, 12).await.unwrap();

    // b's snapshot is the later one: its version wins on both devices, and a did not merge.
    assert_eq!(report.merges, 0);
    assert_eq!(logins(&a), map(&[("github.json", "token by b")]));
    assert_eq!(report.secret_losers_saved, 1);
    let saved = files(&warden_sync::arca_mode::conflicts_dir_for(&a.manifest));
    assert_eq!(saved.len(), 1, "{saved:?}");
    let (path, text) = saved.iter().next().unwrap();
    assert!(path.starts_with("secret/github.json.conflito-"), "{path}");
    assert_eq!(text, "token by a");
}

/// Two devices in sync on `logins`, both of which then edit every one of them: `a` ends up with the version of `b` and keeps its own
/// as a loser copy in its conflicts folder, one per login (the setup of the test above, for the screen that lists and clears them).
async fn device_with_losers(name: &str, logins: &[&str]) -> (Hub, Device, Device, HubStore, HubStore) {
    let hub = hub().await;
    let (a, key) = first_device(&format!("a-{name}"));
    for login in logins {
        write_login(&a, login, "start");
    }
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device(&format!("b-{name}"), key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    for login in logins {
        write_login(&a, login, "token by a");
        write_login(&b, login, "token by b");
    }
    a.engine.arca_sync(&store_a, 10).await.unwrap();
    b.engine.arca_sync(&store_b, 11).await.unwrap();
    let report = a.engine.arca_sync(&store_a, 12).await.unwrap();
    assert_eq!(report.secret_losers_saved, logins.len(), "the setup must leave one loser copy per login");
    (hub, a, b, store_a, store_b)
}

/// P207 (1): a `.tmp-` the arca's `save_conflict_losers` or `clear` would leave, `age` old, at `dir/relative` (folders are created).
fn plant_conflict_temporary(device: &Device, relative: &str, age: Duration) -> PathBuf {
    let path = warden_sync::arca_mode::conflicts_dir_for(&device.manifest).join(relative);
    // 0700 on every folder it creates: the arca refuses a conflicts folder that others can write (`writable_by_others`), and a
    // umask of 002 (a private group per user) would make `create_dir_all` leave 0775, so the sweep would refuse and the test fail here.
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path.parent().unwrap()).unwrap();
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = std::fs::File::create(&path).unwrap();
    file.set_modified(std::time::SystemTime::now() - age).unwrap();
    path
}

/// P207 (1): the cycle removes the `.tmp-<16 hex>` of `arca-conflicts/` that are `ORPHAN_MIN_AGE` old, at any depth, keeps the younger
/// ones and every name that is not that pattern, counts what it removed in its own field (they can be a login in clear text, unlike
/// the store's), and touches nothing outside that folder: an old `.tmp-` in a folder next to it stays (no other sweep reaches it, so
/// a sweep of the wrong folder would be seen). That it sweeps with the `sync_lock` held is by reading (`arca_sync.rs`: the lock is
/// taken first in `arca_sync_allowing_empty`), not proved by this test.
#[tokio::test]
async fn a_cycle_removes_the_old_temporaries_of_the_conflicts_folder_and_nothing_else() {
    let hub = hub().await;
    let (a, _) = first_device("a-conflicts-sweep");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let hour = Duration::from_secs(3600);
    let old_top = plant_conflict_temporary(&a, "secret/.tmp-0123456789abcdef", ORPHAN_MIN_AGE + hour);
    let old_deep = plant_conflict_temporary(&a, "secret/sub/deeper/.tmp-fedcba9876543210", ORPHAN_MIN_AGE + hour);
    // One in `config/` and one right in the conflicts folder: a sweep of `secret/` alone would count 2, not 4.
    let old_config = plant_conflict_temporary(&a, "config/.tmp-4444444444444444", ORPHAN_MIN_AGE + hour);
    let old_root = plant_conflict_temporary(&a, ".tmp-5555555555555555", ORPHAN_MIN_AGE + hour);
    let young = plant_conflict_temporary(&a, "secret/.tmp-1111111111111111", ORPHAN_MIN_AGE - hour);
    let fresh = plant_conflict_temporary(&a, "config/.tmp-2222222222222222", Duration::ZERO);
    let not_the_pattern = plant_conflict_temporary(&a, "secret/.tmp-notes", ORPHAN_MIN_AGE + hour);
    let outside = warden_sync::arca_mode::conflicts_dir_for(&a.manifest).with_file_name("elsewhere").join(".tmp-3333333333333333");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::File::create(&outside).unwrap().set_modified(std::time::SystemTime::now() - ORPHAN_MIN_AGE - hour).unwrap();
    assert!(
        [&old_top, &old_deep, &old_config, &old_root, &young, &fresh, &not_the_pattern, &outside].iter().all(|path| path.is_file()),
        "premise: the eight files exist before the cycle"
    );

    let report = a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();
    assert_eq!(report.conflict_orphans_swept, 4, "the four old ones: in `secret/`, two levels down, in `config/` and in the folder itself");
    assert_eq!(report.orphans_swept, 0, "the store's count is not the conflicts' count");
    assert!(!old_top.exists() && !old_deep.exists() && !old_config.exists() && !old_root.exists(), "the old temporaries are gone");
    assert!(young.is_file() && fresh.is_file(), "the younger ones stay");
    assert!(not_the_pattern.is_file(), "a name that is not `.tmp-<16 hex>` is the person's file");
    assert!(outside.is_file(), "a folder next to the conflicts folder is not swept");

    let again = a.engine.arca_sync(&hub.store("dev-a"), 3).await.unwrap();
    assert_eq!(again.conflict_orphans_swept, 0, "a second cycle finds nothing more to remove");
    assert!(young.is_file() && fresh.is_file() && not_the_pattern.is_file() && outside.is_file(), "and still leaves the others");
}

/// P207 (1): with the mode off the cycle refuses before anything else, so the folder is not swept. Characterization: it passes on the
/// skeleton too (the cycle stops at the same line), and what it fixes is that the sweep needs the mode on.
#[tokio::test]
async fn with_the_mode_off_nothing_in_the_conflicts_folder_is_swept() {
    let hub = hub().await;
    let (a, _) = first_device("a-conflicts-sweep-off");
    let old = plant_conflict_temporary(&a, "secret/.tmp-0123456789abcdef", ORPHAN_MIN_AGE + Duration::from_secs(3600));
    assert!(old.is_file() && load_mode(&mode_path_for(&a.manifest)).unwrap().is_none(), "premise: the file exists and the mode is off");

    let error = a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap_err();

    assert!(error.to_string().contains("not in arca mode"), "{error:#}");
    assert!(old.is_file(), "the temporary is still there");
}

fn conflict_copies(device: &Device) -> BTreeMap<String, String> {
    files(&warden_sync::arca_mode::conflicts_dir_for(&device.manifest))
}

#[tokio::test]
async fn a_saved_loser_is_listed_with_its_name_device_and_size_and_never_its_text_or_absolute_path() {
    let (_hub, a, _b, _store_a, _store_b) = device_with_losers("losers-list", &["github.json"]).await;

    let listed = a.engine.arca_list_losers().await.unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    let copy = &listed[0];
    assert_eq!((copy.class, copy.path.as_str()), (Class::Secret, "github.json"));
    assert!(copy.id.starts_with("secret/github.json.conflito-"), "{}", copy.id);
    assert!(!copy.id.starts_with('/') && !copy.id.contains(".."), "the id is relative to the conflicts folder: {}", copy.id);
    assert!(!copy.device.is_empty());
    assert_eq!(copy.sha_prefix.len(), 16);
    assert!(!copy.edited);
    assert_eq!(copy.size_bytes, Some("token by a".len() as u64));
    assert!(copy.modified_at_ms.is_some_and(|ms| ms > 0));
}

#[tokio::test]
async fn deleting_a_copy_by_id_removes_that_copy_and_only_that_one() {
    let (_hub, a, _b, _store_a, _store_b) = device_with_losers("losers-delete-one", &["github.json", "slack.json"]).await;
    let listed = a.engine.arca_list_losers().await.unwrap();
    assert_eq!(listed.len(), 2);
    let github = listed.iter().find(|c| c.path == "github.json").unwrap().id.clone();

    let cleared = a.engine.arca_clear_losers(std::slice::from_ref(&github)).await.unwrap();
    assert_eq!((cleared.removed, cleared.not_removed.len(), cleared.kept_tmp), (1, 0, 0), "{cleared:?}");

    let left = conflict_copies(&a);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left.keys().next().unwrap().starts_with("secret/slack.json.conflito-"));
    assert_eq!(a.engine.arca_list_losers().await.unwrap().len(), 1);
}

#[tokio::test]
async fn deleting_every_listed_copy_leaves_none() {
    let (_hub, a, _b, _store_a, _store_b) = device_with_losers("losers-delete-all", &["github.json", "slack.json"]).await;
    let ids: Vec<String> = a.engine.arca_list_losers().await.unwrap().into_iter().map(|c| c.id).collect();

    let cleared = a.engine.arca_clear_losers(&ids).await.unwrap();
    assert_eq!(cleared.removed, 2, "{cleared:?}");
    assert!(conflict_copies(&a).is_empty());
    assert!(a.engine.arca_list_losers().await.unwrap().is_empty());
}

#[tokio::test]
async fn an_id_that_is_not_in_the_list_deletes_nothing_even_when_it_points_outside_the_folder() {
    let (_hub, a, _b, _store_a, _store_b) = device_with_losers("losers-foreign-id", &["github.json"]).await;
    let conflicts = warden_sync::arca_mode::conflicts_dir_for(&a.manifest);
    let victim = conflicts.parent().unwrap().join("victim.txt");
    std::fs::write(&victim, "not a copy").unwrap();
    let before = conflict_copies(&a);

    let asked = ["../victim.txt", "secret/../../victim.txt", "secret/other.json.conflito-dev-0123456789abcdef", "secret/github.json", "/etc/hostname", ""].map(String::from);
    let cleared = a.engine.arca_clear_losers(&asked).await.unwrap();

    assert_eq!(cleared.removed, 0, "{cleared:?}");
    assert_eq!(cleared.not_removed.len(), asked.len(), "every id asked for is answered: {cleared:?}");
    assert!(cleared.not_removed.iter().all(|(_, why)| *why == NotCleared::Gone), "{cleared:?}");
    assert!(victim.exists(), "a file outside the conflicts folder was touched");
    assert_eq!(conflict_copies(&a), before, "the real copy was touched");
}

#[tokio::test]
async fn a_copy_the_person_edited_is_marked_and_never_deleted() {
    let (_hub, a, _b, _store_a, _store_b) = device_with_losers("losers-edited", &["github.json"]).await;
    let id = a.engine.arca_list_losers().await.unwrap().remove(0).id;
    let file = warden_sync::arca_mode::conflicts_dir_for(&a.manifest).join(&id);
    std::fs::write(&file, "token by a, fixed by hand").unwrap();

    let listed = a.engine.arca_list_losers().await.unwrap();
    assert!(listed[0].edited, "{listed:?}");
    let cleared = a.engine.arca_clear_losers(&[id.clone()]).await.unwrap();
    assert_eq!(cleared.removed, 0);
    assert_eq!(cleared.not_removed, vec![(id, NotCleared::Edited)]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "token by a, fixed by hand", "the edited copy was changed or deleted");
}

#[tokio::test]
async fn deleting_every_copy_keeps_the_edited_one_and_says_so() {
    let (_hub, a, _b, _store_a, _store_b) = device_with_losers("losers-all-with-edited", &["github.json", "slack.json"]).await;
    let listed = a.engine.arca_list_losers().await.unwrap();
    let slack = listed.iter().find(|c| c.path == "slack.json").unwrap().id.clone();
    std::fs::write(warden_sync::arca_mode::conflicts_dir_for(&a.manifest).join(&slack), "edited").unwrap();
    let ids: Vec<String> = listed.into_iter().map(|c| c.id).collect();

    let cleared = a.engine.arca_clear_losers(&ids).await.unwrap();
    assert_eq!(cleared.removed, 1, "{cleared:?}");
    assert_eq!(cleared.not_removed, vec![(slack, NotCleared::Edited)]);
    assert_eq!(conflict_copies(&a).len(), 1);
}

#[tokio::test]
async fn deleting_twice_is_harmless_and_the_second_time_says_it_is_gone() {
    let (_hub, a, _b, _store_a, _store_b) = device_with_losers("losers-twice", &["github.json"]).await;
    let id = a.engine.arca_list_losers().await.unwrap().remove(0).id;
    assert_eq!(a.engine.arca_clear_losers(&[id.clone()]).await.unwrap().removed, 1);

    let again = a.engine.arca_clear_losers(&[id.clone()]).await.unwrap();
    assert_eq!(again.removed, 0);
    assert_eq!(again.not_removed, vec![(id, NotCleared::Gone)]);
}

#[tokio::test]
async fn clearing_nothing_is_fine_and_before_any_conflict_the_list_is_empty() {
    let (_hub, a, _b, _store_a, _store_b) = two_synced_devices("losers-none", &[("one.md", "1")], &[("github.json", "g")]).await;
    assert!(!warden_sync::arca_mode::conflicts_dir_for(&a.manifest).join("secret").exists(), "the setup must have no loser");
    assert!(a.engine.arca_list_losers().await.unwrap().is_empty());
    assert_eq!(a.engine.arca_clear_losers(&[]).await.unwrap(), warden_sync::arca_sync::LosersCleared::default());
}

#[tokio::test]
async fn with_the_mode_off_the_list_is_empty_and_clearing_says_the_mode_is_off() {
    let (a, _) = first_device("losers-mode-off");
    assert!(a.engine.arca_list_losers().await.unwrap().is_empty());
    let error = a.engine.arca_clear_losers(&["secret/x.json.conflito-d-0123456789abcdef".to_string()]).await.unwrap_err();
    assert!(format!("{error:#}").contains("arca mode"), "{error:#}");
}

// ---------- the originals the arca could not give back (`.arca-kept-*`, arca P-33 item 5) ----------

/// A file the arca set aside after an interrupted apply: `.arca-kept-<first 8 bytes of the sha256, in hex>`, in `folder` under `root`.
/// With `edited` the content on disk is not the one the name says, which is what the arca reads as "the person edited it".
/// Returns the file's name.
fn kept_file(root: &Path, folder: &str, content: &str, edited: bool) -> String {
    use sha2::{Digest, Sha256};
    let hex: String = Sha256::digest(content.as_bytes())[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    let name = format!(".arca-kept-{hex}");
    let dir = root.join(folder);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(&name), if edited { format!("{content} (edited)") } else { content.to_string() }).unwrap();
    name
}

#[tokio::test]
async fn a_kept_file_is_listed_with_its_folder_class_and_size_and_never_its_text_or_absolute_path() {
    let (a, _) = first_device("kept-list");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let in_folder = kept_file(&a.vault, "notes/old", "the original text", false);
    let in_root = kept_file(&a.vault, "", "another original", true);

    let listed = a.engine.arca_list_kept().await.unwrap();
    assert_eq!(listed.len(), 2, "{listed:?}");
    let nested = listed.iter().find(|item| item.folder == "notes/old").expect("the file in the folder is listed");
    assert_eq!(nested.class, Class::Vault);
    assert_eq!(nested.id, format!("vault/notes/old/{in_folder}"));
    assert!(!nested.edited);
    assert_eq!(nested.size_bytes, Some("the original text".len() as u64));
    assert_eq!(nested.sha_prefix.len(), 16);
    assert!(nested.modified_at_ms.is_some_and(|ms| ms > 0));
    let root = listed.iter().find(|item| item.folder.is_empty()).expect("the file in the folder itself is listed");
    assert_eq!(root.id, format!("vault/{in_root}"));
    assert!(root.edited, "its content is not the one its name says");

    let shown = format!("{listed:?}");
    assert!(!shown.contains(a.vault.to_str().unwrap()), "no absolute path: {shown}");
    assert!(!shown.contains("original"), "never the text: {shown}");
}

#[tokio::test]
async fn a_logins_folder_kept_file_is_listed_only_when_the_logins_are_synced() {
    // the logins accepted (what `arca_enable` of the tests does): the `secret` folder is a root, so its kept files show up
    let (with, _) = first_device("kept-secret-on");
    write(&with, "note.md", "hello");
    with.engine.arca_enable(false, 1).await.unwrap();
    let secret = kept_file(&with.oauth, "", "a token", false);
    let listed = with.engine.arca_list_kept().await.unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!((listed[0].class, listed[0].id.as_str()), (Class::Secret, format!("secret/{secret}").as_str()));

    // the real `arca_enable` (no logins): the folder is not a root, so the arca does not look in it
    let (without, _) = first_device("kept-secret-off");
    write(&without, "note.md", "hello");
    without.engine.0.arca_enable(false, 1).await.unwrap();
    std::fs::create_dir_all(&without.oauth).unwrap();
    kept_file(&without.oauth, "", "a token", false);
    assert!(without.engine.arca_list_kept().await.unwrap().is_empty());
}

#[tokio::test]
async fn deleting_a_kept_file_by_id_removes_that_file_and_only_that_one() {
    let (a, _) = first_device("kept-delete-one");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let first = kept_file(&a.vault, "notes", "first original", false);
    let second = kept_file(&a.vault, "notes", "second original", false);
    let id = format!("vault/notes/{first}");

    let cleared = a.engine.arca_clear_kept(std::slice::from_ref(&id)).await.unwrap();
    assert_eq!((cleared.removed, cleared.not_removed.len(), cleared.kept_tmp), (1, 0, 0), "{cleared:?}");
    assert!(!a.vault.join("notes").join(&first).exists());
    assert!(a.vault.join("notes").join(&second).exists(), "the other one is still there");
    assert_eq!(a.engine.arca_list_kept().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_kept_file_the_person_edited_is_never_deleted() {
    let (a, _) = first_device("kept-edited");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let edited = kept_file(&a.vault, "", "an original", true);
    let id = format!("vault/{edited}");

    let cleared = a.engine.arca_clear_kept(std::slice::from_ref(&id)).await.unwrap();
    assert_eq!(cleared.removed, 0);
    assert_eq!(cleared.not_removed, vec![(id, NotCleared::Edited)]);
    assert!(a.vault.join(&edited).exists());
}

/// The id is a key into what the arca lists now, never a path: whatever else the screen sends is `Gone`, and nothing outside the
/// listed files is touched.
#[tokio::test]
async fn an_id_that_is_not_in_the_list_is_gone_and_never_used_as_a_path() {
    let (a, _) = first_device("kept-foreign");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let kept = kept_file(&a.vault, "", "an original", false);
    let bait = a.vault.parent().unwrap().join("bait.txt");
    std::fs::write(&bait, "must survive").unwrap();
    let bait_text = bait.to_str().unwrap().to_string();

    let asked: Vec<String> = vec!["../bait.txt".into(), "vault/../../bait.txt".into(), bait_text, "vault/.arca-kept-0000000000000000".into(), "nonsense".into()];
    let cleared = a.engine.arca_clear_kept(&asked).await.unwrap();
    assert_eq!(cleared.removed, 0);
    assert_eq!(cleared.not_removed.len(), asked.len(), "{cleared:?}");
    assert!(cleared.not_removed.iter().all(|(_, why)| *why == NotCleared::Gone), "{cleared:?}");
    assert_eq!(std::fs::read_to_string(&bait).unwrap(), "must survive");
    assert!(a.vault.join(&kept).exists(), "a file that was not asked for stays");
}

#[tokio::test]
async fn deleting_the_same_kept_file_twice_is_not_an_error() {
    let (a, _) = first_device("kept-twice");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let kept = kept_file(&a.vault, "", "an original", false);
    let id = format!("vault/{kept}");
    assert_eq!(a.engine.arca_clear_kept(&[id.clone(), id.clone()]).await.unwrap().removed, 1, "asked twice, deleted once");

    let again = a.engine.arca_clear_kept(std::slice::from_ref(&id)).await.unwrap();
    assert_eq!(again.removed, 0);
    assert_eq!(again.not_removed, vec![(id, NotCleared::Gone)]);
}

#[tokio::test]
async fn with_the_mode_off_the_kept_list_is_empty_and_deleting_says_the_mode_is_off() {
    let (a, _) = first_device("kept-mode-off");
    let kept = kept_file(&a.vault, "", "an original", false);
    assert!(a.engine.arca_list_kept().await.unwrap().is_empty());
    let error = a.engine.arca_clear_kept(&[format!("vault/{kept}")]).await.unwrap_err();
    assert!(format!("{error:#}").contains("arca mode"), "{error:#}");
    assert!(a.vault.join(&kept).exists(), "nothing is deleted with the mode off");
}

/// M-1: the loser of a `secret` conflict is saved BEFORE the merge manifest is stored. With a conflicts folder the arca refuses, the
/// cycle fails and nothing of the merge is kept, so the next cycle (folder fixed) still sees the conflict and keeps the loser.
#[cfg(unix)]
#[tokio::test]
async fn a_refused_conflicts_folder_stops_the_merge_and_the_next_cycle_still_keeps_the_loser() {
    use std::os::unix::fs::PermissionsExt;
    let hub = hub().await;
    let (a, key) = first_device("a-refused-losers");
    write_login(&a, "github.json", "start");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-refused-losers", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();

    write_login(&a, "github.json", "token by a");
    write_login(&b, "github.json", "token by b");
    a.engine.arca_sync(&store_a, 10).await.unwrap();

    // The folder others can write to: the arca refuses to keep a clear-text loser there.
    let dir = warden_sync::arca_mode::conflicts_dir_for(&b.manifest);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(b.engine.arca_sync(&store_b, 11).await.is_err());

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let report = b.engine.arca_sync(&store_b, 12).await.unwrap();

    // b's snapshot is the later one, so its version stays in place; a's version is kept outside every live folder.
    assert_eq!(report.conflicts, 1);
    assert_eq!(report.secret_losers_saved, 1);
    assert_eq!(logins(&b), map(&[("github.json", "token by b")]));
    let saved = files(&dir);
    assert_eq!(saved.len(), 1, "{saved:?}");
    let (path, text) = saved.iter().next().unwrap();
    assert!(path.starts_with("secret/github.json.conflito-"), "{path}");
    assert_eq!(text, "token by a");
}

/// What the report says this device left out of the logins class, as `(path, reason)`.
fn skipped_logins(report: &warden_sync::arca_sync::ArcaSyncReport) -> Vec<(&str, &str)> {
    report.secret_skipped.iter().map(|s| (s.path.as_str(), s.reason)).collect()
}

#[tokio::test]
async fn a_file_that_is_not_a_login_is_left_alone_reported_and_never_sent() {
    let hub = hub().await;
    for (case, stray) in [("backup", "github.json.bak"), ("hidden", ".github.json"), ("not-json", "github.txt")] {
        let (a, key) = first_device(&format!("a-stray-{case}"));
        write_login(&a, "github.json", "token");
        a.engine.arca_enable(false, 1).await.unwrap();
        write_login(&a, stray, "old-token-leftover");

        let report = a.engine.arca_sync(&hub.store(&format!("dev-a-{case}")), 2).await.expect("a stray file does not stop the cycle");

        assert_eq!(skipped_logins(&report), [(stray, "not accepted by this device")]);
        assert_eq!(logins(&a).len(), 2, "nothing was removed from the folder");
        let b = paired_device(&format!("b-stray-{case}"), key);
        b.engine.arca_enable(false, 3).await.unwrap();
        b.engine.arca_sync(&hub.store(&format!("dev-b-{case}")), 4).await.unwrap();
        assert_eq!(logins(&b), map(&[("github.json", "token")]), "the stray never reached the other device");
    }
}

#[tokio::test]
async fn a_stray_file_does_not_stop_the_vault_from_syncing() {
    let hub = hub().await;
    let (a, key) = first_device("a-stray-vault");
    write(&a, "note.md", "hello");
    write_login(&a, "github.json", "token");
    a.engine.arca_enable(false, 1).await.unwrap();
    write_login(&a, "github.json.bak", "old-token-leftover");
    a.engine.arca_sync(&hub.store("dev-a-vault"), 2).await.unwrap();

    let b = paired_device("b-stray-vault", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b-vault"), 4).await.unwrap();
    assert_eq!(files(&b.vault).get("note.md").map(String::as_str), Some("hello"));
}

#[tokio::test]
async fn a_folder_inside_the_logins_folder_is_ignored_and_the_mode_turns_on() {
    let hub = hub().await;
    let (a, _) = first_device("a-stray-dir");
    write_login(&a, "github.json", "token");
    std::fs::create_dir_all(a.oauth.join("nested")).unwrap();
    std::fs::write(a.oauth.join("nested").join("other.json"), "inner").unwrap();

    a.engine.arca_enable(false, 1).await.expect("a folder inside does not stop the mode from turning on");
    let report = a.engine.arca_sync(&hub.store("dev-a-dir"), 2).await.unwrap();

    assert!(mode_path_for(&a.manifest).exists());
    assert_eq!(skipped_logins(&report), [("nested/other.json", "not accepted by this device")]);
    assert_eq!(logins(&a), map(&[("github.json", "token"), ("nested/other.json", "inner")]), "nothing was touched");
}

/// P184: a vault file the arca's scan refuses (a symlink) stays on disk, never travels, and the cycle says so. The arca's own work
/// files in the vault are not the person's, and a clean vault reports nothing.
#[cfg(unix)]
#[tokio::test]
async fn a_vault_file_the_scan_leaves_out_is_reported_and_never_sent() {
    let hub = hub().await;
    let (a, key) = first_device("a-vault-skipped");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let clean = a.engine.arca_sync(&hub.store("dev-a-vault-skipped"), 2).await.unwrap();
    assert!(clean.vault_skipped.is_empty(), "a vault with nothing left out reports nothing: {:?}", clean.vault_skipped);

    std::os::unix::fs::symlink(a.vault.join("note.md"), a.vault.join("link.md")).unwrap();
    write(&a, "note.md", "hello again");
    write(&a, ".arca-new-3", "left behind");
    let report = a.engine.arca_sync(&hub.store("dev-a-vault-skipped"), 3).await.expect("a symlink does not stop the cycle");

    assert!(report.snapshot_created, "premise: the vault changed, so the cycle took a snapshot");
    let listed: Vec<(&str, &str)> = report.vault_skipped.iter().map(|s| (s.path.as_str(), s.reason)).collect();
    assert_eq!(listed, [("link.md", "symlink")], "the symlink is listed, the arca's work file is not");
    assert!(skipped_logins(&report).is_empty(), "a vault file is not listed as a login");
    assert!(a.vault.join("link.md").exists(), "nothing was removed from the folder");
    assert!(a.vault.join(".arca-new-3").exists(), "premise: the work file is still there, so it is the filter that hides it");

    let b = paired_device("b-vault-skipped", key);
    b.engine.arca_enable(false, 4).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b-vault-skipped"), 5).await.unwrap();
    assert_eq!(files(&b.vault).get("note.md").map(String::as_str), Some("hello again"), "premise: the vault synced");
    assert!(!b.vault.join("link.md").exists(), "the symlink never reached the other device");
}

/// P184, the worst case: every file of the vault is left out (here the only one became a symlink). The arca's floor reads it as an
/// emptied vault and the cycle leaves the vault out; the list still says what was skipped, so the person sees the real cause.
#[cfg(unix)]
#[tokio::test]
async fn a_vault_with_every_file_left_out_still_lists_them() {
    let hub = hub().await;
    let (a, _key) = first_device("a-vault-all-skipped");
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a-all-skipped"), 2).await.unwrap();

    std::fs::remove_file(a.vault.join("note.md")).unwrap();
    std::os::unix::fs::symlink("nowhere", a.vault.join("note.md")).unwrap();
    let report = a.engine.arca_sync(&hub.store("dev-a-all-skipped"), 3).await.expect("the cycle finishes and leaves the vault out");

    assert!(report.vault_emptied, "premise: the floor of the arca took the vault for emptied");
    let listed: Vec<(&str, &str)> = report.vault_skipped.iter().map(|s| (s.path.as_str(), s.reason)).collect();
    assert_eq!(listed, [("note.md", "symlink")], "the list explains it even though the vault was left out of the cycle");
}

/// P206 (hypothesis of the warden#592 review, not measured before this test): a cycle that leaves the vault out (the arca's floor took it
/// for emptied) still pulls a new tip from the hub and moves the folder to it without applying the vault files. If the old files
/// come back afterwards, the next snapshot (built on that tip) would read them as an edit of the person and publish them over what the
/// other device changed, with no conflict. The test asserts only that the other device's text is not lost without a trace.
#[tokio::test]
async fn a_vault_left_out_of_a_cycle_does_not_let_old_files_overwrite_what_another_device_changed() {
    let hub = hub().await;
    let (a, key) = first_device("a-p206");
    write(&a, "note.md", "v1");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a-p206"), hub.store("dev-b-p206"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-p206", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    assert_eq!(files(&b.vault).get("note.md").map(String::as_str), Some("v1"), "premise: both devices start with v1");

    write(&b, "note.md", "v2");
    b.engine.arca_sync(&store_b, 5).await.unwrap();

    std::fs::remove_file(a.vault.join("note.md")).unwrap();
    let left_out = a.engine.arca_sync(&store_a, 6).await.unwrap();
    assert!(left_out.vault_emptied, "premise: the floor of the arca took the vault of A for emptied");
    assert!(files(&a.vault).is_empty(), "premise: the cycle left the vault of A as it was (empty), without applying v2");
    assert_eq!((left_out.pulled, left_out.pushed), (0, 0), "the whole cycle was left out: nothing pulled (the tip must not run ahead of the folder) and nothing sent");
    assert!(left_out.cycle_skipped, "the report says the cycle never reached the hub");

    write(&a, "note.md", "v1");
    let back = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert!(!back.vault_emptied && !back.cycle_skipped, "the files are back and the cycle ran in full");
    b.engine.arca_sync(&store_b, 8).await.unwrap();

    let (notes_a, notes_b, copies_a, copies_b) = (files(&a.vault), files(&b.vault), conflict_copies(&a), conflict_copies(&b));
    assert_eq!((&notes_a, &notes_b), (&map(&[("note.md", "v2")]), &map(&[("note.md", "v2")])), "both devices end with what B wrote: {copies_a:?} {copies_b:?}");
    let still_there = notes_b.values().chain(copies_b.values()).chain(notes_a.values()).chain(copies_a.values()).any(|text| text == "v2");
    assert!(still_there, "v2 was lost without a trace: A {notes_a:?} copies of A {copies_a:?}; B {notes_b:?} copies of B {copies_b:?}");
}

/// P208: a cycle that stops after the pull and before the apply leaves the tip ahead of the folder, and the next cycle takes no
/// snapshot, so the arca's floor never looks at the vault. If the person emptied the vault meanwhile, the apply (which only plays
/// the difference folder -> tip) would bring the one new file, the vault would no longer be an emptied class, and the following
/// snapshot would publish the removal of every old file with no warning. The cycle holds back instead (as in P206), and B keeps its notes.
#[tokio::test]
async fn a_tip_ahead_of_the_folder_does_not_let_an_emptied_vault_publish_the_removal_of_its_files() {
    let (_hub, a, b, store_a, store_b) = stopped_before_the_apply("emptied", &[("a.md", "old a"), ("b.md", "old b")]).await;
    std::fs::remove_dir(a.vault.join("nova.md")).unwrap();
    std::fs::remove_file(a.vault.join("a.md")).unwrap();
    std::fs::remove_file(a.vault.join("b.md")).unwrap();

    let held = a.engine.arca_sync(&store_a, 7).await.expect("the cycle that holds back does not fail");
    assert_eq!((held.vault_emptied, held.secret_emptied, held.cycle_skipped), (true, false, true), "the cycle says only the vault is emptied and never reached the hub: {held:?}");
    assert_eq!((held.pulled, held.pushed, held.files_changed), (0, 0, 0), "nothing pulled, applied or sent");
    assert!(files(&a.vault).is_empty(), "the vault of A stays as the person left it");
    // however many cycles go by, B keeps its notes
    a.engine.arca_sync(&store_a, 8).await.unwrap();
    b.engine.arca_sync(&store_b, 9).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("a.md", "old a"), ("b.md", "old b"), ("nova.md", "new by b")]), "B lost nothing");
}

/// Two devices that start with `vault_files`; B then adds `nova.md` and A's cycle stops right after the pull, because a folder sits where
/// `nova.md` should go (the apply refuses it): the tip of A's store is ahead of its folder. Returns with `nova.md` still a folder in A.
async fn stopped_before_the_apply(tag: &str, vault_files: &[(&str, &str)]) -> (Hub, Device, Device, HubStore, HubStore) {
    let hub = hub().await;
    let (a, key) = first_device(&format!("a-p208-{tag}"));
    for (path, contents) in vault_files {
        write(&a, path, contents);
    }
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store(&format!("dev-a-p208-{tag}")), hub.store(&format!("dev-b-p208-{tag}")));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device(&format!("b-p208-{tag}"), key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    assert_eq!(files(&b.vault), map(vault_files), "premise: both devices start with the same notes");

    write(&b, "nova.md", "new by b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();

    std::fs::create_dir(a.vault.join("nova.md")).unwrap();
    let stopped = a.engine.arca_sync(&store_a, 6).await;
    let error = stopped.as_ref().err().map(|e| format!("{e:?}")).unwrap_or_default();
    assert!(error.contains("applying what other devices changed"), "premise: the cycle of A stopped at the apply, after the pull (the tip is ahead of the folder): {error}");
    (hub, a, b, store_a, store_b)
}

/// Control: the same stop, the vault is NOT emptied. The cycle runs in full and brings the new note.
#[tokio::test]
async fn a_tip_ahead_of_the_folder_with_the_vault_still_full_runs_the_cycle_in_full() {
    let (_hub, a, _b, store_a, _store_b) = stopped_before_the_apply("full", &[("a.md", "old a")]).await;
    std::fs::remove_dir(a.vault.join("nova.md")).unwrap();
    // A note of A that is not in the tip: a snapshot taken after the apply would publish it (and say so), so the assertion below
    // sees a snapshot that no confirmation asked for.
    write(&a, "local.md", "only here");

    let report = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert!(!report.vault_emptied && !report.cycle_skipped, "{report:?}");
    assert_eq!(files(&a.vault), map(&[("a.md", "old a"), ("local.md", "only here"), ("nova.md", "new by b")]));
    // P213: with no confirmation the cycle takes no snapshot after the apply (the automatic cycle is unchanged)
    assert!(!report.snapshot_created, "no snapshot after the apply without a confirmation: {report:?}");
}

/// A vault that was empty when the folder was taken is not "emptied": there was nothing to remove, so the new note is applied.
#[tokio::test]
async fn a_tip_ahead_of_a_folder_that_had_no_notes_applies_the_new_note() {
    let (_hub, a, _b, store_a, _store_b) = stopped_before_the_apply("nothing-before", &[]).await;
    std::fs::remove_dir(a.vault.join("nova.md")).unwrap();
    assert!(files(&a.vault).is_empty(), "premise: the vault of A is empty, as it was in the folder");

    let report = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert!(!report.vault_emptied && !report.cycle_skipped, "{report:?}");
    assert_eq!(files(&a.vault), map(&[("nova.md", "new by b")]));
}

/// The person confirmed the removal of the vault's files (`allow_empty`): the cycle goes on and applies the new note.
#[tokio::test]
async fn a_tip_ahead_of_the_folder_with_the_vault_emptied_goes_on_when_the_person_confirmed() {
    let (_hub, a, _b, store_a, _store_b) = stopped_before_the_apply("confirmed", &[("a.md", "old a")]).await;
    std::fs::remove_dir(a.vault.join("nova.md")).unwrap();
    std::fs::remove_file(a.vault.join("a.md")).unwrap();

    let report = a.engine.arca_sync_allowing_empty(&store_a, 7, &[Class::Vault]).await.unwrap();
    assert!(!report.vault_emptied && !report.cycle_skipped, "{report:?}");
    assert_eq!(files(&a.vault), map(&[("nova.md", "new by b")]));
}

/// Two devices in sync, both holding the same notes and logins (written on A before turning the mode on). Returns the key so a
/// test can open the arca's view of A's storage.
async fn two_synced_with_key(tag: &str, vault_files: &[(&str, &str)], logins_on_a: &[(&str, &str)]) -> (Hub, Device, [u8; 32], Device, HubStore, HubStore) {
    let hub = hub().await;
    let (a, key) = first_device(&format!("a-p214-{tag}"));
    for (path, contents) in vault_files {
        write(&a, path, contents);
    }
    for (path, contents) in logins_on_a {
        write_login(&a, path, contents);
    }
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store(&format!("dev-a-p214-{tag}")), hub.store(&format!("dev-b-p214-{tag}")));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device(&format!("b-p214-{tag}"), key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    assert_eq!(files(&b.vault), map(vault_files), "premise: both devices start with the same notes");
    assert_eq!(logins(&b), map(logins_on_a), "premise: both devices start with the same logins");
    (hub, a, key, b, store_a, store_b)
}

fn folder_id(device: &Device) -> ObjectId {
    std::fs::read_to_string(folder_path_for(&device.manifest)).unwrap().trim().parse().unwrap()
}

async fn manifest_at(device: &Device, key: [u8; 32], id: &ObjectId) -> Manifest {
    let store = DiskStore::open(store_path_for(&device.manifest)).unwrap();
    let bytes = verified_get(&store, id).await.unwrap().expect("the manifest is in the local storage");
    Manifest::open(&EpochKeys::derive(&VaultKey::from_bytes(key), 0), &bytes).unwrap()
}

/// Finishes the apply of `tip` over `folder` (P214 (1)) and dies before `save_folder`: the disk is at the tip's files, the
/// folder pointer still names the older manifest.
async fn finish_apply_without_saving_folder(device: &Device, key: [u8; 32], folder: &ObjectId, tip: &ObjectId) {
    let roots = Roots { vault: Some(device.vault.clone()), config: None, secret: Some(device.oauth.clone()) };
    let view = arca_view(device, key);
    view.apply(Some(folder), tip, &roots).await.expect("premise: the apply finishes");
}

/// P214 (1): another device emptied the vault on purpose (it confirmed the removal) and A's apply of that manifest finished
/// without `save_folder`. The next cycle sees the old folder pointer (with a note) and an empty disk. The group's tip no longer
/// lists a vault entry, so this is not a vault emptied behind the person's back: A must finish the apply and converge without a
/// warning. The tip also carries a login, so only a per-class check skips the emptied vault.
#[tokio::test]
async fn a_tip_that_already_emptied_the_vault_on_purpose_does_not_warn_again_after_an_apply_without_the_save() {
    let (_hub, a, key, b, store_a, store_b) = two_synced_with_key("vault", &[("a.md", "old a")], &[("github.json", "g")]).await;
    let old_folder = folder_id(&a);
    let old_manifest = manifest_at(&a, key, &old_folder).await;
    assert!(old_manifest.files.iter().any(|f| f.class == Class::Vault), "premise: the old folder manifest lists a vault note");

    std::fs::remove_file(b.vault.join("a.md")).unwrap();
    write_login(&b, "gitlab.json", "new by b");
    let confirmed = b.engine.arca_sync_allowing_empty(&store_b, 5, &[Class::Vault]).await.unwrap();
    assert!(!confirmed.vault_emptied && confirmed.snapshot_created, "premise: B published the confirmed removal: {confirmed:?}");
    pull_without_applying(&a, key, &store_a).await;
    let heads = arca_view(&a, key).heads().await.unwrap();
    assert_eq!(heads.tips.len(), 1);
    let tip = heads.tips[0].id;
    let tip_manifest = manifest_at(&a, key, &tip).await;
    assert!(tip_manifest.files.iter().all(|f| f.class != Class::Vault), "premise: the tip lists no vault entry");
    assert!(tip_manifest.files.iter().any(|f| f.class == Class::Secret), "premise: the tip lists a login of another class");
    assert_eq!(folder_id(&a), old_folder, "premise: the folder pointer is still the old manifest");

    finish_apply_without_saving_folder(&a, key, &old_folder, &tip).await;
    assert!(files(&a.vault).is_empty(), "premise: the apply removed the vault note");
    assert_eq!(logins(&a), map(&[("github.json", "g"), ("gitlab.json", "new by b")]), "premise: the apply brought B's login");

    let report = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert!(!report.vault_emptied && !report.secret_emptied && !report.cycle_skipped, "the cycle converges without warning: {report:?}");
    assert_eq!(folder_id(&a), tip, "the folder pointer moved to the tip");
    assert!(files(&a.vault).is_empty());
    assert_eq!(logins(&a), map(&[("github.json", "g"), ("gitlab.json", "new by b")]));
    b.engine.arca_sync(&store_b, 8).await.unwrap();
    assert!(files(&b.vault).is_empty());
    assert_eq!(logins(&b), map(&[("github.json", "g"), ("gitlab.json", "new by b")]));
}

/// P214 (1) for the logins: another device confirmed their removal and A's apply finished without `save_folder`. The tip still
/// carries vault notes, so only a per-class check skips the emptied logins.
#[tokio::test]
async fn a_tip_that_already_emptied_the_logins_on_purpose_does_not_warn_again_after_an_apply_without_the_save() {
    let (_hub, a, key, b, store_a, store_b) = two_synced_with_key("logins", &[("a.md", "old a")], &[("github.json", "g")]).await;
    let old_folder = folder_id(&a);
    let old_manifest = manifest_at(&a, key, &old_folder).await;
    assert!(old_manifest.files.iter().any(|f| f.class == Class::Secret), "premise: the old folder manifest lists a login");

    std::fs::remove_file(b.oauth.join("github.json")).unwrap();
    write(&b, "nova.md", "new by b");
    let confirmed = b.engine.arca_sync_allowing_empty(&store_b, 5, &[Class::Secret]).await.unwrap();
    assert!(!confirmed.secret_emptied && confirmed.snapshot_created, "premise: B published the confirmed removal: {confirmed:?}");
    pull_without_applying(&a, key, &store_a).await;
    let heads = arca_view(&a, key).heads().await.unwrap();
    assert_eq!(heads.tips.len(), 1);
    let tip = heads.tips[0].id;
    let tip_manifest = manifest_at(&a, key, &tip).await;
    assert!(tip_manifest.files.iter().all(|f| f.class != Class::Secret), "premise: the tip lists no login");
    assert!(tip_manifest.files.iter().any(|f| f.class == Class::Vault), "premise: the tip lists a vault note of another class");
    assert_eq!(folder_id(&a), old_folder, "premise: the folder pointer is still the old manifest");

    finish_apply_without_saving_folder(&a, key, &old_folder, &tip).await;
    assert!(logins(&a).is_empty(), "premise: the apply removed the login");
    assert_eq!(files(&a.vault), map(&[("a.md", "old a"), ("nova.md", "new by b")]), "premise: the apply brought B's note");

    let report = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert!(!report.vault_emptied && !report.secret_emptied && !report.cycle_skipped, "the cycle converges without warning: {report:?}");
    assert_eq!(folder_id(&a), tip, "the folder pointer moved to the tip");
    assert!(logins(&a).is_empty());
    assert_eq!(files(&a.vault), map(&[("a.md", "old a"), ("nova.md", "new by b")]));
    b.engine.arca_sync(&store_b, 8).await.unwrap();
    assert!(logins(&b).is_empty());
    assert_eq!(files(&b.vault), map(&[("a.md", "old a"), ("nova.md", "new by b")]));
}

/// P214 (1) with two divergent tips: only one of them lists a vault entry. The cycle must still hold the emptied vault back (the
/// P208 condition is "no tip lists the class", not "some tip does not"). The tips have different counters, so the one WITHOUT the
/// vault is the first in `heads.tips`: checking only `tips[0]` skips the class by mistake.
#[tokio::test]
async fn two_tips_with_only_one_listing_the_vault_still_hold_an_emptied_vault_back() {
    let (_hub, a, key, b, store_a, store_b) = two_synced_with_key("two-tips-mixed", &[("a.md", "old a")], &[("github.json", "g")]).await;
    a.engine.arca_sync(&store_a, 5).await.unwrap();
    assert_eq!(folder_id(&a), folder_id(&b), "premise: both devices reflect the same merged tip");
    let base = folder_id(&a);

    // A makes its own tip on top of the base, with three snapshots (counter base + 3), all listing the vault.
    let roots = Roots { vault: Some(a.vault.clone()), config: None, secret: Some(a.oauth.clone()) };
    let view = arca_view(&a, key);
    for (i, name) in ["c.md", "d.md", "e.md"].into_iter().enumerate() {
        write(&a, name, "only on a");
        let created = view.snapshot(&roots, 6 + i as u64).await.unwrap();
        assert!(matches!(created, Snapshot::Created { .. }), "premise: snapshot {i} created a tip");
    }
    let a_tip = arca_view(&a, key).heads().await.unwrap().tips.remove(0).id;

    // B, without seeing A's tip, removes the vault on purpose; its tip is a sibling on top of the base (counter base + 1).
    std::fs::remove_file(b.vault.join("a.md")).unwrap();
    let confirmed = b.engine.arca_sync_allowing_empty(&store_b, 9, &[Class::Vault]).await.unwrap();
    assert!(!confirmed.vault_emptied && confirmed.snapshot_created, "premise: B published the confirmed removal: {confirmed:?}");

    let view = arca_view(&a, key);
    view.pull(&store_a).await.unwrap();
    let heads = view.heads().await.unwrap();
    assert_eq!(heads.tips.len(), 2, "premise: A's store has two divergent tips");
    assert!(heads.tips[0].manifest.files.iter().all(|f| f.class != Class::Vault), "premise: the first tip (lower counter) lists no vault");
    assert!(heads.tips[1].manifest.files.iter().any(|f| f.class == Class::Vault), "premise: the second tip lists the vault");
    assert_eq!(heads.tips[1].id, a_tip, "premise: the second tip is A's local one");
    assert_eq!(folder_id(&a), base, "premise: the folder pointer is still the base manifest");

    remove_every_file(&a.vault);
    let held = a.engine.arca_sync(&store_a, 10).await.unwrap();
    assert_eq!((held.vault_emptied, held.secret_emptied, held.cycle_skipped), (true, false, true), "one tip lists the vault, so the emptied vault is held back: {held:?}");
    assert_eq!((held.pulled, held.merges, held.pushed, held.files_changed), (0, 0, 0, 0), "nothing moved");
}

/// Two devices that start with `vault_files` and the same notes (P213). Returns the key so a test can open the arca's view of A's storage.
async fn pair_with(tag: &str, vault_files: &[(&str, &str)]) -> (Hub, Device, [u8; 32], Device, HubStore, HubStore) {
    let hub = hub().await;
    let (a, key) = first_device(&format!("a-p213-{tag}"));
    for (path, contents) in vault_files {
        write(&a, path, contents);
    }
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store(&format!("dev-a-p213-{tag}")), hub.store(&format!("dev-b-p213-{tag}")));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device(&format!("b-p213-{tag}"), key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    assert_eq!(files(&b.vault), map(vault_files), "premise: both devices start with the same notes");
    (hub, a, key, b, store_a, store_b)
}

/// The cycle of A stopped right after the pull: the arca's `pull` brings B's tip to A's storage and nothing applies it, so the tip
/// is ahead of the folder, with no obstacle on A's disk (the apply would run if the next cycle got to it).
async fn pull_without_applying(a: &Device, key: [u8; 32], store: &HubStore) {
    let view = arca_view(a, key);
    let before = view.heads().await.unwrap().tips[0].id;
    view.pull(store).await.unwrap();
    let heads = view.heads().await.unwrap();
    assert_eq!(heads.tips.len(), 1, "premise: one tip after the pull");
    assert_ne!(heads.tips[0].id, before, "premise: the tip of A's storage is ahead of what A's folder reflects");
}

/// P213 (b): the tip is ahead of the folder and brings NO new file of the vault (B only removed one that A had removed too). The click
/// on "remove on purpose" applies (nothing to create) but took no snapshot, so the removal never left A and the next cycle, which runs
/// without the confirmation, tripped the arca's floor again: the person had to confirm twice. The cycle of the click publishes the
/// removal now.
#[tokio::test]
async fn a_click_with_the_tip_ahead_and_no_new_file_publishes_the_removal_in_the_same_cycle() {
    let (_hub, a, key, b, store_a, store_b) = pair_with("no-new-file", &[("a.md", "old a"), ("b.md", "old b")]).await;
    std::fs::remove_file(b.vault.join("b.md")).unwrap();
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    pull_without_applying(&a, key, &store_a).await;
    std::fs::remove_file(a.vault.join("a.md")).unwrap();
    std::fs::remove_file(a.vault.join("b.md")).unwrap();

    let held = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert_eq!((held.vault_emptied, held.cycle_skipped), (true, true), "without the click the cycle holds back (P208): {held:?}");

    let click = a.engine.arca_sync_allowing_empty(&store_a, 8, &[Class::Vault]).await.unwrap();
    assert!(!click.vault_emptied && !click.cycle_skipped, "the click lets the cycle go on: {click:?}");
    assert!(click.snapshot_created, "the cycle of the click takes the snapshot that publishes the removal: {click:?}");
    assert!(files(&a.vault).is_empty(), "the vault of A stays empty");
    let next = a.engine.arca_sync(&store_a, 9).await.unwrap();
    assert!(!next.vault_emptied && !next.cycle_skipped, "the cycle that follows has nothing left to warn about: {next:?}");
    b.engine.arca_sync(&store_b, 10).await.unwrap();
    assert!(files(&b.vault).is_empty(), "B received the removal of a.md: {:?}", files(&b.vault));
}

/// P213 (b), the tip brings a new note: the removal goes out in the cycle of the click, not in the next one. Without the snapshot after
/// the apply, B keeps `a.md` until A's following cycle.
#[tokio::test]
async fn a_click_with_the_tip_ahead_and_a_new_note_publishes_the_removal_in_the_same_cycle() {
    let (_hub, a, key, b, store_a, store_b) = pair_with("new-note", &[("a.md", "old a")]).await;
    write(&b, "nova.md", "new by b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    pull_without_applying(&a, key, &store_a).await;
    std::fs::remove_file(a.vault.join("a.md")).unwrap();

    let click = a.engine.arca_sync_allowing_empty(&store_a, 7, &[Class::Vault]).await.unwrap();
    assert!(click.snapshot_created, "the cycle of the click takes the snapshot: {click:?}");
    assert_eq!(files(&a.vault), map(&[("nova.md", "new by b")]), "A applied the new note and kept the vault without a.md");
    b.engine.arca_sync(&store_b, 8).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("nova.md", "new by b")]), "B lost a.md in the very next cycle of B, without A running another one");
}

/// P213, the logins: only they were emptied and the person clicks `[Secret]` (what the desktop sends: one class per click). The cycle
/// applies what B added and takes the snapshot that sends the removal of A's login, so B loses it in B's next cycle.
#[tokio::test]
async fn a_click_with_the_tip_ahead_and_the_logins_emptied_publishes_the_removal_in_the_same_cycle() {
    let hub = hub().await;
    let (a, key) = first_device("a-p213-logins");
    write_login(&a, "github.json", "token a");
    write(&a, "a.md", "old a");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a-p213-logins"), hub.store("dev-b-p213-logins"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-p213-logins", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "token a")]), "premise: both devices start with the same login");
    write_login(&b, "gitlab.json", "token b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    pull_without_applying(&a, key, &store_a).await;
    std::fs::remove_file(a.oauth.join("github.json")).unwrap();

    let held = a.engine.arca_sync(&store_a, 6).await.unwrap();
    assert_eq!((held.vault_emptied, held.secret_emptied, held.cycle_skipped), (false, true, true), "without the click the logins hold the cycle back: {held:?}");
    assert!(held.secret_skipped.is_empty(), "nothing skipped in the empty logins folder: {held:?}");

    let click = a.engine.arca_sync_allowing_empty(&store_a, 7, &[Class::Secret]).await.unwrap();
    assert!(!click.secret_emptied && !click.cycle_skipped, "the click lets the cycle go on: {click:?}");
    assert!(click.snapshot_created, "the cycle of the click takes the snapshot that sends the removal of the login: {click:?}");
    assert_eq!(logins(&a), map(&[("gitlab.json", "token b")]), "A applied the login of B and kept its own removed");
    b.engine.arca_sync(&store_b, 8).await.unwrap();
    assert_eq!(logins(&b), map(&[("gitlab.json", "token b")]), "B lost github.json in its next cycle");
}

/// P213: a click for a class that is NOT emptied (the person kept a note) changes nothing: no snapshot after the apply, so a note of
/// A that is not in the tip is not published by a cycle that no confirmation was needed for.
#[tokio::test]
async fn a_click_with_the_tip_ahead_and_the_vault_not_emptied_takes_no_snapshot() {
    let (_hub, a, key, b, store_a, store_b) = pair_with("not-emptied", &[("a.md", "old a")]).await;
    write(&b, "nova.md", "new by b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    pull_without_applying(&a, key, &store_a).await;
    write(&a, "local.md", "only here");

    let click = a.engine.arca_sync_allowing_empty(&store_a, 7, &[Class::Vault]).await.unwrap();
    assert!(!click.vault_emptied && !click.cycle_skipped, "{click:?}");
    assert!(!click.snapshot_created, "the vault was not emptied, so the click takes no snapshot: {click:?}");
    assert_eq!(files(&a.vault), map(&[("a.md", "old a"), ("local.md", "only here"), ("nova.md", "new by b")]));
}

/// P213 (a), characterization (green on the code of before): the tip UPDATES a file the person removed. The arca's `apply` refuses it
/// (`LocalChanges`, `apply.rs:209` at `f00dbee`), so the click is an error and the vault stays as the person left it. The exit is the
/// one the text already gives: put the file back. Mutating this would be a decision about the arca's policy, which is not Warden's.
#[tokio::test]
async fn a_click_with_the_tip_updating_a_removed_file_stays_an_error_and_keeps_the_other_device() {
    let (_hub, a, key, b, store_a, store_b) = pair_with("updated-removed", &[("a.md", "old a"), ("b.md", "old b")]).await;
    write(&b, "a.md", "a edited by b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    pull_without_applying(&a, key, &store_a).await;
    std::fs::remove_file(a.vault.join("a.md")).unwrap();
    std::fs::remove_file(a.vault.join("b.md")).unwrap();

    let error = a.engine.arca_sync_allowing_empty(&store_a, 7, &[Class::Vault]).await.expect_err("the apply refuses a file the person removed");
    let text = format!("{error:#}");
    assert!(text.starts_with("applying what other devices changed to the vault: "), "the step of the cycle that stopped: {text}");
    assert!(text.contains("differs from what the sync expected"), "the text of the LocalChanges the person already reads: {text}");
    assert!(files(&a.vault).is_empty(), "the vault of A stays as the person left it");
    b.engine.arca_sync(&store_b, 8).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("a.md", "a edited by b"), ("b.md", "old b")]), "B lost nothing");
}

/// Characterization, NOT a proof of the new check: a vault folder the device cannot read is an error of the cycle. The error comes from
/// the `recover` that opens every cycle (the arca opens each root and walks it), before the code of P208 runs, so the scan error
/// inside `classes_emptied_since` has no test (it is reachable only by a race, the folder turning unreadable between the two).
#[cfg(unix)]
#[tokio::test]
async fn a_tip_ahead_of_the_folder_with_an_unreadable_vault_folder_is_refused_before_the_floor() {
    use std::os::unix::fs::PermissionsExt;
    let (_hub, a, _b, store_a, _store_b) = stopped_before_the_apply("unreadable", &[("a.md", "old a")]).await;
    std::fs::remove_dir(a.vault.join("nova.md")).unwrap();
    std::fs::set_permissions(&a.vault, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&a.vault).is_ok();

    let result = a.engine.arca_sync(&store_a, 7).await;
    std::fs::set_permissions(&a.vault, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!readable, "premise: the folder cannot be read (not running as root)");
    let report = result.as_ref().map(|r| (r.vault_emptied, r.cycle_skipped)).map_err(|e| format!("{e:?}"));
    assert!(result.is_err(), "an unreadable folder stops the cycle with an error: {report:?}");
    assert_eq!(files(&a.vault), map(&[("a.md", "old a")]), "nothing was changed");
}

/// The same hole for the logins: the stop happens at the apply of a new login, then the person removes the only login.
#[tokio::test]
async fn a_tip_ahead_of_the_folder_with_the_logins_emptied_holds_the_cycle_back() {
    let hub = hub().await;
    let (a, key) = first_device("a-p208-logins");
    write_login(&a, "github.json", "token a");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a-p208-logins"), hub.store("dev-b-p208-logins"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-p208-logins", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "token a")]), "premise: B has the login of A");

    write_login(&b, "gitlab.json", "token b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    std::fs::create_dir(a.oauth.join("gitlab.json")).unwrap();
    let stopped = a.engine.arca_sync(&store_a, 6).await;
    let error = stopped.as_ref().err().map(|e| format!("{e:?}")).unwrap_or_default();
    assert!(error.contains("applying what other devices changed"), "premise: the cycle of A stopped at the apply: {error}");

    std::fs::remove_dir(a.oauth.join("gitlab.json")).unwrap();
    std::fs::remove_file(a.oauth.join("github.json")).unwrap();
    // A file that is not a login does not count as a login left (the scan of the logins leaves it out).
    write_login(&a, "notes.txt", "not a login");
    let held = a.engine.arca_sync(&store_a, 7).await.expect("the cycle that holds back does not fail");
    assert_eq!((held.vault_emptied, held.secret_emptied, held.cycle_skipped), (false, true, true), "only the logins are emptied: {held:?}");
    assert_eq!((held.pulled, held.pushed, held.files_changed), (0, 0, 0));
    assert_eq!(logins(&a), map(&[("notes.txt", "not a login")]), "the logins folder of A stays as the person left it");
}

/// The same stop as above, but the person confirmed the removal of the logins: only that class is released.
#[tokio::test]
async fn a_tip_ahead_of_the_folder_with_the_logins_emptied_goes_on_when_the_person_confirmed() {
    let hub = hub().await;
    let (a, key) = first_device("a-p208-logins-ok");
    write_login(&a, "github.json", "token a");
    write(&a, "a.md", "old a");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a-p208-logins-ok"), hub.store("dev-b-p208-logins-ok"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-p208-logins-ok", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    write_login(&b, "gitlab.json", "token b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    std::fs::create_dir(a.oauth.join("gitlab.json")).unwrap();
    let stopped = a.engine.arca_sync(&store_a, 6).await;
    let error = stopped.as_ref().err().map(|e| format!("{e:?}")).unwrap_or_default();
    assert!(error.contains("applying what other devices changed"), "premise: the cycle of A stopped at the apply: {error}");
    std::fs::remove_dir(a.oauth.join("gitlab.json")).unwrap();
    std::fs::remove_file(a.oauth.join("github.json")).unwrap();
    std::fs::remove_file(a.vault.join("a.md")).unwrap();

    // The confirmation is per class: with only the logins confirmed, the emptied vault still holds the cycle back.
    let held = a.engine.arca_sync_allowing_empty(&store_a, 7, &[Class::Secret]).await.unwrap();
    assert_eq!((held.vault_emptied, held.secret_emptied, held.cycle_skipped), (true, false, true), "{held:?}");
    assert!(logins(&a).is_empty(), "nothing was applied");

    let report = a.engine.arca_sync_allowing_empty(&store_a, 8, &[Class::Vault, Class::Secret]).await.unwrap();
    // P213: both classes were emptied and confirmed, so the cycle takes the snapshot after the apply that sends the removal
    // (before P213 this was `false` and the removal waited for the next cycle).
    assert_eq!((report.vault_emptied, report.secret_emptied, report.cycle_skipped, report.snapshot_created), (false, false, false, true), "{report:?}");
    assert_eq!(report.files_changed, 1, "the cycle applied what came from B: {report:?}");
    assert_eq!(logins(&a), map(&[("gitlab.json", "token b")]));
}

/// A vault whose only file the scan leaves out (a link) counts as emptied, as in the arca's floor, and the report says what was left out.
#[cfg(unix)]
#[tokio::test]
async fn a_tip_ahead_of_the_folder_with_only_a_link_left_in_the_vault_holds_the_cycle_back_and_names_it() {
    let (_hub, a, _b, store_a, _store_b) = stopped_before_the_apply("link", &[("a.md", "old a")]).await;
    std::fs::remove_dir(a.vault.join("nova.md")).unwrap();
    std::fs::remove_file(a.vault.join("a.md")).unwrap();
    let outside = support::unique_temp_dir("warden-arca-p208-link-target");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("target.md"), "elsewhere").unwrap();
    std::os::unix::fs::symlink(outside.join("target.md"), a.vault.join("a.md")).unwrap();

    let held = a.engine.arca_sync(&store_a, 7).await.expect("the cycle that holds back does not fail");
    assert_eq!((held.vault_emptied, held.cycle_skipped), (true, true), "{held:?}");
    assert!(held.vault_skipped.iter().any(|s| s.path == "a.md"), "the report names the link the scan left out: {held:?}");
}

/// P214 (4): a logins folder whose only login is a link also counts as emptied in the tip-ahead branch, and the report names the
/// link and the file the login scan leaves out, as the snapshot branch does.
#[cfg(unix)]
#[tokio::test]
async fn a_tip_ahead_of_the_folder_with_only_a_link_left_in_the_logins_holds_the_cycle_back_and_names_it() {
    let hub = hub().await;
    let (a, key) = first_device("a-p208-link-logins");
    write_login(&a, "github.json", "token a");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a-p208-link-logins"), hub.store("dev-b-p208-link-logins"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-p208-link-logins", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    write_login(&b, "gitlab.json", "token b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    std::fs::create_dir(a.oauth.join("gitlab.json")).unwrap();
    let stopped = a.engine.arca_sync(&store_a, 6).await;
    let error = stopped.as_ref().err().map(|e| format!("{e:?}")).unwrap_or_default();
    assert!(error.contains("applying what other devices changed"), "premise: the cycle of A stopped at the apply: {error}");

    std::fs::remove_dir(a.oauth.join("gitlab.json")).unwrap();
    std::fs::remove_file(a.oauth.join("github.json")).unwrap();
    let outside = support::unique_temp_dir("warden-arca-p208-link-logins-target");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("target.json"), "elsewhere").unwrap();
    std::os::unix::fs::symlink(outside.join("target.json"), a.oauth.join("github.json")).unwrap();
    write_login(&a, "notes.txt", "not a login");
    let held = a.engine.arca_sync(&store_a, 7).await.expect("the cycle that holds back does not fail");
    assert_eq!((held.secret_emptied, held.cycle_skipped), (true, true), "{held:?}");
    let mut listed = skipped_logins(&held);
    listed.sort();
    assert_eq!(listed, [("github.json", "symlink"), ("notes.txt", "not accepted by this device")], "the report names what the login scan left out: {held:?}");
}

/// P214 (4): with the mark gone and no login file left, the cycle takes the `LoginsFolder::Emptied` branch before the snapshot,
/// and the report names the link and the file the login scan leaves out.
#[cfg(unix)]
#[tokio::test]
async fn a_logins_folder_emptied_without_the_mark_holds_the_cycle_back_and_names_what_the_scan_left_out() {
    let hub = hub().await;
    let (a, _) = first_device("a-p214-4-emptied-mark");
    write_login(&a, "github.json", "token a");
    a.engine.arca_enable(false, 1).await.unwrap();
    let store_a = hub.store("dev-a-p214-4-emptied-mark");
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    assert!(a.oauth.join(SYNCED_MARK).is_file(), "premise: the logins folder is marked");
    std::fs::remove_file(a.oauth.join(SYNCED_MARK)).unwrap();
    std::fs::remove_file(a.oauth.join("github.json")).unwrap();
    let outside = support::unique_temp_dir("warden-arca-p214-4-emptied-mark-target");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("target.json"), "elsewhere").unwrap();
    std::os::unix::fs::symlink(outside.join("target.json"), a.oauth.join("github.json")).unwrap();
    write_login(&a, "notes.txt", "not a login");

    let held = a.engine.arca_sync(&store_a, 3).await.expect("the cycle that holds back does not fail");
    assert_eq!((held.secret_emptied, held.cycle_skipped), (true, true), "{held:?}");
    let mut listed = skipped_logins(&held);
    listed.sort();
    assert_eq!(listed, [("github.json", "symlink"), ("notes.txt", "not accepted by this device")], "the report names what the login scan left out: {held:?}");
}

/// P214 (4): with the mark kept, the check trusts the folder and the snapshot floor refuses the emptied logins class; the report
/// still names the link and the file the login scan leaves out.
#[cfg(unix)]
#[tokio::test]
async fn a_marked_logins_folder_with_only_a_link_left_holds_the_cycle_back_and_names_what_the_scan_left_out() {
    let hub = hub().await;
    let (a, _) = first_device("a-p214-4-floor-logins");
    write_login(&a, "github.json", "token a");
    a.engine.arca_enable(false, 1).await.unwrap();
    let store_a = hub.store("dev-a-p214-4-floor-logins");
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    assert!(a.oauth.join(SYNCED_MARK).is_file(), "premise: the logins folder is marked");
    std::fs::remove_file(a.oauth.join("github.json")).unwrap();
    let outside = support::unique_temp_dir("warden-arca-p214-4-floor-logins-target");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("target.json"), "elsewhere").unwrap();
    std::os::unix::fs::symlink(outside.join("target.json"), a.oauth.join("github.json")).unwrap();
    write_login(&a, "notes.txt", "not a login");

    let held = a.engine.arca_sync(&store_a, 3).await.expect("the cycle that holds back does not fail");
    assert_eq!((held.secret_emptied, held.cycle_skipped), (true, true), "{held:?}");
    let mut listed = skipped_logins(&held);
    listed.sort();
    assert_eq!(listed, [("github.json", "symlink"), ("notes.txt", "not accepted by this device")], "the report names what the login scan left out: {held:?}");
}

/// With two tips at the start of the cycle (the cycle before stopped between the pull and the merge) the snapshot is not taken
/// either, and the same hole opens: the merge keeps the old notes, the apply brings only the new one, and the next snapshot
/// would publish the removal of the rest. The merge is stopped here by a file where the folder of the conflicts should be.
#[tokio::test]
async fn two_tips_at_the_start_of_the_cycle_with_the_vault_emptied_hold_the_cycle_back() {
    let hub = hub().await;
    let (a, key) = first_device("a-p208-two-tips");
    write(&a, "a.md", "old a");
    write(&a, "b.md", "old b");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a-p208-two"), hub.store("dev-b-p208-two"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-p208-two-tips", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();

    write(&a, "c.md", "new by a");
    write(&b, "nova.md", "new by b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    let conflicts = warden_sync::arca_mode::conflicts_dir_for(&a.manifest);
    if conflicts.exists() {
        std::fs::remove_dir_all(&conflicts).unwrap();
    }
    std::fs::write(&conflicts, "a file where the folder of the conflicts goes").unwrap();
    assert!(a.engine.arca_sync(&store_a, 6).await.is_err(), "premise: the cycle of A stopped after the pull and before the merge");
    let tips = arca_view(&a, key).heads().await.unwrap().tips.len();
    assert_eq!(tips, 2, "premise: the store of A holds two tips");

    std::fs::remove_file(&conflicts).unwrap();
    for name in ["a.md", "b.md", "c.md"] {
        std::fs::remove_file(a.vault.join(name)).unwrap();
    }
    let held = a.engine.arca_sync(&store_a, 7).await.expect("the cycle that holds back does not fail");
    assert_eq!((held.vault_emptied, held.secret_emptied, held.cycle_skipped), (true, false, true), "{held:?}");
    assert_eq!((held.pulled, held.merges, held.pushed, held.files_changed), (0, 0, 0, 0), "nothing moved");
}

#[tokio::test]
async fn a_login_named_like_a_windows_device_is_not_sent_and_is_reported() {
    let hub = hub().await;
    let (a, key) = first_device("a-con");
    write_login(&a, "github.json", "token");
    write_login(&a, "con.json", "unsendable");
    a.engine.arca_enable(false, 1).await.unwrap();

    let report = a.engine.arca_sync(&hub.store("dev-a-con"), 2).await.unwrap();

    assert_eq!(skipped_logins(&report), [("con.json", "reserved name")]);
    let b = paired_device("b-con", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b-con"), 4).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "token")]));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn two_logins_that_differ_only_by_case_send_one_and_report_the_other() {
    let hub = hub().await;
    let (a, key) = first_device("a-case");
    write_login(&a, "GitHub.json", "upper");
    write_login(&a, "github.json", "lower");
    a.engine.arca_enable(false, 1).await.unwrap();

    let report = a.engine.arca_sync(&hub.store("dev-a-case"), 2).await.unwrap();

    assert_eq!(skipped_logins(&report), [("github.json", "differs only by case from another file")]);
    assert_eq!(logins(&a).len(), 2, "both stay on this device");
    let b = paired_device("b-case", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b-case"), 4).await.unwrap();
    assert_eq!(logins(&b), map(&[("GitHub.json", "upper")]));
}

/// A peer with the group's key (so its manifest is accepted) that publishes `vault_files` and `secret_files`, whatever their names
/// and sizes: the arca takes every file of a root, so a device that is not this Warden can put anything in `secret`.
async fn publish_as_peer(hub: &Hub, key: [u8; 32], name: &str, vault_files: &[(&str, &str)], secret_files: &[(&str, String)], now: u64) {
    let (vault_root, secret_root) = (support::unique_temp_dir(&format!("warden-arca-peer-vault-{name}")), support::unique_temp_dir(&format!("warden-arca-peer-secret-{name}")));
    std::fs::create_dir_all(&vault_root).unwrap();
    std::fs::create_dir_all(&secret_root).unwrap();
    for (path, contents) in vault_files {
        let full = vault_root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, contents).unwrap();
    }
    for (path, contents) in secret_files {
        let full = secret_root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, contents).unwrap();
    }
    let store = support::unique_temp_dir(&format!("warden-arca-peer-store-{name}"));
    let peer = Engine::new(DiskStore::open(&store).unwrap(), EpochKeys::derive(&VaultKey::from_bytes(key), 0), name).unwrap();
    let roots = arca_core::engine::Roots { vault: Some(vault_root), config: None, secret: Some(secret_root) };
    peer.snapshot(&roots, now).await.unwrap();
    peer.push(&hub.store(&format!("dev-{name}"))).await.unwrap();
}

#[tokio::test]
async fn a_file_that_is_not_a_login_coming_from_another_device_is_ignored_and_does_not_stop_the_cycle() {
    let hub = hub().await;
    let (a, key) = first_device("a-forged");
    a.engine.arca_enable(false, 1).await.unwrap();
    publish_as_peer(&hub, key, "forger", &[], &[("x.bak", "leftover".into())], 5).await;

    let report = a.engine.arca_sync(&hub.store("dev-a"), 6).await.expect("an entry this device would never write does not stop the cycle");

    assert_eq!(report.secret_ignored, 1);
    assert!(logins(&a).is_empty(), "nothing was written: {:?}", logins(&a));
}

/// A peer with the group's key whose newest manifest also lists a vault entry named with a right-to-left override (P-42b). A real
/// device would never send it (its scan skips such a file), so the manifest is made by hand, as a child of the peer's real one: since
/// arca#279 the arca opens it, and its apply does not write that entry.
async fn publish_peer_with_a_disguising_name(hub: &Hub, key: [u8; 32], name: &str, now: u64) {
    // two real files, so that the number of files created (2) is not the number of entries skipped (1)
    publish_as_peer(hub, key, name, &[("also.md", "also"), ("real.md", "real")], &[], now).await;
    // `hub.store(id)` issues a new token and retires the one before it: each store is made right before it is used.
    let view = Engine::new(hub.store(&format!("dev-{name}")), EpochKeys::derive(&VaultKey::from_bytes(key), 0), name).unwrap();
    let heads = view.heads().await.unwrap();
    let tip = heads.tips.last().unwrap();
    let mut child = tip.manifest.clone();
    child.base_version = Some(Hash32(tip.id.hash));
    child.counter += 1;
    child.created_at = now + 1;
    let mut extra = child.files[0].clone();
    extra.path = "fatura-\u{202E}fdp.exe".to_string();
    child.files.push(extra);
    child.files.sort_by(|a, b| (a.class, &a.path).cmp(&(b.class, &b.path)));
    let sealed = child.seal(&EpochKeys::derive(&VaultKey::from_bytes(key), 0)).unwrap();
    hub.store(&format!("dev-{name}")).put(&sealed.id, &sealed.bytes).await.unwrap();
}

#[tokio::test]
async fn an_entry_with_a_disguising_name_from_another_device_is_not_written_and_the_cycle_counts_it() {
    let hub = hub().await;
    let (a, key) = first_device("a-disguise");
    a.engine.arca_enable(false, 1).await.unwrap();
    publish_peer_with_a_disguising_name(&hub, key, "disguiser", 5).await;

    let report = a.engine.arca_sync(&hub.store("dev-a-disguise"), 10).await.expect("a manifest with such a name does not stop the cycle");

    assert_eq!(report.entries_skipped, 1, "{report:?}");
    assert_eq!(report.forged, 0, "{report:?}");
    let names: Vec<String> = files(&a.vault).into_keys().collect();
    assert_eq!(names, ["also.md", "real.md"], "the real files arrived and the disguised one was never written");
    assert_eq!(report.files_changed, 2, "{report:?}");
}

#[tokio::test]
async fn a_hub_object_this_vault_cannot_open_is_counted_every_cycle_and_does_not_stop_it() {
    let hub = hub().await;
    let (a, _key) = first_device("a-stranger");
    a.engine.arca_enable(false, 1).await.unwrap();
    publish_as_peer(&hub, [9; 32], "stranger", &[("x.md", "x")], &[], 5).await;

    let first = a.engine.arca_sync(&hub.store("dev-a-stranger"), 6).await.expect("an object of another vault does not stop the cycle");
    assert_eq!(first.forged, 1, "{first:?}");
    assert_eq!(first.entries_skipped, 0, "{first:?}");
    let second = a.engine.arca_sync(&hub.store("dev-a-stranger"), 7).await.unwrap();
    assert_eq!(second.forged, 1, "the hub still lists it, so the pull sets it aside again: {second:?}");
}

#[tokio::test]
async fn the_vault_and_the_valid_logins_of_a_peer_arrive_next_to_entries_that_are_ignored() {
    let hub = hub().await;
    let (a, key) = first_device("a-mixed");
    a.engine.arca_enable(false, 1).await.unwrap();
    publish_as_peer(&hub, key, "mixed", &[("note.md", "from the peer")], &[("github.json", "token".into()), ("x.bak", "leftover".into()), ("sub/y.json", "{}".into())], 5).await;

    let report = a.engine.arca_sync(&hub.store("dev-a"), 6).await.unwrap();

    assert_eq!(files(&a.vault), map(&[("note.md", "from the peer")]));
    assert_eq!(logins(&a), map(&[("github.json", "token")]), "only the valid login was written");
    assert_eq!(report.secret_ignored, 2, "x.bak and sub/y.json");
}

#[tokio::test]
async fn a_login_a_peer_publishes_too_big_never_replaces_or_removes_the_local_one() {
    let hub = hub().await;
    let (a, key) = first_device("a-too-big");
    write_login(&a, "github.json", "local-token");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();
    publish_as_peer(&hub, key, "big", &[], &[("github.json", "x".repeat(2 << 20))], 5).await;

    let report = a.engine.arca_sync(&hub.store("dev-a"), 6).await.expect("a login that is too big does not stop the cycle");

    assert_eq!(logins(&a), map(&[("github.json", "local-token")]), "the local login stayed as it was");
    assert!(report.secret_ignored >= 1);
}

#[tokio::test]
async fn a_login_of_exactly_one_mib_is_applied_and_one_byte_more_is_ignored() {
    let hub = hub().await;
    let (a, key) = first_device("a-limit");
    a.engine.arca_enable(false, 1).await.unwrap();
    publish_as_peer(&hub, key, "limit", &[], &[("exact.json", "x".repeat(1 << 20)), ("over.json", "x".repeat((1 << 20) + 1))], 5).await;

    let report = a.engine.arca_sync(&hub.store("dev-a"), 6).await.unwrap();

    let got = logins(&a);
    assert_eq!(got.len(), 1, "only the login at the limit was written: {:?}", got.keys().collect::<Vec<_>>());
    assert!(got.contains_key("exact.json"));
    assert_eq!(report.secret_ignored, 1);
}

#[tokio::test]
async fn after_an_ignored_entry_this_device_still_snapshots_and_pushes_and_the_others_get_it() {
    let hub = hub().await;
    let (a, key) = first_device("a-heals");
    a.engine.arca_enable(false, 1).await.unwrap();
    publish_as_peer(&hub, key, "forger-heals", &[], &[("x.bak", "leftover".into())], 5).await;
    a.engine.arca_sync(&hub.store("dev-a"), 6).await.unwrap();

    write(&a, "note.md", "written after the peer's stray entry");
    let report = a.engine.arca_sync(&hub.store("dev-a"), 7).await.unwrap();
    assert!(report.snapshot_created, "the tip no longer holds this device back");
    assert!(report.pushed > 0);

    let b = paired_device("b-heals", key);
    b.engine.arca_enable(false, 8).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b"), 9).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("note.md", "written after the peer's stray entry")]));
    assert!(logins(&b).is_empty(), "the stray entry did not reach b either");
}

#[tokio::test]
async fn a_device_without_a_logins_folder_neither_gets_nor_loses_logins() {
    let hub = hub().await;
    let (a, key) = first_device("a-with");
    write_login(&a, "github.json", "token");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_c) = (hub.store("dev-a"), hub.store("dev-c"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();

    let c = {
        let device = device_with("c-without", false);
        device.engine.adopt_vault_key(key, 0).unwrap();
        device
    };
    write(&c, "note.md", "from c");
    c.engine.arca_enable(false, 3).await.unwrap();
    c.engine.arca_sync(&store_c, 4).await.unwrap();
    a.engine.arca_sync(&store_a, 5).await.unwrap();

    assert!(!c.oauth.exists(), "c has no logins folder and none was created");
    assert_eq!(logins(&a), map(&[("github.json", "token")]), "c's manifest did not delete a's login");
    assert_eq!(files(&a.vault), map(&[("note.md", "from c")]));
}

#[tokio::test]
async fn a_logins_folder_that_holds_the_sync_key_is_refused() {
    // The folder of `sync_secrets.json` (the key) can never be a root: its contents would be sent to the hub as a class.
    // Only `sync_secrets.json` is in the logins folder, and its name is a valid login name, so without the guard the key would travel.
    let base = support::unique_temp_dir("warden-arca-bad-root");
    let logins = base.join("mcp_oauth");
    std::fs::create_dir_all(base.join("vault")).unwrap();
    std::fs::create_dir_all(&logins).unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = SyncEngine::new(base.join("vault"), base.join("config.toml"), logins.join("sync_secrets.json"), manifest.clone()).with_oauth_dir(logins);
    engine.init_fresh().unwrap();
    let err = format!("{:#}", engine.arca_enable_with(false, true, 1).await.unwrap_err());
    assert!(err.contains("holds"), "{err}");
    assert!(!mode_path_for(&manifest).exists());
    assert!(!store_path_for(&manifest).exists());
}

/// An engine whose five paths are all given, to put each one where a guard test needs it. `base` has to exist.
fn guard_engine(vault: &Path, config: &Path, secrets: &Path, manifest: &Path, logins: &Path) -> SyncEngine {
    std::fs::create_dir_all(vault).unwrap();
    SyncEngine::new(vault.to_path_buf(), config.to_path_buf(), secrets.to_path_buf(), manifest.to_path_buf()).with_oauth_dir(logins.to_path_buf())
}

/// Turning the mode on has to fail with `needle` in the error, before anything of the arca is created next to the manifest.
async fn assert_refused(engine: &SyncEngine, manifest: &Path, needle: &str) {
    let err = format!("{:#}", engine.arca_enable_with(false, true, 1).await.unwrap_err());
    assert!(err.contains(needle), "expected {needle:?} in: {err}");
    assert!(!mode_path_for(manifest).exists());
    assert!(!store_path_for(manifest).exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_on_the_way_to_the_logins_folder_cannot_hide_the_sync_key() {
    // The key is in `base/mcp_oauth`, and the logins folder is spelled `base/data/mcp_oauth` with `data -> base`: the text
    // of the two paths shares no prefix, but they are the same folder.
    let base = support::unique_temp_dir("warden-arca-link-way");
    let logins = base.join("mcp_oauth");
    std::fs::create_dir_all(&logins).unwrap();
    std::os::unix::fs::symlink(&base, base.join("data")).unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = guard_engine(&base.join("vault"), &base.join("config.toml"), &logins.join("sync_secrets.json"), &manifest, &base.join("data").join("mcp_oauth"));
    engine.init_fresh().unwrap();
    assert_refused(&engine, &manifest, "holds").await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_manifest_reached_through_a_link_inside_the_logins_folder_is_refused() {
    // `via -> mcp_oauth`, and the manifest is `base/via/sync_manifest.json`: it lives in the logins folder.
    let base = support::unique_temp_dir("warden-arca-link-manifest");
    let logins = base.join("mcp_oauth");
    std::fs::create_dir_all(&logins).unwrap();
    std::os::unix::fs::symlink(&logins, base.join("via")).unwrap();
    let manifest = base.join("via").join("sync_manifest.json");
    let engine = guard_engine(&base.join("vault"), &base.join("config.toml"), &base.join("sync_secrets.json"), &manifest, &logins);
    engine.init_fresh().unwrap();
    assert_refused(&engine, &manifest, "holds").await;
}

#[tokio::test]
async fn a_parent_step_in_the_logins_folder_cannot_hide_the_sync_key() {
    let base = support::unique_temp_dir("warden-arca-dotdot-key");
    let logins = base.join("mcp_oauth");
    std::fs::create_dir_all(&logins).unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = guard_engine(&base.join("vault"), &base.join("config.toml"), &logins.join("sync_secrets.json"), &manifest, &logins.join("..").join("mcp_oauth"));
    engine.init_fresh().unwrap();
    assert_refused(&engine, &manifest, "holds").await;
}

#[tokio::test]
async fn a_parent_step_that_leaves_the_logins_folder_is_not_a_false_alarm() {
    // `mcp_oauth/../sync_secrets.json` is `base/sync_secrets.json`: outside the logins folder, so the mode turns on.
    let base = support::unique_temp_dir("warden-arca-dotdot-fine");
    let logins = base.join("mcp_oauth");
    std::fs::create_dir_all(&logins).unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = guard_engine(&base.join("vault"), &base.join("config.toml"), &logins.join("..").join("sync_secrets.json"), &manifest, &logins);
    engine.init_fresh().unwrap();
    engine.arca_enable(false, 1).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_logins_folder_that_is_itself_a_link_is_refused() {
    let base = support::unique_temp_dir("warden-arca-link-root");
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let logins = base.join("mcp_oauth");
    std::os::unix::fs::symlink(&elsewhere, &logins).unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = guard_engine(&base.join("vault"), &base.join("config.toml"), &base.join("sync_secrets.json"), &manifest, &logins);
    engine.init_fresh().unwrap();
    assert_refused(&engine, &manifest, "is a link").await;
}

#[tokio::test]
async fn a_logins_folder_that_overlaps_the_vault_is_refused() {
    // The vault is `base/data/vault`; the key, the manifest and the config are in `base/keys`, so only the vault can trip the guard.
    for (case, logins_of) in [("same", "data/vault"), ("inside", "data/vault/logins"), ("around", "data")] {
        let base = support::unique_temp_dir(&format!("warden-arca-overlap-{case}"));
        let keys = base.join("keys");
        std::fs::create_dir_all(&keys).unwrap();
        let manifest = keys.join("sync_manifest.json");
        let engine = guard_engine(&base.join("data").join("vault"), &keys.join("config.toml"), &keys.join("sync_secrets.json"), &manifest, &base.join(logins_of));
        engine.init_fresh().unwrap();
        assert_refused(&engine, &manifest, "vault").await;
    }
}

#[tokio::test]
async fn a_logins_folder_with_a_parent_step_through_a_missing_folder_is_refused() {
    // `missing` does not exist, so nothing says where `missing/..` leads: the guard does not guess.
    let base = support::unique_temp_dir("warden-arca-dotdot-missing");
    std::fs::create_dir_all(&base).unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = guard_engine(&base.join("vault"), &base.join("config.toml"), &base.join("sync_secrets.json"), &manifest, &base.join("missing").join("..").join("mcp_oauth"));
    engine.init_fresh().unwrap();
    assert_refused(&engine, &manifest, "..").await;
}

#[tokio::test]
async fn a_missing_logins_folder_is_created_empty_when_the_person_accepts() {
    let base = support::unique_temp_dir("warden-arca-missing-root");
    std::fs::create_dir_all(&base).unwrap();
    let logins = base.join("mcp_oauth");
    let manifest = base.join("sync_manifest.json");
    let engine = guard_engine(&base.join("vault"), &base.join("config.toml"), &base.join("sync_secrets.json"), &manifest, &logins);
    engine.init_fresh().unwrap();
    engine.arca_enable_with(false, true, 1).await.unwrap();
    assert!(logins.is_dir());
    let held: Vec<_> = std::fs::read_dir(&logins).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(held, [SYNCED_MARK], "no login, only the mark of a folder that was turned on (P216)");
}

#[tokio::test]
async fn only_the_folder_beside_the_manifest_can_be_the_logins_folder_and_nothing_is_created_or_recorded() {
    // P-36 (3): a folder that is not `<manifest folder>/mcp_oauth` could hold `hubs.json` (tokens), the arca's storage or its state.
    for (case, logins_of) in [("renamed", "logins"), ("elsewhere", "other/mcp_oauth"), ("deep", "deep/er/mcp_oauth")] {
        let base = support::unique_temp_dir(&format!("warden-arca-rigid-{case}"));
        std::fs::create_dir_all(&base).unwrap();
        let logins = base.join(logins_of);
        let manifest = base.join("sync_manifest.json");
        let engine = guard_engine(&base.join("vault"), &base.join("config.toml"), &base.join("sync_secrets.json"), &manifest, &logins);
        engine.init_fresh().unwrap();
        assert_refused(&engine, &manifest, "next to the manifest").await;
        assert!(!logins.exists(), "{case}: the refused folder was not created");

        // Turned on without the logins, then asked to accept them: the same refusal, and nothing is recorded.
        engine.arca_enable(false, 1).await.unwrap();
        let err = format!("{:#}", engine.arca_accept_logins().await.unwrap_err());
        assert!(err.contains("next to the manifest"), "{case}: {err}");
        assert!(!load_mode(&mode_path_for(&manifest)).unwrap().unwrap().secret_accepted, "{case}");
        assert!(!logins.exists(), "{case}: accepting did not create it");
    }
}

/// P209: the folder is gone while another device changes the logins. The cycle must not move this device's folder past logins it
/// never wrote to disk: the person later puts the old files back, and they must not read as an edit of this device.
#[tokio::test]
async fn old_logins_restored_after_the_folder_was_gone_do_not_undo_what_another_device_changed() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("p209-restore", &[], &[("github.json", "old")]).await;
    std::fs::remove_dir_all(&a.oauth).unwrap();
    write_login(&b, "github.json", "new");
    write_login(&b, "slack.json", "s");
    b.engine.arca_sync(&store_b, 5).await.unwrap();

    let gone = a.engine.arca_sync(&store_a, 6).await.unwrap();
    assert!(gone.secret_folder_missing, "premise: the cycle of A saw the folder missing: {gone:?}");
    assert!(!a.oauth.exists(), "premise: the folder was not recreated");

    write_login(&a, "github.json", "old");
    a.engine.arca_sync(&store_a, 7).await.unwrap();
    b.engine.arca_sync(&store_b, 8).await.unwrap();

    let expected = map(&[("github.json", "new"), ("slack.json", "s")]);
    let wrong: Vec<String> = [("B", logins(&b)), ("A", logins(&a))]
        .into_iter()
        .filter(|(_, found)| *found != expected)
        .map(|(device, found)| format!("{device} has {found:?}"))
        .collect();
    assert!(wrong.is_empty(), "both devices keep what B changed and created: {wrong:#?}");
}

/// P209: with the tip already ahead of the folder, a missing logins folder holds the cycle back too (nothing is applied).
#[tokio::test]
async fn a_tip_ahead_of_the_folder_with_the_logins_folder_gone_holds_the_cycle_back() {
    let (_hub, a, _b, store_a, _store_b) = stopped_before_the_apply("folder-gone", &[("a.md", "old a")]).await;
    std::fs::remove_dir(a.vault.join("nova.md")).unwrap();
    std::fs::remove_dir_all(&a.oauth).unwrap();

    let held = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert!(held.secret_folder_missing && held.cycle_skipped, "the missing folder ends the cycle: {held:?}");
    assert_eq!((held.pulled, held.pushed, held.files_changed), (0, 0, 0), "nothing pulled, applied or sent");
    assert_eq!(files(&a.vault), map(&[("a.md", "old a")]), "the new note was not applied");
}

/// P209: the way out the warning names: stop syncing the logins, then accept them again. The group's logins come back to this
/// device and nothing is removed for the others.
#[tokio::test]
async fn stopping_and_accepting_the_logins_again_brings_them_back_after_the_folder_was_gone() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("p209-stop", &[], &[("github.json", "old")]).await;
    std::fs::remove_dir_all(&a.oauth).unwrap();
    write_login(&b, "github.json", "new");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    a.engine.arca_sync(&store_a, 6).await.unwrap();

    a.engine.arca_revoke_logins().await.unwrap();
    write(&a, "note.md", "a works on without the logins");
    a.engine.arca_sync(&store_a, 7).await.unwrap();
    a.engine.arca_accept_logins().await.unwrap();
    a.engine.arca_sync(&store_a, 8).await.unwrap();
    b.engine.arca_sync(&store_b, 9).await.unwrap();

    assert_eq!(logins(&a), map(&[("github.json", "new")]), "the group's login is back on A");
    assert_eq!(logins(&b), map(&[("github.json", "new")]), "nothing was removed or undone for B");
    assert_eq!(files(&b.vault), map(&[("note.md", "a works on without the logins")]));
}

#[tokio::test]
async fn a_logins_folder_that_was_deleted_holds_the_whole_cycle_back_and_nobody_loses_the_logins() {
    // P-36 (9f): the arca reads a missing root as an error so that a vanished folder does not erase the class; recreating it
    // empty every cycle used to turn "folder deleted" into "every login removed" for the whole group.
    let hub = hub().await;
    let (a, key) = first_device("a-folder-gone");
    write_login(&a, "github.json", r#"{"token":"a"}"#);
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device("b-folder-gone", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", r#"{"token":"a"}"#)]));

    std::fs::remove_dir_all(&a.oauth).unwrap();
    write(&a, "note.md", "written while the logins folder is gone");
    let report = a.engine.arca_sync(&store_a, 5).await.unwrap();
    assert!(report.secret_folder_missing, "the cycle says why nothing is syncing");
    assert!(!a.oauth.exists(), "the folder was not recreated empty");
    assert!(report.cycle_skipped, "P209: the whole cycle is left out: {report:?}");
    assert_eq!((report.pulled, report.pushed), (0, 0), "nothing pulled or sent");

    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert!(files(&b.vault).is_empty(), "the note did not reach b while the logins folder is gone");
    assert_eq!(logins(&b), map(&[("github.json", r#"{"token":"a"}"#)]), "b kept the login: nothing was removed for the group");

    // The person restores the folder with its files: the warning goes away and everything syncs as before.
    write_login(&a, "github.json", r#"{"token":"a"}"#);
    let again = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert!(!again.secret_folder_missing && !again.cycle_skipped);
    b.engine.arca_sync(&store_b, 8).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("note.md", "written while the logins folder is gone")]));
    assert_eq!(logins(&b), map(&[("github.json", r#"{"token":"a"}"#)]));
}

const TWO_LOGINS: [(&str, &str); 2] = [("github.json", "g"), ("slack.json", "s")];

/// P216: what a sign-in does when the logins folder is gone (`write_login_atomically` creates it): the folder is back with that
/// login alone.
fn recreate_with_one_login(device: &Device, name: &str, contents: &str) {
    std::fs::remove_dir_all(&device.oauth).unwrap();
    write_login(device, name, contents);
}

#[tokio::test]
async fn a_logins_folder_recreated_by_a_new_login_removes_nothing_from_the_other_devices() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("p216-recreated", &[], &TWO_LOGINS).await;
    recreate_with_one_login(&a, "notion.json", "n");

    let report = a.engine.arca_sync(&store_a, 5).await.unwrap();
    b.engine.arca_sync(&store_b, 6).await.unwrap();

    let mut wrong = Vec::new();
    if !(report.secret_folder_missing && report.cycle_skipped) {
        wrong.push(format!("A did not hold the cycle back: {report:?}"));
    }
    if logins(&b) != map(&TWO_LOGINS) {
        wrong.push(format!("B has {:?}", logins(&b)));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn stopping_and_accepting_again_merges_a_recreated_logins_folder_with_the_groups() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("p216-way-out", &[], &TWO_LOGINS).await;
    recreate_with_one_login(&a, "notion.json", "n");
    a.engine.arca_sync(&store_a, 5).await.unwrap();

    a.engine.arca_revoke_logins().await.unwrap();
    a.engine.arca_sync(&store_a, 6).await.unwrap();
    a.engine.arca_accept_logins().await.unwrap();
    a.engine.arca_sync(&store_a, 7).await.unwrap();
    b.engine.arca_sync(&store_b, 8).await.unwrap();

    let expected = map(&[("github.json", "g"), ("notion.json", "n"), ("slack.json", "s")]);
    assert_eq!((logins(&a), logins(&b)), (expected.clone(), expected));
}

/// With no tip in the local storage there is nothing to check the folder against, so it is not marked: the next cycle checks it.
#[tokio::test]
async fn a_recreated_logins_folder_is_not_trusted_by_a_cycle_that_could_not_check_it() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("p216-empty-store", &[], &TWO_LOGINS).await;
    recreate_with_one_login(&a, "notion.json", "n");
    std::fs::remove_dir_all(store_path_for(&a.manifest)).unwrap();

    a.engine.arca_sync(&store_a, 5).await.unwrap();
    assert!(!a.oauth.join(SYNCED_MARK).exists(), "not marked without a check");
    let report = a.engine.arca_sync(&store_a, 6).await.unwrap();
    b.engine.arca_sync(&store_b, 7).await.unwrap();

    assert!(report.secret_folder_missing && report.cycle_skipped, "{report:?}");
    assert_eq!(logins(&b), map(&TWO_LOGINS));
}

/// The way out when a login of the group was signed into again: accepting refuses the new one until it is removed.
#[tokio::test]
async fn accepting_after_signing_into_a_synced_login_again_needs_that_login_disconnected_first() {
    let (_hub, a, _b, store_a, _store_b) = two_synced_devices("p216-same-name", &[], &TWO_LOGINS).await;
    recreate_with_one_login(&a, "github.json", "a new token");
    assert!(a.engine.arca_sync(&store_a, 5).await.unwrap().secret_folder_missing, "premise");
    a.engine.arca_revoke_logins().await.unwrap();
    a.engine.arca_sync(&store_a, 6).await.unwrap();

    let err = format!("{:#}", a.engine.arca_accept_logins().await.unwrap_err());
    assert_eq!(err, refusal_naming_one("github"));

    std::fs::remove_file(a.oauth.join("github.json")).unwrap();
    a.engine.arca_accept_logins().await.unwrap();
    assert_eq!(logins(&a), map(&TWO_LOGINS));
}

#[tokio::test]
async fn a_logins_folder_recreated_right_after_accepting_holds_the_cycle_back() {
    let (_hub, a, _b, store_a, _store_b) = two_synced_devices("p216-accept", &[], &TWO_LOGINS).await;
    a.engine.arca_revoke_logins().await.unwrap();
    a.engine.arca_sync(&store_a, 5).await.unwrap();
    a.engine.arca_accept_logins().await.unwrap();
    recreate_with_one_login(&a, "notion.json", "n");

    let report = a.engine.arca_sync(&store_a, 6).await.unwrap();
    assert!(report.secret_folder_missing && report.cycle_skipped, "{report:?}");
}

/// Whoever had the logins accepted before the mark existed: the folder still holds everything it synced, so it is trusted.
#[tokio::test]
async fn an_intact_logins_folder_without_the_mark_syncs_and_gets_it() {
    let (_hub, a, _b, store_a, _store_b) = two_synced_devices("p216-upgrade", &[], &TWO_LOGINS).await;
    let mark = a.oauth.join(SYNCED_MARK);
    let _ = std::fs::remove_file(&mark);

    let report = a.engine.arca_sync(&store_a, 5).await.unwrap();
    assert!(!report.secret_folder_missing && !report.cycle_skipped, "{report:?}");
    assert!(mark.is_file(), "the folder is marked from now on");
    // The second cycle scans a folder that already has the mark.
    let report = a.engine.arca_sync(&store_a, 6).await.unwrap();
    assert!(report.secret_skipped.is_empty(), "the mark is not one of the person's files: {:?}", report.secret_skipped);
}

/// The logins are all deleted by name (the mark, a hidden file, stays), and then one is signed in again.
#[tokio::test]
async fn a_new_login_after_all_of_them_were_deleted_removes_nothing_from_the_other_devices() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("p216-emptied", &[], &TWO_LOGINS).await;
    assert!(a.oauth.join(SYNCED_MARK).is_file(), "premise: the folder is marked");
    for (name, _) in TWO_LOGINS {
        std::fs::remove_file(a.oauth.join(name)).unwrap();
    }
    let emptied = a.engine.arca_sync(&store_a, 5).await.unwrap();
    assert!(emptied.secret_emptied, "premise: {emptied:?}");

    write_login(&a, "notion.json", "n");
    let report = a.engine.arca_sync(&store_a, 6).await.unwrap();
    b.engine.arca_sync(&store_b, 7).await.unwrap();

    let mut wrong = Vec::new();
    if !(report.secret_folder_missing && report.cycle_skipped) {
        wrong.push(format!("A did not hold the cycle back: {report:?}"));
    }
    if logins(&b) != map(&TWO_LOGINS) {
        wrong.push(format!("B has {:?}", logins(&b)));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_logins_folder_recreated_right_after_turning_the_mode_on_holds_the_cycle_back() {
    let hub = hub().await;
    let (a, _) = first_device("a-p216-enable");
    for (name, contents) in TWO_LOGINS {
        write_login(&a, name, contents);
    }
    a.engine.arca_enable(false, 1).await.unwrap();
    recreate_with_one_login(&a, "notion.json", "n");

    let report = a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();
    assert!(report.secret_folder_missing && report.cycle_skipped, "{report:?}");
}

/// A folder that was marked when the mode went on is trusted before any cycle: disconnecting a login is a removal.
#[tokio::test]
async fn a_login_deleted_right_after_turning_the_mode_on_does_not_hold_the_cycle_back() {
    let hub = hub().await;
    let (a, _) = first_device("a-p216-enable-delete");
    for (name, contents) in TWO_LOGINS {
        write_login(&a, name, contents);
    }
    a.engine.arca_enable(false, 1).await.unwrap();
    std::fs::remove_file(a.oauth.join("slack.json")).unwrap();

    let report = a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();
    assert!(!report.secret_folder_missing && !report.cycle_skipped, "{report:?}");
}

#[tokio::test]
async fn a_login_deleted_right_after_accepting_does_not_hold_the_cycle_back() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("p216-accept-delete", &[], &TWO_LOGINS).await;
    a.engine.arca_revoke_logins().await.unwrap();
    a.engine.arca_sync(&store_a, 5).await.unwrap();
    std::fs::remove_file(a.oauth.join(SYNCED_MARK)).unwrap();
    a.engine.arca_accept_logins().await.unwrap();
    std::fs::remove_file(a.oauth.join("slack.json")).unwrap();

    let report = a.engine.arca_sync(&store_a, 6).await.unwrap();
    assert!(!report.secret_folder_missing && !report.cycle_skipped, "{report:?}");
    b.engine.arca_sync(&store_b, 7).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "g")]), "the removal reached the group");
}

/// Two devices in sync on `logins` (written on A) and `vault` files (written on A); A enabled with the logins accepted.
async fn two_synced_devices(name: &str, vault: &[(&str, &str)], logins_on_a: &[(&str, &str)]) -> (Hub, Device, Device, HubStore, HubStore) {
    let hub = hub().await;
    let (a, key) = first_device(&format!("a-{name}"));
    for (path, contents) in vault {
        write(&a, path, contents);
    }
    for (path, contents) in logins_on_a {
        write_login(&a, path, contents);
    }
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let b = paired_device(&format!("b-{name}"), key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    (hub, a, b, store_a, store_b)
}

fn remove_every_file(root: &Path) {
    for entry in std::fs::read_dir(root).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
}

#[tokio::test]
async fn logins_all_deleted_with_the_folder_kept_leave_the_whole_cycle_out_with_a_warning_until_the_logins_are_back() {
    // arca#80: a class that would end up with no entry is refused by the snapshot. A kept-but-empty logins folder used to publish
    // "every login removed" to the whole group. P206: the whole cycle is left out (no pull, apply or push), because applying a
    // new tip without the emptied class and moving the folder to it lets the old files overwrite another device's edit later.
    let (_hub, a, b, store_a, store_b) = two_synced_devices("logins-emptied", &[], &[("github.json", "g"), ("slack.json", "s")]).await;

    remove_every_file(&a.oauth);
    write(&a, "note.md", "written while the logins are gone");
    let report = a.engine.arca_sync(&store_a, 5).await.expect("the cycle does not fail");
    assert!(report.secret_emptied, "the cycle says why nothing is syncing");
    assert!(!report.vault_emptied);
    assert_eq!(report.pushed, 0, "nothing was sent");

    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert!(files(&b.vault).is_empty(), "the vault note did not reach b while the logins are out");
    assert_eq!(logins(&b), map(&[("github.json", "g"), ("slack.json", "s")]), "b kept every login: nothing was removed for the group");

    write_login(&a, "github.json", "g");
    write_login(&a, "slack.json", "s");
    let again = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert!(!again.secret_emptied, "the logins are back");
    b.engine.arca_sync(&store_b, 8).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("note.md", "written while the logins are gone")]), "the note travels once the logins are back");
    assert_eq!(logins(&b), map(&[("github.json", "g"), ("slack.json", "s")]));
}

/// P206 for the logins: the same sequence as the vault test, with a login that another device changed while this folder was emptied.
#[tokio::test]
async fn logins_left_out_of_a_cycle_do_not_let_old_logins_overwrite_what_another_device_changed() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("logins-p206", &[], &[("github.json", "old")]).await;
    assert_eq!(logins(&b), map(&[("github.json", "old")]), "premise: both devices start with the old login");

    write_login(&b, "github.json", "new");
    b.engine.arca_sync(&store_b, 5).await.unwrap();

    remove_every_file(&a.oauth);
    let left_out = a.engine.arca_sync(&store_a, 6).await.unwrap();
    assert!(left_out.secret_emptied, "premise: the floor of the arca took the logins of A for emptied");
    assert!(logins(&a).is_empty(), "premise: the cycle left the logins of A as they were (empty), without applying the new one");
    assert_eq!((left_out.pulled, left_out.pushed), (0, 0), "the whole cycle was left out: nothing pulled (the tip must not run ahead of the folder) and nothing sent");
    assert!(left_out.cycle_skipped, "the report says the cycle never reached the hub");

    write_login(&a, "github.json", "old");
    let back = a.engine.arca_sync(&store_a, 7).await.unwrap();
    assert!(!back.secret_emptied, "the logins are back");
    b.engine.arca_sync(&store_b, 8).await.unwrap();

    let (logins_a, logins_b, copies_a, copies_b) = (logins(&a), logins(&b), conflict_copies(&a), conflict_copies(&b));
    assert_eq!((&logins_a, &logins_b), (&map(&[("github.json", "new")]), &map(&[("github.json", "new")])), "both devices end with what B wrote: {copies_a:?} {copies_b:?}");
    let still_there = logins_a.values().chain(logins_b.values()).chain(copies_a.values()).chain(copies_b.values()).any(|text| text == "new");
    assert!(still_there, "the new login was lost without a trace: A {logins_a:?} copies of A {copies_a:?}; B {logins_b:?} copies of B {copies_b:?}");
}

#[tokio::test]
async fn a_vault_with_every_file_deleted_is_left_out_with_a_warning_and_the_other_device_keeps_its_files() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("vault-emptied", &[("one.md", "1"), ("two.md", "2")], &[("github.json", "g")]).await;

    remove_every_file(&a.vault);
    let report = a.engine.arca_sync(&store_a, 5).await.expect("the cycle does not fail");
    assert!(report.vault_emptied);
    assert!(!report.secret_emptied);

    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("one.md", "1"), ("two.md", "2")]), "b kept the vault");
    assert!(files(&a.vault).is_empty(), "nothing was applied back onto the emptied folder");
}

#[tokio::test]
async fn both_classes_emptied_in_the_same_cycle_give_both_warnings_and_no_error() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("both-emptied", &[("one.md", "1")], &[("github.json", "g")]).await;

    remove_every_file(&a.vault);
    remove_every_file(&a.oauth);
    let report = a.engine.arca_sync(&store_a, 5).await.expect("the cycle does not fail");
    assert!(report.vault_emptied && report.secret_emptied);

    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("one.md", "1")]));
    assert_eq!(logins(&b), map(&[("github.json", "g")]));
}

#[tokio::test]
async fn removing_only_some_logins_is_not_an_emptied_class_and_still_reaches_the_group() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("logins-partial", &[], &[("github.json", "g"), ("slack.json", "s")]).await;

    std::fs::remove_file(a.oauth.join("slack.json")).unwrap();
    let report = a.engine.arca_sync(&store_a, 5).await.unwrap();
    assert!(!report.secret_emptied && !report.vault_emptied);

    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "g")]));
}

#[tokio::test]
async fn the_emptied_warning_goes_away_when_the_files_are_back() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("logins-restored", &[], &[("github.json", "g")]).await;

    remove_every_file(&a.oauth);
    assert!(a.engine.arca_sync(&store_a, 5).await.unwrap().secret_emptied);

    write_login(&a, "github.json", "g");
    let again = a.engine.arca_sync(&store_a, 6).await.unwrap();
    assert!(!again.secret_emptied);
    b.engine.arca_sync(&store_b, 7).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "g")]));
}

#[tokio::test]
async fn a_change_another_device_made_to_an_emptied_class_is_not_applied_onto_the_empty_folder_and_the_cycle_does_not_fail() {
    // The class is left out of the whole cycle, not only of the snapshot: applying B's new tip would try to rewrite a login that is
    // gone from A's folder, and the arca's apply refuses a file that no longer matches (`LocalChanges`), which would fail the cycle.
    let (_hub, a, b, store_a, store_b) = two_synced_devices("logins-emptied-peer-edit", &[], &[("github.json", "old")]).await;

    write_login(&b, "github.json", "new");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    remove_every_file(&a.oauth);
    let report = a.engine.arca_sync(&store_a, 6).await.expect("the cycle does not fail");

    assert!(report.secret_emptied);
    assert!(logins(&a).is_empty(), "nothing was written back onto the emptied folder");
    assert_eq!(logins(&b), map(&[("github.json", "new")]), "b keeps its own edit");
}

#[tokio::test]
async fn an_emptied_vault_the_person_confirmed_reaches_the_other_device() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("vault-emptied-on-purpose", &[("one.md", "1"), ("two.md", "2")], &[("github.json", "g")]).await;

    remove_every_file(&a.vault);
    let report = a.engine.arca_sync_allowing_empty(&store_a, 5, &[Class::Vault]).await.expect("the cycle does not fail");
    assert!(!report.vault_emptied, "the person confirmed, so there is nothing left to warn about");
    assert!(report.snapshot_created, "the removal was published");

    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert!(files(&b.vault).is_empty(), "b removed the files too");
    assert_eq!(logins(&b), map(&[("github.json", "g")]), "the logins were not part of the confirmation");
}

#[tokio::test]
async fn emptied_logins_the_person_confirmed_reach_the_other_device_and_the_vault_is_left_alone() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("logins-emptied-on-purpose", &[("one.md", "1")], &[("github.json", "g"), ("slack.json", "s")]).await;

    remove_every_file(&a.oauth);
    let report = a.engine.arca_sync_allowing_empty(&store_a, 5, &[Class::Secret]).await.expect("the cycle does not fail");
    assert!(!report.secret_emptied);
    assert!(report.snapshot_created);

    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert!(logins(&b).is_empty(), "b removed every login");
    assert_eq!(files(&b.vault), map(&[("one.md", "1")]));
}

#[tokio::test]
async fn confirming_one_class_does_not_confirm_the_other_one_that_was_emptied_too() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("only-one-confirmed", &[("one.md", "1")], &[("github.json", "g")]).await;

    remove_every_file(&a.vault);
    remove_every_file(&a.oauth);
    let report = a.engine.arca_sync_allowing_empty(&store_a, 5, &[Class::Vault]).await.expect("the cycle does not fail");
    assert!(!report.vault_emptied);
    assert!(report.secret_emptied, "the logins were not confirmed: still left out, with the warning");

    // P206: the logins left the whole cycle out, so the confirmed removal of the vault was not sent either (no push).
    assert_eq!(report.pushed, 0, "nothing was sent while the logins are out");
    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("one.md", "1")]), "the confirmed removal of the vault did not reach b");
    assert_eq!(logins(&b), map(&[("github.json", "g")]), "b kept every login");
}

#[tokio::test]
async fn the_confirmation_is_for_that_one_cycle_and_a_plain_cycle_after_it_warns_again() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("confirmation-is-not-kept", &[("one.md", "1")], &[("github.json", "g")]).await;

    remove_every_file(&a.vault);
    a.engine.arca_sync_allowing_empty(&store_a, 5, &[Class::Vault]).await.unwrap();
    write(&a, "two.md", "2");
    a.engine.arca_sync(&store_a, 6).await.unwrap();
    remove_every_file(&a.vault);

    let again = a.engine.arca_sync(&store_a, 7).await.expect("the cycle does not fail");
    assert!(again.vault_emptied, "the earlier confirmation did not carry over");
    b.engine.arca_sync(&store_b, 8).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("two.md", "2")]), "the second emptying never reached b");
}

#[tokio::test]
async fn confirming_a_class_that_was_not_emptied_changes_nothing() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("confirmed-but-not-emptied", &[("one.md", "1"), ("two.md", "2")], &[("github.json", "g")]).await;

    std::fs::remove_file(a.vault.join("two.md")).unwrap();
    let report = a.engine.arca_sync_allowing_empty(&store_a, 5, &[Class::Vault, Class::Secret]).await.unwrap();
    assert!(!report.vault_emptied && !report.secret_emptied);

    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert_eq!(files(&b.vault), map(&[("one.md", "1")]));
    assert_eq!(logins(&b), map(&[("github.json", "g")]));
}

#[tokio::test]
async fn a_device_that_never_accepted_the_logins_has_no_missing_folder_to_report() {
    let hub = hub().await;
    let (a, _) = first_device("a-no-accept-no-warning");
    a.engine.0.arca_enable(false, 1).await.unwrap();
    let report = a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();
    assert!(!report.secret_folder_missing, "not accepting is a choice, not a missing folder");
    assert!(!a.oauth.exists());
}

#[tokio::test]
async fn a_cycle_with_logins_and_nothing_new_changes_nothing() {
    let hub = hub().await;
    let (a, _) = first_device("a-login-idle");
    write_login(&a, "github.json", "token");
    a.engine.arca_enable(false, 1).await.unwrap();
    let store = hub.store("dev-a");
    a.engine.arca_sync(&store, 2).await.unwrap();
    let second = a.engine.arca_sync(&store, 3).await.unwrap();
    assert!(!second.snapshot_created);
    assert_eq!((second.pulled, second.merges, second.conflicts, second.files_changed, second.secret_losers_saved, second.pushed), (0, 0, 0, 0, 0, 0));
}

// ---- P-36 (1, 8): the logins (class `secret`) travel only after the person accepted ----

#[tokio::test]
async fn a_switch_written_before_the_consent_existed_reads_as_not_accepted() {
    let (a, _) = first_device("a-oldconsent");
    std::fs::write(mode_path_for(&a.manifest), r#"{ "version": 1, "enabled_at_ms": 5, "hub_id": "hub-1" }"#).unwrap();
    let mode = load_mode(&mode_path_for(&a.manifest)).unwrap().expect("the mode is on");
    assert!(!mode.secret_accepted);
}

#[tokio::test]
async fn turning_the_mode_on_records_whether_the_logins_were_accepted() {
    let (with, _) = first_device("a-consent-yes");
    with.engine.0.arca_enable_with(false, true, 1).await.unwrap();
    assert!(load_mode(&mode_path_for(&with.manifest)).unwrap().unwrap().secret_accepted);

    let (without, _) = first_device("a-consent-no");
    without.engine.0.arca_enable(false, 1).await.unwrap();
    assert!(!load_mode(&mode_path_for(&without.manifest)).unwrap().unwrap().secret_accepted, "the plain enable asks for no logins");
}

#[tokio::test]
async fn a_mode_turned_on_without_the_logins_neither_sends_them_nor_creates_their_folder() {
    let hub = hub().await;
    let (a, key) = first_device("a-noconsent");
    write(&a, "note.md", "vault stays in sync");
    write_login(&a, "github.json", r#"{"token":"secret"}"#);
    a.engine.0.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();

    let b = paired_device("b-noconsent", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b"), 4).await.unwrap();

    assert_eq!(files(&b.vault), map(&[("note.md", "vault stays in sync")]), "the vault still syncs");
    assert!(logins(&b).is_empty(), "a's login was never sent");
    assert_eq!(logins(&a), map(&[("github.json", r#"{"token":"secret"}"#)]), "and a's own login is untouched");
}

#[tokio::test]
async fn a_device_that_did_not_accept_does_not_write_the_logins_a_peer_sends() {
    let hub = hub().await;
    let (a, key) = first_device("a-sends");
    write_login(&a, "github.json", "token");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();

    let b = paired_device("b-declines", key);
    write(&b, "note.md", "from b");
    b.engine.0.arca_enable(false, 3).await.unwrap();
    let report = b.engine.arca_sync(&hub.store("dev-b"), 4).await.unwrap();

    assert!(!b.oauth.exists(), "b has not accepted: no logins folder was created or filled");
    assert_eq!(report.secret_ignored, 0, "not accepting is not 'ignoring a bad entry'");
    a.engine.arca_sync(&hub.store("dev-a"), 5).await.unwrap();
    assert_eq!(logins(&a), map(&[("github.json", "token")]), "b's manifest did not delete a's login");
}

#[tokio::test]
async fn accepting_later_starts_sending_the_logins_in_the_next_cycle_and_keeps_the_hub() {
    let hub = hub().await;
    let (a, key) = first_device("a-later");
    a.engine.0.arca_enable(false, 1).await.unwrap();
    a.engine.arca_set_hub("hub-1").await.unwrap();
    let store_a = hub.store("dev-a");
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    write_login(&a, "github.json", "token");
    a.engine.arca_sync(&store_a, 3).await.unwrap();

    let b = paired_device("b-later", key);
    b.engine.arca_enable(false, 4).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b"), 5).await.unwrap();
    assert!(logins(&b).is_empty(), "nothing before the consent");

    a.engine.arca_accept_logins().await.unwrap();
    let mode = load_mode(&mode_path_for(&a.manifest)).unwrap().unwrap();
    assert!((mode.secret_accepted, mode.hub_id.as_deref(), mode.enabled_at_ms) == (true, Some("hub-1"), 1), "{mode:?}");
    a.engine.arca_sync(&store_a, 6).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b"), 7).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "token")]));
}

#[tokio::test]
async fn accepting_needs_the_mode_on() {
    let (a, _) = first_device("a-accept-off");
    assert!(a.engine.arca_accept_logins().await.is_err());
    assert!(!mode_path_for(&a.manifest).exists(), "no switch was created by accepting");
}

#[tokio::test]
async fn revoking_the_acceptance_records_it_and_keeps_the_hub_and_the_start_of_the_mode() {
    let (a, _) = first_device("a-revoke-records");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_set_hub("hub-1").await.unwrap();
    assert!(load_mode(&mode_path_for(&a.manifest)).unwrap().unwrap().secret_accepted, "the setup must have the logins accepted");

    a.engine.arca_revoke_logins().await.unwrap();

    let mode = load_mode(&mode_path_for(&a.manifest)).unwrap().unwrap();
    assert!((mode.secret_accepted, mode.hub_id.as_deref(), mode.enabled_at_ms) == (false, Some("hub-1"), 1), "{mode:?}");
}

#[tokio::test]
async fn revoking_needs_the_mode_on_and_creates_no_switch() {
    let (a, _) = first_device("a-revoke-off");
    let error = a.engine.arca_revoke_logins().await.unwrap_err();
    assert!(format!("{error:#}").contains("arca mode"), "{error:#}");
    assert!(!mode_path_for(&a.manifest).exists(), "no switch was created by revoking");
}

#[tokio::test]
async fn revoking_twice_is_not_an_error_and_a_device_that_never_accepted_can_revoke_too() {
    let (a, _) = first_device("a-revoke-twice");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_revoke_logins().await.unwrap();
    a.engine.arca_revoke_logins().await.expect("already stopped is fine");
    assert!(!load_mode(&mode_path_for(&a.manifest)).unwrap().unwrap().secret_accepted);

    let (never, _) = first_device("a-revoke-never");
    never.engine.0.arca_enable(false, 1).await.unwrap();
    never.engine.arca_revoke_logins().await.expect("nothing to stop is fine");
}

#[tokio::test]
async fn after_revoking_the_cycle_neither_reads_nor_writes_the_logins_folder() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("revoked-cycle", &[("note.md", "n")], &[("github.json", "old")]).await;
    a.engine.arca_revoke_logins().await.unwrap();

    write_login(&a, "local.json", "only here");
    write_login(&b, "github.json", "new by b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    let report = a.engine.arca_sync(&store_a, 6).await.unwrap();

    assert_eq!(logins(&a), map(&[("github.json", "old"), ("local.json", "only here")]), "b's change was not written here and the folder was not read");
    assert!(!report.secret_folder_missing && !report.secret_emptied && report.secret_skipped.is_empty() && report.secret_ignored == 0, "{report:?}");
    b.engine.arca_sync(&store_b, 7).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "new by b")]), "local.json was never sent, and b kept its own change");
}

#[tokio::test]
async fn a_revoked_device_whose_logins_folder_is_gone_has_nothing_to_report_and_the_folder_is_not_recreated() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("revoked-folder-gone", &[], &[("github.json", "g")]).await;
    a.engine.arca_revoke_logins().await.unwrap();
    std::fs::remove_dir_all(&a.oauth).unwrap();

    let report = a.engine.arca_sync(&store_a, 5).await.expect("the cycle does not fail");
    assert!(!report.secret_folder_missing && !report.secret_emptied, "{report:?}");
    assert!(!a.oauth.exists(), "revoked: the folder is not the arca's business any more");
    b.engine.arca_sync(&store_b, 6).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "g")]), "nothing was removed for the group");
}

#[tokio::test]
async fn a_device_that_stopped_still_carries_the_logins_of_the_others_so_nothing_is_removed_for_them() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("revoked-carries", &[], &[("github.json", "g"), ("slack.json", "s")]).await;
    a.engine.arca_revoke_logins().await.unwrap();

    write(&a, "note.md", "a keeps working on the vault");
    let report = a.engine.arca_sync(&store_a, 5).await.unwrap();
    assert!(report.snapshot_created, "the vault still syncs");
    b.engine.arca_sync(&store_b, 6).await.unwrap();

    assert_eq!(logins(&b), map(&[("github.json", "g"), ("slack.json", "s")]), "a's snapshot carried the logins instead of dropping them");
    assert_eq!(files(&b.vault), map(&[("note.md", "a keeps working on the vault")]));
    assert_eq!(logins(&a), map(&[("github.json", "g"), ("slack.json", "s")]), "and a's own folder is untouched");
}

#[tokio::test]
async fn revoking_deletes_nothing_the_logins_folder_the_conflict_copies_and_what_they_list_stay() {
    let (_hub, a, _b, _store_a, _store_b) = device_with_losers("revoke-keeps", &["github.json"]).await;
    let (copies, folder) = (conflict_copies(&a), logins(&a));
    assert_eq!(a.engine.arca_list_losers().await.unwrap().len(), 1);

    a.engine.arca_revoke_logins().await.unwrap();

    assert_eq!(conflict_copies(&a), copies, "the conflict copies were touched");
    assert_eq!(logins(&a), folder, "the logins folder was touched");
    assert_eq!(a.engine.arca_list_losers().await.unwrap().len(), 1, "the copies can still be listed and deleted from the screen");
}

/// P-37 (1). A device stops syncing the logins, another one adds a login meanwhile, and the first accepts again. The acceptance must
/// bring the group's logins to the folder before the class counts, so the snapshot does not read "the folder lacks notion.json" as a
/// removal. (Measured in Warden#134, Session 74: before the fix, b's `notion.json` was removed for the group.)
#[tokio::test]
async fn accepting_again_after_a_peer_added_a_login_brings_it_here_and_removes_nothing_for_the_group() {
    let (_hub, a, b, store_a, store_b) = two_synced_devices("reaccept", &[], &[("github.json", "g"), ("slack.json", "s")]).await;
    a.engine.arca_revoke_logins().await.unwrap();

    write_login(&b, "notion.json", "n");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    a.engine.arca_sync(&store_a, 6).await.unwrap();
    assert!(!a.oauth.join("notion.json").exists(), "stopped: b's new login was not written here");

    a.engine.arca_accept_logins().await.unwrap();
    assert_eq!(logins(&a), map(&[("github.json", "g"), ("slack.json", "s"), ("notion.json", "n")]), "accepting brings the group's logins here");
    a.engine.arca_sync(&store_a, 7).await.unwrap();
    b.engine.arca_sync(&store_b, 8).await.unwrap();

    let all = map(&[("github.json", "g"), ("slack.json", "s"), ("notion.json", "n")]);
    assert_eq!(logins(&b), all, "b's own notion.json survives a's acceptance");
    assert_eq!(logins(&a), all);
}

/// The same bug in its other form: a device turned the mode on without the logins, peers already send theirs, and it accepts late.
#[tokio::test]
async fn a_late_first_acceptance_brings_the_group_logins_and_removes_nothing_for_the_group() {
    let hub = hub().await;
    let (a, key) = first_device("a-late");
    write_login(&a, "github.json", "g");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();

    let b = paired_device("b-late", key);
    b.engine.0.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    assert!(logins(&b).is_empty(), "b has not accepted yet");

    b.engine.arca_accept_logins().await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "g")]), "accepting brings a's login here");
    b.engine.arca_sync(&store_b, 5).await.unwrap();
    a.engine.arca_sync(&store_a, 6).await.unwrap();

    assert_eq!(logins(&a), map(&[("github.json", "g")]), "a's login was not removed by b's acceptance");
}

/// A login on this device with the name of one the group has but different contents: the acceptance is refused, saying why, and
/// nothing is written (no login brought, nothing recorded). Neither side's version is lost.
#[tokio::test]
async fn accepting_with_a_local_login_that_differs_from_the_groups_is_refused_and_writes_nothing() {
    let hub = hub().await;
    let (a, key) = first_device("a-diverges");
    write_login(&a, "github.json", "from the group");
    write_login(&a, "slack.json", "s");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (store_a, store_b) = (hub.store("dev-a"), hub.store("dev-b"));
    a.engine.arca_sync(&store_a, 2).await.unwrap();

    let b = paired_device("b-diverges", key);
    b.engine.0.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    write_login(&b, "github.json", "mine, different");

    let err = format!("{:#}", b.engine.arca_accept_logins().await.unwrap_err());
    assert_eq!(err, refusal_naming_one("github"));
    assert_eq!(logins(&b), map(&[("github.json", "mine, different")]), "nothing was written: slack.json was not brought either");
    assert!(!load_mode(&mode_path_for(&b.manifest)).unwrap().unwrap().secret_accepted, "the acceptance was not recorded");
}

fn refusal_naming_one(name: &str) -> String {
    format!("this login differs from the one the group has: {name}. Nothing was changed: disconnect it in Settings, or delete its .json file from the mcp_oauth folder, and sync the MCP logins again")
}

/// A group with the `github` and `slack` logins, and a device that joined it with the mode on and the logins not accepted yet.
async fn group_and_newcomer(name: &str) -> (Hub, Device) {
    let hub = hub().await;
    let (a, key) = first_device(&format!("{name}-a"));
    write_login(&a, "github.json", "from the group");
    write_login(&a, "slack.json", "s");
    // A vault file with a login's name: it is not a login, whatever B has under that name.
    write(&a, "notion.json", "a note");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();

    let b = paired_device(&format!("{name}-b"), key);
    b.engine.0.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b"), 4).await.unwrap();
    assert!(b.vault.join("notion.json").is_file(), "premise: the note is in the group's vault");
    (hub, b)
}

async fn accept_refusal(device: &Device) -> String {
    format!("{:#}", device.engine.arca_accept_logins().await.unwrap_err())
}

/// P220 (8): only the login that differs is named; an equal one and one the group does not have are not, and no contents.
#[tokio::test]
async fn the_refusal_names_the_login_that_differs_and_no_other() {
    let (_hub, b) = group_and_newcomer("p220-one").await;
    write_login(&b, "github.json", "mine, different");
    write_login(&b, "slack.json", "s");
    write_login(&b, "notion.json", "only here");

    let err = accept_refusal(&b).await;

    assert_eq!(err, refusal_naming_one("github"));
    assert_eq!(logins(&b), map(&[("github.json", "mine, different"), ("notion.json", "only here"), ("slack.json", "s")]));
}

#[tokio::test]
async fn the_refusal_names_every_login_that_differs() {
    let (_hub, b) = group_and_newcomer("p220-two").await;
    write_login(&b, "github.json", "mine, different");
    write_login(&b, "slack.json", "mine too");

    let err = accept_refusal(&b).await;

    assert_eq!(err, "these logins differ from the ones the group has: github, slack. Nothing was changed: disconnect them in Settings, or delete their .json files from the mcp_oauth folder, and sync the MCP logins again");
}

/// A login that cannot be read does not take the names already found with it, and is not said to differ.
#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_login_leaves_the_others_named() {
    use std::os::unix::fs::PermissionsExt;
    let (_hub, b) = group_and_newcomer("p220-unreadable").await;
    write_login(&b, "github.json", "mine, different");
    write_login(&b, "slack.json", "x");
    std::fs::set_permissions(b.oauth.join("slack.json"), std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(std::fs::read(b.oauth.join("slack.json")).is_err(), "premise: not running as root");

    let err = accept_refusal(&b).await;

    assert_eq!(err, refusal_naming_one("github"));
}

#[tokio::test]
async fn the_refusal_names_a_login_that_differs_without_changing_size() {
    let (_hub, b) = group_and_newcomer("p220-size").await;
    write_login(&b, "github.json", "from the grouq");
    assert_eq!("from the grouq".len(), "from the group".len(), "premise: same size");

    let err = accept_refusal(&b).await;

    assert_eq!(err, refusal_naming_one("github"));
}

/// Something that is not a plain file where a login goes refuses the acceptance too, and is named.
#[tokio::test]
async fn the_refusal_names_a_login_whose_place_holds_something_else() {
    let mut wrong = Vec::new();
    let (_hub, b) = group_and_newcomer("p220-folder").await;
    std::fs::create_dir_all(b.oauth.join("github.json")).unwrap();
    wrong.push(("folder", accept_refusal(&b).await));
    #[cfg(unix)]
    {
        let (_hub, b) = group_and_newcomer("p220-link").await;
        // The link has the size of the group's login and leads to its very contents: only its type tells.
        std::fs::write(b.oauth.with_file_name("elsewh.json"), "from the group").unwrap();
        std::fs::create_dir_all(&b.oauth).unwrap();
        std::os::unix::fs::symlink("../elsewh.json", b.oauth.join("github.json")).unwrap();
        assert_eq!(std::fs::symlink_metadata(b.oauth.join("github.json")).unwrap().len(), "from the group".len() as u64, "premise");
        wrong.push(("link", accept_refusal(&b).await));
    }

    wrong.retain(|(_, err)| *err != refusal_naming_one("github"));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn accepting_a_logins_folder_that_holds_the_sync_key_is_refused_and_nothing_is_recorded() {
    let base = support::unique_temp_dir("warden-arca-accept-bad-root");
    let logins = base.join("mcp_oauth");
    std::fs::create_dir_all(base.join("vault")).unwrap();
    std::fs::create_dir_all(&logins).unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = guard_engine(&base.join("vault"), &base.join("config.toml"), &logins.join("sync_secrets.json"), &manifest, &logins);
    engine.init_fresh().unwrap();
    engine.arca_enable(false, 1).await.unwrap();
    let err = format!("{:#}", engine.arca_accept_logins().await.unwrap_err());
    assert!(err.contains("holds"), "{err}");
    assert!(!load_mode(&mode_path_for(&manifest)).unwrap().unwrap().secret_accepted);
}

// ---- I-1: a crash in the middle of an apply, and the arca's own work files in the logins folder ----

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// What the arca leaves in a folder when the process dies in the middle of `Engine::apply` replacing `name` (the journal format is the
/// arca's own, `journal.rs`, so this test is tied to it): the journal still `open`, the new login in place, the old one set aside.
/// `on_disk` is what `name` holds now: the new login for an untouched crash, something else when a person edited it afterwards.
fn plant_interrupted_apply(device: &Device, name: &str, old: &str, new: &str, on_disk: &str) {
    let journal = format!(
        r#"{{"version":1,"phase":"open","entries":[{{"n":0,"kind":"update","path":"{name}","from_sha":"{}","to_sha":"{}"}}]}}"#,
        sha256_hex(old),
        sha256_hex(new)
    );
    let journal_path = device.oauth.join(".arca-apply-journal");
    std::fs::write(&journal_path, journal).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&journal_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::write(device.oauth.join(name), on_disk).unwrap();
    std::fs::write(device.oauth.join(".arca-old-0"), old).unwrap();
}

#[tokio::test]
async fn a_crash_in_the_middle_of_an_apply_of_a_login_is_undone_by_the_next_cycle() {
    let hub = hub().await;
    let (a, key) = first_device("a-crash");
    write_login(&a, "github.json", "old-token");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();

    // Another device adds a note to the vault while a's apply is cut short.
    let b = paired_device("b-crash", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    write(&b, "note.md", "from b");
    b.engine.arca_sync(&hub.store("dev-b"), 4).await.unwrap();

    plant_interrupted_apply(&a, "github.json", "old-token", "new-token", "new-token");
    let report = a.engine.arca_sync(&hub.store("dev-a"), 5).await.expect("the cycle finishes the interrupted apply instead of refusing the folder");

    assert_eq!(logins(&a), map(&[("github.json", "old-token")]), "the login went back to what it was, and no work file is left");
    assert_eq!(files(&a.vault), map(&[("note.md", "from b")]), "the vault was not held back by the logins folder");
    assert_eq!(report.recovered_kept, 0);
}

#[tokio::test]
async fn the_arcas_own_work_files_in_the_logins_folder_neither_stop_the_cycle_nor_travel() {
    let hub = hub().await;
    let (a, key) = first_device("a-work-files");
    write_login(&a, "github.json", "token");
    a.engine.arca_enable(false, 1).await.unwrap();
    let work_files = [".tmp-0123456789abcdef", ".arca-kept-0123456789abcdef", ".arca-new-3", ".arca-old-7"];
    for name in work_files {
        write_login(&a, name, "left behind");
    }
    let report = a.engine.arca_sync(&hub.store("dev-a"), 2).await.expect("work files of the arca are not the person's files");
    assert!(report.secret_skipped.is_empty(), "the arca's own work files are not reported as the person's: {:?}", report.secret_skipped);

    let b = paired_device("b-work-files", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b"), 4).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "token")]), "only the login travelled");
    // P198 (2): since `870c102` (the sweep is from arca#685; pinned now: `feb541a`) the `recover` of each cycle runs BEFORE the snapshot and sweeps a
    // `.tmp-<16 hex>` left in the folder, so for that one name "does not travel" now holds because it is gone, not because the scan
    // skips it; that the snapshot skips it is proved by `turning_the_mode_on_with_a_work_file_of_the_arca_in_the_logins_folder_does_not_send_it`
    // (`arca_enable` does not run `recover`). A `.tmp` written between the `recover` and the snapshot has no cycle-level test (limit, P198).
    // The arca's other work files stay where they were, with their contents.
    assert_eq!(
        logins(&a),
        map(&[
            ("github.json", "token"),
            (".arca-kept-0123456789abcdef", "left behind"),
            (".arca-new-3", "left behind"),
            (".arca-old-7", "left behind"),
        ]),
        "the swept temporary is gone and the other work files stay where they were"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_login_written_before_with_the_umasks_mode_is_closed_to_its_owner_when_the_mode_turns_on() {
    use std::os::unix::fs::PermissionsExt;
    let (a, _) = first_device("a-old-mode");
    write_login(&a, "github.json", r#"{"token":"t"}"#);
    write_login(&a, "closed.json", "c");
    let open = a.oauth.join("github.json");
    let closed = a.oauth.join("closed.json");
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o400)).unwrap();
    a.engine.arca_enable(false, 1).await.unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&open), 0o600, "a login open to group and others is closed");
    assert_eq!(std::fs::read_to_string(&open).unwrap(), r#"{"token":"t"}"#, "the content is the same");
    assert_eq!(mode(&closed), 0o400, "a file already closed is left as it is");
}

#[tokio::test]
async fn names_that_only_look_like_the_arcas_work_files_are_the_persons_files_so_they_are_reported() {
    let hub = hub().await;
    for (case, stray) in [("notes", ".tmp-notes"), ("upper", ".tmp-0123456789ABCDEF"), ("short", ".arca-kept-0123"), ("journal-bak", ".arca-apply-journal.bak")] {
        let (a, _) = first_device(&format!("a-lookalike-{case}"));
        write_login(&a, "github.json", "token");
        a.engine.arca_enable(false, 1).await.unwrap();
        write_login(&a, stray, "leftover");
        let report = a.engine.arca_sync(&hub.store(&format!("dev-{case}")), 2).await.expect("a lookalike does not stop the cycle");
        assert_eq!(skipped_logins(&report), [(stray, "not accepted by this device")]);
    }
}

#[tokio::test]
async fn an_apply_whose_login_a_person_edited_afterwards_is_not_overwritten_and_is_reported() {
    let hub = hub().await;
    let (a, key) = first_device("a-edited");
    write_login(&a, "github.json", "old-token");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();

    // The disk no longer matches the journal (neither the old nor the new login), so the recovery must not touch the file.
    plant_interrupted_apply(&a, "github.json", "old-token", "new-token", "edited by hand");
    let report = a.engine.arca_sync(&hub.store("dev-a"), 3).await.expect("a kept file does not stop the cycle");

    assert_eq!(std::fs::read_to_string(a.oauth.join("github.json")).unwrap(), "edited by hand", "the person's edit was not overwritten");
    assert_eq!(report.recovered_kept, 1, "the cycle says it left a file for the person to decide");
    let b = paired_device("b-edited", key);
    b.engine.arca_enable(false, 4).await.unwrap();
    b.engine.arca_sync(&hub.store("dev-b"), 5).await.unwrap();
    assert_eq!(logins(&b), map(&[("github.json", "edited by hand")]), "the set-aside old login did not travel");
}

/// P190 (4): two old copies set aside by the same interrupted apply that have the same content become ONE `.arca-kept-<hash>` file,
/// and the cycle counts that file once. The arca reports the destination path once per original (`journal.rs` `keep`), so the
/// count has to count the files on disk, not the paths in the report. The recovery walks the entries in reverse, so the reported
/// paths come in the order A, B, A: the duplicates are not adjacent and the count has to sort before deduplicating.
#[tokio::test]
async fn two_old_copies_of_the_same_content_become_one_kept_file_and_are_counted_once() {
    let hub = hub().await;
    let (a, _) = first_device("a-kept-once");
    write_login(&a, "github.json", "same-old");
    write_login(&a, "slack.json", "other-old");
    write_login(&a, "notion.json", "same-old");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();

    let journal = format!(
        r#"{{"version":1,"phase":"open","entries":[{{"n":0,"kind":"update","path":"github.json","from_sha":"{}","to_sha":"{}"}},{{"n":1,"kind":"update","path":"slack.json","from_sha":"{}","to_sha":"{}"}},{{"n":2,"kind":"update","path":"notion.json","from_sha":"{}","to_sha":"{}"}}]}}"#,
        sha256_hex("same-old"),
        sha256_hex("new-github"),
        sha256_hex("other-old"),
        sha256_hex("new-slack"),
        sha256_hex("same-old"),
        sha256_hex("new-notion")
    );
    let journal_path = a.oauth.join(".arca-apply-journal");
    std::fs::write(&journal_path, journal).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&journal_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::write(a.oauth.join("github.json"), "edited github").unwrap();
    std::fs::write(a.oauth.join("slack.json"), "edited slack").unwrap();
    std::fs::write(a.oauth.join("notion.json"), "edited notion").unwrap();
    std::fs::write(a.oauth.join(".arca-old-0"), "same-old").unwrap();
    std::fs::write(a.oauth.join(".arca-old-1"), "other-old").unwrap();
    std::fs::write(a.oauth.join(".arca-old-2"), "same-old").unwrap();

    let report = a.engine.arca_sync(&hub.store("dev-a"), 3).await.expect("a kept file does not stop the cycle");
    let mut kept_files: Vec<String> = std::fs::read_dir(&a.oauth)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".arca-kept-"))
        .collect();
    kept_files.sort();
    let mut expected = vec![
        format!(".arca-kept-{}", &sha256_hex("same-old")[..16]),
        format!(".arca-kept-{}", &sha256_hex("other-old")[..16]),
    ];
    expected.sort();
    assert_eq!(kept_files, expected, "the two equal old copies became one kept file, the other content another");
    assert!(!a.oauth.join(".arca-old-0").exists() && !a.oauth.join(".arca-old-1").exists() && !a.oauth.join(".arca-old-2").exists(), "no old copy is left behind");
    assert_eq!(report.recovered_kept, 2, "the cycle counts the kept files once each, not once per original");
}

/// P-44 (arca `CleanupBlocked`): the arca committed the swap of `sub/note.md` and was cut before it removed the old copy it set aside
/// (the journal stays `committed`; the journal format is the arca's own, `journal.rs`, so this test is tied to it, like
/// `plant_interrupted_apply`). While the folder cannot be written the recovery at the start of every cycle fails, and the text says the
/// cause and how it ends; once the folder is writable again the next cycle finishes it by itself.
#[cfg(unix)]
#[tokio::test]
async fn an_old_copy_the_cycle_cannot_remove_stops_it_with_the_cause_and_the_next_cycle_finishes_it() {
    use std::os::unix::fs::PermissionsExt;
    let hub = hub().await;
    let (a, _) = first_device("a-blocked-cleanup");
    write(&a, "sub/note.md", "old");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a"), 2).await.unwrap();

    let journal = format!(
        r#"{{"version":1,"phase":"committed","entries":[{{"n":0,"kind":"update","path":"sub/note.md","from_sha":"{}","to_sha":"{}"}}]}}"#,
        sha256_hex("old"),
        sha256_hex("new")
    );
    let journal_path = a.vault.join(".arca-apply-journal");
    std::fs::write(&journal_path, journal).unwrap();
    std::fs::set_permissions(&journal_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let sub = a.vault.join("sub");
    std::fs::write(sub.join("note.md"), "new").unwrap();
    std::fs::write(sub.join(".arca-old-0"), "old").unwrap();
    // The folder loses its write permission (the journal lives in the vault's root, which stays writable), so the old copy stays.
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::write(sub.join("probe"), "").is_ok() {
        // running as root: the permission stops nothing, so the test proves nothing
        eprintln!("skipped: running as root, so the folder stays writable");
        std::fs::remove_file(sub.join("probe")).unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }

    let blocked = a.engine.arca_sync(&hub.store("dev-a"), 3).await;
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let error = format!("{:#}", blocked.expect_err("a cycle that cannot finish the interrupted apply stops"));
    assert!(error.contains(&std::io::ErrorKind::PermissionDenied.to_string()), "the cause is named: {error}");
    assert!(error.contains("this device does not sync until it is fixed"), "the person is told it stops, and what ends it: {error}");
    assert!(journal_path.exists(), "the journal stays: it is what says the old copy is the arca's");
    assert_eq!(std::fs::read_to_string(sub.join(".arca-old-0")).unwrap(), "old", "nothing was lost");

    a.engine.arca_sync(&hub.store("dev-a"), 4).await.expect("the next cycle finishes it once the folder can be written");
    assert!(!journal_path.exists(), "the journal went with the old copy");
    assert!(!sub.join(".arca-old-0").exists());
    assert_eq!(std::fs::read_to_string(sub.join("note.md")).unwrap(), "new");
}

/// P192 (b) (arca `FolderBlocked`, arca#523): the recovery at the start of the cycle cannot open the folder of an entry of an
/// interrupted apply (`sub` has no permission). The cycle stops with the `FolderBlocked` text, sends and pulls nothing (another
/// device's file waits on the hub), and keeps the journal and the old copy; once the folder can be opened, the next cycle finishes
/// the apply and syncs normally.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_the_recovery_cannot_open_stops_the_cycle_and_the_next_one_finishes_it() {
    use std::os::unix::fs::PermissionsExt;
    let hub = hub().await;
    let (a, key) = first_device("a-blocked-folder");
    write(&a, "sub/note.md", "old");
    a.engine.arca_enable(false, 1).await.unwrap();
    let store_a = hub.store("dev-a");
    a.engine.arca_sync(&store_a, 2).await.unwrap();

    // Another device publishes a file while a's interrupted apply waits there: a cycle that ran would pull it.
    let b = paired_device("b-blocked-folder", key);
    b.engine.arca_enable(false, 3).await.unwrap();
    let store_b = hub.store("dev-b");
    b.engine.arca_sync(&store_b, 4).await.unwrap();
    write(&b, "from-b.md", "from b");
    b.engine.arca_sync(&store_b, 5).await.unwrap();

    let journal = format!(
        r#"{{"version":1,"phase":"committed","entries":[{{"n":0,"kind":"update","path":"sub/note.md","from_sha":"{}","to_sha":"{}"}}]}}"#,
        sha256_hex("old"),
        sha256_hex("new")
    );
    let journal_path = a.vault.join(".arca-apply-journal");
    std::fs::write(&journal_path, journal).unwrap();
    std::fs::set_permissions(&journal_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let sub = a.vault.join("sub");
    std::fs::write(sub.join("note.md"), "new").unwrap();
    std::fs::write(sub.join(".arca-old-0"), "old").unwrap();
    let before = files(&a.vault);
    // The journal lives in the vault's root, which stays readable; only the entry's folder cannot be opened.
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&sub).is_ok() {
        // running as root: the permission stops nothing, so the test proves nothing
        eprintln!("skipped: running as root, so the folder stays readable");
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }
    let manifests_on_the_hub = store_a.list(ObjectKind::Manifest).await.unwrap().len();
    let local = DiskStore::open(store_path_for(&a.manifest)).unwrap();
    let local_before = (local.list(ObjectKind::Manifest).await.unwrap().len(), local.list(ObjectKind::Blob).await.unwrap().len());

    let blocked = a.engine.arca_sync(&store_a, 6).await;
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let error = format!("{:#}", blocked.expect_err("a cycle that cannot open the folder of the interrupted apply stops"));
    assert!(error.contains("a folder the interrupted apply touched cannot be opened"), "{error}");
    assert!(error.contains(&std::io::ErrorKind::PermissionDenied.to_string()), "the cause is named: {error}");
    assert!(error.contains("this device does not sync until it is fixed"), "the person is told it stops, and what ends it: {error}");
    assert!(error.contains("the next cycle finishes it by itself"), "{error}");
    assert!(journal_path.exists(), "the journal stays: it is what says the interrupted apply is not finished");
    assert_eq!(std::fs::read_to_string(sub.join(".arca-old-0")).unwrap(), "old", "nothing was lost");
    assert_eq!(files(&a.vault), before, "the stopped cycle neither applied nor pulled anything");
    assert!(!a.vault.join("from-b.md").exists(), "the other device's file was not pulled while the cycle stops");
    assert_eq!(store_a.list(ObjectKind::Manifest).await.unwrap().len(), manifests_on_the_hub, "the stopped cycle published nothing");
    assert_eq!(
        (local.list(ObjectKind::Manifest).await.unwrap().len(), local.list(ObjectKind::Blob).await.unwrap().len()),
        local_before,
        "the stopped cycle pulled no object into the local store"
    );

    let report = a.engine.arca_sync(&store_a, 7).await.expect("the next cycle finishes the apply and syncs once the folder can be opened");
    assert!(!journal_path.exists(), "the journal went with the old copy");
    assert!(!sub.join(".arca-old-0").exists());
    assert_eq!(report.recovered_kept, 0);
    assert_eq!(files(&a.vault), map(&[("from-b.md", "from b"), ("sub/note.md", "new")]), "the next cycle finished the apply and pulled the other device's file");
}

#[tokio::test]
async fn turning_the_mode_on_with_a_work_file_of_the_arca_in_the_logins_folder_does_not_send_it() {
    let (a, key) = first_device("a-enable-work-file");
    write_login(&a, "github.json", "token");
    write_login(&a, ".tmp-0123456789abcdef", "left behind");
    a.engine.arca_enable(false, 1).await.expect("the work file does not stop turning the mode on");
    let heads = arca_view(&a, key).heads().await.unwrap();
    let paths: Vec<&str> = heads.tips[0].manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["github.json"], "the first manifest holds the login and not the work file");
}

// ---------- a newer key epoch (arca ADR 0018, P-49 A1) ----------

/// Another device of the group that rotated the key: it holds the old key, starts epoch 1 with a new one (`begin_epoch`) and pushes
/// that to the hub. Returns the id of the epoch-1 manifest. Each `name` publishes a different manifest (its own file).
async fn rotate_elsewhere(hub: &Hub, name: &str, old_key: [u8; 32], new_key: [u8; 32]) -> ObjectId {
    let base = support::unique_temp_dir(&format!("warden-arca-rotator-{name}"));
    let vault = base.join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("rotated.md"), name).unwrap();
    let local = Backend::Disk(DiskStore::open(base.join("store")).unwrap());
    let old = Engine::new(local, EpochKeys::derive(&VaultKey::from_bytes(old_key), 0), name).unwrap();
    let roots = Roots { vault: Some(vault), ..Roots::default() };
    let (next, snapshot) = old.begin_epoch(&VaultKey::from_bytes(new_key), &roots, 10).await.unwrap();
    let Snapshot::Created { id, .. } = snapshot else { panic!("the first manifest of the new epoch is created") };
    next.push(&hub.store(name)).await.unwrap();
    id
}

const NEW_KEY: [u8; 32] = [7u8; 32];

/// A device in arca mode that already completed one cycle against `hub`.
async fn synced_device(hub: &Hub, name: &str) -> (Device, [u8; 32]) {
    let (a, key) = first_device(name);
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    a.engine.arca_sync(&hub.store(&format!("dev-{name}")), 2).await.unwrap();
    (a, key)
}

#[tokio::test]
async fn a_newer_key_epoch_on_the_hub_stops_the_cycle_in_words_and_the_object_never_reaches_the_device() {
    let hub = hub().await;
    let (a, key) = synced_device(&hub, "a-rotated").await;
    let rotated = rotate_elsewhere(&hub, "rot-1", key, NEW_KEY).await;

    let stopped = a.engine.arca_sync(&hub.store("dev-a-rotated"), 3).await.expect_err("a newer epoch stops the cycle");
    let message = format!("{stopped:#}");
    // The second half tells the cycle's error from `heads_failure`'s, which opens the same way.
    assert!(message.contains("a newer key is announced for this vault") && message.contains("so this cycle did nothing"), "{message}");
    assert!(message.contains("/arca swap offer") && message.contains("/arca swap grant"), "{message}");
    assert!(!message.contains("pair this device again"), "{message}");
    assert!(!message.contains(&rotated.to_string()), "the object id is not shown: {message}");
    let local = DiskStore::open(store_path_for(&a.manifest)).unwrap();
    assert_eq!(local.has(&rotated).await, Ok(false), "the pull does not write the object of another epoch");
}

#[tokio::test]
async fn what_blocks_the_vault_is_listed_before_anything_is_acknowledged() {
    let hub = hub().await;
    let (a, key) = synced_device(&hub, "a-listed").await;
    assert_eq!(a.engine.arca_pending_epochs().await.unwrap(), vec![], "a healthy vault has nothing pending");
    let rotated = rotate_elsewhere(&hub, "rot-2", key, NEW_KEY).await;
    a.engine.arca_sync(&hub.store("dev-a-listed"), 3).await.expect_err("stopped");

    assert_eq!(a.engine.arca_pending_epochs().await.unwrap(), vec![PendingEpoch { epoch: 1, id: rotated }]);
}

#[tokio::test]
async fn acknowledging_the_epoch_the_person_saw_lets_the_cycle_go_on() {
    let hub = hub().await;
    let (a, key) = synced_device(&hub, "a-acked").await;
    rotate_elsewhere(&hub, "rot-3", key, NEW_KEY).await;
    a.engine.arca_sync(&hub.store("dev-a-acked"), 3).await.expect_err("stopped");

    let seen = a.engine.arca_pending_epochs().await.unwrap();
    a.engine.arca_acknowledge_epochs(&seen).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a-acked"), 4).await.expect("acknowledged, the cycle goes on");
    assert_eq!(a.engine.arca_pending_epochs().await.unwrap(), vec![]);
}

/// P220 (9): from the second cycle on, a device left behind by another one's change of key stops at `heads`, on the noted epoch
/// alone (the object was never stored here). The text there holds for it, in the cycle and in "use the group's logins".
#[tokio::test]
async fn a_device_left_behind_reads_the_way_out_from_its_second_cycle_on() {
    let hub = hub().await;
    let (a, key) = synced_device(&hub, "a-behind").await;
    let rotated = rotate_elsewhere(&hub, "rot-behind", key, NEW_KEY).await;
    a.engine.arca_sync(&hub.store("dev-a-behind"), 3).await.expect_err("stopped");
    let local = DiskStore::open(store_path_for(&a.manifest)).unwrap();
    assert_eq!(local.has(&rotated).await, Ok(false), "premise: the object of the new key is not here");

    let again = a.engine.arca_sync(&hub.store("dev-a-behind"), 4).await.expect_err("still stopped");
    let accepting = a.engine.arca_accept_logins().await.expect_err("stopped too");

    for why in [format!("{again:#}"), format!("{accepting:#}")] {
        assert!(why.starts_with("a newer key is announced for this vault (epoch 1; this device has 0)"), "{why}");
        assert!(why.contains("/arca rotate resume") && why.contains("24 words"), "the normal cycle keeps the resume sentence: {why}");
    }
}

/// P220 (9a): what the acknowledge confirmation says. The acknowledgement covers the notice seen, `(epoch, object id)`: another
/// manifest of the SAME epoch is offered again. The last call passes a head the hub does not hold, so `HashMismatch` shows the swap
/// got past "is there something newer".
#[tokio::test]
async fn after_an_acknowledge_a_new_manifest_of_the_same_epoch_is_offered_for_the_swap_again() {
    let hub = hub().await;
    let (a, key) = synced_device(&hub, "a-ack-again").await;
    rotate_elsewhere(&hub, "rot-ack-again", key, NEW_KEY).await;
    a.engine.arca_sync(&hub.store("dev-a-ack-again"), 3).await.expect_err("stopped");
    let seen = a.engine.arca_pending_epochs().await.unwrap();
    assert_eq!(seen.len(), 1, "premise: one newer epoch is pending");
    a.engine.arca_acknowledge_epochs(&seen).await.unwrap();
    assert_eq!(a.engine.arca_pending_epochs().await.unwrap(), vec![], "premise: the acknowledge took it off the list");

    rotate_elsewhere(&hub, "rot-ack-again-2", key, [8u8; 32]).await;
    a.engine.arca_sync(&hub.store("dev-a-ack-again"), 4).await.expect_err("stopped again");
    let nowhere = ObjectId { kind: ObjectKind::Manifest, hash: [1u8; 32] };
    let offered = a.engine.arca_replace_key(&hub.store("dev-a-ack-again"), [8u8; 32], 1, nowhere, 5).await;
    assert!(matches!(offered, Err(KeySwapError::HashMismatch)), "{offered:?}");
}

/// The other half: the notice already acknowledged is not offered; a newer epoch is.
#[tokio::test]
async fn an_acknowledged_notice_is_not_offered_for_the_swap_and_a_newer_epoch_is() {
    let hub = hub().await;
    let (a, key) = synced_device(&hub, "a-ack-swap").await;
    rotate_elsewhere(&hub, "rot-ack-swap", key, NEW_KEY).await;
    a.engine.arca_sync(&hub.store("dev-a-ack-swap"), 3).await.expect_err("stopped");
    let seen = a.engine.arca_pending_epochs().await.unwrap();
    assert_eq!(seen.len(), 1, "premise: one newer epoch is pending");
    a.engine.arca_acknowledge_epochs(&seen).await.unwrap();

    let nowhere = ObjectId { kind: ObjectKind::Manifest, hash: [1u8; 32] };
    let refused = a.engine.arca_replace_key(&hub.store("dev-a-ack-swap"), NEW_KEY, 1, nowhere, 4).await;
    assert!(matches!(refused, Err(KeySwapError::NothingNewer)), "{refused:?}");

    let base = support::unique_temp_dir("warden-arca-second-rotator");
    let vault = base.join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("again.md"), "again").unwrap();
    let local = Backend::Disk(DiskStore::open(base.join("store")).unwrap());
    let old = Engine::new(local, EpochKeys::derive(&VaultKey::from_bytes(NEW_KEY), 1), "rot-ack-swap-2").unwrap();
    let newer = [8u8; 32];
    let (next, _) = old.begin_epoch(&VaultKey::from_bytes(newer), &Roots { vault: Some(vault), ..Roots::default() }, 10).await.unwrap();
    next.push(&hub.store("rot-ack-swap-2")).await.unwrap();

    a.engine.arca_sync(&hub.store("dev-a-ack-swap"), 5).await.expect_err("the still newer epoch stops the cycle");
    let offered = a.engine.arca_replace_key(&hub.store("dev-a-ack-swap"), newer, 2, nowhere, 6).await;
    assert!(matches!(offered, Err(KeySwapError::HashMismatch)), "{offered:?}");
}

#[tokio::test]
async fn acknowledging_nothing_releases_nothing() {
    let hub = hub().await;
    let (a, key) = synced_device(&hub, "a-empty-ack").await;
    rotate_elsewhere(&hub, "rot-4", key, NEW_KEY).await;
    a.engine.arca_sync(&hub.store("dev-a-empty-ack"), 3).await.expect_err("stopped");

    a.engine.arca_acknowledge_epochs(&[]).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a-empty-ack"), 4).await.expect_err("still stopped");
}

#[tokio::test]
async fn a_new_manifest_of_the_same_epoch_stops_the_cycle_again_after_the_first_was_acknowledged() {
    let hub = hub().await;
    let (a, key) = synced_device(&hub, "a-again").await;
    rotate_elsewhere(&hub, "rot-5", key, NEW_KEY).await;
    a.engine.arca_sync(&hub.store("dev-a-again"), 3).await.expect_err("stopped");
    let seen = a.engine.arca_pending_epochs().await.unwrap();
    a.engine.arca_acknowledge_epochs(&seen).await.unwrap();
    a.engine.arca_sync(&hub.store("dev-a-again"), 4).await.unwrap();

    // the next epoch is predictable, so acknowledging "epoch 1" must not hide the real rotation: it has other ids
    let real = rotate_elsewhere(&hub, "rot-6", key, [8u8; 32]).await;
    a.engine.arca_sync(&hub.store("dev-a-again"), 5).await.expect_err("stopped again");
    assert_eq!(a.engine.arca_pending_epochs().await.unwrap(), vec![PendingEpoch { epoch: 1, id: real }]);
}

#[tokio::test]
async fn with_the_mode_off_nothing_is_pending() {
    let (a, _) = first_device("a-off");
    assert_eq!(a.engine.arca_pending_epochs().await.unwrap(), vec![]);
}

// ---------- swapping the key (P-49 C2, warden ADR 0002 item 4) ----------

/// Two devices of one group on one hub. `a` rotated the key (epoch 1) and pushed it; `b` still has the old key, ran a cycle that
/// stopped on the newer epoch (so the pull noted it) and is the one that will swap.
struct Group {
    a: Device,
    a_access: HubAccess,
    a_store: HubStore,
    b: Device,
    b_id: String,
    b_access: HubAccess,
    b_store: HubStore,
    /// The 24 words of the key `a` rotated to, as a person would read them on that device.
    a_phrase: String,
}

async fn rotated_group(hub: &Hub, name: &str) -> Group {
    let (a, key) = first_device(&format!("{name}-a"));
    write(&a, "note.md", "hello");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (a_access, a_store) = hub.pair(&format!("dev-{name}-a"));
    a.engine.arca_sync(&a_store, 2).await.unwrap();

    let b = paired_device(&format!("{name}-b"), key);
    b.engine.arca_enable(false, 3).await.unwrap();
    let b_id = format!("dev-{name}-b");
    let (b_access, b_store) = hub.pair(&b_id);
    b.engine.arca_sync(&b_store, 4).await.unwrap();

    let rotation = PendingRotation::generate().unwrap();
    let phrase = rotation.phrase().unwrap();
    let words: Vec<&str> = phrase.words().collect();
    let typed: Vec<&str> = rotation.positions().iter().map(|position| words[position - 1]).collect();
    let a_phrase = words.join(" ");
    rotation.confirm(&typed, true, &a.engine, 5).await.unwrap();
    a.engine.arca_sync(&a_store, 6).await.unwrap();

    b.engine.arca_sync(&b_store, 7).await.expect_err("the cycle stops on the newer epoch");
    assert!(!b.engine.arca_pending_epochs().await.unwrap().is_empty(), "b sees the newer epoch");
    Group { a, a_access, a_store, b, b_id, b_access, b_store, a_phrase }
}

fn secrets_of(device: &Device) -> warden_sync::manifest::SyncSecrets {
    warden_sync::manifest::load_secrets(&device.manifest.with_file_name("sync_secrets.json")).unwrap().unwrap()
}

/// What the device that rotated hands over: the key, its epoch, and the manifest it shows the head code of.
async fn handed_over(a: &Device) -> ([u8; 32], u32, ObjectId) {
    let secrets = secrets_of(a);
    (secrets.vault_key, secrets.key_epoch, a.engine.arca_head_id().await.unwrap())
}

fn names_under(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries {
            let path = entry.unwrap().path();
            out.push(path.strip_prefix(root).unwrap().to_string_lossy().into_owned());
            if path.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// Everything a swap may write on a device, to compare before and after a swap that must write nothing.
#[derive(Debug, PartialEq)]
struct Disk {
    pair: ([u8; 32], u32, String),
    state: Option<DeviceState>,
    store: Vec<String>,
    folder: Option<String>,
}

fn disk_of(device: &Device) -> Disk {
    let secrets = secrets_of(device);
    Disk {
        pair: (secrets.vault_key, secrets.key_epoch, secrets.device_id),
        state: DeviceState::load(&state_path_for(&device.manifest)).unwrap(),
        store: names_under(&store_path_for(&device.manifest)),
        folder: std::fs::read_to_string(folder_path_for(&device.manifest)).ok(),
    }
}

#[tokio::test]
async fn swapping_the_key_writes_the_pair_whole_wipes_the_replica_and_seeds_the_state() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-ok").await;
    // A file only the old replica has: the wipe is what removes it (what the hub gives back by the pull is another matter).
    let marker = store_path_for(&g.b.manifest).join("stale-marker");
    std::fs::write(&marker, "old replica").unwrap();
    let before = disk_of(&g.b);
    let (key, epoch, seed) = handed_over(&g.a).await;
    assert_eq!(epoch, 1, "the group rotated once");

    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await.expect("the swap goes through");

    let after = disk_of(&g.b);
    assert_eq!(after.pair, (key, 1, before.pair.2.clone()), "the new key and its epoch together, and the same device id");
    assert_eq!(after.state, Some(DeviceState { key_epoch: 1, last_accepted: Hash32(seed.hash) }), "the state holds the head the person confirmed");
    assert!(before.store.iter().any(|name| name == "stale-marker"), "the marker was in the old replica");
    assert!(!marker.exists(), "the old replica was wiped");
    assert_ne!(after.folder, before.folder, "the folder points at the first manifest of the new epoch");
    assert_eq!(g.b.engine.arca_pending_epochs().await.unwrap(), vec![], "nothing newer is pending any more");

    g.b.engine.arca_sync(&g.b_store, 9).await.expect("a cycle on the new key goes through");
    g.a.engine.arca_sync(&g.a_store, 10).await.unwrap();
    assert_eq!(files(&g.b.vault), files(&g.a.vault));
}

#[tokio::test]
async fn a_local_edit_made_since_the_rotation_survives_the_swap() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-edit").await;
    write(&g.b, "note.md", "edited locally");
    write(&g.b, "new-here.md", "only here");
    let (key, epoch, seed) = handed_over(&g.a).await;

    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await.unwrap();
    g.b.engine.arca_sync(&g.b_store, 9).await.expect("the cycle after the swap finds a base to merge on");

    let texts: Vec<String> = files(&g.b.vault).into_values().collect();
    assert!(texts.iter().any(|t| t == "edited locally"), "the local edit is still there: {texts:?}");
    assert!(texts.iter().any(|t| t == "only here"), "the new file is still there: {texts:?}");
    assert!(texts.iter().any(|t| t == "hello"), "the other side's text is kept too: {texts:?}");
}

#[tokio::test]
async fn a_head_the_hub_does_not_hold_stops_the_swap_and_writes_nothing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-no-seed").await;
    let before = disk_of(&g.b);
    let (key, epoch, _) = handed_over(&g.a).await;
    let unknown = ObjectId { kind: ObjectKind::Manifest, hash: [9u8; 32] };

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, unknown, 8).await;

    assert!(matches!(result, Err(KeySwapError::HashMismatch)), "{result:?}");
    assert_eq!(disk_of(&g.b), before);
}

#[tokio::test]
async fn with_the_mode_off_the_swap_is_refused_and_writes_nothing() {
    let hub = hub().await;
    let (b, _) = first_device("swap-mode-off");
    let before = secrets_of(&b).vault_key;
    let seed = ObjectId { kind: ObjectKind::Manifest, hash: [1u8; 32] };

    let result = b.engine.arca_replace_key(&hub.store("dev-swap-mode-off"), NEW_KEY, 1, seed, 8).await;

    assert!(matches!(result, Err(KeySwapError::NotInArcaMode)), "{result:?}");
    assert_eq!(secrets_of(&b).vault_key, before);
    assert!(!mode_path_for(&b.manifest).exists(), "the mode stays off");
}

#[tokio::test]
async fn with_no_newer_epoch_the_swap_is_refused_and_writes_nothing() {
    let hub = hub().await;
    let (b, _) = synced_device(&hub, "swap-nothing-newer").await;
    let before = disk_of(&b);
    let seed = ObjectId { kind: ObjectKind::Manifest, hash: [1u8; 32] };

    let result = b.engine.arca_replace_key(&hub.store("dev-swap-nothing-newer"), NEW_KEY, 1, seed, 8).await;

    assert!(matches!(result, Err(KeySwapError::NothingNewer)), "{result:?}");
    assert_eq!(disk_of(&b), before);
}

#[tokio::test]
async fn a_head_of_an_earlier_epoch_is_refused_and_writes_nothing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-old-head").await;
    let before = disk_of(&g.b);
    let (key, epoch, _) = handed_over(&g.a).await;
    // the manifest b itself accepted before the rotation: the hub holds it, but it is of epoch 0 and `epoch` is 1
    let old_head = before.state.expect("b accepted a manifest before the rotation").last_accepted;
    let seed = ObjectId { kind: ObjectKind::Manifest, hash: old_head.0 };

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await;

    assert!(matches!(result, Err(KeySwapError::HashMismatch)), "{result:?}");
    assert_eq!(disk_of(&g.b), before, "a device that refused is not left holding a head it can never reach");
}

#[tokio::test]
async fn a_head_the_new_key_cannot_open_is_refused_and_writes_nothing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-foreign-head").await;
    let before = disk_of(&g.b);
    let (key, epoch, _) = handed_over(&g.a).await;
    // a manifest the hub holds and lists, of the SAME epoch (1) but sealed by an unrelated group's key: the header epoch matches,
    // the hub serves it, and the key does not open it
    let seed = rotate_elsewhere(&hub, "swap-foreign-head-s", [5u8; 32], [6u8; 32]).await;

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await;

    assert!(matches!(result, Err(KeySwapError::HashMismatch)), "{result:?}");
    assert_eq!(disk_of(&g.b), before);
}

#[tokio::test]
async fn a_key_that_is_not_newer_than_the_devices_own_is_refused_and_writes_nothing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-not-newer").await;
    let before = disk_of(&g.b);
    let (new_key, new_epoch, seed) = handed_over(&g.a).await;
    let (old_key, old_epoch) = (before.pair.0, before.pair.1);

    // the same key, at a higher epoch
    let same_key = g.b.engine.arca_replace_key(&g.b_store, old_key, new_epoch, seed, 8).await;
    assert!(matches!(same_key, Err(KeySwapError::NotNewer)), "{same_key:?}");
    // another key, at the epoch the device already has
    let same_epoch = g.b.engine.arca_replace_key(&g.b_store, new_key, old_epoch, seed, 8).await;
    assert!(matches!(same_epoch, Err(KeySwapError::NotNewer)), "{same_epoch:?}");
    assert_eq!(disk_of(&g.b), before);
}

// ---- a hub that hides a manifest in the middle (T15) ----

/// The hub's file of a manifest, under `<dir>/arca/`.
fn hub_manifest_file(hub: &Hub, id: &ObjectId) -> PathBuf {
    fn walk(dir: &Path, hex: &str, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, hex, out);
            } else if path.to_string_lossy().contains("manifest") && path.to_string_lossy().contains(hex) {
                out.push(path);
            }
        }
    }
    let hex: String = id.hash.iter().map(|b| format!("{b:02x}")).collect();
    let mut found = Vec::new();
    walk(&hub.dir.join("arca"), &hex, &mut found);
    assert_eq!(found.len(), 1, "premise: the hub holds that manifest once: {found:?}");
    found.remove(0)
}

/// After the rotation, A adds a note, removes it and writes another one. Returns the manifests of those three steps.
async fn three_steps_on_a(g: &Group) -> [ObjectId; 3] {
    write(&g.a, "gone.md", "to be removed");
    g.a.engine.arca_sync(&g.a_store, 11).await.unwrap();
    let added = g.a.engine.arca_head_id().await.unwrap();
    std::fs::remove_file(g.a.vault.join("gone.md")).unwrap();
    g.a.engine.arca_sync(&g.a_store, 12).await.unwrap();
    let removed = g.a.engine.arca_head_id().await.unwrap();
    write(&g.a, "later.md", "later");
    g.a.engine.arca_sync(&g.a_store, 13).await.unwrap();
    let later = g.a.engine.arca_head_id().await.unwrap();
    assert!(added != removed && removed != later, "premise: three different manifests");
    [added, removed, later]
}

#[tokio::test]
async fn a_hub_that_hides_a_manifest_in_the_middle_stops_the_swap_and_the_removed_file_stays_removed() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-gap").await;
    let [_, removed, head] = three_steps_on_a(&g).await;
    let (key, epoch, _) = handed_over(&g.a).await;
    let before = disk_of(&g.b);
    let b_files = files(&g.b.vault);
    let hidden = hub_manifest_file(&hub, &removed);
    let bytes = std::fs::read(&hidden).unwrap();
    std::fs::remove_file(&hidden).unwrap();

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, head, 20).await;

    assert!(matches!(result, Err(KeySwapError::HistoryGap)), "{result:?}");
    assert_eq!(disk_of(&g.b), before, "the key, the state, the replica and the folder are as they were (P230)");
    assert_eq!(files(&g.b.vault), b_files, "the vault is not touched");
    assert!(!swap_dir(&g.b).exists() && !swap_marker(&g.b).exists(), "nothing of the swap is left");
    let stopped = g.b.engine.arca_sync(&g.b_store, 21).await.expect_err("still on the old key");
    let why = format!("{stopped:#}");
    assert!(why.starts_with(&format!("a newer key is announced for this vault (epoch {epoch}; this device has ")), "{why}");
    assert!(why.contains("replace this device's key (`/arca swap offer`"), "{why}");
    assert_eq!(files(&g.b.vault), b_files, "and the vault is still as it was");

    std::fs::write(&hidden, bytes).unwrap();
    g.b.engine.arca_replace_key(&g.b_store, key, epoch, head, 21).await.expect("with the history whole, the same swap goes through");
    g.b.engine.arca_sync(&g.b_store, 22).await.unwrap();
    assert!(!files(&g.b.vault).contains_key("gone.md"), "the removed note does not come back: {:?}", files(&g.b.vault));
}

#[tokio::test]
async fn a_gap_after_the_head_the_person_typed_stops_the_swap_too() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-gap-above").await;
    let [added, removed, _] = three_steps_on_a(&g).await;
    let (key, epoch, _) = handed_over(&g.a).await;
    let before = disk_of(&g.b);
    std::fs::remove_file(hub_manifest_file(&hub, &removed)).unwrap();

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, added, 20).await;

    assert!(matches!(result, Err(KeySwapError::HistoryGap)), "{result:?}");
    assert_eq!(disk_of(&g.b).pair, before.pair, "the old key stays");
}

/// The bytes of the manifest on the hub's disk no longer match its id. This hub checks and answers an error, so the client sees it as
/// unreadable; a hub that hands out the wrong bytes as they are (`corrupt`) is not covered by a test.
#[tokio::test]
async fn a_damaged_manifest_in_the_middle_stops_the_swap_and_is_not_told_as_a_missing_one() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-gap-damaged").await;
    let [_, removed, head] = three_steps_on_a(&g).await;
    let (key, epoch, _) = handed_over(&g.a).await;
    let before = disk_of(&g.b);
    std::fs::write(hub_manifest_file(&hub, &removed), b"not what the id says").unwrap();

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, head, 20).await;

    assert!(matches!(&result, Err(KeySwapError::Failed(why)) if why.contains("damaged or could not be read")), "{result:?}");
    assert_eq!(disk_of(&g.b), before, "nothing of the device changed (P230)");
}

/// A hidden manifest plus an unrelated damaged one: the damaged one is not what is missing, so the warning about the hub stays.
#[tokio::test]
async fn an_unrelated_damaged_manifest_does_not_hide_that_one_is_missing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-gap-bait").await;
    let [_, removed, head] = three_steps_on_a(&g).await;
    let (key, epoch, _) = handed_over(&g.a).await;
    let hidden = hub_manifest_file(&hub, &removed);
    let name = hidden.file_name().unwrap().to_string_lossy().into_owned();
    let hex: String = removed.hash.iter().map(|b| format!("{b:02x}")).collect();
    let bait = ObjectId { kind: ObjectKind::Manifest, hash: [0xaau8; 32] };
    std::fs::write(hidden.with_file_name(name.replace(&hex, &"aa".repeat(32))), b"junk").unwrap();
    std::fs::remove_file(&hidden).unwrap();
    assert!(g.b_store.list(ObjectKind::Manifest).await.unwrap().contains(&bait), "premise: the hub lists the bait");

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, head, 20).await;

    assert!(matches!(result, Err(KeySwapError::HistoryGap)), "{result:?}");
}

/// Two manifests missing, one damaged and one hidden: not every missing one is damaged, so it is told as a gap.
#[tokio::test]
async fn one_missing_manifest_hidden_among_damaged_ones_is_still_a_gap() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-gap-mixed").await;
    let [added, _, later] = three_steps_on_a(&g).await;
    write(&g.a, "fourth.md", "fourth");
    g.a.engine.arca_sync(&g.a_store, 14).await.unwrap();
    let (key, epoch, head) = handed_over(&g.a).await;
    std::fs::write(hub_manifest_file(&hub, &added), b"not what the id says").unwrap();
    std::fs::remove_file(hub_manifest_file(&hub, &later)).unwrap();

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, head, 20).await;

    assert!(matches!(result, Err(KeySwapError::HistoryGap)), "{result:?}");
}

// ---- a swap that stopped half way is not finished by `rotate resume` (P220 9b) ----

/// Every blob the hub keeps, under `<dir>/arca/`.
fn hub_blob_files(hub: &Hub) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.to_string_lossy().contains("blob") {
                out.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(&hub.dir.join("arca"), &mut found);
    found
}

/// What `/arca rotate resume` does with the 24 words typed.
async fn resume(device: &Device, phrase: &str, now_ms: u64) -> Result<(), RotationFailure> {
    PendingRotation::from_phrase(phrase).unwrap().confirm_detailed(&[], true, &device.engine, now_ms).await
}

const SWAP_IS_NOT_A_ROTATION: &str = "these 24 words are the key of a key swap from another device, not of a key change made on this device";

/// The words of the other device's key, typed where the person finishes their own key change, would save that key without the head
/// code that the swap compares.
fn assert_refused_as_a_stopped_swap(result: Result<(), RotationFailure>) {
    let failure = result.expect_err("a swap that stopped is not a key change of this device");
    assert_eq!(failure.remedy, Some(Remedy::NothingToResume), "{failure:?}");
    assert_eq!(failure.cause(), SWAP_IS_NOT_A_ROTATION, "{failure:?}");
}

#[tokio::test]
async fn a_swap_that_stopped_before_downloading_a_manifest_is_not_finished_by_a_resume() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-resume").await;
    let (key, epoch, first) = handed_over(&g.a).await;
    write(&g.a, "later.md", "later");
    g.a.engine.arca_sync(&g.a_store, 8).await.unwrap();
    let seed = g.a.engine.arca_head_id().await.unwrap();
    assert!(first != seed, "premise: two manifests of the new epoch");
    // A blob that cannot be delivered holds every manifest back (the auditor of the plan): no crash is needed to stop here.
    let blobs = damage_blobs(&hub);
    let before = disk_of(&g.b);

    let stopped = g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 9).await;
    assert!(matches!(stopped, Err(KeySwapError::Failed(_))), "premise: the swap stops: {stopped:?}");
    assert_eq!(disk_of(&g.b), before, "the key, the state, the replica and the folder are as they were (P230)");
    assert!(!swap_dir(&g.b).exists() && !swap_marker(&g.b).exists(), "nothing of the swap is left");
    let refused = resume(&g.b, &g.a_phrase, 10).await.expect_err("nothing of the new key is here");
    assert_eq!(refused.remedy, Some(Remedy::NothingToResume), "{refused:?}");
    assert_eq!(disk_of(&g.b), before, "nothing was written");

    // What a swap stopped by an older version left: a manifest of the new key in the replica, and its mark.
    left_in_bs_replica(&g, &first).await;
    plant_swap_marker(&g.b, &g.b_store, first).await;
    assert_refused_as_a_stopped_swap(resume(&g.b, &g.a_phrase, 11).await);
    let mark = std::fs::read(swap_marker(&g.b)).unwrap();
    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 12).await.expect_err("premise: it stops again");
    assert_eq!(std::fs::read(swap_marker(&g.b)).unwrap(), mark, "a swap that downloaded nothing does not take over the mark");

    restore(blobs);
    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 13).await.expect("the way out the text offers works");
    assert!(!swap_marker(&g.b).exists(), "a swap that finished leaves no mark");
}

/// Overwrites every blob the hub keeps and returns what was there.
fn damage_blobs(hub: &Hub) -> Vec<(PathBuf, Vec<u8>)> {
    let blobs: Vec<(PathBuf, Vec<u8>)> = hub_blob_files(hub).into_iter().map(|path| (path.clone(), std::fs::read(&path).unwrap())).collect();
    assert!(!blobs.is_empty(), "premise: the hub holds blobs");
    for (path, _) in &blobs {
        std::fs::write(path, b"not what the id says").unwrap();
    }
    blobs
}

fn restore(files: Vec<(PathBuf, Vec<u8>)>) {
    for (path, bytes) in files {
        std::fs::write(path, bytes).unwrap();
    }
}

// ---- the swap builds the new copy aside and only then takes the place of the old one (P230) ----

/// Where a swap builds the new replica before anything of the device changes.
fn swap_dir(device: &Device) -> PathBuf {
    device.manifest.with_file_name("arca-swap")
}

fn foreign_of(device: &Device) -> Option<Vec<u8>> {
    std::fs::read(device.manifest.with_file_name("arca_state.json.foreign")).ok()
}

#[tokio::test]
async fn a_swap_that_fails_on_the_download_leaves_the_device_as_it_was() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-aside").await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    let marker = store_path_for(&g.b.manifest).join("stale-marker");
    std::fs::write(&marker, "old replica").unwrap();
    let incomplete = g.b.manifest.with_file_name("arca-incomplete");
    std::fs::create_dir_all(&incomplete).unwrap();
    std::fs::write(incomplete.join("kept"), "set aside before").unwrap();
    damage_blobs(&hub);
    let before = (disk_of(&g.b), foreign_of(&g.b), names_under(&incomplete), files(&g.b.vault));
    assert!(before.0.state.is_some() && before.1.is_some(), "premise: there is a state and a pending epoch");

    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await.expect_err("premise: the swap stops");

    assert_eq!((disk_of(&g.b), foreign_of(&g.b), names_under(&incomplete), files(&g.b.vault)), before);
    assert!(!swap_dir(&g.b).exists() && !swap_marker(&g.b).exists(), "nothing of the swap is left");
}

#[tokio::test]
async fn a_newer_epoch_read_by_a_swap_that_failed_does_not_block_the_next_try() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-forged").await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    // Someone who holds another key puts a manifest of a still higher epoch on the hub, after B noted the real one.
    let base = support::unique_temp_dir("warden-arca-swap-forger");
    let vault = base.join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("forged.md"), "forged").unwrap();
    let local = Backend::Disk(DiskStore::open(base.join("store")).unwrap());
    let old = Engine::new(local, EpochKeys::derive(&VaultKey::from_bytes([5u8; 32]), 1), "swap-forger").unwrap();
    let (next, _) = old.begin_epoch(&VaultKey::from_bytes([6u8; 32]), &Roots { vault: Some(vault), ..Roots::default() }, 10).await.unwrap();
    next.push(&hub.store("swap-forger")).await.unwrap();
    let blobs = damage_blobs(&hub);

    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await.expect_err("premise: the first try stops");
    restore(blobs);
    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 9).await.expect("the second try goes through");

    let pending: Vec<u32> = g.b.engine.arca_pending_epochs().await.unwrap().iter().map(|foreign| foreign.epoch).collect();
    assert_eq!(pending, vec![2], "what the download of the swap that went through saw is kept");
}

#[tokio::test]
async fn leftovers_of_a_swap_do_not_reach_the_next_one() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-leftovers").await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    // A state of another history: what a process killed half way could leave.
    std::fs::create_dir_all(swap_dir(&g.b)).unwrap();
    DeviceState { key_epoch: epoch, last_accepted: Hash32([9u8; 32]) }.save(&swap_dir(&g.b).join("arca_state.json")).unwrap();

    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await.expect("the swap goes through");

    assert!(!swap_dir(&g.b).exists(), "nothing of the swap is left");
    g.b.engine.arca_sync(&g.b_store, 9).await.expect("a cycle on the new key goes through");
}

#[tokio::test]
async fn a_file_where_the_swap_folder_goes_does_not_block_the_swap() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-dir-is-file").await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    std::fs::write(swap_dir(&g.b), "not a folder").unwrap();

    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await.expect("the swap goes through");

    assert!(!swap_dir(&g.b).exists(), "and it is gone");
}

#[tokio::test]
async fn a_cycle_removes_what_a_killed_swap_left() {
    let hub = hub().await;
    let g = swapped_group(&hub, "swap-cycle-cleans").await;
    for replica in ["arca-store", "previous-store"] {
        std::fs::create_dir_all(swap_dir(&g.b).join(replica).join("blob")).unwrap();
    }
    std::fs::write(swap_dir(&g.b).join("arca_state.json"), "half").unwrap();

    g.b.engine.arca_sync(&g.b_store, 10).await.unwrap();

    assert!(!swap_dir(&g.b).exists(), "the cycle removes it");
}

/// The file a swap leaves next to the manifest while it is not finished: the id of the manifest the person confirmed, a newline,
/// and its sealed bytes.
fn swap_marker(device: &Device) -> PathBuf {
    device.manifest.with_file_name("arca_swap_pending")
}

async fn plant_swap_marker(device: &Device, hub: &HubStore, id: ObjectId) {
    let mut content = format!("{id}\n").into_bytes();
    content.extend(hub.get(&id).await.unwrap().expect("premise: the hub holds it"));
    std::fs::write(swap_marker(device), content).unwrap();
}

/// A key change of this device that stops after the manifest of the new epoch is out and before the key is saved. Returns its words.
async fn own_change_stopped_half_way(device: &Device, now_ms: u64) -> String {
    let rotation = PendingRotation::generate().unwrap();
    let phrase = rotation.phrase().unwrap();
    let words: Vec<&str> = phrase.words().collect();
    let typed: Vec<&str> = rotation.positions().iter().map(|position| words[position - 1]).collect();
    let shown = words.join(" ");
    let blocker = device.manifest.with_file_name("sync_secrets.tmp");
    std::fs::create_dir(&blocker).unwrap();
    let stopped = rotation.confirm(&typed, true, &device.engine, now_ms).await;
    assert!(matches!(stopped, Err(RotationError::Failed(_))), "premise: the change stopped half way: {stopped:?}");
    std::fs::remove_dir(blocker).unwrap();
    shown
}

#[tokio::test]
async fn the_mark_of_another_key_does_not_stop_the_resume_of_a_change_of_this_device() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "resume-other-mark").await;
    let epoch = secrets_of(&a).key_epoch;
    let shown = own_change_stopped_half_way(&a, 5).await;
    // Planted: a manifest of the SAME next epoch, sealed by an unrelated key.
    let other = rotate_elsewhere(&hub, "resume-other-mark-s", [5u8; 32], [6u8; 32]).await;
    plant_swap_marker(&a, &hub.store("dev-resume-other-mark-reader"), other).await;

    resume(&a, &shown, 6).await.expect("the words do not open the manifest of the mark");

    assert_eq!(secrets_of(&a).key_epoch, epoch + 1, "the change was finished");
}

#[tokio::test]
async fn a_mark_left_by_a_swap_that_finished_is_not_told_as_a_stopped_swap() {
    let hub = hub().await;
    let g = swapped_group(&hub, "resume-old-mark").await;
    let head = g.a.engine.arca_head_id().await.unwrap();
    // Planted: the removal of the mark failed after the swap. The words are the key B now uses.
    plant_swap_marker(&g.b, &g.b_store, head).await;

    let failure = resume(&g.b, &g.a_phrase, 20).await.expect_err("the change is already done");

    assert_eq!(failure.remedy, Some(Remedy::SameKey), "{failure:?}");
}

#[tokio::test]
async fn a_damaged_mark_refuses_a_typed_resume_and_is_not_read_for_a_new_change() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "damaged-mark").await;
    let shown = own_change_stopped_half_way(&a, 5).await;
    let other = rotate_elsewhere(&hub, "damaged-mark-s", [5u8; 32], [6u8; 32]).await;
    // Pure junk, and a good id over bytes that are not its own.
    for content in [b"junk".to_vec(), format!("{other}\nnot the manifest of this id").into_bytes()] {
        std::fs::write(swap_marker(&a), &content).unwrap();
        let before = disk_of(&a);
        let failure = resume(&a, &shown, 6).await.expect_err("a mark that cannot be checked refuses");
        assert_eq!(failure.remedy, Some(Remedy::NeedsRepair), "{failure:?}");
        let expected = format!(
            "the mark of a key swap is damaged: {}. If you started making a new key on this device and these are its 24 words, delete only that file and try again",
            swap_marker(&a).display()
        );
        assert_eq!(failure.cause(), expected, "the file is named, and when to delete it: {failure:?}");
        assert_eq!(disk_of(&a), before, "nothing was written");
    }
    // What the text says to do works.
    let epoch = secrets_of(&a).key_epoch;
    std::fs::remove_file(swap_marker(&a)).unwrap();
    resume(&a, &shown, 6).await.expect("without the mark the change of this device finishes");
    assert_eq!(secrets_of(&a).key_epoch, epoch + 1);

    // Another hub: on this one the manifest of epoch 1 above would stop its first cycle.
    let other_hub = self::hub().await;
    let (b, _) = synced_device(&other_hub, "damaged-mark-new-change").await;
    std::fs::write(swap_marker(&b), b"junk").unwrap();
    rotate(&b, 7).await.expect("a change whose phrase was generated here does not read the mark");
}

#[tokio::test]
async fn a_swap_that_cannot_leave_its_mark_erases_nothing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-no-mark").await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    std::fs::create_dir(swap_marker(&g.b)).unwrap();
    let before = disk_of(&g.b);

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await;

    assert!(matches!(result, Err(KeySwapError::Failed(_))), "{result:?}");
    assert_eq!(disk_of(&g.b), before);
    assert!(!swap_dir(&g.b).exists(), "nothing of the swap is left");
}

#[tokio::test]
async fn a_swap_that_cannot_save_the_key_puts_everything_back() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-no-save").await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    std::fs::write(store_path_for(&g.b.manifest).join("stale-marker"), "old replica").unwrap();
    let incomplete = g.b.manifest.with_file_name("arca-incomplete");
    std::fs::create_dir_all(&incomplete).unwrap();
    // The mark of another swap, as one stopped before would have left it.
    std::fs::write(swap_marker(&g.b), "of another swap").unwrap();
    let before = (disk_of(&g.b), foreign_of(&g.b));
    // The key is the last thing the swap writes: by then the replica, the state, the notes and the folder record were.
    std::fs::create_dir(g.b.manifest.with_file_name("sync_secrets.tmp")).unwrap();

    let stopped = g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await;

    assert!(matches!(stopped, Err(KeySwapError::Failed(_))), "premise: {stopped:?}");
    std::fs::remove_dir(g.b.manifest.with_file_name("sync_secrets.tmp")).unwrap();
    assert_eq!((disk_of(&g.b), foreign_of(&g.b)), before, "the replica, the state, the notes and the folder record are back");
    assert!(incomplete.is_dir(), "what was set aside stays");
    assert_eq!(std::fs::read_to_string(swap_marker(&g.b)).unwrap(), "of another swap", "the mark that was there is back");
    assert!(!swap_dir(&g.b).exists(), "nothing of the swap is left");

    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 9).await.expect("running it again finishes it");
    assert!(!incomplete.exists(), "what the old key set aside goes with its replica");
    assert!(!swap_marker(&g.b).exists(), "a swap that finished leaves no mark");
}

/// The mark is what keeps `rotate resume` off a swap killed half way: a swap that cannot write it changes nothing.
#[tokio::test]
async fn a_swap_that_cannot_write_its_mark_changes_nothing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-mark-unwritable").await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    // The temporary the mark is written through: reading the mark still says "there is none".
    std::fs::create_dir(g.b.manifest.with_file_name("arca_swap_pending.tmp")).unwrap();
    let before = disk_of(&g.b);

    let result = g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await;

    assert!(matches!(result, Err(KeySwapError::Failed(_))), "{result:?}");
    assert_eq!(disk_of(&g.b), before);
}

/// `.seen` is a cache: something odd in its place does not stop a swap.
#[tokio::test]
async fn a_folder_in_place_of_the_cache_of_old_manifests_does_not_stop_the_swap() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-odd-seen").await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    let seen = g.b.manifest.with_file_name("arca_state.json.seen");
    let _ = std::fs::remove_file(&seen);
    std::fs::create_dir_all(&seen).unwrap();

    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await.expect("the swap goes through");
}

#[tokio::test]
async fn a_vault_folder_inside_the_swap_folder_is_not_emptied() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "vault-in-swap-dir").await;
    let vault = swap_dir(&a).join("notes");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("kept.md"), "mine").unwrap();
    let base = a.manifest.parent().unwrap();
    let engine = SyncEngine::new(vault.clone(), base.join("config.toml"), base.join("sync_secrets.json"), a.manifest.clone());

    let leftover = swap_dir(&a).join("previous-store");
    std::fs::create_dir_all(&leftover).unwrap();

    let _ = engine.arca_sync(&hub.store("dev-vault-in-swap-dir-2"), 5).await;

    assert!(!leftover.exists(), "premise: the cycle got as far as removing what a swap leaves");
    assert_eq!(std::fs::read_to_string(vault.join("kept.md")).unwrap(), "mine");
}

/// A vault folder that is `arca-swap` itself is refused before anything in it is taken for a leftover.
#[tokio::test]
async fn a_vault_folder_that_is_the_swap_folder_is_refused_and_not_emptied() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "vault-is-swap-dir").await;
    let vault = swap_dir(&a);
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("loose.md"), "mine").unwrap();
    let base = a.manifest.parent().unwrap();
    let engine = SyncEngine::new(vault.clone(), base.join("config.toml"), base.join("sync_secrets.json"), a.manifest.clone());

    engine.arca_sync(&hub.store("dev-vault-is-swap-dir-2"), 5).await.expect_err("refused");

    assert_eq!(std::fs::read_to_string(vault.join("loose.md")).unwrap(), "mine");
}

#[tokio::test]
async fn a_swap_that_stopped_on_a_gap_in_the_history_is_not_finished_by_a_resume() {
    let hub = hub().await;
    let g = rotated_group(&hub, "swap-resume-gap").await;
    let [_, removed, head] = three_steps_on_a(&g).await;
    let (key, epoch, _) = handed_over(&g.a).await;
    std::fs::remove_file(hub_manifest_file(&hub, &removed)).unwrap();
    let stopped = g.b.engine.arca_replace_key(&g.b_store, key, epoch, head, 20).await;
    assert!(matches!(stopped, Err(KeySwapError::HistoryGap)), "premise: {stopped:?}");
    assert!(!swap_marker(&g.b).exists(), "nothing changed, so no mark (P230)");
    // What a swap stopped by an older version left.
    left_in_bs_replica(&g, &head).await;
    plant_swap_marker(&g.b, &g.b_store, head).await;
    let before = disk_of(&g.b);

    assert_refused_as_a_stopped_swap(resume(&g.b, &g.a_phrase, 21).await);
    assert_eq!(disk_of(&g.b), before, "nothing was written");
}

// ---- the 24 words of the key in use, on request (P225, warden ADR 0007) ----

async fn words_of(device: &Device) -> Result<String, PhraseRefusal> {
    device.engine.arca_recovery_phrase().await.map(|phrase| phrase.words().collect::<Vec<_>>().join(" "))
}

fn words_of_the_saved_key(device: &Device) -> String {
    VaultKey::from_bytes(secrets_of(device).vault_key).to_phrase().unwrap().words().collect::<Vec<_>>().join(" ")
}

#[tokio::test]
async fn a_vault_that_never_changed_its_key_gives_the_words_of_the_saved_key_and_writes_nothing() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "phrase-first").await;
    let before = disk_of(&a);

    assert_eq!(words_of(&a).await, Ok(words_of_the_saved_key(&a)));

    assert_eq!(disk_of(&a), before);
}

#[tokio::test]
async fn asking_for_the_words_does_not_create_the_vault_folder_again() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "phrase-no-folder").await;
    std::fs::remove_dir_all(&a.vault).unwrap();

    assert_eq!(words_of(&a).await, Ok(words_of_the_saved_key(&a)));

    assert!(!a.vault.exists(), "the command only reads");
}

#[tokio::test]
async fn after_a_key_change_the_words_are_those_of_the_new_key() {
    let hub = hub().await;
    let g = rotated_group(&hub, "phrase-new-key").await;
    assert_eq!(words_of(&g.a).await, Ok(g.a_phrase.clone()));
}

#[tokio::test]
async fn a_vault_without_the_arca_mode_gives_no_words() {
    let (a, _) = first_device("phrase-mode-off");
    assert_eq!(words_of(&a).await, Err(PhraseRefusal::NotInArcaMode));
}

#[tokio::test]
async fn a_device_whose_pairing_head_has_not_arrived_gives_no_words() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "phrase-anchor").await;
    anchor_at(&a, 0, &a.engine.arca_head_id().await.unwrap());
    assert_eq!(words_of(&a).await, Err(PhraseRefusal::PairingPending));
}

#[tokio::test]
async fn a_key_another_device_changed_is_not_shown() {
    let hub = hub().await;
    let g = rotated_group(&hub, "phrase-elsewhere").await;
    assert_eq!(words_of(&g.b).await, Err(PhraseRefusal::ChangedElsewhere));
}

#[tokio::test]
async fn a_swap_between_devices_that_stopped_shows_no_words() {
    let hub = hub().await;
    let g = rotated_group(&hub, "phrase-stopped-swap").await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    let blocker = g.b.manifest.with_file_name("sync_secrets.tmp");
    std::fs::create_dir(&blocker).unwrap();
    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await.expect_err("premise: the swap stopped saving the key");
    std::fs::remove_dir(blocker).unwrap();
    assert_eq!(words_of(&g.b).await, Err(PhraseRefusal::ChangedElsewhere));

    // Once the person acknowledged the notice, only the mark of a swap killed half way is left to say the key changed.
    let pending = g.b.engine.arca_pending_epochs().await.unwrap();
    g.b.engine.arca_acknowledge_epochs(&pending).await.unwrap();
    plant_swap_marker(&g.b, &g.b_store, seed).await;

    assert_eq!(words_of(&g.b).await, Err(PhraseRefusal::ChangedElsewhere));
}

#[tokio::test]
async fn a_key_change_of_this_device_that_stopped_shows_no_words_even_once_acknowledged() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "phrase-own-change").await;
    own_change_stopped_half_way(&a, 5).await;
    assert_eq!(words_of(&a).await, Err(PhraseRefusal::ChangeUnfinished));

    let pending = a.engine.arca_pending_epochs().await.unwrap();
    assert!(!pending.is_empty(), "premise: the new epoch is pending");
    a.engine.arca_acknowledge_epochs(&pending).await.unwrap();

    assert_eq!(words_of(&a).await, Err(PhraseRefusal::ChangeUnfinished));
}

#[tokio::test]
async fn a_mark_left_by_a_swap_that_finished_does_not_hide_the_words_even_after_another_change() {
    let hub = hub().await;
    let g = swapped_group(&hub, "phrase-old-mark").await;
    let head = g.a.engine.arca_head_id().await.unwrap();
    // Planted: the removal of the mark failed after the swap.
    plant_swap_marker(&g.b, &g.b_store, head).await;
    assert_eq!(words_of(&g.b).await, Ok(words_of_the_saved_key(&g.b)));

    rotate(&g.b, 20).await.unwrap();

    assert_eq!(words_of(&g.b).await, Ok(words_of_the_saved_key(&g.b)));
}

#[tokio::test]
async fn a_damaged_mark_shows_no_words() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "phrase-damaged-mark").await;
    std::fs::write(swap_marker(&a), "junk").unwrap();
    assert_eq!(words_of(&a).await, Err(PhraseRefusal::MarkUnreadable(swap_marker(&a))));
}

/// A damaged disk is not a key change: nobody is sent to type 24 words that may not exist.
#[tokio::test]
async fn a_manifest_that_cannot_be_read_is_not_told_as_a_key_change() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "phrase-damaged-store").await;
    let store = store_path_for(&a.manifest);
    let manifest = names_under(&store)
        .into_iter()
        .filter(|name| name.starts_with("manifest"))
        .map(|name| store.join(name))
        .find(|path| path.is_file())
        .expect("premise: a local manifest");
    std::fs::write(manifest, "junk").unwrap();

    let refused = words_of(&a).await;

    assert!(matches!(refused, Err(PhraseRefusal::Failed(_))), "{refused:?}");
}

#[tokio::test]
async fn the_words_are_not_read_while_another_process_is_syncing_and_the_wait_is_short() {
    let hub = hub().await;
    let (a, _) = synced_device(&hub, "phrase-busy").await;
    let _held = SyncLock::acquire(&lock_path_for(&a.manifest)).await.unwrap();

    let started = std::time::Instant::now();
    let refused = words_of(&a).await;

    assert!(matches!(&refused, Err(PhraseRefusal::Failed(why)) if why.contains("still syncing")), "{refused:?}");
    assert!(started.elapsed() >= Duration::from_secs(4) && started.elapsed() < Duration::from_secs(60), "{:?}", started.elapsed());
}

// ---- the ordinary cycle and a manifest without its parents (P218) ----

/// `rotated_group` with B already on the new key and one cycle run.
async fn swapped_group(hub: &Hub, name: &str) -> Group {
    let g = rotated_group(hub, name).await;
    let (key, epoch, seed) = handed_over(&g.a).await;
    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 8).await.unwrap();
    g.b.engine.arca_sync(&g.b_store, 9).await.unwrap();
    g
}

/// A adds `gone.md` and B receives it; then A removes it and writes two more notes, which B has not seen. Returns those four manifests.
async fn a_removal_b_has_not_seen(g: &Group) -> [ObjectId; 4] {
    write(&g.a, "gone.md", "to be removed");
    g.a.engine.arca_sync(&g.a_store, 11).await.unwrap();
    let added = g.a.engine.arca_head_id().await.unwrap();
    g.b.engine.arca_sync(&g.b_store, 12).await.unwrap();
    assert!(files(&g.b.vault).contains_key("gone.md"), "premise: B received the note before it was removed");
    std::fs::remove_file(g.a.vault.join("gone.md")).unwrap();
    g.a.engine.arca_sync(&g.a_store, 13).await.unwrap();
    let removed = g.a.engine.arca_head_id().await.unwrap();
    write(&g.a, "later.md", "later");
    g.a.engine.arca_sync(&g.a_store, 14).await.unwrap();
    let later = g.a.engine.arca_head_id().await.unwrap();
    write(&g.a, "fourth.md", "fourth");
    g.a.engine.arca_sync(&g.a_store, 15).await.unwrap();
    let fourth = g.a.engine.arca_head_id().await.unwrap();
    assert!(added != removed && removed != later && later != fourth, "premise: four different manifests");
    [added, removed, later, fourth]
}

/// Takes the manifest off the hub's disk and returns its bytes. A device that holds it puts it back with its next push.
fn hide(hub: &Hub, id: &ObjectId) -> Vec<u8> {
    let path = hub_manifest_file(hub, id);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    bytes
}

fn replica(device: &Device) -> DiskStore {
    DiskStore::open(store_path_for(&device.manifest)).unwrap()
}

/// Puts one manifest of the hub straight into B's replica, as a cycle stopped between the pull and the cleanup would leave it.
async fn left_in_bs_replica(g: &Group, id: &ObjectId) {
    let bytes = g.b_store.get(id).await.unwrap().expect("premise: the hub holds it");
    replica(&g.b).put(id, &bytes).await.unwrap();
}

async fn rotate(device: &Device, now_ms: u64) -> Result<(), String> {
    let rotation = PendingRotation::generate().unwrap();
    let phrase = rotation.phrase().unwrap();
    let words: Vec<&str> = phrase.words().collect();
    let typed: Vec<&str> = rotation.positions().iter().map(|position| words[position - 1]).collect();
    rotation.confirm(&typed, true, &device.engine, now_ms).await.map(|_| ()).map_err(|error| format!("{error:?}"))
}

#[tokio::test]
async fn a_cycle_leaves_out_what_a_hidden_manifest_holds_up_and_syncs_the_rest() {
    let hub = hub().await;
    let g = swapped_group(&hub, "cycle-gap").await;
    let [added, removed, later, fourth] = a_removal_b_has_not_seen(&g).await;
    hide(&hub, &removed);
    write(&g.b, "local.md", "mine");

    let result = g.b.engine.arca_sync(&g.b_store, 20).await;
    g.a.engine.arca_sync(&g.a_store, 21).await.unwrap();

    let on_a = files(&g.a.vault);
    assert!(!on_a.contains_key("gone.md"), "the removed note must not come back to A: {on_a:?}");
    let why = format!("{:#}", result.expect_err("B is told that the history has parts missing"));
    assert!(why.contains("parts missing"), "{why}");
    assert!(why.contains("may come back"), "the way out it offers is told with its cost: {why}");
    assert!(on_a.contains_key("local.md"), "B's edit reached the hub: {on_a:?}");
    let on_b = files(&g.b.vault);
    assert!(on_b.contains_key("gone.md") && !on_b.contains_key("later.md") && !on_b.contains_key("fourth.md"), "{on_b:?}");
    let store = replica(&g.b);
    assert!(store.has(&added).await.unwrap(), "the whole part stays in the replica");
    assert!(!store.has(&later).await.unwrap() && !store.has(&fourth).await.unwrap(), "the incomplete ones are not kept, descendants included");
}

#[tokio::test]
async fn the_cycle_keeps_refusing_until_the_manifest_is_back_and_then_merges_right() {
    let hub = hub().await;
    let g = swapped_group(&hub, "cycle-gap-repeat").await;
    let [_, removed, _, _] = a_removal_b_has_not_seen(&g).await;
    hide(&hub, &removed);
    g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the first cycle reports the gap");

    write(&g.b, "second.md", "written while the gap lasts");
    let why = format!("{:#}", g.b.engine.arca_sync(&g.b_store, 21).await.expect_err("and so does the second"));
    assert!(why.contains("parts missing"), "{why}");
    g.a.engine.arca_sync(&g.a_store, 22).await.unwrap();
    assert!(files(&g.a.vault).contains_key("second.md"), "an edit made during the gap is still sent: {:?}", files(&g.a.vault));

    // A's push above put the hidden manifest back on the hub.
    g.b.engine.arca_sync(&g.b_store, 23).await.expect("with the history whole, the cycle goes through");
    let on_b = files(&g.b.vault);
    assert!(!on_b.contains_key("gone.md"), "the removal arrives: {on_b:?}");
    assert!(["later.md", "fourth.md", "second.md", "note.md"].iter().all(|name| on_b.contains_key(*name)), "{on_b:?}");
}

#[tokio::test]
async fn an_incomplete_manifest_left_in_the_replica_is_dropped_before_the_cycle_uses_it() {
    let hub = hub().await;
    let g = swapped_group(&hub, "cycle-leftover").await;
    let [_, removed, later, fourth] = a_removal_b_has_not_seen(&g).await;
    left_in_bs_replica(&g, &later).await;
    for id in [&removed, &later, &fourth] {
        hide(&hub, id);
    }

    write(&g.b, "local.md", "mine");

    let why = format!("{:#}", g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("what was left is still incomplete"));

    assert!(why.contains("parts missing"), "{why}");
    assert!(!files(&g.b.vault).contains_key("later.md"), "{:?}", files(&g.b.vault));
    assert!(!replica(&g.b).has(&later).await.unwrap());
    // Had the leftover been counted as a tip, there would be two and no snapshot: the edit would have stayed here.
    g.a.engine.arca_sync(&g.a_store, 21).await.unwrap();
    assert!(files(&g.a.vault).contains_key("local.md"), "{:?}", files(&g.a.vault));
    assert!(!files(&g.a.vault).contains_key("gone.md"), "{:?}", files(&g.a.vault));
}

#[tokio::test]
async fn what_was_set_aside_is_used_once_its_parent_arrives_without_being_downloaded_again() {
    let hub = hub().await;
    let g = swapped_group(&hub, "cycle-aside").await;
    let [_, removed, later, fourth] = a_removal_b_has_not_seen(&g).await;
    let bytes_of_removed = {
        let path = hub_manifest_file(&hub, &removed);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        (path, bytes)
    };
    g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the cycle reports the gap");
    // The hub gets the parent back and no longer has the two that waited: only this device's copy can bring them.
    std::fs::write(&bytes_of_removed.0, bytes_of_removed.1).unwrap();
    hide(&hub, &later);
    hide(&hub, &fourth);

    g.b.engine.arca_sync(&g.b_store, 21).await.expect("the history is whole again");

    let on_b = files(&g.b.vault);
    assert!(on_b.contains_key("later.md") && on_b.contains_key("fourth.md") && !on_b.contains_key("gone.md"), "{on_b:?}");
}

#[tokio::test]
async fn one_manifest_hidden_and_another_damaged_is_told_as_parts_missing() {
    let hub = hub().await;
    let g = swapped_group(&hub, "cycle-gap-mixed").await;
    let [_, removed, _, fourth] = a_removal_b_has_not_seen(&g).await;
    write(&g.a, "fifth.md", "fifth");
    g.a.engine.arca_sync(&g.a_store, 16).await.unwrap();
    std::fs::write(hub_manifest_file(&hub, &removed), b"not what the id says").unwrap();
    hide(&hub, &fourth);

    let why = format!("{:#}", g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the cycle reports it"));

    assert!(why.contains("parts missing"), "{why}");
}

#[tokio::test]
async fn a_damaged_manifest_in_the_replica_does_not_stop_the_acceptance_of_the_logins() {
    let hub = hub().await;
    let g = swapped_group(&hub, "accept-damaged").await;
    let damaged = ObjectId { kind: ObjectKind::Manifest, hash: [0xaau8; 32] };
    std::fs::write(store_path_for(&g.b.manifest).join(damaged.to_string()), b"not what the id says").unwrap();
    assert!(replica(&g.b).list(ObjectKind::Manifest).await.unwrap().contains(&damaged), "premise: the replica lists it");

    g.b.engine.arca_accept_logins().await.expect("as before P218: only the tips are read here");
}

#[tokio::test]
async fn accepting_the_logins_drops_a_leftover_incomplete_manifest_first() {
    let hub = hub().await;
    let g = swapped_group(&hub, "accept-leftover").await;
    let [_, _, later, _] = a_removal_b_has_not_seen(&g).await;
    left_in_bs_replica(&g, &later).await;

    g.b.engine.arca_accept_logins().await.expect("the leftover is not a second version to merge");

    assert!(!replica(&g.b).has(&later).await.unwrap());
}

#[tokio::test]
async fn a_key_change_drops_a_leftover_incomplete_manifest_first() {
    let hub = hub().await;
    let g = swapped_group(&hub, "rotate-leftover").await;
    let [_, _, later, _] = a_removal_b_has_not_seen(&g).await;
    left_in_bs_replica(&g, &later).await;

    rotate(&g.b, 20).await.expect("the leftover does not count as a divergence");

    assert!(!replica(&g.b).has(&later).await.unwrap());
}

#[tokio::test]
async fn after_a_cycle_that_reported_a_gap_the_key_can_still_be_changed() {
    let hub = hub().await;
    let g = swapped_group(&hub, "rotate-after-gap").await;
    let [_, removed, _, _] = a_removal_b_has_not_seen(&g).await;
    hide(&hub, &removed);
    write(&g.b, "local.md", "mine");
    g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the cycle reports the gap");

    rotate(&g.b, 21).await.expect("the way out the text offers works");
}

#[tokio::test]
async fn a_hidden_manifest_that_is_only_damaged_on_the_hub_is_told_as_damage() {
    let hub = hub().await;
    let g = swapped_group(&hub, "cycle-gap-damaged").await;
    let [_, removed, later, _] = a_removal_b_has_not_seen(&g).await;
    std::fs::write(hub_manifest_file(&hub, &removed), b"not what the id says").unwrap();

    let why = format!("{:#}", g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the cycle reports it"));

    assert!(why.contains("damaged or could not be read") && !why.contains("parts missing"), "{why}");
    assert!(why.contains("may come back"), "the way out it offers is told with its cost: {why}");
    assert!(!replica(&g.b).has(&later).await.unwrap());
}

#[tokio::test]
async fn an_ancestor_lost_from_the_local_disk_comes_back_and_nothing_is_dropped() {
    let hub = hub().await;
    let g = swapped_group(&hub, "cycle-local-loss").await;
    let [_, removed, later, fourth] = a_removal_b_has_not_seen(&g).await;
    g.b.engine.arca_sync(&g.b_store, 20).await.unwrap();
    replica(&g.b).delete(&removed).await.unwrap();

    g.b.engine.arca_sync(&g.b_store, 21).await.expect("the pull gives it back");

    let store = replica(&g.b);
    for id in [&removed, &later, &fourth] {
        assert!(store.has(id).await.unwrap(), "{id} is in the replica");
    }
}

/// LIMIT, fixed here as it is (P218): an accepted manifest lost from this disk AND withheld by the hub leaves the older one as a tip
/// with no common ancestor, so the merge is a union and the removed note comes back, with no error. Older than P218.
#[tokio::test]
async fn a_gap_below_what_was_already_accepted_does_not_stop_the_cycle() {
    let hub = hub().await;
    let g = swapped_group(&hub, "cycle-old-gap").await;
    let [_, removed, later, fourth] = a_removal_b_has_not_seen(&g).await;
    g.b.engine.arca_sync(&g.b_store, 20).await.unwrap();
    replica(&g.b).delete(&removed).await.unwrap();
    hide(&hub, &removed);
    write(&g.b, "local.md", "mine");

    g.b.engine.arca_sync(&g.b_store, 21).await.expect("a gap that was accepted before is tolerated");
    g.b.engine.arca_sync(&g.b_store, 22).await.unwrap();

    let store = replica(&g.b);
    assert!(store.has(&later).await.unwrap() && store.has(&fourth).await.unwrap(), "nothing accepted is moved away");
    assert!(files(&g.b.vault).contains_key("gone.md"), "the limit above: {:?}", files(&g.b.vault));
}

#[tokio::test]
async fn a_newer_key_is_told_before_the_gap_and_nothing_is_sent() {
    let hub = hub().await;
    let g = swapped_group(&hub, "cycle-gap-new-key").await;
    let [_, removed, _, _] = a_removal_b_has_not_seen(&g).await;
    rotate(&g.a, 16).await.unwrap();
    g.a.engine.arca_sync(&g.a_store, 17).await.unwrap();
    hide(&hub, &removed);
    write(&g.b, "local.md", "mine");
    let mut before = g.b_store.list(ObjectKind::Manifest).await.unwrap();

    let why = format!("{:#}", g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the cycle stops"));

    // The second half tells the cycle's error from `heads_failure`'s, which opens the same way.
    assert!(why.contains("a newer key is announced for this vault") && why.contains("so this cycle did nothing"), "{why}");
    let mut after = g.b_store.list(ObjectKind::Manifest).await.unwrap();
    before.sort_by_key(|id| id.hash);
    after.sort_by_key(|id| id.hash);
    assert_eq!(after, before, "nothing was sent with the old key");
}

// ---- the conversation between the two devices ----

/// A person at one device: what they type is fixed in advance, and what the flow showed and asked is kept.
#[derive(Default)]
struct Script {
    pick: Option<usize>,
    typed: Option<String>,
    shown: Vec<Shown>,
    asked: Vec<Ask>,
}

impl PairingPrompts for Script {
    async fn wait(&mut self, pause: Duration) -> Wait {
        tokio::time::sleep(pause).await;
        Wait::Continue
    }
    fn show(&mut self, shown: Shown) {
        self.shown.push(shown);
    }
    async fn choose_offer(&mut self, _offers: &[PendingOffer]) -> Option<usize> {
        self.pick
    }
    async fn ask(&mut self, ask: Ask) -> Option<String> {
        self.asked.push(ask);
        self.typed.clone()
    }
}

const POLL: Duration = Duration::from_millis(20);
const WAIT: Duration = Duration::from_secs(5);

async fn wait_for_the_offer(access: &HubAccess) -> PendingOffer {
    for _ in 0..250 {
        if let Some(offer) = list_offers(access).await.unwrap().into_iter().next() {
            return offer;
        }
        tokio::time::sleep(POLL).await;
    }
    panic!("the stranded device never published its offer");
}

/// Both sides at once: `a` hands over (the person types B's code on it), `b` swaps with `typed_on_b`. Returns what each side ended
/// with and what A's screen showed.
async fn swap_through_the_pairing(a: &Device, a_access: &HubAccess, b: &Device, b_id: &str, b_access: &HubAccess, b_store: &HubStore, typed_on_b: String) -> (Result<(), KeySwapError>, Result<(), KeySwapError>, Script) {
    let a_side = async {
        let offer = wait_for_the_offer(a_access).await;
        let mut script = Script { pick: Some(0), typed: Some(offer.code().to_uppercase()), ..Script::default() };
        let result = run_grant_replacing(a_access, &a.engine, &mut script).await;
        (result, script)
    };
    let mut b_script = Script { typed: Some(typed_on_b), ..Script::default() };
    let b_side = run_replace_key(b_access, b_store, b_id, &b.engine, &mut b_script, POLL, WAIT, 8);
    let (b_result, (a_result, a_script)) = tokio::join!(b_side, a_side);
    (b_result, a_result, a_script)
}

#[tokio::test]
async fn the_person_types_the_fingerprint_and_the_head_code_and_the_key_is_swapped() {
    let hub = hub().await;
    let g = rotated_group(&hub, "flow-ok").await;
    let (key, epoch, head) = handed_over(&g.a).await;
    let shown = format!("{} {}", key_fingerprint(&key), head_code(&head));
    // typed in another spelling: upper case, spaces instead of dashes
    let typed = shown.to_uppercase().replace('-', " ");

    let (b_result, a_result, a_script) = swap_through_the_pairing(&g.a, &g.a_access, &g.b, &g.b_id, &g.b_access, &g.b_store, typed).await;

    a_result.expect("A handed the key over");
    b_result.expect("B swapped");
    assert_eq!(a_script.shown, vec![Shown::KeyFingerprint(shown)], "A shows the fingerprint and the head code in one text");
    let secrets = secrets_of(&g.b);
    assert_eq!((secrets.vault_key, secrets.key_epoch), (key, epoch));
    g.b.engine.arca_sync(&g.b_store, 9).await.expect("a cycle on the new key goes through");
}

#[tokio::test]
async fn a_wrong_head_code_stops_the_swap_and_writes_nothing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "flow-bad-head").await;
    let before = disk_of(&g.b);
    let (key, _, _) = handed_over(&g.a).await;
    let typed = format!("{} 0000-0000-0000-0000-0000-0000-0000-0000", key_fingerprint(&key));

    let (b_result, _, _) = swap_through_the_pairing(&g.a, &g.a_access, &g.b, &g.b_id, &g.b_access, &g.b_store, typed).await;

    assert!(matches!(b_result, Err(KeySwapError::HashMismatch)), "{b_result:?}");
    assert_eq!(disk_of(&g.b), before);
}

#[tokio::test]
async fn a_wrong_fingerprint_stops_the_swap_and_writes_nothing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "flow-bad-fp").await;
    let before = disk_of(&g.b);
    let (_, _, head) = handed_over(&g.a).await;
    let typed = format!("0000-0000-0000-0000 {}", head_code(&head));

    let (b_result, _, _) = swap_through_the_pairing(&g.a, &g.a_access, &g.b, &g.b_id, &g.b_access, &g.b_store, typed).await;

    assert!(matches!(b_result, Err(KeySwapError::Pairing(PairingError::FingerprintMismatch))), "{b_result:?}");
    assert_eq!(disk_of(&g.b), before);
}

#[tokio::test]
async fn a_key_that_opens_none_of_the_hubs_manifests_is_refused_and_writes_nothing() {
    let hub = hub().await;
    let g = rotated_group(&hub, "flow-foreign-key").await;
    let before = disk_of(&g.b);
    // another group's device: its key opens nothing this hub holds
    let (stranger, _) = first_device("flow-foreign-key-s");
    write(&stranger, "x.md", "x");
    stranger.engine.arca_enable(false, 1).await.unwrap();
    let (stranger_access, _) = hub.pair("dev-flow-foreign-key-s");
    let (key, _, head) = handed_over(&stranger).await;
    let typed = format!("{} {}", key_fingerprint(&key), head_code(&head));

    let (b_result, _, _) = swap_through_the_pairing(&stranger, &stranger_access, &g.b, &g.b_id, &g.b_access, &g.b_store, typed).await;

    assert!(matches!(b_result, Err(KeySwapError::Pairing(PairingError::Adopt(_)))), "{b_result:?}");
    assert_eq!(disk_of(&g.b), before);
}

#[tokio::test]
async fn the_stranded_device_is_checked_before_any_offer_is_published() {
    let hub = hub().await;
    let (watcher, _) = hub.pair("dev-flow-watcher");
    let mut script = Script::default();

    // mode off
    let (off, _) = first_device("flow-off");
    let (off_access, off_store) = hub.pair("dev-flow-off");
    let result = run_replace_key(&off_access, &off_store, "dev-flow-off", &off.engine, &mut script, POLL, WAIT, 8).await;
    assert!(matches!(result, Err(KeySwapError::NotInArcaMode)), "{result:?}");
    assert!(list_offers(&watcher).await.unwrap().is_empty(), "no offer was published");

    // mode on, nothing newer
    let (healthy, _) = synced_device(&hub, "flow-healthy").await;
    let (healthy_access, healthy_store) = hub.pair("dev-flow-healthy-2");
    let result = run_replace_key(&healthy_access, &healthy_store, "dev-flow-healthy-2", &healthy.engine, &mut script, POLL, WAIT, 8).await;
    assert!(matches!(result, Err(KeySwapError::NothingNewer)), "{result:?}");
    assert!(list_offers(&watcher).await.unwrap().is_empty(), "no offer was published");

    // no key at all: the ordinary pairing is the way for this one
    let new = device("flow-new");
    let (new_access, new_store) = hub.pair("dev-flow-new");
    let result = run_replace_key(&new_access, &new_store, "dev-flow-new", &new.engine, &mut script, POLL, WAIT, 8).await;
    assert!(matches!(result, Err(KeySwapError::NotInArcaMode)), "{result:?}");
    assert!(!new.engine.is_initialized());
    assert!(list_offers(&watcher).await.unwrap().is_empty(), "no offer was published");
}

/// Two tips that both descend from the manifest `a` accepted, with `x_files` and `y_files` paths of their own (`x/00000`, `y/00000`),
/// every entry citing the blob of `note.md` (the merge only asks the store whether each cited blob is there). Made by hand and put
/// in the local store, as a peer's would be after the pull. Returns the size of the larger sealed tip and the ids of the two tips.
async fn put_two_sibling_tips(a: &Device, key: [u8; 32], x_files: usize, y_files: usize) -> (usize, Vec<ObjectId>) {
    let keys = EpochKeys::derive(&VaultKey::from_bytes(key), 0);
    let mut heads = arca_view(a, key).heads().await.unwrap();
    assert_eq!(heads.tips.len(), 1, "the device starts from one accepted manifest");
    let accepted = heads.tips.remove(0);
    let store = DiskStore::open(store_path_for(&a.manifest)).unwrap();
    // wide enough for the largest index, so the paths stay in strict order whatever `MAX_FILES` becomes
    let width = MAX_FILES.to_string().len();
    let (mut largest, mut ids) = (0, Vec::new());
    for (device, prefix, count) in [("peer-x", "x", x_files), ("peer-y", "y", y_files)] {
        let mut tip = accepted.manifest.clone();
        tip.base_version = Some(Hash32(accepted.id.hash));
        tip.counter = accepted.manifest.counter + 1;
        tip.device = device.to_string();
        tip.created_at = 3;
        tip.files = (0..count)
            .map(|i| {
                let mut entry = accepted.manifest.files[0].clone();
                entry.path = format!("{prefix}/{i:0width$}");
                entry
            })
            .collect();
        let sealed = tip.seal(&keys).unwrap();
        largest = largest.max(sealed.bytes.len());
        store.put(&sealed.id, &sealed.bytes).await.unwrap();
        ids.push(sealed.id);
    }
    (largest, ids)
}

/// The wiring of the merge in the cycle (`arca_sync.rs`, the `map_err` of `merge_with_losers`): two tips that each fit but together
/// have one file over `MAX_FILES`. The arca reports this as `InvalidManifest("too many files")`, not as the merge's own error, and
/// the cycle has to show the merge text, not the generic one with the arca's sentence twice. The unit tests of `merge_failure` prove
/// the swap on the error `validate()` returns; this proves the cycle sends the merge's error through it. The other points that
/// seal a manifest (the snapshot, the first manifest, the new epoch) also go through `engine_failure` and are not covered here.
/// Characterization: the swap is already on `main` (#501), so there is no red round; the proof is the mutations (the wiring of the
/// merge in the cycle is caught only here). Cost, measured in CI: about 30 s of wall time for the whole test (the arca opens ~9 MB
/// manifests several times, in debug).
#[tokio::test]
async fn a_cycle_whose_merge_goes_over_the_file_count_says_the_merge_text_and_sends_nothing() {
    let hub = hub().await;
    let (a, key) = synced_device(&hub, "a-count").await;
    // one file over the ceiling, whatever its parity
    let (x_files, y_files) = (MAX_FILES - MAX_FILES / 2 + 1, MAX_FILES / 2);
    assert_eq!(x_files + y_files, MAX_FILES + 1, "the two tips together have one file over the ceiling");
    let (largest, tips) = put_two_sibling_tips(&a, key, x_files, y_files).await;
    // Premises: two tips to merge, and what overflows is the COUNT (the merge text is the same for bytes). The arca checks the count
    // before the bytes today; the size premise keeps the test honest if a new arca reorders them: each sealed tip is far below the
    // ceiling, even doubled.
    assert_eq!(arca_view(&a, key).heads().await.unwrap().tips.len(), 2, "two tips are waiting to be merged");
    assert!(2 * largest < MAX_MANIFEST_JSON_BYTES, "the merge is under the size ceiling, so only the count can overflow: {largest}");
    let before = files(&a.vault);
    assert_eq!(before.len(), 1, "{before:?}");

    let error = a.engine.arca_sync(&hub.store("dev-a-count"), 10).await.expect_err("the merge cannot be written");

    assert_eq!(
        format!("{error:#}"),
        "merging, and keeping the losers of config and secret conflicts: two versions in the store list, together, more files (or longer \
         paths) than one manifest can hold, so they could not be merged; this cycle sent nothing and this step applied nothing. If another device \
         is still syncing, removing files on it can let a later cycle merge its newer version (if the two devices never merged before, \
         removing a file the other device also has with the same content does not help); if every device shows this, none can publish \
         a smaller version and it does not clear by itself."
    );
    assert_eq!(files(&a.vault), before, "nothing was applied to the vault");
    assert_eq!(arca_view(&a, key).heads().await.unwrap().tips.len(), 2, "no merge manifest was stored: the two tips are still there");
    // "sent nothing" is what the text tells the person: the hub has neither tip (only the manifest `a` pushed before)
    let on_the_hub = hub.store("dev-a-count");
    for tip in &tips {
        assert!(!on_the_hub.has(tip).await.unwrap(), "the cycle failed before the push, so the hub has no tip of the merge");
    }
}

// ---- the version confirmed at pairing (P215, T15) ----

struct Anchored {
    a: Device,
    a_access: HubAccess,
    a_store: HubStore,
    b: Device,
    b_access: HubAccess,
    b_store: HubStore,
    /// A's version that removed `gone.md`: the parent of `anchor`.
    removed: ObjectId,
    /// A's head, which B was given at pairing.
    anchor: ObjectId,
}

fn anchor_at(device: &Device, key_epoch: u32, id: &ObjectId) {
    DeviceState { key_epoch, last_accepted: Hash32(id.hash) }.save(&anchor_path_for(&device.manifest)).unwrap();
}

/// A's history is one version with `gone.md`, one that removed it and one more; B has the key, the mode on and no cycle yet, with A's
/// head as the pairing anchors it.
async fn anchored(hub: &Hub, name: &str) -> Anchored {
    let (a, key) = first_device(&format!("{name}-a"));
    write(&a, "note.md", "hello");
    write(&a, "gone.md", "to be removed");
    a.engine.arca_enable(false, 1).await.unwrap();
    let (a_access, a_store) = hub.pair(&format!("dev-{name}-a"));
    a.engine.arca_sync(&a_store, 2).await.unwrap();
    let old = a.engine.arca_head_id().await.unwrap();
    std::fs::remove_file(a.vault.join("gone.md")).unwrap();
    a.engine.arca_sync(&a_store, 3).await.unwrap();
    let removed = a.engine.arca_head_id().await.unwrap();
    write(&a, "later.md", "later");
    a.engine.arca_sync(&a_store, 4).await.unwrap();
    let anchor = a.engine.arca_head_id().await.unwrap();
    assert!(old != removed && removed != anchor, "premise: three different manifests");

    let b = paired_device(&format!("{name}-b"), key);
    b.engine.arca_enable(false, 5).await.unwrap();
    let (b_access, b_store) = hub.pair(&format!("dev-{name}-b"));
    anchor_at(&b, 0, &anchor);
    Anchored { a, a_access, a_store, b, b_access, b_store, removed, anchor }
}

async fn on_the_hub(store: &HubStore) -> Vec<ObjectId> {
    let mut ids = store.list(ObjectKind::Manifest).await.unwrap();
    ids.sort_by_key(|id| id.hash);
    ids
}

/// The cycle of an anchored device that must stop on the anchor: nothing of the group reaches the vault or leaves this device, and the
/// anchor stays.
async fn held_back(g: &Anchored) -> AnchorError {
    let before = on_the_hub(&g.b_store).await;
    let error = g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the cycle stops on the anchor");
    let why = *error.downcast_ref::<AnchorError>().unwrap_or_else(|| panic!("not the anchor's error: {error:#}"));
    assert_eq!(files(&g.b.vault), BTreeMap::new(), "nothing of the group was applied");
    assert_eq!(on_the_hub(&g.b_store).await, before, "nothing was published");
    assert!(anchor_path_for(&g.b.manifest).exists(), "the anchor stays");
    why
}

#[tokio::test]
async fn an_anchored_device_does_not_take_an_old_version_of_the_vault() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-old").await;
    hide(&hub, &g.removed);
    hide(&hub, &g.anchor);

    assert_eq!(held_back(&g).await, AnchorError::VersionMissing);

    g.a.engine.arca_sync(&g.a_store, 21).await.expect("A puts back what the hub lost");
    g.b.engine.arca_sync(&g.b_store, 22).await.expect("the anchored version is here now");
    let on_b = files(&g.b.vault);
    assert!(on_b.contains_key("later.md") && !on_b.contains_key("gone.md"), "{on_b:?}");
    assert!(!anchor_path_for(&g.b.manifest).exists(), "checked once");
}

#[tokio::test]
async fn an_anchored_device_whose_hub_shows_the_history_syncs_and_drops_the_anchor() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-ok").await;

    g.b.engine.arca_sync(&g.b_store, 20).await.unwrap();

    let on_b = files(&g.b.vault);
    assert!(on_b.contains_key("later.md") && !on_b.contains_key("gone.md"), "{on_b:?}");
    assert!(!anchor_path_for(&g.b.manifest).exists());
    g.b.engine.arca_head_id().await.expect("nothing is pending any more");
}

#[tokio::test]
async fn a_gap_under_the_anchored_version_is_told_as_parts_missing() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-gap").await;
    hide(&hub, &g.removed);

    assert_eq!(held_back(&g).await, AnchorError::PartsMissing);
}

#[tokio::test]
async fn a_damaged_version_under_the_anchor_is_told_as_damaged() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-damaged").await;
    std::fs::write(hub_manifest_file(&hub, &g.removed), b"not what the id says").unwrap();

    assert_eq!(held_back(&g).await, AnchorError::Damaged);
}

#[tokio::test]
async fn a_cycle_held_by_the_anchor_does_not_block_an_edit_made_before_the_next_one() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-edit").await;
    hide(&hub, &g.removed);
    hide(&hub, &g.anchor);
    assert_eq!(held_back(&g).await, AnchorError::VersionMissing);

    write(&g.b, "note.md", "mine");
    g.a.engine.arca_sync(&g.a_store, 21).await.unwrap();
    g.b.engine.arca_sync(&g.b_store, 22).await.expect("the edit is part of this device's history, so the merge can apply");

    let on_b = files(&g.b.vault);
    assert!(on_b.contains_key("later.md") && !on_b.contains_key("gone.md"), "{on_b:?}");
    assert!(on_b.values().any(|contents| contents == "mine"), "the edit is kept, in place or as the loser of a conflict: {on_b:?}");
}

#[tokio::test]
async fn a_hub_outage_between_two_held_cycles_does_not_strand_an_edit() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-outage").await;
    hide(&hub, &g.removed);
    hide(&hub, &g.anchor);
    assert_eq!(held_back(&g).await, AnchorError::VersionMissing);
    let nowhere = HubStore::new("http://127.0.0.1:1", "no-such-token").unwrap();
    g.b.engine.arca_sync(&nowhere, 21).await.expect_err("premise: the hub is out of reach");

    write(&g.b, "note.md", "mine");
    g.a.engine.arca_sync(&g.a_store, 22).await.unwrap();
    g.b.engine.arca_sync(&g.b_store, 23).await.expect("the edit was taken in before the pull");

    assert!(files(&g.b.vault).values().any(|contents| contents == "mine"));
}

#[tokio::test]
async fn a_held_cycle_keeps_the_manifest_this_device_accepted() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-accepted").await;
    hide(&hub, &g.removed);
    hide(&hub, &g.anchor);
    assert_eq!(held_back(&g).await, AnchorError::VersionMissing);
    let folder = folder_path_for(&g.b.manifest);
    let before = std::fs::read_to_string(&folder).unwrap();
    write(&g.b, "local.md", "mine");
    g.b.engine.arca_sync(&g.b_store, 21).await.expect_err("still held");
    // As a stop between the snapshot and the folder pointer leaves it: the state names the new manifest, the pointer the old one.
    assert_ne!(std::fs::read_to_string(&folder).unwrap(), before, "premise: the held cycle took a snapshot");
    std::fs::write(&folder, before).unwrap();
    g.b.engine.arca_sync(&g.b_store, 22).await.expect_err("still held");

    g.a.engine.arca_sync(&g.a_store, 23).await.unwrap();
    g.b.engine.arca_sync(&g.b_store, 24).await.expect("the hub shows the anchored version now");

    let on_b = files(&g.b.vault);
    assert!(on_b.contains_key("later.md") && on_b.contains_key("local.md") && !on_b.contains_key("gone.md"), "{on_b:?}");
}

#[tokio::test]
async fn a_checked_anchor_is_the_state_before_anything_is_merged() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-seeded").await;
    // The cycle stops between the check and the merge: a file where the folder of the conflict copies goes.
    std::fs::write(g.b.manifest.with_file_name("arca-conflicts"), b"in the way").unwrap();

    g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("premise: the cycle stops before the merge");

    assert!(!anchor_path_for(&g.b.manifest).exists(), "premise: the anchor was checked");
    let state = DeviceState::load(&state_path_for(&g.b.manifest)).unwrap().unwrap();
    assert_eq!(state.last_accepted, Hash32(g.anchor.hash));
}

#[tokio::test]
async fn a_gap_above_the_anchored_version_takes_the_anchor_and_syncs_the_rest() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-above").await;
    write(&g.a, "next.md", "next");
    g.a.engine.arca_sync(&g.a_store, 11).await.unwrap();
    let next = g.a.engine.arca_head_id().await.unwrap();
    write(&g.a, "last.md", "last");
    g.a.engine.arca_sync(&g.a_store, 12).await.unwrap();
    hide(&hub, &next);

    let why = format!("{:#}", g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the gap is told"));

    assert!(why.contains("The incomplete part was left out and the rest was synced"), "{why}");
    let on_b = files(&g.b.vault);
    assert!(on_b.contains_key("later.md") && !on_b.contains_key("gone.md") && !on_b.contains_key("last.md"), "{on_b:?}");
    assert!(!anchor_path_for(&g.b.manifest).exists());
}

#[cfg(unix)]
#[tokio::test]
async fn an_anchor_that_cannot_be_read_right_now_is_not_called_damaged() {
    use std::os::unix::fs::PermissionsExt;
    let hub = hub().await;
    let g = anchored(&hub, "anchor-unreadable").await;
    let path = anchor_path_for(&g.b.manifest);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(std::fs::read(&path).is_err(), "premise: not run as root");

    let error = g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the cycle stops");

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(error.downcast_ref::<AnchorError>(), None, "{error:#}");
    assert!(files(&g.b.vault).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn an_anchor_record_that_cannot_be_trusted_stops_the_cycle() {
    let mut wrong: Vec<String> = Vec::new();
    for case in ["not json", "a link", "of a newer key", "a folder"] {
        let hub = hub().await;
        let g = anchored(&hub, "anchor-broken").await;
        let path = anchor_path_for(&g.b.manifest);
        match case {
            "not json" => std::fs::write(&path, b"{").unwrap(),
            "a link" => {
                let elsewhere = path.with_file_name("elsewhere.json");
                std::fs::rename(&path, &elsewhere).unwrap();
                std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
            }
            "of a newer key" => anchor_at(&g.b, 1, &g.anchor),
            _ => {
                std::fs::remove_file(&path).unwrap();
                std::fs::create_dir(&path).unwrap();
            }
        }
        let before = on_the_hub(&g.b_store).await;
        let result = g.b.engine.arca_sync(&g.b_store, 20).await;
        match result {
            Err(error) if error.downcast_ref::<AnchorError>() == Some(&AnchorError::BrokenRecord) => {}
            other => wrong.push(format!("{case}: {other:?}")),
        }
        if !files(&g.b.vault).is_empty() || on_the_hub(&g.b_store).await != before {
            wrong.push(format!("{case}: something was applied or published"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Runs the hub pairing from `g.a` to an arbitrary device `b`, with A's accepted head code as the text the person types.
async fn pair_again(g: &Anchored, b: &Device, b_access: &HubAccess, b_id: &str) -> Result<(), FlowError> {
    let key = g.a.engine.export_vault_key().unwrap();
    let typed = format!("{} {}", key_fingerprint(&key), head_code(&g.anchor));
    let mut b_script = Script { typed: Some(typed), ..Script::default() };
    let b_future = run_offer(b_access, b_id, &b.engine, &mut b_script, POLL, WAIT);
    let a_future = async {
        let offer = wait_for_the_offer(&g.a_access).await;
        let mut script = Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() };
        run_grant(&g.a_access, &g.a.engine, &mut script).await
    };
    let (b_result, a_result) = tokio::join!(b_future, a_future);
    a_result.unwrap();
    b_result
}

fn repair_mark(device: &Device) -> PathBuf {
    device.manifest.with_file_name("arca_repair_pending")
}

/// P215 PR 3: the pairing record is damaged, the error sends the person to pair again, and now pairing again works even
/// though this device already has a key and arca mode; the derived state is cleaned, user data stays and the next cycle syncs.
#[tokio::test]
async fn a_damaged_pairing_record_can_pair_again_cleans_derived_state_and_syncs() {
    for case in ["not json", "a newer epoch", "a folder"] {
        let name = format!("repair-{}", case.replace(' ', "-"));
        let hub = hub().await;
        let g = anchored(&hub, &name).await;
        let anchor_path = anchor_path_for(&g.b.manifest);
        let incomplete = incomplete_path_for(&g.b.manifest);
        std::fs::create_dir_all(&incomplete).unwrap();
        std::fs::write(incomplete.join("waiting.json"), b"x").unwrap();
        std::fs::create_dir_all(swap_dir_for(&g.b.manifest)).unwrap();
        std::fs::write(swap_dir_for(&g.b.manifest).join("left"), b"x").unwrap();
        std::fs::write(swap_mark_path_for(&g.b.manifest), b"mark").unwrap();
        std::fs::write(verify_state_path_for(&g.b.manifest), b"{}").unwrap();
        std::fs::write(state_path_for(&g.b.manifest), b"bad").unwrap();
        std::fs::write(g.b.manifest.with_file_name("arca_state.json.foreign"), b"x").unwrap();
        std::fs::write(g.b.manifest.with_file_name("arca_state.json.seen"), b"x").unwrap();
        let conflicts = conflicts_dir_for(&g.b.manifest);
        std::fs::create_dir_all(&conflicts).unwrap();
        std::fs::write(conflicts.join("keep.md"), "conflict copy").unwrap();
        std::fs::create_dir_all(&g.b.oauth).unwrap();
        std::fs::write(g.b.oauth.join("github.json"), "login").unwrap();
        std::fs::write(g.b.vault.join("keep.md"), "mine").unwrap();
        match case {
            "not json" => std::fs::write(&anchor_path, b"{").unwrap(),
            "a newer epoch" => anchor_at(&g.b, 1, &g.anchor),
            _ => {
                std::fs::remove_file(&anchor_path).unwrap();
                std::fs::create_dir(&anchor_path).unwrap();
            }
        }

        let result = pair_again(&g, &g.b, &g.b_access, &format!("dev-{name}-b")).await;
        assert!(result.is_ok(), "{case}: {result:?}");
        let anchor = DeviceState::load(&anchor_path).unwrap().expect("the pair wrote a new anchor");
        assert_eq!((anchor.key_epoch, anchor.last_accepted.0), (0, g.anchor.hash), "{case}: the new anchor names A's head");
        assert!(!store_path_for(&g.b.manifest).exists(), "{case}: the old store is gone");
        assert!(!incomplete_path_for(&g.b.manifest).exists(), "{case}: the old incomplete dir is gone");
        assert!(!state_path_for(&g.b.manifest).exists(), "{case}: the old state is gone");
        assert!(!g.b.manifest.with_file_name("arca_state.json.foreign").exists(), "{case}: foreign is gone");
        assert!(!g.b.manifest.with_file_name("arca_state.json.seen").exists(), "{case}: seen is gone");
        assert!(!folder_path_for(&g.b.manifest).exists(), "{case}: the folder pointer is gone");
        assert!(!mode_path_for(&g.b.manifest).exists(), "{case}: the mode switch is gone");
        assert!(!swap_mark_path_for(&g.b.manifest).exists(), "{case}: the swap mark is gone");
        assert!(!swap_dir_for(&g.b.manifest).exists(), "{case}: the swap dir is gone");
        assert!(!verify_state_path_for(&g.b.manifest).exists(), "{case}: the verify state is gone");
        assert!(conflicts.join("keep.md").is_file(), "{case}: conflict copies are user data and stay");
        assert!(g.b.oauth.join("github.json").is_file(), "{case}: logins stay");
        assert!(g.b.vault.join("keep.md").is_file(), "{case}: vault files stay");

        g.b.engine.arca_enable(false, 50).await.unwrap();
        g.b.engine.arca_sync(&g.b_store, 51).await.unwrap();
        let on_b = files(&g.b.vault);
        assert!(on_b.contains_key("later.md") && on_b.contains_key("keep.md") && !on_b.contains_key("gone.md"), "{case}: {on_b:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_damaged_pairing_can_be_repaired_when_the_anchor_path_is_a_link() {
    let hub = hub().await;
    let g = anchored(&hub, "repair-link").await;
    let anchor_path = anchor_path_for(&g.b.manifest);
    let elsewhere = g.b.manifest.with_file_name("elsewhere.json");
    std::fs::write(&elsewhere, b"keep this").unwrap();
    std::fs::remove_file(&anchor_path).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &anchor_path).unwrap();

    let result = pair_again(&g, &g.b, &g.b_access, "dev-repair-link-b").await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(std::fs::read(&elsewhere).unwrap(), b"keep this", "the link's target survives");
    assert!(DeviceState::load(&anchor_path).unwrap().is_some(), "a fresh anchor file replaced the link");
}

/// P215 PR 3: cleaning derived state refuses to delete anything that holds the vault, config, secrets, manifest or logins;
/// direct or through a link/ancestor link.
#[cfg(unix)]
#[tokio::test]
async fn a_damaged_pairing_refuses_to_clean_derived_state_that_holds_the_vault() {
    for case in ["direct", "vault link", "ancestor link"] {
        let name = format!("guard-{}", case.replace(' ', "-"));
        let hub = hub().await;
        let g = anchored(&hub, &name).await;
        let base = support::unique_temp_dir(&format!("warden-guard-{}", case.replace(' ', "-")));
        let (vault, manifest, secrets, config) = match case {
            "direct" => {
                let vault = base.join("arca-store").join("notes");
                std::fs::create_dir_all(&vault).unwrap();
                (vault, base.join("sync_manifest.json"), base.join("sync_secrets.json"), base.join("config.toml"))
            }
            "vault link" => {
                let real = base.join("arca-store").join("notes");
                std::fs::create_dir_all(&real).unwrap();
                let link = base.join("vault-link");
                std::os::unix::fs::symlink(&real, &link).unwrap();
                let manifest = base.join("sync_manifest.json");
                (link, manifest.clone(), base.join("sync_secrets.json"), base.join("config.toml"))
            }
            _ => {
                let real = base.join("real");
                std::fs::create_dir_all(real.join("arca-store").join("notes")).unwrap();
                let alias = base.join("alias");
                std::os::unix::fs::symlink(&real, &alias).unwrap();
                let vault = alias.join("arca-store").join("notes");
                let manifest = alias.join("sync_manifest.json");
                (vault, manifest.clone(), alias.join("sync_secrets.json"), alias.join("config.toml"))
            }
        };
        std::fs::write(vault.join("precious.md"), "do not delete").unwrap();
        let mut engine = SyncEngine::new(vault.clone(), config, secrets, manifest.clone());
        engine = engine.with_oauth_dir(base.join("mcp_oauth"));
        engine.init_fresh().unwrap();
        std::fs::write(anchor_path_for(&manifest), b"{").unwrap();
        let b = Device { engine: TestEngine(engine), vault: vault.clone(), manifest: manifest.clone(), oauth: base.join("mcp_oauth") };
        let (b_access, _b_store) = hub.pair(&format!("dev-{name}-b"));
        let result = pair_again(&g, &b, &b_access, &format!("dev-{name}-b")).await;
        let error = format!("{result:?}");
        assert!(result.is_err() && error.contains("which the pairing repair has to remove"), "{case}: the guard itself refuses: {error}");
        assert!(vault.join("precious.md").is_file(), "{case}: the vault was not deleted");
        assert!(!repair_mark(&b).exists(), "{case}: the refusal happens before the repair mark");
    }
}

#[tokio::test]
async fn a_repair_mark_blocks_the_cycle_and_legacy_engines_and_is_cleared_by_a_new_pairing() {
    let hub = hub().await;
    let g = anchored(&hub, "repair-mark").await;
    let mark = repair_mark(&g.b);
    std::fs::write(&mark, b"").unwrap();

    let error = g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the mark blocks the cycle");
    assert_eq!(error.downcast_ref::<AnchorError>(), Some(&AnchorError::BrokenRecord), "{error:#}");

    let error = g.b.engine.arca_accept_logins().await.expect_err("the mark blocks accepting the logins");
    assert!(error.to_string().contains("Pair this device again"), "{error}");
    let mut script = Script::default();
    let error = run_grant(&g.b_access, &g.b.engine, &mut script).await.expect_err("the mark blocks granting");
    assert!(error.to_string().contains("Pair this device again"), "{error}");

    std::fs::remove_file(mode_path_for(&g.b.manifest)).unwrap();
    let error = g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the mark blocks the cycle without the mode switch too");
    assert_eq!(error.downcast_ref::<AnchorError>(), Some(&AnchorError::BrokenRecord), "{error:#}");
    assert!(ensure_off(&g.b.manifest).is_err(), "the legacy sync engines refuse while the mark is there");
    let error = g.b.engine.arca_enable(false, 21).await.expect_err("the mode does not turn on over the mark");
    assert!(error.to_string().contains("Pair this device again"), "{error}");

    let result = pair_again(&g, &g.b, &g.b_access, "dev-repair-mark-b").await;
    assert!(result.is_ok(), "{result:?}");
    assert!(!mark.exists(), "the pair removes the mark last");
    assert!(DeviceState::load(&anchor_path_for(&g.b.manifest)).unwrap().is_some());
}

#[tokio::test]
async fn a_failed_repair_keeps_the_mark_and_can_be_retried() {
    let hub = hub().await;
    let g = anchored(&hub, "repair-fail").await;
    std::fs::write(anchor_path_for(&g.b.manifest), b"{").unwrap();
    let manifest_backup = std::fs::read(&g.b.manifest).unwrap();
    std::fs::remove_file(&g.b.manifest).unwrap();
    std::fs::create_dir(&g.b.manifest).unwrap();

    let result = pair_again(&g, &g.b, &g.b_access, "dev-repair-fail-b").await;
    assert!(result.is_err(), "saving the manifest over a folder fails");
    assert!(repair_mark(&g.b).is_file(), "the repair mark stays after the failure");

    std::fs::remove_dir(&g.b.manifest).unwrap();
    std::fs::write(&g.b.manifest, manifest_backup).unwrap();
    let result = pair_again(&g, &g.b, &g.b_access, "dev-repair-fail-b").await;
    assert!(result.is_ok(), "a retry after fixing the cause works: {result:?}");
    assert!(!repair_mark(&g.b).exists());
    assert!(DeviceState::load(&anchor_path_for(&g.b.manifest)).unwrap().is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn derived_state_that_is_a_link_is_unlinked_and_its_target_survives() {
    let hub = hub().await;
    let g = anchored(&hub, "repair-derived-link").await;
    let outside = g.b.manifest.with_file_name("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("sentinel"), b"keep").unwrap();
    let target_file = outside.join("target.json");
    std::fs::write(&target_file, b"keep").unwrap();
    let store = store_path_for(&g.b.manifest);
    std::fs::remove_dir_all(&store).unwrap();
    std::os::unix::fs::symlink(&outside, &store).unwrap();
    let state = state_path_for(&g.b.manifest);
    let _ = std::fs::remove_file(&state);
    std::os::unix::fs::symlink(&target_file, &state).unwrap();
    let folder = folder_path_for(&g.b.manifest);
    let _ = std::fs::remove_file(&folder);
    std::os::unix::fs::symlink(&target_file, &folder).unwrap();
    std::fs::write(anchor_path_for(&g.b.manifest), b"{").unwrap();

    let result = pair_again(&g, &g.b, &g.b_access, "dev-repair-derived-link-b").await;
    assert!(result.is_ok(), "{result:?}");
    assert!(outside.join("sentinel").is_file(), "the link's directory target survives");
    assert!(target_file.is_file(), "the link's file target survives");
    assert!(!store.exists() && !state.exists() && !folder.exists(), "the links themselves are gone");
}

#[tokio::test]
async fn a_non_empty_anchor_folder_is_refused_and_keeps_its_contents() {
    let hub = hub().await;
    let g = anchored(&hub, "repair-anchor-non-empty").await;
    let anchor_path = anchor_path_for(&g.b.manifest);
    std::fs::remove_file(&anchor_path).unwrap();
    std::fs::create_dir(&anchor_path).unwrap();
    std::fs::write(anchor_path.join("keep.md"), b"mine").unwrap();

    let result = pair_again(&g, &g.b, &g.b_access, "dev-repair-anchor-non-empty-b").await;

    let message = result.expect_err("a non-empty anchor folder is refused").to_string().to_lowercase();
    assert!(message.contains("directory not empty"), "{message}");
    assert_eq!(std::fs::read(anchor_path.join("keep.md")).unwrap(), b"mine", "the non-empty folder is not touched");
    assert!(!repair_mark(&g.b).exists(), "the refusal happens before the repair mark");
}

#[tokio::test]
async fn a_repair_mark_wins_over_corrupt_secrets_in_the_cycle() {
    let hub = hub().await;
    let g = anchored(&hub, "repair-mark-secrets").await;
    std::fs::write(repair_mark(&g.b), b"").unwrap();
    std::fs::write(g.b.manifest.with_file_name("sync_secrets.json"), b"{").unwrap();

    let error = g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the mark stops the cycle before reading secrets");
    assert_eq!(error.downcast_ref::<AnchorError>(), Some(&AnchorError::BrokenRecord), "{error:#}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_damaged_pairing_refuses_to_clean_derived_state_that_holds_other_protected_files() {
    for case in ["vault in incomplete", "vault link in incomplete", "config in store", "secrets in incomplete", "oauth in store"] {
        let name = format!("guard2-{}", case.replace(' ', "-"));
        let hub = hub().await;
        let g = anchored(&hub, &name).await;
        let base = support::unique_temp_dir(&format!("warden-guard2-{}", case.replace(' ', "-")));
        std::fs::create_dir_all(base.join("vault")).unwrap();
        std::fs::write(base.join("vault/note.md"), "mine").unwrap();
        let manifest = base.join("sync_manifest.json");
        let (vault, config, secrets, oauth) = match case {
            "vault in incomplete" => {
                let vault = base.join("arca-incomplete").join("notes");
                std::fs::create_dir_all(&vault).unwrap();
                std::fs::write(vault.join("precious.md"), "do not delete").unwrap();
                (vault, base.join("config.toml"), base.join("sync_secrets.json"), base.join("mcp_oauth"))
            }
            "vault link in incomplete" => {
                let real = base.join("arca-incomplete").join("notes");
                std::fs::create_dir_all(&real).unwrap();
                std::fs::write(real.join("precious.md"), "do not delete").unwrap();
                let link = base.join("vault-link");
                std::os::unix::fs::symlink(&real, &link).unwrap();
                (link, base.join("config.toml"), base.join("sync_secrets.json"), base.join("mcp_oauth"))
            }
            "config in store" => {
                std::fs::create_dir_all(base.join("arca-store")).unwrap();
                (base.join("vault"), base.join("arca-store/config.toml"), base.join("sync_secrets.json"), base.join("mcp_oauth"))
            }
            "secrets in incomplete" => {
                (base.join("vault"), base.join("config.toml"), base.join("arca-incomplete/sync_secrets.json"), base.join("mcp_oauth"))
            }
            _ => {
                (base.join("vault"), base.join("config.toml"), base.join("sync_secrets.json"), base.join("arca-store/mcp_oauth"))
            }
        };
        let mut engine = SyncEngine::new(vault.clone(), config.clone(), secrets.clone(), manifest.clone()).with_oauth_dir(oauth.clone());
        engine.init_fresh().unwrap();
        std::fs::write(anchor_path_for(&manifest), b"{").unwrap();
        let b = Device { engine: TestEngine(engine), vault: vault.clone(), manifest: manifest.clone(), oauth: oauth.clone() };
        let (b_access, _b_store) = hub.pair(&format!("dev-{name}-b"));
        let result = pair_again(&g, &b, &b_access, &format!("dev-{name}-b")).await;
        let error = format!("{result:?}");
        assert!(result.is_err() && error.contains("which the pairing repair has to remove"), "{case}: {error}");
        assert!(std::fs::metadata(&secrets).is_ok(), "{case}: the secrets were not deleted");
        assert!(std::fs::metadata(&manifest).is_ok(), "{case}: the manifest was not deleted");
        if case.contains("incomplete") && case.contains("vault") {
            let note = if case.contains("link") { base.join("arca-incomplete/notes/precious.md") } else { vault.join("precious.md") };
            assert_eq!(std::fs::read_to_string(note).unwrap(), "do not delete", "{case}: the vault was not deleted");
        }
        if case == "config in store" {
            assert!(base.join("arca-store").is_dir(), "the store holding the config was not deleted");
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_damaged_pairing_refuses_to_clean_derived_state_that_holds_a_linked_manifest() {
    let hub = hub().await;
    let g = anchored(&hub, "guard-manifest-link").await;
    let base = support::unique_temp_dir("warden-guard-manifest-link");
    std::fs::create_dir_all(base.join("vault")).unwrap();
    std::fs::write(base.join("vault/note.md"), "mine").unwrap();
    std::fs::create_dir_all(base.join("arca-store")).unwrap();
    std::fs::write(base.join("arca-store/real_manifest.json"), b"keep").unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = SyncEngine::new(base.join("vault"), base.join("config.toml"), base.join("sync_secrets.json"), manifest.clone());
    engine.init_fresh().unwrap();
    std::fs::remove_file(&manifest).unwrap();
    std::os::unix::fs::symlink(base.join("arca-store/real_manifest.json"), &manifest).unwrap();
    std::fs::write(anchor_path_for(&manifest), b"{").unwrap();
    let b = Device { engine: TestEngine(engine), vault: base.join("vault"), manifest: manifest.clone(), oauth: base.join("mcp_oauth") };
    let (b_access, _b_store) = hub.pair("dev-guard-manifest-link-b");

    let result = pair_again(&g, &b, &b_access, "dev-guard-manifest-link-b").await;

    let error = format!("{result:?}");
    assert!(result.is_err() && error.contains("which the pairing repair has to remove"), "{error}");
    assert_eq!(std::fs::read(base.join("arca-store/real_manifest.json")).unwrap(), b"keep", "the manifest target survives");
    assert!(manifest.is_symlink(), "the manifest link was not removed");
}

#[tokio::test]
async fn a_healthy_device_with_a_key_is_still_refused_and_nothing_changes() {
    let hub = hub().await;
    let g = anchored(&hub, "healthy-refuse").await;
    let base = g.b.manifest.parent().unwrap().to_path_buf();
    let before = tree(&base);
    let mut script = Script::default();

    let result = run_offer(&g.b_access, "dev-healthy-refuse-b", &g.b.engine, &mut script, POLL, WAIT).await;

    assert!(matches!(result, Err(FlowError::AlreadyHasKey)), "{result:?}");
    assert_eq!(tree(&base), before, "a refused offer changes no file on the device");
    assert!(list_offers(&g.a_access).await.unwrap().is_empty(), "no offer was published");
}

#[tokio::test]
async fn an_anchor_from_before_a_key_change_is_dropped() {
    let hub = hub().await;
    let g = swapped_group(&hub, "anchor-stale").await;
    anchor_at(&g.b, 0, &ObjectId { kind: ObjectKind::Manifest, hash: [0xaau8; 32] });

    g.b.engine.arca_sync(&g.b_store, 20).await.expect("an anchor of an old key holds nothing back");

    assert!(!anchor_path_for(&g.b.manifest).exists());
}

#[tokio::test]
async fn with_the_anchor_pending_the_key_is_neither_changed_nor_handed_over_and_the_logins_wait() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-pending").await;
    let mut wrong: Vec<String> = Vec::new();
    const SAYS: &str = "has not checked the version from the pairing";

    match g.b.engine.arca_head_id().await {
        Err(KeySwapError::NoKey(why)) if why.contains(SAYS) => {}
        other => wrong.push(format!("head for a key change: {other:?}")),
    }
    match rotate(&g.b, 10).await {
        Err(why) if why.contains(SAYS) => {}
        other => wrong.push(format!("key change: {other:?}")),
    }
    match g.b.engine.arca_accept_logins().await {
        Err(error) if error.downcast_ref::<AnchorError>() == Some(&AnchorError::Pending) => {}
        other => wrong.push(format!("logins: {other:?}")),
    }
    match warden_sync::arca_pairing_flow::run_grant(&g.b_access, &g.b.engine, &mut Script::default()).await {
        Err(error) if error.to_string().contains(SAYS) => {}
        other => wrong.push(format!("pairing: {other:?}")),
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The hub shows the whole history, so the version from the pairing passes: the newer key is told at the first cycle without
/// the resume sentence (that device was just paired; `/arca rotate resume` is refused while the anchor is pending).
#[tokio::test]
async fn a_newer_key_on_a_whole_history_is_told_without_the_resume_at_the_first_cycle() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-rotated-whole").await;
    rotate(&g.a, 10).await.unwrap();
    g.a.engine.arca_sync(&g.a_store, 11).await.unwrap();

    let why = format!("{:#}", g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the key changed"));
    assert!(why.contains("a newer key is announced for this vault") && why.contains("/arca swap offer"), "{why}");
    assert!(!why.contains("/arca rotate resume") && !why.contains("24 words") && !why.contains("Resume an interrupted change"), "no resume at the first cycle: {why}");
    assert!(files(&g.b.vault).is_empty(), "nothing was applied");
    assert!(!anchor_path_for(&g.b.manifest).exists(), "the version from the pairing was checked");

    let (key, epoch, seed) = handed_over(&g.a).await;
    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 21).await.unwrap();
    g.b.engine.arca_sync(&g.b_store, 22).await.expect("the swapped device syncs");
}

#[tokio::test]
async fn a_newer_key_is_told_before_the_anchor_and_the_swap_ends_it() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-rotated").await;
    rotate(&g.a, 10).await.unwrap();
    g.a.engine.arca_sync(&g.a_store, 11).await.unwrap();
    hide(&hub, &g.removed);

    let why = format!("{:#}", g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the key changed"));
    assert!(why.contains("a newer key is announced for this vault") && why.contains("/arca swap offer"), "{why}");
    assert!(!why.contains("/arca rotate resume") && !why.contains("24 words"), "no resume while the anchor is pending: {why}");
    assert!(files(&g.b.vault).is_empty(), "nothing was applied");

    // Second pass: the anchor stays and the newer manifest is now in the local store, so the early heads sees it too.
    let again = format!("{:#}", g.b.engine.arca_sync(&g.b_store, 20).await.expect_err("the key changed again"));
    assert!(again.contains("a newer key is announced for this vault") && again.contains("/arca swap offer"), "{again}");
    assert!(!again.contains("/arca rotate resume") && !again.contains("24 words") && !again.contains("Resume an interrupted change"), "no resume while the anchor is pending: {again}");

    let (key, epoch, seed) = handed_over(&g.a).await;
    g.b.engine.arca_replace_key(&g.b_store, key, epoch, seed, 21).await.unwrap();
    assert!(!anchor_path_for(&g.b.manifest).exists(), "the swap confirmed a head of its own");
    g.b.engine.arca_sync(&g.b_store, 22).await.expect("the swapped device syncs");
}

// ---------- restoring from the 24 words (warden ADR 0007, P225) ----------

use warden_sync::arca_pairing::{restore_precheck, RestoreRefusal, TypedKey};
use warden_sync::arca_sync::is_auth_rejected;

fn phrase_of(key: [u8; 32]) -> String {
    VaultKey::from_bytes(key).to_phrase().unwrap().words().collect::<Vec<_>>().join(" ")
}

/// What `/arca restore` does with the words on a device with nothing, then `/arca on` (no logins) and one cycle.
async fn restore_on(device: &Device, phrase: &str, store: &HubStore, now_ms: u64) -> (u32, bool) {
    restore_precheck(&device.engine).await.expect("a device with nothing");
    let found = TypedKey::from_phrase(phrase).expect("a valid phrase").find(store).await.expect("the words open the vault");
    let shown = (found.epoch(), found.has_newer());
    found.adopt(&device.engine).await.expect("saved");
    device.engine.0.arca_enable(false, now_ms).await.expect("the mode turns on over an empty folder");
    shown
}

#[tokio::test]
async fn a_device_restored_from_the_words_gets_the_files_and_the_hub_loses_nothing() {
    let hub = hub().await;
    let (a, key) = first_device("a-restore");
    write(&a, "note.md", "hello");
    write(&a, "deep/dir/idea.md", "an idea");
    write_login(&a, "github.json", "token");
    a.engine.arca_enable(false, 1).await.unwrap();
    let store_a = hub.store("dev-a");
    a.engine.arca_sync(&store_a, 2).await.unwrap();
    let before = (files(&a.vault), logins(&a));

    let new = device("new-restore");
    let store_new = hub.store("dev-new");
    assert_eq!(restore_on(&new, &phrase_of(key), &store_new, 3).await, (0, false));
    new.engine.arca_sync(&store_new, 4).await.expect("the first cycle of the restored device");
    assert_eq!(files(&new.vault), before.0, "the files come back");

    a.engine.arca_sync(&store_a, 5).await.unwrap();
    assert_eq!((files(&a.vault), logins(&a)), before, "the device that had them loses and changes nothing");
    let tips = arca_view(&new, key).heads().await.unwrap().tips;
    assert_eq!(tips.len(), 1);
    assert_eq!(tips[0].manifest.files.iter().filter(|file| file.class == Class::Secret).count(), 1, "the login stays in the group's history");
}

#[tokio::test]
async fn words_of_the_key_in_use_restore_after_a_key_change() {
    let hub = hub().await;
    let g = rotated_group(&hub, "restore-epoch").await;
    let new = device("restore-epoch-new");
    let store = hub.store("dev-restore-epoch-new");

    assert_eq!(restore_on(&new, &g.a_phrase, &store, 20).await, (1, false));
    new.engine.arca_sync(&store, 21).await.expect("syncs with the key in use");
    assert_eq!(files(&new.vault), files(&g.a.vault));
    assert!(!files(&new.vault).is_empty(), "premise: there was something to bring back");
}

#[tokio::test]
async fn words_from_before_a_key_change_are_told_and_the_cycle_then_asks_for_the_newer_key() {
    let hub = hub().await;
    let g = rotated_group(&hub, "restore-old").await;
    let old_key = g.b.engine.export_vault_key().unwrap();
    let new = device("restore-old-new");
    let store = hub.store("dev-restore-old-new");

    assert_eq!(restore_on(&new, &phrase_of(old_key), &store, 20).await, (0, true));
    let why = format!("{:#}", new.engine.arca_sync(&store, 21).await.expect_err("the key changed"));
    assert!(why.contains("a newer key is announced for this vault"), "{why}");
    assert!(!new.engine.arca_pending_epochs().await.unwrap().is_empty(), "there is something to acknowledge");
}

/// The other half of what the second warning promises: after `/arca ack` what comes back is what was there before the change.
#[tokio::test]
async fn words_from_before_a_key_change_bring_back_what_was_there_before_it_once_acknowledged() {
    let hub = hub().await;
    let g = rotated_group(&hub, "restore-ack").await;
    let before = files(&g.b.vault);
    assert!(before.contains_key("note.md"), "premise: there was something before the change: {before:?}");
    write(&g.a, "after.md", "written with the new key");
    g.a.engine.arca_sync(&g.a_store, 8).await.unwrap();
    let new = device("restore-ack-new");
    let store = hub.store("dev-restore-ack-new");

    restore_on(&new, &phrase_of(g.b.engine.export_vault_key().unwrap()), &store, 20).await;
    new.engine.arca_sync(&store, 21).await.expect_err("stopped until acknowledged");
    let seen = new.engine.arca_pending_epochs().await.unwrap();
    new.engine.arca_acknowledge_epochs(&seen).await.unwrap();
    new.engine.arca_sync(&store, 22).await.expect("acknowledged, the cycle goes on");

    assert_eq!(files(&new.vault), before);
}

#[tokio::test]
async fn a_hub_that_refuses_the_token_saves_nothing_and_says_so() {
    let hub = hub().await;
    let (_, key) = synced_device(&hub, "a-refused").await;
    let new = device("restore-refused");
    let store = HubStore::new(&format!("http://{}", hub.addr), "not-a-token").unwrap();

    let refusal = TypedKey::from_phrase(&phrase_of(key)).unwrap().find(&store).await.map(|_| ());
    let Err(RestoreRefusal::Failed(why)) = refusal else { panic!("{refusal:?}") };
    assert!(is_auth_rejected(&why), "the screen tells a refused token apart: {why:#}");
    assert!(!new.manifest.with_file_name("sync_secrets.json").exists());
}


#[tokio::test]
async fn a_device_whose_own_history_is_not_whole_does_not_grant() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-not-whole").await;
    Offer::publish(&g.b_access, "new-device").await.unwrap();
    let offer = wait_for_the_offer(&g.a_access).await;
    let parent = store_path_for(&g.a.manifest).join(g.removed.to_string());
    assert!(parent.is_file(), "premise: the parent of the accepted head is in the local store");
    std::fs::remove_file(&parent).unwrap();

    let mut script = Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() };
    let result = run_grant(&g.a_access, &g.a.engine, &mut script).await;

    assert!(matches!(result, Err(FlowError::HistoryIncomplete(_))), "{result:?}");
    assert!(script.shown.is_empty(), "no fingerprint or head code is shown when it cannot give the version");
    assert!(list_offers(&g.a_access).await.unwrap().iter().any(|o| o.device_id == offer.device_id), "no grant was sent: the offer is still waiting");
}

#[tokio::test]
async fn a_pairing_from_an_anchored_device_writes_the_head_code_as_the_new_devices_anchor() {
    let hub = hub().await;
    let g = anchored(&hub, "anchor-pair-seed").await;
    let (c, c_access, c_store) = {
        let c = device("anchor-pair-seed-c");
        let (access, store) = hub.pair("dev-anchor-pair-seed-c");
        (c, access, store)
    };
    let key = g.a.engine.export_vault_key().unwrap();
    let typed = format!("{} {}", key_fingerprint(&key), head_code(&g.anchor));
    std::fs::write(anchor_path_for(&c.manifest), b"left over").unwrap();
    let mut b_script = Script { typed: Some(typed.clone()), ..Script::default() };
    let b_future = run_offer(&c_access, "dev-c", &c.engine, &mut b_script, POLL, WAIT);
    let a_future = async {
        let offer = wait_for_the_offer(&g.a_access).await;
        let mut script = Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() };
        let result = run_grant(&g.a_access, &g.a.engine, &mut script).await;
        (result, script)
    };
    let (b_result, (a_result, a_script)) = tokio::join!(b_future, a_future);
    a_result.unwrap();
    b_result.unwrap();

    assert_eq!(a_script.shown, vec![Shown::KeyFingerprint(typed)], "A shows the fingerprint and the head code of its accepted version");
    assert_eq!(c.engine.export_vault_key().unwrap(), key);
    let anchor = DeviceState::load(&anchor_path_for(&c.manifest)).unwrap().expect("the pairing wrote the anchor");
    assert_eq!((anchor.key_epoch, anchor.last_accepted.0), (0, g.anchor.hash), "the anchor names the version whose head code was typed");

    c.engine.arca_enable(false, 6).await.unwrap();
    hide(&hub, &g.removed);
    hide(&hub, &g.anchor);
    let why = format!("{:#}", c.engine.arca_sync(&c_store, 7).await.expect_err("the anchored version is hidden"));
    assert!(why.contains("does not show the version you confirmed when pairing"), "{why}");
    assert!(anchor_path_for(&c.manifest).exists(), "the anchor stays while the version it names is not shown");
    assert!(files(&c.vault).is_empty(), "nothing of the old version was applied");
}
