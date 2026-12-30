//! `/arca restore` (warden ADR 0007, P225): when a device may take a key from the 24 words, and what the hub's objects say about
//! them. A `DiskStore` stands for the hub here; the cycle against the real hub is in `warden-server/tests/arca_mode.rs`.

use std::path::{Path, PathBuf};

use arca_core::crypto::{EpochKeys, VaultKey};
use arca_core::disk::DiskStore;
use arca_core::envelope::{Alg, Header};
use arca_core::manifest::Manifest;
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::BlobStore;
use arca_core::FORMAT_VERSION;
use warden_sync::arca_pairing::{restore_precheck, FoundKey, RestoreRefusal, TypedKey};
use warden_sync::lock::{lock_path_for, SyncLock};
use warden_sync::manifest::load_secrets;
use warden_sync::SyncEngine;

const KEY: [u8; 32] = [1; 32];
const OTHER_KEY: [u8; 32] = [2; 32];

struct Device {
    base: PathBuf,
    engine: SyncEngine,
}

impl Device {
    fn secrets(&self) -> PathBuf {
        self.base.join("sync_secrets.json")
    }
}

fn temp_dir(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "warden-arca-restore-{name}-{}-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A device with no key and nothing left over.
fn device(name: &str) -> Device {
    let base = temp_dir(name);
    std::fs::create_dir_all(base.join("vault")).unwrap();
    let engine = SyncEngine::new(base.join("vault"), base.join("config.toml"), base.join("sync_secrets.json"), base.join("sync_manifest.json"));
    Device { base, engine }
}

fn phrase_of(key: [u8; 32]) -> String {
    VaultKey::from_bytes(key).to_phrase().unwrap().words().collect::<Vec<_>>().join(" ")
}

fn hub(name: &str) -> DiskStore {
    DiskStore::open(temp_dir(name).join("store")).unwrap()
}

async fn publish(store: &DiskStore, key: [u8; 32], epoch: u32) {
    let manifest = Manifest {
        format_version: FORMAT_VERSION as u16,
        key_epoch: epoch,
        base_version: None,
        merged_from: vec![],
        counter: 1,
        device: "old-device".to_string(),
        created_at: 1_000,
        files: vec![],
    };
    let sealed = manifest.seal(&EpochKeys::derive(&VaultKey::from_bytes(key), epoch)).unwrap();
    store.put(&sealed.id, &sealed.bytes).await.unwrap();
}

/// A manifest header of `epoch` with nothing that opens behind it: what anyone who can write to the hub can plant, with no key.
async fn forge(store: &DiskStore, epoch: u32) {
    let header = Header { format_version: FORMAT_VERSION as u16, alg: Alg::XChaCha20Poly1305, kind: ObjectKind::Manifest, key_epoch: epoch, nonce: [0; 24] };
    let mut bytes = header.encode().to_vec();
    bytes.extend_from_slice(&[0; 64]);
    store.put(&ObjectId::of(ObjectKind::Manifest, &bytes), &bytes).await.unwrap();
}

async fn find(key: [u8; 32], store: &DiskStore) -> Result<FoundKey, RestoreRefusal> {
    TypedKey::from_phrase(&phrase_of(key)).expect("a valid phrase").find(store).await
}

#[tokio::test]
async fn a_device_with_nothing_may_restore() {
    restore_precheck(&device("clean").engine).await.expect("a clean device");
}

#[tokio::test]
async fn a_device_that_has_a_key_is_refused() {
    let device = device("has-key");
    device.engine.init_fresh().unwrap();
    assert!(matches!(restore_precheck(&device.engine).await, Err(RestoreRefusal::HasKey)));
}

#[tokio::test]
async fn a_key_file_that_cannot_be_read_is_said_apart_and_kept() {
    let device = device("broken-key");
    std::fs::write(device.secrets(), "{ not json").unwrap();
    let refusal = restore_precheck(&device.engine).await;
    assert!(matches!(&refusal, Err(RestoreRefusal::KeyUnreadable(path)) if *path == device.secrets()), "{refusal:?}");
    assert_eq!(std::fs::read_to_string(device.secrets()).unwrap(), "{ not json", "it is not touched");
}

#[cfg(unix)]
#[tokio::test]
async fn a_key_path_that_links_nowhere_is_unreadable_and_not_absent() {
    let device = device("dangling-key");
    std::os::unix::fs::symlink(device.base.join("nowhere"), device.secrets()).unwrap();
    let refusal = restore_precheck(&device.engine).await;
    assert!(matches!(&refusal, Err(RestoreRefusal::KeyUnreadable(path)) if *path == device.secrets()), "{refusal:?}");
}

#[tokio::test]
async fn each_leftover_of_an_earlier_vault_refuses_and_stays() {
    let files = [
        "arca_mode.json",
        "arca_state.json",
        "arca_state.json.foreign",
        "arca_folder.txt",
        "arca_anchor.json",
        "arca_swap_pending",
        "sync_manifest.json",
        "vault/.arca-apply-journal",
    ];
    for name in files {
        let device = device("leftover");
        let path = device.base.join(name);
        std::fs::write(&path, "left").unwrap();
        let refusal = restore_precheck(&device.engine).await;
        assert!(matches!(&refusal, Err(RestoreRefusal::Leftovers(paths)) if paths == std::slice::from_ref(&path)), "{name}: {refusal:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "left", "{name} is not touched");
    }
    for name in ["arca-store", "arca-incomplete"] {
        let device = device("leftover-dir");
        let path = device.base.join(name);
        std::fs::create_dir_all(&path).unwrap();
        let refusal = restore_precheck(&device.engine).await;
        assert!(matches!(&refusal, Err(RestoreRefusal::Leftovers(paths)) if paths == std::slice::from_ref(&path)), "{name}: {refusal:?}");
        assert!(path.is_dir(), "{name} is not touched");
    }
}

#[tokio::test]
async fn caches_locks_and_conflict_copies_do_not_block() {
    let device = device("harmless");
    for name in ["sync_manifest.lock", "arca_state.json.seen", "arca_state.json.lock", "arca_verify.json"] {
        std::fs::write(device.base.join(name), "x").unwrap();
    }
    std::fs::create_dir_all(device.base.join("arca-conflicts")).unwrap();
    restore_precheck(&device.engine).await.expect("nothing of this is a vault left over");
}

/// A path under a file cannot be looked at (not "not found"): what cannot be looked at is never read as absent.
#[cfg(unix)]
#[tokio::test]
async fn what_cannot_be_looked_at_counts_as_there() {
    let base = temp_dir("not-a-dir");
    std::fs::write(base.join("file"), "x").unwrap();
    let under = base.join("file");
    let engine = |secrets: PathBuf, manifest: PathBuf| SyncEngine::new(base.join("vault"), base.join("config.toml"), secrets, manifest);

    let key = engine(under.join("sync_secrets.json"), base.join("sync_manifest.json"));
    let refusal = restore_precheck(&key).await;
    assert!(matches!(&refusal, Err(RestoreRefusal::KeyUnreadable(path)) if *path == under.join("sync_secrets.json")), "{refusal:?}");

    let left = engine(base.join("sync_secrets.json"), under.join("sync_manifest.json"));
    let refusal = restore_precheck(&left).await;
    assert!(matches!(&refusal, Err(RestoreRefusal::Leftovers(paths)) if paths.contains(&under.join("arca_mode.json"))), "{refusal:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_vault_link_that_leads_nowhere_is_not_an_empty_folder() {
    let device = device("dangling-vault");
    std::fs::remove_dir_all(device.base.join("vault")).unwrap();
    std::os::unix::fs::symlink(device.base.join("nowhere"), device.base.join("vault")).unwrap();
    let refusal = restore_precheck(&device.engine).await;
    assert!(matches!(&refusal, Err(RestoreRefusal::Failed(why)) if format!("{why:#}").contains("cannot be read")), "{refusal:?}");
}

#[tokio::test]
async fn a_vault_folder_with_a_file_is_refused() {
    let device = device("full-vault");
    std::fs::write(device.base.join("vault/note.md"), "old").unwrap();
    assert!(matches!(restore_precheck(&device.engine).await, Err(RestoreRefusal::VaultHasFiles)));
}

/// Warden writes its search index in the vault on every chat turn, an empty vault included: on a new device that is the only
/// file there, and it is rebuilt at will.
#[tokio::test]
async fn the_search_index_alone_does_not_make_the_folder_full() {
    let device = device("index");
    std::fs::create_dir_all(device.base.join("vault/.warden")).unwrap();
    std::fs::write(device.base.join("vault/.warden/semantic_index.json"), "{}").unwrap();
    restore_precheck(&device.engine).await.expect("only the index");

    for other in ["vault/note.md", "vault/.warden/other.json", "vault/semantic_index.json"] {
        std::fs::write(device.base.join(other), "x").unwrap();
        assert!(matches!(restore_precheck(&device.engine).await, Err(RestoreRefusal::VaultHasFiles)), "{other}");
        std::fs::remove_file(device.base.join(other)).unwrap();
    }
}

#[tokio::test]
async fn every_leftover_is_listed_not_only_the_first() {
    let device = device("two-leftovers");
    let both = [device.base.join("arca_mode.json"), device.base.join("arca_folder.txt")];
    for path in &both {
        std::fs::write(path, "left").unwrap();
    }
    let refusal = restore_precheck(&device.engine).await;
    assert!(matches!(&refusal, Err(RestoreRefusal::Leftovers(paths)) if *paths == both), "{refusal:?}");
}

#[tokio::test]
async fn a_busy_sync_lock_saves_nothing() {
    let store = hub("busy");
    publish(&store, KEY, 0).await;
    let device = device("busy");
    let found = find(KEY, &store).await.unwrap();
    assert_eq!(format!("{found:?}"), "FoundKey { epoch: 0, newer: false, .. }");
    let _held = SyncLock::acquire(&lock_path_for(&device.base.join("sync_manifest.json"))).await.unwrap();

    let refusal = found.adopt(&device.engine).await;
    assert!(matches!(&refusal, Err(RestoreRefusal::Failed(_))), "{refusal:?}");
    assert!(!device.secrets().exists());
}

#[tokio::test]
async fn a_vault_folder_that_is_not_there_is_fine() {
    let device = device("no-vault");
    std::fs::remove_dir_all(device.base.join("vault")).unwrap();
    restore_precheck(&device.engine).await.expect("no folder, no files");
}

#[cfg(unix)]
#[tokio::test]
async fn a_vault_folder_that_cannot_be_read_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let device = device("closed-vault");
    let vault = device.base.join("vault");
    std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o000)).unwrap();
    let refusal = restore_precheck(&device.engine).await;
    std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(&refusal, Err(RestoreRefusal::Failed(why)) if format!("{why:#}").contains("cannot be read")), "{refusal:?}");
}

#[tokio::test]
async fn words_that_are_not_a_phrase_are_refused_before_any_hub() {
    let refusal = TypedKey::from_phrase("twelve words are not enough").map(|_| ());
    assert!(matches!(&refusal, Err(RestoreRefusal::BadPhrase(_))), "{refusal:?}");
}

#[tokio::test]
async fn an_empty_hub_is_a_refusal_and_not_epoch_zero() {
    let refusal = find(KEY, &hub("empty")).await.map(|_| ());
    assert!(matches!(&refusal, Err(RestoreRefusal::EmptyHub)), "{refusal:?}");
}

#[tokio::test]
async fn words_of_another_vault_open_nothing() {
    let store = hub("other");
    publish(&store, KEY, 0).await;
    let refusal = find(OTHER_KEY, &store).await.map(|_| ());
    assert!(matches!(&refusal, Err(RestoreRefusal::NoneOpens)), "{refusal:?}");
}

#[tokio::test]
async fn the_key_is_saved_with_the_epoch_the_hub_shows() {
    for epoch in [0, 1] {
        let store = hub("epoch");
        publish(&store, KEY, epoch).await;
        let device = device("epoch");
        let found = find(KEY, &store).await.expect("the words open it");
        assert_eq!((found.epoch(), found.has_newer()), (epoch, false));
        assert!(!device.secrets().exists(), "finding writes nothing");
        found.adopt(&device.engine).await.expect("saved");
        let secrets = load_secrets(&device.secrets()).unwrap().expect("the key file");
        assert_eq!((secrets.vault_key, secrets.key_epoch), (KEY, epoch));
    }
}

#[tokio::test]
async fn a_header_of_a_later_epoch_is_told_and_does_not_move_the_epoch() {
    let store = hub("forged");
    publish(&store, KEY, 0).await;
    forge(&store, 9).await;
    let found = find(KEY, &store).await.expect("the words open the real one");
    assert_eq!((found.epoch(), found.has_newer()), (0, true));
}

#[tokio::test]
async fn what_shows_up_between_the_look_and_the_save_is_still_refused() {
    let store = hub("late");
    publish(&store, KEY, 0).await;

    let left = device("late-leftover");
    let found = find(KEY, &store).await.unwrap();
    std::fs::write(left.base.join("arca_folder.txt"), "x").unwrap();
    assert!(matches!(found.adopt(&left.engine).await, Err(RestoreRefusal::Leftovers(_))));
    assert!(!left.secrets().exists());

    let filled = device("late-file");
    let found = find(KEY, &store).await.unwrap();
    std::fs::write(filled.base.join("vault/note.md"), "new").unwrap();
    assert!(matches!(found.adopt(&filled.engine).await, Err(RestoreRefusal::VaultHasFiles)));
    assert!(!filled.secrets().exists());

    let keyed = device("late-key");
    let found = find(KEY, &store).await.unwrap();
    keyed.engine.init_fresh().unwrap();
    let before = std::fs::read(keyed.secrets()).unwrap();
    assert!(matches!(found.adopt(&keyed.engine).await, Err(RestoreRefusal::HasKey)));
    assert_eq!(std::fs::read(keyed.secrets()).unwrap(), before, "the key that was there stays");
}

#[test]
fn a_refusal_and_a_key_never_print_the_words() {
    let typed = TypedKey::from_phrase(&phrase_of(KEY)).expect("a valid phrase");
    assert_eq!(format!("{typed:?}"), "TypedKey(<redacted>)");
    let path: &Path = Path::new("x");
    assert_eq!(format!("{:?}", RestoreRefusal::KeyUnreadable(path.to_path_buf())), "KeyUnreadable(\"x\")");
}
