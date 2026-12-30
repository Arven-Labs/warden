//! The client of the hub's arca pairing routes (`/arca/v1/pairing/`, see `warden-server`'s `arca_pairing.rs` and arca's ADR 0016):
//! hands the `vault_key` from a device that has it (A) to a new one (B), through the hub, encrypted to B (ECIES).
//!
//! The hub is not trusted with this. It chooses which public key A is shown, and ECIES does not say who encrypted, so a person
//! has to compare two codes, and this API makes that unskippable by type:
//! - A cannot grant without the **typed** `verification_code` of the offer it is granting to (`grant` compares it, and a
//!   mismatch fails before any request is made);
//! - B cannot adopt the key without the **typed** text A shows: the `key_fingerprint`, followed by the head code of the version A
//!   accepted or `none` (`Received::confirm` compares both, and anything else writes nothing).
//!
//! Typed means what the person typed, compared whole: case, spaces and dashes are forgiven, a single wrong digit is not.
//!
//! The requests go out over `reqwest` (the workspace's, `ring`), never following a redirect and never through a proxy from the
//! environment: the device token would go with them. What comes back is read up to a cap, so a hub cannot make a device hold
//! more than it documents.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use arca_core::crypto::{EpochKeys, VaultKey};
use arca_core::discover::{discover_epoch, DiscoverError};
use arca_core::disk::DiskStore;
use arca_core::manifest::{Class, Manifest};
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::recovery::PhraseError;
use arca_core::state::DeviceState;
use arca_core::store::{verified_get, BlobStore, StoreError};
use reqwest::{Client, Method, StatusCode, Url};
use warden_truthid::crypto::{canonical_public_key, ecies_decrypt, ecies_encrypt, generate_ecies_keypair, EciesKeyPair};

use crate::arca_mode::{load_mode, mode_path_for, state_path_for, store_path_for};
use crate::lock::SyncLock;
use crate::SyncEngine;

pub use warden_truthid::crypto::{key_fingerprint, verification_code};

/// Hex digits of the manifest hash the head code carries (128 bits), and of the fingerprint (`key_fingerprint`, 64 bits).
pub(crate) const HEAD_CODE_HEX: usize = 32;
pub(crate) const FINGERPRINT_HEX: usize = 16;

/// The head code of a manifest: the first 32 hex digits of its hash, in groups of four (`0123-4567-...`).
pub fn head_code(id: &ObjectId) -> String {
    let hex: String = id.hash.iter().take(HEAD_CODE_HEX / 2).map(|byte| format!("{byte:02x}")).collect();
    hex.as_bytes().chunks(4).map(|group| std::str::from_utf8(group).unwrap_or_default()).collect::<Vec<_>>().join("-")
}

/// P215 PR 3: the one reading of the pairing record shared by the cycle and the pairing role/repair predicate.
pub(crate) enum AnchorRecordStatus {
    Missing,
    Whole(DeviceState),
    Broken,
    Unreadable(arca_core::engine::EngineError),
}

pub(crate) fn anchor_record_status(path: &std::path::Path) -> AnchorRecordStatus {
    match DeviceState::load(path) {
        Ok(None) => AnchorRecordStatus::Missing,
        Ok(Some(state)) => AnchorRecordStatus::Whole(state),
        Err(arca_core::engine::EngineError::CorruptState) => AnchorRecordStatus::Broken,
        Err(error) => AnchorRecordStatus::Unreadable(error),
    }
}

/// P215 PR 3: whether the pairing record is the damaged one of `AnchorError::BrokenRecord` (the rule of `pairing_anchor`):
/// `DeviceState::load` says `CorruptState` (bad JSON, a folder or a link in its place) or the anchor is of a later key epoch.
/// Unreadable (I/O), absent or an anchor of an older/current epoch is not damaged.
pub(crate) fn pairing_record_is_broken(path: &std::path::Path, key_epoch: u32) -> bool {
    match anchor_record_status(path) {
        AnchorRecordStatus::Whole(anchor) => anchor.key_epoch > key_epoch,
        AnchorRecordStatus::Broken => true,
        AnchorRecordStatus::Missing => false,
        AnchorRecordStatus::Unreadable(_) => true,
    }
}

/// What can be reached from one manifest in the store (P215).
pub(crate) struct History {
    pub(crate) reached: HashSet<[u8; 32]>,
    /// Named, and not in the store.
    pub(crate) absent: Vec<[u8; 32]>,
    /// Some manifest is in the store and does not open: what is under it cannot be told.
    pub(crate) unopened: bool,
}

/// Walks every parent from `from`. Unlike `missing_parents`, a manifest that is there and does not open is not skipped: it counts
/// against the history, or a damaged one would pass for a whole one.
pub(crate) async fn history_of(store: &DiskStore, keys: &EpochKeys, from: [u8; 32]) -> Result<History, StoreError> {
    let mut history = History { reached: HashSet::new(), absent: Vec::new(), unopened: false };
    let mut next = vec![from];
    while let Some(hash) = next.pop() {
        if !history.reached.insert(hash) {
            continue;
        }
        let bytes = match verified_get(store, &ObjectId { kind: ObjectKind::Manifest, hash }).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                history.absent.push(hash);
                continue;
            }
            Err(StoreError::Corrupt | StoreError::Unavailable(std::io::ErrorKind::InvalidData)) => {
                history.unopened = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        match Manifest::open(keys, &bytes) {
            Ok(manifest) => next.extend(manifest.base_version.iter().chain(&manifest.merged_from).map(|parent| parent.0)),
            Err(_) => history.unopened = true,
        }
    }
    Ok(history)
}

impl SyncEngine {
    /// P215: the version this device accepted under its current key, for the new device to check at the pairing. `None` when there
    /// is no accepted version of this key to show (the mode is off, no cycle accepted one yet, or the record is of an earlier key).
    /// Refuses when the record or the local history cannot be read as a whole: showing no head then would silently drop the check,
    /// and showing a head whose parents are missing sends the new device to a cycle it can only fail.
    pub async fn arca_pairing_head(&self) -> anyhow::Result<Option<ObjectId>> {
        // The mode is read before the lock: a vault not in arca mode has nothing to show and must not wait behind an old sync (or need
        // the lock file created) just to pair with the ordinary flow.
        let Some(_mode) = load_mode(&mode_path_for(&self.manifest_path))? else { return Ok(None) };
        let _one_sync_at_a_time = SyncLock::acquire(&crate::lock::lock_path_for(&self.manifest_path)).await?;
        let secrets = self.load_secrets()?;
        let state = match DeviceState::load(&state_path_for(&self.manifest_path)) {
            Ok(Some(state)) => state,
            Ok(None) => return Ok(None),
            Err(arca_core::engine::EngineError::CorruptState) => anyhow::bail!("the accepted version record is damaged"),
            Err(error) => return Err(anyhow::Error::from(error).context("reading the accepted version record")),
        };
        if state.key_epoch < secrets.key_epoch {
            return Ok(None);
        }
        if state.key_epoch > secrets.key_epoch {
            anyhow::bail!("the accepted version record is of a later key epoch than this device's key");
        }
        let store_path = store_path_for(&self.manifest_path);
        if !store_path.exists() {
            anyhow::bail!("the local vault history is missing (there is no local store)");
        }
        let store = DiskStore::open(store_path)?;
        let keys = EpochKeys::derive(&VaultKey::from_bytes(secrets.vault_key), secrets.key_epoch);
        let history = history_of(&store, &keys, state.last_accepted.0).await.map_err(|error| anyhow::anyhow!("reading the local vault history: {error}"))?;
        if !history.absent.is_empty() || history.unopened {
            let missing = history.absent.len();
            anyhow::bail!(
                "the local vault history is not whole ({} version(s) missing{})",
                missing,
                if history.unopened { ", and at least one cannot be opened" } else { "" }
            );
        }
        Ok(Some(ObjectId { kind: ObjectKind::Manifest, hash: state.last_accepted.0 }))
    }
}

/// The most a grant can be (ECIES of 32 bytes is 93) and a little more; anything bigger is not what the hub documents.
const MAX_GRANT_BYTES: usize = 8 * 1024;
/// A list of offers: at most a handful of small objects.
const MAX_LIST_BYTES: usize = 64 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a pairing call did not go through. `Display` is meant for the person.
#[derive(Debug)]
pub enum PairingError {
    /// `http` to a host that is not this computer, without having said that is fine: the device token would travel in the clear.
    InsecureUrl,
    /// Not a hub address (no host, credentials in it, a path or a query).
    BadUrl,
    /// The hub does not offer the arca routes (`404`): it was not started with `--arca`.
    NotAvailable,
    /// `401`: the token is not one this hub issued.
    Unauthorized,
    /// `403`: this device is not approved on the hub (pending or revoked).
    Forbidden,
    /// `409`: the offer holds another key now.
    Conflict,
    /// `404` on a grant: that device has no live offer.
    NoOffer,
    /// The typed verification code is not the offer's.
    CodeMismatch,
    /// The typed fingerprint is not the key's.
    FingerprintMismatch,
    /// The typed head code names no single manifest of the vault the key opens at the key's epoch (P215).
    HeadMismatch,
    /// The old device showed `none`, but the hub already holds versions of this vault: the old device must sync first (P215).
    NoneWithHistory,
    /// The key could not be stored on this device (it already has one, or the disk refused).
    Adopt(String),
    /// Anything else: network, an answer that is not what the hub documents, a hub that is full or unavailable.
    Hub(String),
}

impl std::fmt::Display for PairingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PairingError::InsecureUrl => write!(f, "this hub address is plain http to another computer: the device token would travel unencrypted"),
            PairingError::BadUrl => write!(f, "that is not a hub address (expected https://host[:port], with no user, path or query)"),
            PairingError::NotAvailable => write!(f, "this hub does not offer the arca routes (start it with --arca)"),
            PairingError::Unauthorized => write!(f, "the hub does not know this device's token"),
            PairingError::Forbidden => write!(f, "this device is not approved on the hub"),
            PairingError::Conflict => write!(f, "the other device made a new offer in the meantime; list the offers again"),
            PairingError::NoOffer => write!(f, "that device has no offer waiting (it expired, or was used)"),
            PairingError::CodeMismatch => write!(f, "that is not the code of this offer"),
            PairingError::FingerprintMismatch => write!(f, "that is not the fingerprint of the key that arrived; nothing was stored"),
            PairingError::HeadMismatch => write!(f, "that is not the head code of a version of this vault on the hub; nothing was stored. Check the text on the old device, and whether it has synced; if both are right, do not trust this hub"),
            PairingError::NoneWithHistory => write!(f, "the old device showed none, but the hub already holds manifests: sync the old device first, then pair again"),
            PairingError::Adopt(why) => write!(f, "could not store the key on this device: {why}"),
            PairingError::Hub(why) => write!(f, "the hub call failed: {why}"),
        }
    }
}

impl std::error::Error for PairingError {}

/// Where the hub is and the token it issued to this device. Never shows the token in `Debug`.
#[derive(Clone)]
pub struct HubAccess {
    base: Url,
    token: String,
}

impl HubAccess {
    /// `https` to any host, `http` only to this computer (`127.0.0.1`, `::1`, `localhost`).
    pub fn new(url: &str, device_token: &str) -> Result<Self, PairingError> {
        Self::parse(url, device_token, false)
    }

    /// Same, but also `http` to another host: the token travels in the clear (the name is on purpose).
    pub fn new_allowing_insecure_http(url: &str, device_token: &str) -> Result<Self, PairingError> {
        Self::parse(url, device_token, true)
    }

    fn parse(url: &str, device_token: &str, allow_insecure: bool) -> Result<Self, PairingError> {
        let parsed = Url::parse(url.trim()).map_err(|_| PairingError::BadUrl)?;
        let plain = match parsed.scheme() {
            "https" => false,
            "http" => true,
            _ => return Err(PairingError::BadUrl),
        };
        if parsed.host().is_none() || !parsed.username().is_empty() || parsed.password().is_some() || !matches!(parsed.path(), "" | "/") || parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(PairingError::BadUrl);
        }
        if plain && !allow_insecure && !is_this_computer(&parsed) {
            return Err(PairingError::InsecureUrl);
        }
        Ok(Self { base: parsed, token: device_token.to_string() })
    }

    /// A read-only view of the hub's manifests, to find the key epoch (`Received::confirm`), over the same client rules as the
    /// pairing calls (`ring`, no redirect, no proxy).
    pub fn manifests(&self) -> HubManifests<'_> {
        HubManifests { access: self }
    }

    /// `https://hub:port/arca/v1/pairing/<tail...>`, each part percent-encoded as one path segment.
    fn url(&self, tail: &[&str]) -> Url {
        self.url_under("pairing", tail)
    }

    /// `https://hub:port/arca/v1/<section>/<tail...>`.
    fn url_under(&self, section: &str, tail: &[&str]) -> Url {
        let mut url = self.base.clone();
        {
            let mut segments = url.path_segments_mut().expect("an http(s) address can have a path");
            segments.clear().extend(["arca", "v1", section]).extend(tail);
        }
        url
    }

    async fn send(&self, method: Method, url: Url, body: Option<Vec<u8>>, content_type: &str, cap: usize) -> Result<(StatusCode, Vec<u8>), PairingError> {
        let client = Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().timeout(REQUEST_TIMEOUT).build().map_err(|e| PairingError::Hub(e.to_string()))?;
        let mut request = client.request(method, url).bearer_auth(&self.token);
        if let Some(body) = body {
            request = request.header("Content-Type", content_type).body(body);
        }
        let mut response = request.send().await.map_err(|e| PairingError::Hub(e.without_url().to_string()))?;
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| PairingError::Hub(e.without_url().to_string()))? {
            if body.len() + chunk.len() > cap {
                return Err(PairingError::Hub("the hub's answer is bigger than it documents".into()));
            }
            body.extend_from_slice(&chunk);
        }
        Ok((status, body))
    }
}

/// Most ids one `list` page may hold, pages one `list` may follow, ids one `list` may gather: the hub is not trusted, so a lie
/// cannot make this device loop or hold more than arca's own client would (`arca_core::hub`).
const LIST_PAGE_LIMIT: usize = 1000;
const MAX_LIST_PAGES: usize = 10_000;
const MAX_LIST_IDS: usize = 1_000_000;
const MAX_LIST_PAGE_BYTES: usize = 1 << 20;

#[derive(serde::Deserialize)]
struct ListPage {
    ids: Vec<String>,
    next: Option<String>,
}

/// What `HubAccess::manifests` returns: `list` and `get` of manifests, which is all `discover_epoch` asks. Writing is refused, so
/// the pairing cannot change the hub through it. A copy of the part of arca's `HubStore` the mobile bridge cannot take (its `hub`
/// feature brings `aws-lc-rs`).
pub struct HubManifests<'a> {
    access: &'a HubAccess,
}

fn unavailable(kind: std::io::ErrorKind) -> arca_core::store::StoreError {
    arca_core::store::StoreError::Unavailable(kind)
}

/// Failures of a read: no token or an unapproved device, and everything else.
fn read_failure(status: StatusCode) -> arca_core::store::StoreError {
    match status.as_u16() {
        401 | 403 => unavailable(std::io::ErrorKind::PermissionDenied),
        _ => unavailable(std::io::ErrorKind::Other),
    }
}

impl arca_core::store::BlobStore for HubManifests<'_> {
    async fn put(&self, _: &arca_core::object::ObjectId, _: &[u8]) -> Result<(), arca_core::store::StoreError> {
        Err(unavailable(std::io::ErrorKind::Unsupported))
    }

    async fn get(&self, id: &arca_core::object::ObjectId) -> Result<Option<Vec<u8>>, arca_core::store::StoreError> {
        let tail = id.to_string();
        let parts: Vec<&str> = tail.split('/').collect();
        let cap = arca_core::server::MAX_MANIFEST_OBJECT_BYTES as usize;
        let (status, body) = self.access.send(Method::GET, self.access.url_under("objects", &parts), None, "", cap).await.map_err(|_| unavailable(std::io::ErrorKind::Other))?;
        match status.as_u16() {
            200 => Ok(Some(body)),
            404 => Ok(None),
            _ => Err(read_failure(status)),
        }
    }

    async fn has(&self, _: &arca_core::object::ObjectId) -> Result<bool, arca_core::store::StoreError> {
        Err(unavailable(std::io::ErrorKind::Unsupported))
    }

    async fn list(&self, kind: arca_core::object::ObjectKind) -> Result<Vec<arca_core::object::ObjectId>, arca_core::store::StoreError> {
        let invalid = || unavailable(std::io::ErrorKind::InvalidData);
        // The prefix of an object key in the hub's routes (`blob/<hex>`, `manifest/<hex>`).
        let name = match kind {
            arca_core::object::ObjectKind::Blob => "blob",
            arca_core::object::ObjectKind::Manifest => "manifest",
        };
        let mut out: Vec<arca_core::object::ObjectId> = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut url = self.access.url_under("objects", &[]);
            url.query_pairs_mut().append_pair("kind", name).append_pair("limit", &LIST_PAGE_LIMIT.to_string());
            if let Some(after) = &after {
                url.query_pairs_mut().append_pair("after", after);
            }
            let (status, body) = self.access.send(Method::GET, url, None, "", MAX_LIST_PAGE_BYTES).await.map_err(|_| unavailable(std::io::ErrorKind::Other))?;
            if status.as_u16() != 200 {
                return Err(read_failure(status));
            }
            let page: ListPage = serde_json::from_slice(&body).map_err(|_| invalid())?;
            // The hub is an untrusted input: ids in hex, strictly increasing and after `after`; `next` must move forward.
            let mut last = after.clone();
            for hex in &page.ids {
                let id: arca_core::object::ObjectId = format!("{name}/{hex}").parse().map_err(|_| invalid())?;
                if last.as_ref().is_some_and(|l| hex <= l) {
                    return Err(invalid());
                }
                last = Some(hex.clone());
                out.push(id);
                if out.len() > MAX_LIST_IDS {
                    return Err(invalid());
                }
            }
            let Some(next) = page.next else {
                return Ok(out);
            };
            let next_ok = format!("{name}/{next}").parse::<arca_core::object::ObjectId>().is_ok() && !page.ids.is_empty() && last.as_ref().is_none_or(|l| next >= *l);
            if !next_ok {
                return Err(invalid());
            }
            after = Some(next);
        }
        Err(invalid())
    }

    async fn delete(&self, _: &arca_core::object::ObjectId) -> Result<(), arca_core::store::StoreError> {
        Err(unavailable(std::io::ErrorKind::Unsupported))
    }

    fn capabilities(&self) -> arca_core::store::Capabilities {
        arca_core::store::Capabilities::new(true)
    }
}

fn is_this_computer(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

impl std::fmt::Debug for HubAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubAccess").field("base", &self.base.as_str()).field("token", &"<redacted>").finish()
    }
}

/// What the statuses every route can answer mean; `None`: the caller decides (a `404` means something different per route).
fn common_failure(status: StatusCode) -> Option<PairingError> {
    match status.as_u16() {
        401 => Some(PairingError::Unauthorized),
        403 => Some(PairingError::Forbidden),
        409 => Some(PairingError::Conflict),
        507 => Some(PairingError::Hub("the hub has too many offers waiting for this owner".into())),
        503 => Some(PairingError::Hub("the hub is busy or its storage is unavailable; try again".into())),
        s if s >= 400 => Some(PairingError::Hub(format!("the hub refused the call ({s})"))),
        _ => None,
    }
}

/// The one status a route documents for success. A redirect (not followed), a bare `200` where a `204` is documented, or a `202` from
/// a proxy in front of the hub are not "stored": the person must not be told it worked.
fn require(status: StatusCode, documented: u16) -> Result<(), PairingError> {
    if status.as_u16() == documented {
        Ok(())
    } else {
        Err(PairingError::Hub(format!("the hub answered with an unexpected status ({})", status.as_u16())))
    }
}

/// What the person typed, as it is compared: no spaces, no dashes, lowercase.
fn normalized(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace() && *c != '-').flat_map(char::to_lowercase).collect()
}

/// B's side: the offer this device made, and the key pair that lives only here.
pub struct Offer {
    device_id: String,
    pair: EciesKeyPair,
}

impl Offer {
    /// Makes a key pair and publishes its public half as this device's offer, replacing the one it had.
    pub async fn publish(access: &HubAccess, device_id: &str) -> Result<Offer, PairingError> {
        let pair = generate_ecies_keypair();
        let body = serde_json::to_vec(&serde_json::json!({ "public_key": pair.public_hex })).map_err(|e| PairingError::Hub(e.to_string()))?;
        let (status, _) = access.send(Method::PUT, access.url(&["offer"]), Some(body), "application/json", MAX_GRANT_BYTES).await?;
        if status == StatusCode::NOT_FOUND {
            return Err(PairingError::NotAvailable);
        }
        if let Some(failure) = common_failure(status) {
            return Err(failure);
        }
        require(status, 204)?;
        Ok(Offer { device_id: device_id.to_string(), pair })
    }

    /// What B shows, for the person to type on A.
    pub fn code(&self) -> String {
        verification_code(&self.device_id, &self.pair.public_hex)
    }

    /// One try at reading the grant: `None` while there is none (or after it was read, or expired).
    pub async fn receive(&self, access: &HubAccess) -> Result<Option<Received>, PairingError> {
        let (status, body) = access.send(Method::GET, access.url(&["grant"]), None, "", MAX_GRANT_BYTES).await?;
        if status == StatusCode::NOT_FOUND {
            // The hub says "no grant" when the route exists; any other 404 is a hub without the routes.
            return if String::from_utf8_lossy(&body).contains("no grant") { Ok(None) } else { Err(PairingError::NotAvailable) };
        }
        if let Some(failure) = common_failure(status) {
            return Err(failure);
        }
        require(status, 200)?;
        let plain = ecies_decrypt(&body, &self.pair.secret).map_err(|_| PairingError::Hub("the grant could not be decrypted with this device's key".into()))?;
        let key: [u8; 32] = plain.try_into().map_err(|_| PairingError::Hub("the grant is not a 32-byte key".into()))?;
        Ok(Some(Received { key }))
    }
}

impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Offer").field("device_id", &self.device_id).field("secret", &"<redacted>").finish()
    }
}

/// A's side: an offer the hub lists. What is in it is what the hub says; the person is the one who checks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOffer {
    pub device_id: String,
    pub public_key: String,
}

impl PendingOffer {
    /// What this device computes from what the hub gave it, for A to show (and compare with what B shows).
    pub fn code(&self) -> String {
        verification_code(&self.device_id, &self.public_key)
    }
}

/// The offers waiting for the caller's owner, by device id.
pub async fn list_offers(access: &HubAccess) -> Result<Vec<PendingOffer>, PairingError> {
    let (status, body) = access.send(Method::GET, access.url(&["offers"]), None, "", MAX_LIST_BYTES).await?;
    if status == StatusCode::NOT_FOUND {
        return Err(PairingError::NotAvailable);
    }
    if let Some(failure) = common_failure(status) {
        return Err(failure);
    }
    require(status, 200)?;
    let json: serde_json::Value = serde_json::from_slice(&body).map_err(|_| PairingError::Hub("the list of offers is not what the hub documents".into()))?;
    let offers = json["offers"].as_array().ok_or_else(|| PairingError::Hub("the list of offers is not what the hub documents".into()))?;
    offers
        .iter()
        .map(|offer| match (offer["device_id"].as_str(), offer["public_key"].as_str()) {
            (Some(device_id), Some(public_key)) => Ok(PendingOffer { device_id: device_id.to_string(), public_key: public_key.to_string() }),
            _ => Err(PairingError::Hub("an offer is not what the hub documents".into())),
        })
        .collect()
}

/// Encrypts `vault_key` to the offer's key and leaves it on the hub. `typed_code` is what the person typed after reading it on
/// B; if it is not this offer's `verification_code` the call fails with `CodeMismatch` **before any request**.
pub async fn grant(access: &HubAccess, offer: &PendingOffer, typed_code: &str, vault_key: &[u8; 32]) -> Result<(), PairingError> {
    if normalized(typed_code) != normalized(&offer.code()) {
        return Err(PairingError::CodeMismatch);
    }
    let public_key = canonical_public_key(&offer.public_key).map_err(|_| PairingError::Hub("the offer's public key is not a valid key".into()))?;
    let blob = ecies_encrypt(vault_key, &public_key).map_err(|_| PairingError::Hub("could not encrypt the key to the offer".into()))?;
    let mut url = access.url(&["grant", &offer.device_id]);
    url.query_pairs_mut().append_pair("key", &public_key);
    let (status, body) = access.send(Method::PUT, url, Some(blob), "application/octet-stream", MAX_GRANT_BYTES).await?;
    if status == StatusCode::NOT_FOUND {
        return if String::from_utf8_lossy(&body).contains("no offer") { Err(PairingError::NoOffer) } else { Err(PairingError::NotAvailable) };
    }
    if let Some(failure) = common_failure(status) {
        return Err(failure);
    }
    require(status, 204)
}

/// B's side: a key that came through the hub and is not trusted yet. Nothing is written until `confirm`.
pub struct Received {
    key: [u8; 32],
}

impl Received {
    /// Adopts the key on `engine` if the person typed what A showed: this key's `key_fingerprint` followed by the head code of the
    /// version A accepted, or `none`. A wrong fingerprint is `FingerprintMismatch`; a missing or wrong head code is `HeadMismatch`;
    /// `none` while the hub already holds versions of this vault is `NoneWithHistory`. In all of them nothing is written.
    ///
    /// The key epoch is found, not assumed (warden ADR 0002): the highest epoch in which a manifest of `store` opens with
    /// the key. A store with no manifest is a vault that never wrote one, so epoch 0. A key that opens none of the manifests
    /// is refused (`Adopt`), and a store that cannot be read is `Hub`; in both cases nothing is written.
    ///
    /// With a head code, the named manifest has to be the only one the hub holds with that hash prefix and has to open with the
    /// key at that epoch; it becomes `arca_anchor.json` (P215) before the key is saved. `none` removes any leftover anchor.
    pub async fn confirm<S: arca_core::store::BlobStore>(self, typed: &str, store: &S, engine: &SyncEngine) -> Result<(), PairingError> {
        let all = normalized(typed);
        // Counted in characters, not bytes: the person may have typed anything, and a byte index could fall inside a character.
        let split = all.char_indices().nth(FINGERPRINT_HEX).map_or(all.len(), |(at, _)| at);
        let (typed_fingerprint, typed_head) = all.split_at(split);
        if typed_fingerprint != normalized(&key_fingerprint(&self.key)) {
            return Err(PairingError::FingerprintMismatch);
        }
        let key = VaultKey::from_bytes(self.key);
        let (epoch, anchor) = if typed_head == "none" {
            // Decided by what the hub lists, not by whether the key opens it: any manifest means there is a history this device would
            // take without an anchor, even one of another vault/key.
            let ids = store.list(ObjectKind::Manifest).await.map_err(|e| PairingError::Hub(e.to_string()))?;
            if !ids.is_empty() {
                return Err(PairingError::NoneWithHistory);
            }
            (0, None)
        } else {
            let epoch = match discover_epoch(store, &key).await {
                Ok(found) => found.epoch,
                Err(DiscoverError::Empty) => 0,
                Err(DiscoverError::NoneOpens) => return Err(PairingError::Adopt("this key opens none of the vault's manifests".into())),
                Err(DiscoverError::Store(e)) => return Err(PairingError::Hub(e.to_string())),
            };
            (epoch, Some(find_head(store, &key, epoch, typed_head).await?))
        };
        engine.adopt_vault_key_anchored(self.key, epoch, anchor).await.map_err(|e| PairingError::Adopt(e.to_string()))
    }

    /// The key, if `typed_fingerprint` is its `key_fingerprint` (same check as `confirm`, same normalization); otherwise
    /// `FingerprintMismatch`. For the key swap (`arca_key_swap`), which does its own writing after more checks. Nothing is written.
    pub(crate) fn into_key_if_fingerprint_matches(self, typed_fingerprint: &str) -> Result<[u8; 32], PairingError> {
        if normalized(typed_fingerprint) != normalized(&key_fingerprint(&self.key)) {
            return Err(PairingError::FingerprintMismatch);
        }
        Ok(self.key)
    }

    /// A `Received` for tests of what `confirm` does with the key.
    #[cfg(test)]
    pub(crate) fn from_key_for_test(key: [u8; 32]) -> Self {
        Self { key }
    }
}

/// The manifest of `store` whose head code the person typed (already normalized): exactly one, and it has to open with `key` at
/// `epoch`. Anything else is `HeadMismatch`; a store failure is `Hub`.
async fn find_head<S: BlobStore>(store: &S, key: &VaultKey, epoch: u32, typed_head: &str) -> Result<ObjectId, PairingError> {
    if typed_head.chars().count() != HEAD_CODE_HEX {
        return Err(PairingError::HeadMismatch);
    }
    let ids = store.list(ObjectKind::Manifest).await.map_err(|e| PairingError::Hub(e.to_string()))?;
    let mut matching = ids.into_iter().filter(|id| normalized(&head_code(id)) == typed_head);
    let id = match (matching.next(), matching.next()) {
        (Some(id), None) => id,
        _ => return Err(PairingError::HeadMismatch),
    };
    let bytes = match verified_get(store, &id).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) | Err(StoreError::Corrupt | StoreError::Unavailable(std::io::ErrorKind::InvalidData)) => return Err(PairingError::HeadMismatch),
        Err(error) => return Err(PairingError::Hub(error.to_string())),
    };
    if Manifest::open(&EpochKeys::derive(key, epoch), &bytes).is_err() {
        return Err(PairingError::HeadMismatch);
    }
    Ok(id)
}

impl std::fmt::Debug for Received {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Received(<redacted>)")
    }
}

// ---------- restoring from the 24 words (warden ADR 0007, P225) ----------

/// Why the 24 words were not adopted. Each screen says it in its own words. Nothing is written when one of these is returned,
/// except by `FoundKey::adopt`'s `Failed`, which may come after the key was saved.
#[derive(Debug)]
pub enum RestoreRefusal {
    /// This device already has a key.
    HasKey,
    /// A key file is there and cannot be read (or the path is a link that leads nowhere).
    KeyUnreadable(PathBuf),
    /// Files of an earlier arca vault are still here, without a key.
    Leftovers(Vec<PathBuf>),
    /// The vault folder has files the first snapshot would take, which would win over the hub's in a conflict.
    VaultHasFiles,
    BadPhrase(PhraseError),
    /// The hub showed no manifest at all.
    EmptyHub,
    /// The hub showed manifests and the words open none.
    NoneOpens,
    Failed(anyhow::Error),
}

/// How long saving the key waits for another process that holds the sync lock: a person is at the screen.
const RESTORE_LOCK_WAIT: Duration = Duration::from_secs(5);

/// Whether this device may take a key from the 24 words: it has no key, nothing is left of an earlier arca vault, and the vault
/// folder holds nothing but the search index. What cannot be looked at is never read as "not there".
pub async fn restore_precheck(engine: &SyncEngine) -> Result<(), RestoreRefusal> {
    let secrets = &engine.secrets_path;
    match std::fs::symlink_metadata(secrets) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(RestoreRefusal::KeyUnreadable(secrets.clone())),
        Ok(_) => {
            return Err(match crate::manifest::load_secrets(secrets) {
                Ok(Some(_)) => RestoreRefusal::HasKey,
                _ => RestoreRefusal::KeyUnreadable(secrets.clone()),
            })
        }
    }
    let left = leftovers(engine);
    if !left.is_empty() {
        return Err(RestoreRefusal::Leftovers(left));
    }
    vault_has_nothing(engine.vault.root().clone()).await
}

/// What an earlier arca vault leaves behind. `.seen`, `.lock`, the verify counter and the conflict copies are not here: they do not
/// change what the restored device does. `sync_manifest.json` is here because saving the key rewrites it.
fn leftovers(engine: &SyncEngine) -> Vec<PathBuf> {
    use crate::arca_mode::{anchor_path_for, folder_path_for, incomplete_path_for, mode_path_for, state_path_for, store_path_for, swap_mark_path_for};

    let manifest = &engine.manifest_path;
    let beside = [
        mode_path_for(manifest),
        state_path_for(manifest),
        manifest.with_file_name("arca_state.json.foreign"),
        store_path_for(manifest),
        folder_path_for(manifest),
        anchor_path_for(manifest),
        incomplete_path_for(manifest),
        swap_mark_path_for(manifest),
        manifest.clone(),
    ];
    let mut left: Vec<PathBuf> = beside
        .into_iter()
        .filter(|path| !matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound))
        .collect();
    // The journal of an interrupted apply lives in the vault folder. A folder that cannot be looked into is refused by the scan
    // that follows, with its cause, so only a journal that is really seen counts here.
    let journal = engine.vault.root().join(".arca-apply-journal");
    if std::fs::symlink_metadata(&journal).is_ok() {
        left.push(journal);
    }
    left
}

/// The search index `warden-core` writes in the vault on every chat turn, an empty vault included (`memory/mod.rs`,
/// `search_semantic_own`). It is derived and rebuilt at will, so a new device where someone only chatted still counts as empty.
/// It does go into the first snapshot, where it may leave a conflict copy of the hub's index on every device; the vault search
/// skips hidden folders, so that copy is not read as a note.
const SEARCH_INDEX: &str = ".warden/semantic_index.json";

/// Refuses a vault folder with a file the first snapshot would take: that snapshot is dated now, so in a conflict it wins over the
/// hub's on every device (arca `merge.rs`). The same scan as `refuse_if_the_vault_was_emptied`.
async fn vault_has_nothing(root: PathBuf) -> Result<(), RestoreRefusal> {
    let unreadable = |why: &dyn std::fmt::Display| RestoreRefusal::Failed(anyhow::anyhow!("the vault folder {} cannot be read: {why}", root.display()));
    let scan_root = root.clone();
    match tokio::task::spawn_blocking(move || arca_core::scan::scan_class_with(Class::Vault, &scan_root, None)).await {
        Ok(Ok(scan)) if scan.candidates.iter().all(|file| file.path == SEARCH_INDEX) => Ok(()),
        Ok(Ok(_)) => Err(RestoreRefusal::VaultHasFiles),
        // Only a root that is really not there counts as empty: a link that leads nowhere is unreadable.
        Ok(Err(error))
            if error.kind() == std::io::ErrorKind::NotFound && matches!(std::fs::symlink_metadata(&root), Err(e) if e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(())
        }
        Ok(Err(error)) => Err(unreadable(&error)),
        Err(error) => Err(unreadable(&error)),
    }
}

/// The key the typed words stand for, not yet looked for on any hub.
pub struct TypedKey(VaultKey);

impl TypedKey {
    pub fn from_phrase(phrase: &str) -> Result<TypedKey, RestoreRefusal> {
        VaultKey::from_phrase(phrase).map(TypedKey).map_err(RestoreRefusal::BadPhrase)
    }

    /// Finds the key epoch in `store` (the hub). Nothing is written. Unlike the pairing, a store with no manifest is a refusal:
    /// there is nothing to restore, and the key would be saved for nothing. The download of every manifest has no total deadline.
    pub async fn find<S: BlobStore>(self, store: &S) -> Result<FoundKey, RestoreRefusal> {
        match discover_epoch(store, &self.0).await {
            Ok(found) => Ok(FoundKey { epoch: found.epoch, newer: !found.newer.is_empty(), key: self.0 }),
            Err(DiscoverError::Empty) => Err(RestoreRefusal::EmptyHub),
            Err(DiscoverError::NoneOpens) => Err(RestoreRefusal::NoneOpens),
            // The `StoreError` stays in the chain: `is_auth_rejected` reads it there.
            Err(DiscoverError::Store(error)) => Err(RestoreRefusal::Failed(anyhow::Error::new(error).context("reading the hub"))),
        }
    }
}

/// A key that opens what a hub showed, not yet saved.
pub struct FoundKey {
    key: VaultKey,
    epoch: u32,
    newer: bool,
}

impl FoundKey {
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Whether the hub has manifests marked as newer than `epoch` that the words do not open. The mark is not authenticated.
    pub fn has_newer(&self) -> bool {
        self.newer
    }

    /// Saves the key on this device, after looking at it again under the sync lock: the person may have taken any time to
    /// answer. `init_fresh` and the pairings do not take this lock, so a race with them stays possible.
    pub async fn adopt(self, engine: &SyncEngine) -> Result<(), RestoreRefusal> {
        let lock = crate::lock::lock_path_for(&engine.manifest_path);
        let _one_at_a_time = crate::lock::SyncLock::acquire_with_timeout(&lock, RESTORE_LOCK_WAIT).await.map_err(RestoreRefusal::Failed)?;
        restore_precheck(engine).await?;
        engine.adopt_vault_key(*self.key.export_bytes(), self.epoch).map_err(RestoreRefusal::Failed)
    }
}

impl std::fmt::Debug for TypedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TypedKey(<redacted>)")
    }
}

impl std::fmt::Debug for FoundKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoundKey").field("epoch", &self.epoch).field("newer", &self.newer).finish_non_exhaustive()
    }
}
