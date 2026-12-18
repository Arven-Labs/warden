//! P-49 (audit): `PendingRotation::confirm` on the **first** attempt of a rotation when the vault folder is gone or empty, on a device
//! whose arca head still lists a file, must be refused before anything is written.
//!
//! Since arca-core `499628b` (arca#198) the engine has this floor on a first attempt too: `begin_epoch` takes the old head as the base
//! of `ClassEmptied`, and `rotation_error_of` reads that error on a first attempt as a refusal (`arca_rotation_carried_classes.rs`).
//! The check of Warden (`refuse_if_the_vault_was_emptied`) stays as defence in depth, and it refuses BEFORE the engine runs: since
//! arca#208 (`c8e0941`) the engine's floor comes before the blobs of the candidates, but its second floor (a file that vanishes
//! between the two passes) can still leave blobs in the store, and this check does not. The cases below are the ones that check
//! answers, and the paragraph that follows is the bug it was written for (the rev before `499628b`).
//!
//! Why: `Engine::begin_epoch` (arca-core, before `499628b`) passes `prev = None` to `build_snapshot` on a first attempt (no manifest of
//! the new epoch yet: `own.is_empty()`). The refusal of an emptied class (`ClassEmptied`) compares the files found with `prev_files`,
//! and with `prev = None` that list is empty, so `had == 0` and the floor never fires: the new epoch was published with no file at
//! all (`base_version` none), which the other devices would take as the vault when they pair again. And
//! `SyncEngine::arca_engine_with` ran `create_dir_all(vault root)` first, so a folder that was gone reached `begin_epoch` as an empty
//! one. The CI showed it: on the commit with only these tests, the folder gone and the folder empty both ended with the store
//! holding `[(0, ["note.md"]), (1, [])]`. The fix is `SyncEngine::refuse_if_the_vault_was_emptied` in `arca_sync.rs`.
//!
//! Each test states its premise first (what the folder and the store looked like when `confirm` was called) and checks the store
//! afterwards by opening the manifests with the keys of each epoch, not only by the result of the call. The control (a folder with a
//! file) and the vault that never had a file show the refusal is about the emptied folder and nothing else.
//!
//! Not here: what another device does with an empty manifest of the new epoch (it needs a second device and a hub), and the resume
//! of a stopped rotation over an emptied folder (`arca_sync.rs` tests it: `ClassEmptied`).
#![cfg(feature = "arca")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use arca_core::crypto::{EpochKeys, VaultKey};
use arca_core::disk::DiskStore;
use arca_core::envelope::Header;
use arca_core::manifest::Manifest;
use arca_core::object::ObjectKind;
use arca_core::store::BlobStore;
use warden_sync::arca_mode::{state_path_for, store_path_for};
use warden_sync::arca_rotation::{PendingRotation, Remedy, RotationError, RotationFailure};
use warden_sync::manifest::{load_secrets, SyncSecrets};
use warden_sync::{ArweaveClient, SyncEngine};

/// What the store holds: `(epoch in the header, paths of the files the manifest lists)` of every manifest, ascending.
type StoreView = Vec<(u32, Vec<String>)>;

struct Device {
    base: PathBuf,
    engine: SyncEngine,
}

impl Device {
    fn vault(&self) -> PathBuf {
        self.base.join("vault")
    }

    fn secrets(&self) -> SyncSecrets {
        load_secrets(&self.base.join("sync_secrets.json")).unwrap().unwrap()
    }

    fn folder_pointer(&self) -> String {
        std::fs::read_to_string(self.base.join("arca_folder.txt")).unwrap()
    }

    /// The bytes of the arca's anti-rollback state file (`None` if it is not there).
    fn state_bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(state_path_for(&self.base.join("sync_manifest.json"))).ok()
    }

    /// The name of everything under `base` (folders end in `/`), sorted, except the lock file that every sync takes and leaves behind.
    fn listing(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut pending = vec![self.base.clone()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let relative = path.strip_prefix(&self.base).unwrap().to_string_lossy().into_owned();
                if entry.file_type().unwrap().is_dir() {
                    pending.push(path);
                    names.push(format!("{relative}/"));
                } else if relative != "sync_manifest.lock" {
                    names.push(relative);
                }
            }
        }
        names.sort();
        names
    }

    /// Every manifest of the arca's own store, opened with the keys of its epoch: epoch 0 with `old`, epoch 1 with `new`. A manifest
    /// that does not open (or an epoch other than 0 and 1) fails the test, so the view never hides what is in the store.
    async fn store_view(&self, old: &VaultKey, new: &VaultKey) -> StoreView {
        let store = DiskStore::open(store_path_for(&self.base.join("sync_manifest.json"))).unwrap();
        let mut view: StoreView = Vec::new();
        for id in store.list(ObjectKind::Manifest).await.unwrap() {
            let bytes = store.get(&id).await.unwrap().expect("a listed manifest is there");
            let epoch = Header::decode(&bytes).unwrap().0.key_epoch;
            let key = match epoch {
                0 => old,
                1 => new,
                other => panic!("a manifest of epoch {other} in the store"),
            };
            let manifest = Manifest::open(&EpochKeys::derive(key, epoch), &bytes).unwrap_or_else(|e| panic!("the manifest {id} of epoch {epoch} does not open: {e:?}"));
            let mut paths: Vec<String> = manifest.files.iter().map(|f| f.path.clone()).collect();
            paths.sort();
            view.push((epoch, paths));
        }
        view.sort();
        view
    }
}

fn device(name: &str) -> Device {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let base = std::env::temp_dir().join(format!("warden-sync-rotation-missing-vault-{name}-{}-{}-{nanos}", std::process::id(), COUNTER.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(base.join("vault")).unwrap();
    // A gateway nobody listens on, as in the tests of `arca_sync.rs`: nothing here goes to the network.
    let dead = ArweaveClient::new("http://127.0.0.1:1/graphql", "http://127.0.0.1:1");
    let engine = SyncEngine::new(base.join("vault"), base.join("config.toml"), base.join("sync_secrets.json"), base.join("sync_manifest.json"))
        .with_arweave_client(dead)
        .with_oauth_dir(base.join("mcp_oauth"));
    Device { base, engine }
}

/// A device in arca mode whose first manifest (epoch 0) lists `note.md`: what a device that synced for a while looks like.
async fn device_in_arca_mode(name: &str) -> Device {
    let device = device(name);
    device.engine.init_fresh().unwrap();
    std::fs::write(device.vault().join("note.md"), b"hello").unwrap();
    device.engine.arca_enable_after_pull(false, false, 7).await.unwrap();
    device
}

/// What the test knows of the device right before `confirm` is called.
struct Premise {
    old_key: VaultKey,
    secrets_bytes: Vec<u8>,
    folder_pointer: String,
    state_bytes: Option<Vec<u8>>,
    listing: Vec<String>,
}

/// The state every case shares, asserted (not assumed): a first attempt, with an epoch-0 manifest that lists `note.md`. Call it
/// **after** the test changed the vault folder: the listing it keeps is the one the refusal must leave as it is.
async fn assert_first_attempt_premise(device: &Device) -> Premise {
    let secrets = device.secrets();
    assert_eq!(secrets.key_epoch, 0, "the device starts at epoch 0");
    let old_key = VaultKey::from_bytes(secrets.vault_key);
    // `new` is not used while the store has only epoch 0; a key that opens nothing would fail the view, so pass the old one.
    let view = device.store_view(&old_key, &old_key).await;
    assert_eq!(view, vec![(0, vec!["note.md".to_string()])], "first attempt: only the epoch-0 manifest exists, and it lists note.md");
    assert!(device.state_bytes().is_some(), "the device has an anti-rollback state file, so a rewrite of it would show");
    Premise {
        old_key,
        secrets_bytes: std::fs::read(device.base.join("sync_secrets.json")).unwrap(),
        folder_pointer: device.folder_pointer(),
        state_bytes: device.state_bytes(),
        listing: device.listing(),
    }
}

/// Calls the rotation to a fresh key, typing back the words asked. Returns the result and the new key (so the store can be opened
/// whether or not the call published anything).
async fn rotate(device: &Device) -> (Result<(), RotationFailure>, VaultKey) {
    let pending = PendingRotation::generate().unwrap();
    let phrase = pending.phrase().unwrap();
    let new_key = VaultKey::from_phrase(phrase.expose()).unwrap();
    let words: Vec<&str> = phrase.words().collect();
    let typed: Vec<&str> = pending.positions().iter().map(|position| words[position - 1]).collect();
    let result = pending.confirm_detailed(&typed, true, &device.engine, 100).await;
    (result, new_key)
}

/// What a refused rotation leaves: the call failed, and the store, the key, the epoch and the folder pointer are as they were. Returns
/// the refusal text for the caller's own checks.
async fn assert_refused_without_writing(device: &Device, premise: &Premise, result: Result<(), RotationFailure>, new_key: &VaultKey, what: &str) -> String {
    let after = device.store_view(&premise.old_key, new_key).await;
    assert!(result.is_err(), "{what}: the rotation was accepted, and the store now holds (epoch, files): {after:?}");
    // A refusal "before this attempt wrote anything" (`Refused`), not a stop half way (`Failed`, which tells the person to resume).
    let failure = result.as_ref().unwrap_err();
    assert!(matches!(failure.error, RotationError::Refused(_)), "{what}: expected a refusal, got {failure:?}");
    assert_eq!(after, vec![(0, vec!["note.md".to_string()])], "{what}: the rotation failed with {result:?} but the store changed");
    assert_eq!(std::fs::read(device.base.join("sync_secrets.json")).unwrap(), premise.secrets_bytes, "{what}: the saved key or epoch changed");
    assert_eq!(device.folder_pointer(), premise.folder_pointer, "{what}: the folder pointer moved");
    assert_eq!(device.state_bytes(), premise.state_bytes, "{what}: the anti-rollback state file changed");
    assert_eq!(device.listing(), premise.listing, "{what}: files or folders appeared or vanished under the device's folder");
    // The text says what happened and what to do, and nothing about a phrase: on a resume none was shown, and each screen decides.
    let RotationError::Refused(text) = &failure.error else { unreachable!("checked above") };
    assert!(!text.contains("thrown away"), "{what}: the refusal says something about the phrase: {text}");
    text.clone()
}

/// What a refused rotation leaves, plus the emptied-folder text those cases share.
async fn assert_nothing_was_published(device: &Device, premise: &Premise, result: Result<(), RotationFailure>, new_key: &VaultKey, what: &str) {
    let text = assert_refused_without_writing(device, premise, result, new_key, what).await;
    assert!(text.contains("no file"), "{what}: the refusal does not say the folder has no file: {text}");
}

/// P190 (2): the scan also returns `NotFound` when the vault root path still exists but leads nowhere (here a vault configured
/// through a link whose target folder is not there, like an unmounted disk). The refusal must say the folder cannot be read, not
/// send the person to put files back into a folder that still exists. Unix only (the link). The other cause of that `NotFound`,
/// an ancestor changed in the middle of the scan, is a race this test cannot provoke without arca-core's test-only hook; it falls
/// in the same guard, so it is covered by reading, not by this test.
#[cfg(unix)]
#[tokio::test]
async fn a_vault_folder_that_is_a_link_pointing_nowhere_is_refused_as_unreadable_not_as_emptied() {
    let device = device_in_arca_mode("folder-dangling-link").await;
    std::fs::remove_dir_all(device.vault()).unwrap();
    let missing = device.base.join("not-mounted");
    std::os::unix::fs::symlink(&missing, device.vault()).unwrap();
    assert!(std::fs::symlink_metadata(device.vault()).unwrap().file_type().is_symlink(), "premise: the vault folder path is a link");
    assert!(std::fs::metadata(device.vault()).is_err(), "premise: the link points to a folder that is not there");
    let premise = assert_first_attempt_premise(&device).await;

    let (result, new_key) = rotate(&device).await;
    let text = assert_refused_without_writing(&device, &premise, result, &new_key, "vault folder link pointing nowhere").await;
    assert!(text.contains("the vault folder cannot be read"), "the refusal does not say the folder cannot be read: {text}");
    assert!(!text.contains("no file") && !text.contains("put back ALL"), "the refusal sends the person to restore files although the folder path still exists: {text}");
    assert!(std::fs::symlink_metadata(device.vault()).unwrap().file_type().is_symlink(), "the refused rotation replaced the vault link");
}

#[tokio::test]
async fn a_vault_folder_that_is_gone_does_not_publish_an_empty_manifest_of_the_new_epoch() {
    let device = device_in_arca_mode("folder-gone").await;
    std::fs::remove_dir_all(device.vault()).unwrap();
    assert!(!device.vault().exists(), "premise: the vault folder is gone when the rotation is called");
    let premise = assert_first_attempt_premise(&device).await;

    let (result, new_key) = rotate(&device).await;
    assert_nothing_was_published(&device, &premise, result, &new_key, "vault folder gone").await;
    // The refusal does not leave behind a folder the person did not have.
    assert!(!device.vault().exists(), "the refused rotation created the vault folder");
}

#[tokio::test]
async fn a_vault_folder_that_is_empty_does_not_publish_an_empty_manifest_of_the_new_epoch() {
    let device = device_in_arca_mode("folder-empty").await;
    std::fs::remove_file(device.vault().join("note.md")).unwrap();
    assert_eq!(std::fs::read_dir(device.vault()).unwrap().count(), 0, "premise: the vault folder exists and is empty when the rotation is called");
    let premise = assert_first_attempt_premise(&device).await;

    let (result, new_key) = rotate(&device).await;
    assert_nothing_was_published(&device, &premise, result, &new_key, "vault folder empty").await;
}

/// The control: same device, same call, same first attempt, but the folder has a file. It isolates the folder as the only
/// difference: here the rotation must go through and publish a manifest of epoch 1 that lists the file.
#[tokio::test]
async fn control_a_vault_folder_with_a_file_rotates_and_publishes_the_file_in_the_new_epoch() {
    let device = device_in_arca_mode("folder-with-file").await;
    let premise = assert_first_attempt_premise(&device).await;
    // Edited after the epoch-0 manifest, so the folder is not a copy of what that manifest lists.
    std::fs::write(device.vault().join("note.md"), b"hello, edited").unwrap();
    assert_eq!(std::fs::read_dir(device.vault()).unwrap().count(), 1, "premise: the vault folder has one file when the rotation is called");

    let (result, new_key) = rotate(&device).await;
    result.unwrap();

    let secrets = device.secrets();
    assert_eq!(secrets.key_epoch, 1);
    assert_eq!(secrets.vault_key, *new_key.export_bytes(), "the new key was saved");
    assert_ne!(secrets.vault_key, *premise.old_key.export_bytes());
    let after = device.store_view(&premise.old_key, &new_key).await;
    assert_eq!(after, vec![(0, vec!["note.md".to_string()]), (1, vec!["note.md".to_string()])]);
    assert_ne!(device.folder_pointer(), premise.folder_pointer, "the folder pointer follows the new manifest");
}

/// The other side of the refusal: a vault whose head never listed a file has nothing to lose, so a folder that is gone does not stop
/// the rotation, and (as before the refusal existed) the folder is created empty by the rotation.
#[tokio::test]
async fn a_vault_that_never_had_a_file_still_rotates_even_with_the_folder_gone() {
    let device = device("never-had-a-file");
    device.engine.init_fresh().unwrap();
    device.engine.arca_enable_after_pull(false, false, 7).await.unwrap();
    let old_key = VaultKey::from_bytes(device.secrets().vault_key);
    assert_eq!(device.store_view(&old_key, &old_key).await, vec![(0, Vec::<String>::new())], "premise: the epoch-0 manifest lists no file");
    std::fs::remove_dir_all(device.vault()).unwrap();
    assert!(!device.vault().exists(), "premise: the vault folder is gone when the rotation is called");

    let (result, new_key) = rotate(&device).await;
    result.unwrap();

    assert_eq!(device.secrets().key_epoch, 1);
    assert_eq!(device.store_view(&old_key, &new_key).await, vec![(0, Vec::<String>::new()), (1, Vec::<String>::new())]);
    assert!(device.vault().is_dir(), "the rotation creates the vault folder, as every other entry point does");
}

/// I4 (P-49, warden ADR 0004, option 3): a resume by a typed phrase when NOTHING of the new epoch was published is refused and writes
/// nothing. There is no manifest of the next epoch in the store, so there is nothing to finish; accepting the phrase would rotate
/// the vault to a key that no earlier attempt ever published (the person may have typed a wrong phrase that still passes the checksum,
/// about 1 in 256). Before this refusal the same call rotated to whatever valid phrase was typed (warden#350 pinned that behavior in a test).
///
/// A refusal stands in for the stop before the manifest is out (the emptied-folder floor is the way this file already provokes
/// "nothing published"; the code cannot tell the two apart, both leave the store at epoch 0). The cases that stay as they were: a stop
/// AFTER the manifest was published is finished by the same phrase and refused for another (`NewerEpoch`:
/// `another_key_after_a_stop_is_refused_and_does_not_publish_over_the_first` in `arca_sync.rs`), and a typed phrase that is the key
/// already in use is `SameKey` (`rotating_to_the_key_already_in_use_is_refused`).
#[tokio::test]
async fn a_resume_with_nothing_published_is_refused_and_writes_nothing() {
    let device = device_in_arca_mode("resume-nothing-published").await;
    std::fs::remove_file(device.vault().join("note.md")).unwrap();
    let first_premise = assert_first_attempt_premise(&device).await;

    // The first attempt: refused before anything is written. Its phrase is the one the person would have on paper.
    let (first, first_key) = rotate(&device).await;
    assert_nothing_was_published(&device, &first_premise, first, &first_key, "first attempt over an emptied folder").await;

    // The files come back and the person resumes, but types another valid phrase (a typo that still passes the checksum looks the same).
    std::fs::write(device.vault().join("note.md"), b"hello").unwrap();
    let premise = assert_first_attempt_premise(&device).await;
    let other = PendingRotation::generate().unwrap();
    let other_phrase = other.phrase().unwrap().expose().to_string();
    let other_key = VaultKey::from_phrase(&other_phrase).unwrap();
    assert_ne!(other_key.export_bytes(), first_key.export_bytes(), "premise: the phrase typed is not the one of the first attempt");

    let result = PendingRotation::from_phrase(&other_phrase).unwrap().confirm_detailed(&[], true, &device.engine, 100).await;

    let after = device.store_view(&premise.old_key, &other_key).await;
    let failure = result.as_ref().expect_err(&format!("the resume was accepted, and the store now holds (epoch, files): {after:?}"));
    assert!(matches!(failure.error, RotationError::Refused(_)), "expected a refusal (nothing was written), got {failure:?}");
    assert_eq!(failure.remedy, Some(Remedy::NothingToResume), "the refusal is the one of this rule, not another one: {failure:?}");
    assert_eq!(after, vec![(0, vec!["note.md".to_string()])], "the refusal left a manifest behind");
    assert_eq!(std::fs::read(device.base.join("sync_secrets.json")).unwrap(), premise.secrets_bytes, "the saved key or epoch changed");
    assert_eq!(device.folder_pointer(), premise.folder_pointer, "the folder pointer moved");
    assert_eq!(device.state_bytes(), premise.state_bytes, "the anti-rollback state file changed");
    assert_eq!(device.listing(), premise.listing, "files or folders appeared or vanished under the device's folder");
}

/// The order the refusal promises: it comes before the engine opens and before the vault folder could be created, so over a folder
/// that is gone a typed phrase gets THIS refusal (not the emptied-folder one) and no folder appears (warden ADR 0004, option 3).
#[tokio::test]
async fn a_resume_with_nothing_published_over_a_folder_that_is_gone_is_this_refusal_and_creates_no_folder() {
    let device = device_in_arca_mode("resume-folder-gone").await;
    std::fs::remove_dir_all(device.vault()).unwrap();
    assert!(!device.vault().exists(), "premise: the vault folder is gone when the resume is called");
    let premise = assert_first_attempt_premise(&device).await;
    let other = PendingRotation::generate().unwrap();
    let other_phrase = other.phrase().unwrap().expose().to_string();
    let other_key = VaultKey::from_phrase(&other_phrase).unwrap();

    let result = PendingRotation::from_phrase(&other_phrase).unwrap().confirm_detailed(&[], true, &device.engine, 100).await;

    let after = device.store_view(&premise.old_key, &other_key).await;
    let failure = result.as_ref().expect_err(&format!("the resume was accepted, and the store now holds (epoch, files): {after:?}"));
    assert_eq!(failure.remedy, Some(Remedy::NothingToResume), "not the refusal of the emptied folder: {failure:?}");
    assert!(!device.vault().exists(), "the refusal created the vault folder");
    assert_eq!(after, vec![(0, vec!["note.md".to_string()])]);
    assert_eq!(std::fs::read(device.base.join("sync_secrets.json")).unwrap(), premise.secrets_bytes, "the saved key or epoch changed");
}

/// A failure BEFORE anything is published (here a vault folder the scan cannot read, on a vault whose head lists no file, so the
/// emptied-folder check steps aside and the engine meets the folder itself) wrote nothing, so the way out is a new key, not "type the
/// same 24 words": a resume of it would be refused (`NothingToResume`) with nothing to finish. It must come back as that refusal and
/// not as a stop half way (`Failed`), whose text sends the person to the resume. Unix only (a mode that denies the read).
#[cfg(unix)]
#[tokio::test]
async fn a_failure_before_anything_is_published_is_a_refusal_and_does_not_send_the_person_to_a_resume_that_would_be_refused() {
    let device = device("fails-before-publish");
    device.engine.init_fresh().unwrap();
    device.engine.arca_enable_after_pull(false, false, 7).await.unwrap();
    let old_key = VaultKey::from_bytes(device.secrets().vault_key);
    let secrets_before = std::fs::read(device.base.join("sync_secrets.json")).unwrap();
    let locked = device.vault().join("locked");
    std::fs::create_dir(&locked).unwrap();
    let denied = DeniedFolder::new(&locked, 0o000);

    let pending = PendingRotation::generate().unwrap();
    let phrase = pending.phrase().unwrap().expose().to_string();
    let new_key = VaultKey::from_phrase(&phrase).unwrap();
    let words: Vec<String> = pending.positions().iter().map(|position| phrase.split(' ').nth(position - 1).unwrap().to_string()).collect();
    let typed: Vec<&str> = words.iter().map(String::as_str).collect();
    let first = pending.confirm_detailed(&typed, true, &device.engine, 100).await;
    let resumed = PendingRotation::from_phrase(&phrase).unwrap().confirm_detailed(&[], true, &device.engine, 101).await;
    // Put the mode back before anything walks the folder again (the helpers below).
    drop(denied);

    let after = device.store_view(&old_key, &new_key).await;
    let first_failure = first.as_ref().expect_err(&format!("the first attempt was accepted, and the store now holds (epoch, files): {after:?}"));
    assert!(matches!(first_failure.error, RotationError::Refused(_)), "a failure before the manifest is out wrote nothing, so it is a refusal, not a stop half way: {first_failure:?}");
    assert_eq!(first_failure.remedy, Some(Remedy::NothingToResume), "{first_failure:?}");
    let resumed_failure = resumed.as_ref().expect_err("the resume was accepted");
    assert_eq!(resumed_failure.remedy, Some(Remedy::NothingToResume), "the resume of a rotation that published nothing is refused, and says so: {resumed_failure:?}");
    assert_eq!(after, vec![(0, Vec::<String>::new())], "nothing of the new epoch is in the store");
    assert_eq!(std::fs::read(device.base.join("sync_secrets.json")).unwrap(), secrets_before, "the saved key or epoch changed");
}

/// A folder whose mode denies everything until it is dropped: the mode comes back even if the test panics in between, so the folder
/// can be removed afterwards. Unix only.
#[cfg(unix)]
struct DeniedFolder(PathBuf);

#[cfg(unix)]
impl DeniedFolder {
    fn new(path: &std::path::Path, mode: u32) -> Self {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        DeniedFolder(path.to_path_buf())
    }
}

#[cfg(unix)]
impl Drop for DeniedFolder {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// The other side of the rule above, the one that keeps a published key from being thrown away: a first attempt whose failure comes
/// AFTER the manifest of the new epoch is out is still a stop (`Failed`), and the same phrase finishes it. Provoked by a device folder
/// that denies writing right after the manifest went to the store: the arca's state file cannot be saved (`StateNotSaved`, "the change
/// was made"). If the failure were read as "nothing published" (the store not read again), the person would be told to make a new key
/// and the phrase of a key that is already in the store would be discarded. Unix only (a mode that denies the write).
#[cfg(unix)]
#[tokio::test]
async fn a_failure_after_the_manifest_is_out_stays_a_stop_and_the_same_phrase_finishes_it() {
    let device = device_in_arca_mode("fails-after-publish").await;
    let old_key = VaultKey::from_bytes(device.secrets().vault_key);
    let pending = PendingRotation::generate().unwrap();
    let phrase = pending.phrase().unwrap().expose().to_string();
    let new_key = VaultKey::from_phrase(&phrase).unwrap();
    let words: Vec<String> = pending.positions().iter().map(|position| phrase.split(' ').nth(position - 1).unwrap().to_string()).collect();
    let typed: Vec<&str> = words.iter().map(String::as_str).collect();
    // Only the folder of the device's own files (the state file lives there) denies writes; the store is a folder of its own inside it.
    let denied = DeniedFolder::new(&device.base, 0o500);
    let first = pending.confirm_detailed(&typed, true, &device.engine, 100).await;
    drop(denied);

    let published = device.store_view(&old_key, &new_key).await;
    let failure = first.as_ref().expect_err(&format!("the first attempt was accepted, and the store now holds (epoch, files): {published:?}"));
    assert_eq!(published, vec![(0, vec!["note.md".to_string()]), (1, vec!["note.md".to_string()])], "the premise: the manifest of the new epoch is out when it fails: {failure:?}");
    assert!(matches!(failure.error, RotationError::Failed(_)), "a failure after the manifest is out is a stop, not a refusal to make a new key: {failure:?}");
    assert_ne!(failure.remedy, Some(Remedy::NothingToResume), "{failure:?}");

    // The same phrase finishes it: the manifest already published is adopted, not made twice.
    PendingRotation::from_phrase(&phrase).unwrap().confirm_detailed(&[], true, &device.engine, 101).await.expect("the resume finishes the stopped rotation");
    let secrets = device.secrets();
    assert_eq!(secrets.key_epoch, 1);
    assert_eq!(secrets.vault_key, *new_key.export_bytes(), "the key saved is the one of the phrase");
    assert_eq!(device.store_view(&old_key, &new_key).await, vec![(0, vec!["note.md".to_string()]), (1, vec!["note.md".to_string()])]);
}
