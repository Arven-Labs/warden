//! `warden_sync::arca_pairing_flow` (the conversation with a person) against the real hub. The "person" is a script: it types
//! what it is told to, and records what the flow showed and asked, so the tests can check what reached the hub and the disk.

mod support;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use warden_core::memory::Vault;
use warden_core::orchestrator::Orchestrator;
use warden_server::arca_api::ArcaLimits;
use warden_server::{PairingProof, PairingStore, Server};
use warden_sync::arca_mode::{anchor_path_for, store_path_for};
use warden_sync::arca_pairing::{head_code, key_fingerprint, list_offers, HubAccess, Offer, PairingError, PendingOffer};
use warden_sync::arca_pairing_flow::{channel_prompts, run_grant, run_offer, Ask, FlowError, PairEvent, PairReply, PairingPrompts, PairingSide, Shown, Wait};
use warden_sync::arca_sync::{BlobStore, HubStore};
use warden_sync::SyncEngine;

struct Hub {
    addr: SocketAddr,
    devices: PairingStore,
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
}

async fn hub() -> Hub {
    let dir = support::unique_temp_dir("warden-server-arca-pairing-flow");
    let orchestrator = Orchestrator::new(Arc::new(support::MockProvider::replying("hi")), Arc::new(Vault::new(dir.join("vault"))));
    let devices_path = dir.join("devices.json");
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), "test-key", "Test Hub", Arc::new(orchestrator), dir.join("conversations"), devices_path.clone())
        .await
        .unwrap()
        .with_arca_limits(dir.join("arca"), ArcaLimits::default());
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.serve());
    Hub { addr, devices: PairingStore::new(devices_path) }
}

impl Hub {
    fn approved(&self, id: &str) -> HubAccess {
        let proof = if self.devices.list().unwrap().is_empty() {
            PairingProof::PairingKey
        } else {
            PairingProof::Invite(self.devices.create_invite("test", Duration::from_secs(60)).unwrap())
        };
        let token = self.devices.authenticate_as(id, id, None, proof).unwrap().unwrap().issued_token.unwrap();
        self.devices.approve(id).unwrap();
        HubAccess::new(&format!("http://{}", self.addr), &token).unwrap()
    }
}

fn device_paths(name: &str) -> (Arc<SyncEngine>, PathBuf) {
    let base = support::unique_temp_dir(&format!("warden-sync-flow-{name}"));
    std::fs::create_dir_all(&base).unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = Arc::new(SyncEngine::new(base.join("vault"), base.join("config.toml"), base.join("sync_secrets.json"), manifest));
    (engine, base)
}

fn device(name: &str) -> Arc<SyncEngine> {
    device_paths(name).0
}

fn a_device_with_a_key(name: &str) -> (Arc<SyncEngine>, [u8; 32]) {
    let engine = device(name);
    engine.init_fresh().unwrap();
    let key = engine.export_vault_key().unwrap();
    (engine, key)
}

/// A person at one device: what they type is fixed in advance (`None` = they give up), and what the flow showed and asked is kept.
#[derive(Default)]
struct Script {
    pick: Option<usize>,
    typed: Option<String>,
    shown: Vec<Shown>,
    asked: Vec<Ask>,
    /// The person gives up during this pause (1 = the first), if set.
    cancel_at_wait: Option<usize>,
    waits: usize,
}

impl PairingPrompts for Script {
    async fn wait(&mut self, pause: Duration) -> Wait {
        self.waits += 1;
        tokio::time::sleep(pause).await;
        if self.cancel_at_wait.is_some_and(|at| self.waits >= at) {
            Wait::Cancelled
        } else {
            Wait::Continue
        }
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
const WRONG: &str = "0000-0000-0000-0000";

fn pairing_error(result: Result<(), FlowError>) -> PairingError {
    match result {
        Err(FlowError::Pairing(e)) => e,
        other => panic!("expected a pairing error, got {other:?}"),
    }
}

/// B's offer as the hub lists it for A (waits for B to have published).
async fn wait_for_offer(a: &HubAccess) -> PendingOffer {
    for _ in 0..250 {
        if let Some(offer) = list_offers(a).await.unwrap().into_iter().next() {
            return offer;
        }
        tokio::time::sleep(POLL).await;
    }
    panic!("B never published its offer");
}

#[tokio::test]
async fn the_key_moves_when_the_person_types_both_codes_right() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, key) = a_device_with_a_key("a");
    let b_engine = device("b");

    // B waits; the person will type A's fingerprint on it in another spelling.
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move {
            let mut script = Script { typed: Some(format!("{} none", key_fingerprint(&key)).to_uppercase().replace('-', " ")), ..Script::default() };
            let result = run_offer(&b, "dev-b", &b_engine, &mut script, POLL, WAIT).await;
            (result, script)
        }
    });

    // The person reads B's code on B's screen and types it on A.
    let offer = wait_for_offer(&a).await;
    let mut a_script = Script { pick: Some(0), typed: Some(offer.code().to_uppercase()), ..Script::default() };
    run_grant(&a, &a_engine, &mut a_script).await.unwrap();

    assert_eq!(a_script.asked, vec![Ask::CodeShownByTheNewDevice]);
    assert_eq!(a_script.shown, vec![Shown::KeyFingerprint(format!("{} none", key_fingerprint(&key)))], "A shows the fingerprint and none when it has no accepted version");

    let (b_result, b_script) = b_task.await.unwrap();
    b_result.unwrap();
    assert_eq!(b_script.asked, vec![Ask::FingerprintShownByTheOldDevice]);
    assert_eq!(b_script.shown, vec![Shown::OfferCode(offer.code())], "B shows its code, the one A computes from what the hub gave it");
    assert_eq!(b_engine.export_vault_key().unwrap(), key);
}

#[tokio::test]
async fn a_wrong_code_typed_on_the_giving_side_grants_nothing() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, _key) = a_device_with_a_key("a");
    let b_engine = device("b");
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut Script { typed: Some(WRONG.into()), ..Script::default() }, POLL, Duration::from_millis(400)).await }
    });

    wait_for_offer(&a).await;
    let mut a_script = Script { pick: Some(0), typed: Some(WRONG.into()), ..Script::default() };
    let result = run_grant(&a, &a_engine, &mut a_script).await;

    assert!(matches!(pairing_error(result), PairingError::CodeMismatch));
    assert!(a_script.shown.is_empty(), "A shows no fingerprint when it did not grant");
    // Nothing was granted: B waits until its time runs out.
    assert!(matches!(b_task.await.unwrap(), Err(FlowError::TimedOut)));
    assert!(!b_engine.is_initialized());
}

#[tokio::test]
async fn a_wrong_fingerprint_typed_on_the_receiving_side_stores_nothing() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, _key) = a_device_with_a_key("a");
    let b_engine = device("b");
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut Script { typed: Some(WRONG.into()), ..Script::default() }, POLL, WAIT).await }
    });

    let offer = wait_for_offer(&a).await;
    run_grant(&a, &a_engine, &mut Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() }).await.unwrap();

    assert!(matches!(pairing_error(b_task.await.unwrap()), PairingError::FingerprintMismatch));
    assert!(!b_engine.is_initialized(), "nothing is written when the fingerprint is wrong");
}

#[tokio::test]
async fn giving_up_when_asked_for_the_code_grants_nothing() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, _key) = a_device_with_a_key("a");
    let b_engine = device("b");
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut Script::default(), POLL, Duration::from_millis(400)).await }
    });

    wait_for_offer(&a).await;
    let result = run_grant(&a, &a_engine, &mut Script { pick: Some(0), typed: None, ..Script::default() }).await;

    assert!(matches!(result, Err(FlowError::Cancelled)), "{result:?}");
    assert!(matches!(b_task.await.unwrap(), Err(FlowError::TimedOut)));
}

#[tokio::test]
async fn with_no_offer_waiting_the_person_is_not_asked_anything() {
    let hub = hub().await;
    let a = hub.approved("dev-a");
    let (a_engine, _key) = a_device_with_a_key("a");
    let mut script = Script { pick: Some(0), typed: Some(WRONG.into()), ..Script::default() };

    let result = run_grant(&a, &a_engine, &mut script).await;

    assert!(matches!(result, Err(FlowError::NoOffers)), "{result:?}");
    assert!(script.asked.is_empty());
}

#[tokio::test]
async fn a_device_with_no_key_cannot_grant_and_is_not_asked_for_the_code() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let no_key = device("no-key");
    let b_engine = device("b");
    let b_task = tokio::spawn(async move { run_offer(&b, "dev-b", &b_engine, &mut Script::default(), POLL, Duration::from_millis(300)).await });

    wait_for_offer(&a).await;
    let mut script = Script { pick: Some(0), typed: Some(WRONG.into()), ..Script::default() };
    let result = run_grant(&a, &no_key, &mut script).await;

    assert!(matches!(result, Err(FlowError::NoKey(_))), "{result:?}");
    assert!(script.asked.is_empty(), "no point asking for a code when there is no key to give");
    let _ = b_task.await;
}

#[tokio::test]
async fn the_new_device_that_hears_nothing_gives_up_without_asking_for_a_fingerprint() {
    let hub = hub().await;
    let b = hub.approved("dev-b");
    let b_engine = device("b");
    let mut script = Script { typed: Some(WRONG.into()), ..Script::default() };

    let result = run_offer(&b, "dev-b", &b_engine, &mut script, POLL, Duration::from_millis(200)).await;

    assert!(matches!(result, Err(FlowError::TimedOut)), "{result:?}");
    assert!(script.asked.is_empty());
    assert!(!b_engine.is_initialized());
}

#[tokio::test]
async fn a_new_device_that_already_has_a_key_does_not_even_make_an_offer() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (b_engine, _key) = a_device_with_a_key("b-with-key");
    let mut script = Script { typed: Some(WRONG.into()), ..Script::default() };

    let result = run_offer(&b, "dev-b", &b_engine, &mut script, POLL, Duration::from_millis(200)).await;

    assert!(matches!(result, Err(FlowError::AlreadyHasKey)), "{result:?}");
    assert!(list_offers(&a).await.unwrap().is_empty(), "no offer was left on the hub");
    assert!(script.shown.is_empty() && script.asked.is_empty(), "the person was not asked or shown anything");
}

#[tokio::test]
async fn the_person_can_give_up_while_the_new_device_waits() {
    let hub = hub().await;
    let b = hub.approved("dev-b");
    let b_engine = device("b");
    let mut script = Script { typed: Some(WRONG.into()), cancel_at_wait: Some(2), ..Script::default() };

    let result = run_offer(&b, "dev-b", &b_engine, &mut script, POLL, WAIT).await;

    assert!(matches!(result, Err(FlowError::Cancelled)), "{result:?}");
    assert_eq!(script.waits, 2, "it stopped at the pause where the person gave up");
    assert!(script.asked.is_empty(), "the fingerprint was never asked for");
    assert!(!b_engine.is_initialized());
}

/// A "hub" that answers `PUT .../offer` with 204 and every `GET .../grant` from `answers` (status line, body), one after the other,
/// repeating the last one. Returns the access and how many `GET`s it got.
async fn scripted_hub(answers: Vec<(&'static str, &'static str)>) -> (HubAccess, Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let gets = Arc::new(AtomicUsize::new(0));
    let seen = gets.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { return };
            let (answers, gets) = (answers.clone(), seen.clone());
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = stream.read(&mut chunk).await else { return };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
                        let declared: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                        if raw.len() >= split + 4 + declared {
                            break;
                        }
                    }
                }
                let (status, body) = if raw.starts_with(b"PUT") {
                    ("204 No Content", "")
                } else {
                    let index = gets.fetch_add(1, Ordering::SeqCst);
                    answers[index.min(answers.len() - 1)]
                };
                let answer = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (HubAccess::new(&format!("http://{addr}"), "token").unwrap(), gets)
}

#[tokio::test]
async fn two_failed_looks_at_the_hub_in_a_row_do_not_end_the_wait() {
    let (access, gets) = scripted_hub(vec![("503 Service Unavailable", ""), ("503 Service Unavailable", ""), ("404 Not Found", "no grant")]).await;
    let b_engine = device("b");

    let result = run_offer(&access, "dev-b", &b_engine, &mut Script::default(), POLL, Duration::from_millis(400)).await;

    assert!(matches!(result, Err(FlowError::TimedOut)), "{result:?}");
    assert!(gets.load(std::sync::atomic::Ordering::SeqCst) >= 3, "it kept looking after the two failures");
}

#[tokio::test]
async fn a_third_failure_in_a_row_ends_the_wait_with_the_hub_error() {
    let (access, gets) = scripted_hub(vec![("503 Service Unavailable", "")]).await;
    let b_engine = device("b");

    let result = run_offer(&access, "dev-b", &b_engine, &mut Script::default(), POLL, WAIT).await;

    assert!(matches!(pairing_error(result), PairingError::Hub(_)));
    assert_eq!(gets.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_token_the_hub_refuses_ends_the_wait_at_the_first_look() {
    let (access, gets) = scripted_hub(vec![("401 Unauthorized", "")]).await;
    let b_engine = device("b");

    let result = run_offer(&access, "dev-b", &b_engine, &mut Script::default(), POLL, WAIT).await;

    assert!(matches!(pairing_error(result), PairingError::Unauthorized));
    assert_eq!(gets.load(std::sync::atomic::Ordering::SeqCst), 1, "a refusal is not retried");
}

// ---- ChannelPrompts: the same conversation for a window that draws events and sends replies ----

async fn next_event(side: &mut PairingSide) -> PairEvent {
    tokio::time::timeout(WAIT, side.events.recv()).await.expect("the flow sent no event in time").expect("the flow ended without an event")
}

fn reply(side: &PairingSide, reply: PairReply) {
    let _ = side.replies.send(reply);
}

/// B started, published and showed its code: the person reads it off B's screen.
async fn b_shows_its_code(side: &mut PairingSide) -> String {
    match next_event(side).await {
        PairEvent::Show(Shown::OfferCode(code)) => code,
        other => panic!("expected B to show its code, got {other:?}"),
    }
}

#[tokio::test]
async fn a_window_moves_the_key_when_the_person_types_both_codes_right() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, key) = a_device_with_a_key("a");
    let b_engine = device("b");
    let (mut b_prompts, mut b_side) = channel_prompts();
    let (mut a_prompts, mut a_side) = channel_prompts();
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut b_prompts, POLL, WAIT).await }
    });
    let code = b_shows_its_code(&mut b_side).await;

    let a_task = tokio::spawn(async move { run_grant(&a, &a_engine, &mut a_prompts).await });
    assert_eq!(next_event(&mut a_side).await, PairEvent::Choose(vec!["dev-b".to_string()]), "A lists the waiting devices by id, never their codes");
    reply(&a_side, PairReply::Picked(0));
    assert_eq!(next_event(&mut a_side).await, PairEvent::Ask(Ask::CodeShownByTheNewDevice));
    reply(&a_side, PairReply::Typed(code));
    assert_eq!(next_event(&mut a_side).await, PairEvent::Show(Shown::KeyFingerprint(format!("{} none", key_fingerprint(&key)))));
    a_task.await.unwrap().unwrap();

    assert_eq!(next_event(&mut b_side).await, PairEvent::Ask(Ask::FingerprintShownByTheOldDevice));
    reply(&b_side, PairReply::Typed(format!("{} none", key_fingerprint(&key))));
    b_task.await.unwrap().unwrap();
    assert_eq!(b_engine.export_vault_key().unwrap(), key);
}

#[tokio::test]
async fn a_window_that_types_a_wrong_code_on_the_giving_side_grants_nothing() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, _key) = a_device_with_a_key("a");
    let b_engine = device("b");
    let (mut b_prompts, mut b_side) = channel_prompts();
    let (mut a_prompts, mut a_side) = channel_prompts();
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut b_prompts, POLL, Duration::from_millis(500)).await }
    });
    b_shows_its_code(&mut b_side).await;

    let a_task = tokio::spawn(async move { run_grant(&a, &a_engine, &mut a_prompts).await });
    next_event(&mut a_side).await;
    reply(&a_side, PairReply::Picked(0));
    next_event(&mut a_side).await;
    reply(&a_side, PairReply::Typed(WRONG.into()));

    assert!(matches!(pairing_error(a_task.await.unwrap()), PairingError::CodeMismatch));
    assert!(a_side.events.try_recv().is_err(), "A shows no fingerprint when it did not grant");
    assert!(matches!(b_task.await.unwrap(), Err(FlowError::TimedOut)));
    assert!(!b_engine.is_initialized());
}

#[tokio::test]
async fn a_window_that_types_a_wrong_fingerprint_on_the_receiving_side_stores_nothing() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, _key) = a_device_with_a_key("a");
    let b_engine = device("b");
    let (mut b_prompts, mut b_side) = channel_prompts();
    let (mut a_prompts, mut a_side) = channel_prompts();
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut b_prompts, POLL, WAIT).await }
    });
    let code = b_shows_its_code(&mut b_side).await;
    let a_task = tokio::spawn(async move { run_grant(&a, &a_engine, &mut a_prompts).await });
    next_event(&mut a_side).await;
    reply(&a_side, PairReply::Picked(0));
    next_event(&mut a_side).await;
    reply(&a_side, PairReply::Typed(code));
    a_task.await.unwrap().unwrap();

    assert_eq!(next_event(&mut b_side).await, PairEvent::Ask(Ask::FingerprintShownByTheOldDevice));
    reply(&b_side, PairReply::Typed(WRONG.into()));

    assert!(matches!(pairing_error(b_task.await.unwrap()), PairingError::FingerprintMismatch));
    assert!(!b_engine.is_initialized());
}

#[tokio::test]
async fn giving_up_while_b_waits_ends_the_wait_without_a_key() {
    let hub = hub().await;
    let b = hub.approved("dev-b");
    let b_engine = device("b");
    let (mut b_prompts, mut b_side) = channel_prompts();
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut b_prompts, POLL, WAIT).await }
    });
    b_shows_its_code(&mut b_side).await;

    reply(&b_side, PairReply::GiveUp);

    assert!(matches!(b_task.await.unwrap(), Err(FlowError::Cancelled)));
    assert!(!b_engine.is_initialized());
}

#[tokio::test]
async fn closing_the_window_never_leaves_the_flow_hanging() {
    // While B waits.
    let b = hub().await.approved("dev-b");
    let (mut b_prompts, mut b_side) = channel_prompts();
    let b_engine = device("b");
    let b_task = tokio::spawn(async move { run_offer(&b, "dev-b", &b_engine, &mut b_prompts, POLL, WAIT).await });
    b_shows_its_code(&mut b_side).await;
    drop(b_side);
    assert!(matches!(tokio::time::timeout(WAIT, b_task).await.expect("the wait never ended").unwrap(), Err(FlowError::Cancelled)));

    // While A is asked for the code.
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, _key) = a_device_with_a_key("a");
    Offer::publish(&b, "dev-b").await.unwrap();
    let (mut a_prompts, mut a_side) = channel_prompts();
    let a_task = tokio::spawn(async move { run_grant(&a, &a_engine, &mut a_prompts).await });
    next_event(&mut a_side).await;
    reply(&a_side, PairReply::Picked(0));
    assert_eq!(next_event(&mut a_side).await, PairEvent::Ask(Ask::CodeShownByTheNewDevice));
    drop(a_side);
    assert!(matches!(tokio::time::timeout(WAIT, a_task).await.expect("the question never ended").unwrap(), Err(FlowError::Cancelled)));
}

#[tokio::test]
async fn text_sent_while_b_waits_never_answers_the_fingerprint_question() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, key) = a_device_with_a_key("a");
    let b_engine = device("b");
    let (mut b_prompts, mut b_side) = channel_prompts();
    let (mut a_prompts, mut a_side) = channel_prompts();
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut b_prompts, POLL, WAIT).await }
    });
    let code = b_shows_its_code(&mut b_side).await;

    // The person types on B before any question was asked; with the right fingerprint, even: it must still not count.
    reply(&b_side, PairReply::Typed(format!("{} none", key_fingerprint(&key))));
    tokio::time::sleep(POLL * 3).await;
    let a_task = tokio::spawn(async move { run_grant(&a, &a_engine, &mut a_prompts).await });
    next_event(&mut a_side).await;
    reply(&a_side, PairReply::Picked(0));
    next_event(&mut a_side).await;
    reply(&a_side, PairReply::Typed(code));
    a_task.await.unwrap().unwrap();

    assert_eq!(next_event(&mut b_side).await, PairEvent::Ask(Ask::FingerprintShownByTheOldDevice));
    // Nothing answered for the person: B is still waiting for what they type now.
    tokio::time::sleep(POLL * 5).await;
    assert!(!b_task.is_finished(), "an answer typed before the question was used");
    assert!(!b_engine.is_initialized());
    reply(&b_side, PairReply::GiveUp);
    assert!(matches!(b_task.await.unwrap(), Err(FlowError::Cancelled)));
}

#[tokio::test]
async fn a_reply_that_is_already_queued_when_the_question_is_asked_is_not_its_answer() {
    // The race `wait` cannot cover: the text lands after the last wait ended and before the question starts.
    let (mut prompts, side) = channel_prompts();
    reply(&side, PairReply::Typed("early".into()));

    let answered = tokio::time::timeout(POLL * 5, prompts.ask(Ask::FingerprintShownByTheOldDevice)).await;

    assert!(answered.is_err(), "the early text answered the question: {answered:?}");
    drop(side);
}

#[tokio::test]
async fn giving_up_while_nobody_asks_still_counts_when_the_question_comes() {
    // The person clicks Cancel during a network call, before any question exists: that is not a stale answer, it is giving up.
    let (mut prompts, side) = channel_prompts();
    reply(&side, PairReply::GiveUp);

    let answered = tokio::time::timeout(POLL * 5, prompts.ask(Ask::CodeShownByTheNewDevice)).await;

    assert_eq!(answered.expect("the question hung after the person gave up"), None);
    drop(side);
}

#[tokio::test]
async fn giving_up_before_the_choice_is_offered_cancels_the_whole_grant() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, _key) = a_device_with_a_key("a");
    Offer::publish(&b, "dev-b").await.unwrap();
    let (mut a_prompts, a_side) = channel_prompts();
    reply(&a_side, PairReply::GiveUp);

    let result = tokio::time::timeout(WAIT, run_grant(&a, &a_engine, &mut a_prompts)).await.expect("the grant hung after the person gave up");

    assert!(matches!(result, Err(FlowError::Cancelled)), "{result:?}");
    drop(a_side);
}

#[tokio::test]
async fn an_offer_number_outside_the_list_or_giving_up_at_the_choice_grants_nothing() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, _key) = a_device_with_a_key("a");
    Offer::publish(&b, "dev-b").await.unwrap();

    for answer in [PairReply::Picked(7), PairReply::GiveUp] {
        let (mut a_prompts, mut a_side) = channel_prompts();
        let a_task = tokio::spawn({
            let (a, a_engine) = (a.clone(), a_engine.clone());
            async move { run_grant(&a, &a_engine, &mut a_prompts).await }
        });
        assert_eq!(next_event(&mut a_side).await, PairEvent::Choose(vec!["dev-b".to_string()]));
        reply(&a_side, answer);
        assert!(matches!(a_task.await.unwrap(), Err(FlowError::Cancelled)));
        assert!(a_side.events.try_recv().is_err(), "the person was never asked for a code");
    }
}

// ---- the version confirmed at the pairing (P215, T15) ----

#[tokio::test]
async fn the_plain_pairing_shows_the_fingerprint_with_none_and_stores_no_anchor() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, key) = a_device_with_a_key("a");
    let (b_engine, b_base) = device_paths("b");
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move {
            let mut script = Script { typed: Some(format!("{} none", key_fingerprint(&key))), ..Script::default() };
            let result = run_offer(&b, "dev-b", &b_engine, &mut script, POLL, WAIT).await;
            (result, script)
        }
    });

    let offer = wait_for_offer(&a).await;
    let mut a_script = Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() };
    run_grant(&a, &a_engine, &mut a_script).await.unwrap();

    let expected = format!("{} none", key_fingerprint(&key));
    assert_eq!(a_script.shown, vec![Shown::KeyFingerprint(expected)], "A shows the fingerprint and none when it has no accepted version");
    let (result, _) = b_task.await.unwrap();
    result.unwrap();
    assert_eq!(b_engine.export_vault_key().unwrap(), key);
    assert!(!anchor_path_for(&b_base.join("sync_manifest.json")).exists(), "none leaves no anchor");
}

#[tokio::test]
async fn typing_only_the_fingerprint_is_refused_and_writes_nothing() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, key) = a_device_with_a_key("a");
    let (b_engine, b_base) = device_paths("b");
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut Script { typed: Some(key_fingerprint(&key)), ..Script::default() }, POLL, WAIT).await }
    });

    let offer = wait_for_offer(&a).await;
    run_grant(&a, &a_engine, &mut Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() }).await.unwrap();

    let error = pairing_error(b_task.await.unwrap());
    assert!(matches!(error, PairingError::HeadMismatch), "{error:?}");
    assert!(!b_engine.is_initialized(), "nothing is written without the head code or none");
    assert!(!anchor_path_for(&b_base.join("sync_manifest.json")).exists());
}

#[tokio::test]
async fn a_leftover_anchor_is_removed_when_the_old_device_shows_none() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, key) = a_device_with_a_key("a");
    let (b_engine, b_base) = device_paths("b");
    let b_anchor = anchor_path_for(&b_base.join("sync_manifest.json"));
    std::fs::write(&b_anchor, b"left over").unwrap();
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut Script { typed: Some(format!("{} none", key_fingerprint(&key))), ..Script::default() }, POLL, WAIT).await }
    });

    let offer = wait_for_offer(&a).await;
    run_grant(&a, &a_engine, &mut Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() }).await.unwrap();

    b_task.await.unwrap().unwrap();
    assert_eq!(b_engine.export_vault_key().unwrap(), key);
    assert!(!b_anchor.exists(), "a leftover anchor is cleared when none is typed");
}

#[tokio::test]
async fn a_wrong_head_code_is_refused_and_writes_nothing() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, key) = a_device_with_a_key("a");
    let (b_engine, b_base) = device_paths("b");
    let typed = format!("{} 0123-4567-89ab-cdef-0123-4567-89ab-cdef", key_fingerprint(&key));
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut Script { typed: Some(typed), ..Script::default() }, POLL, WAIT).await }
    });

    let offer = wait_for_offer(&a).await;
    run_grant(&a, &a_engine, &mut Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() }).await.unwrap();

    let error = pairing_error(b_task.await.unwrap());
    assert!(matches!(error, PairingError::HeadMismatch), "{error:?}");
    assert!(!b_engine.is_initialized());
    assert!(!anchor_path_for(&b_base.join("sync_manifest.json")).exists());
}

#[tokio::test]
async fn none_is_refused_when_the_hub_already_holds_versions_of_the_vault() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, key) = a_device_with_a_key("a-no-state");
    let (other, other_base) = device_paths("other-history");
    other.adopt_vault_key(key, 0).unwrap();
    std::fs::create_dir_all(other_base.join("vault")).unwrap();
    std::fs::write(other_base.join("vault").join("note.md"), "hello").unwrap();
    other.arca_enable(false, 1).await.unwrap();
    other.arca_sync(&hub.store("dev-other"), 2).await.unwrap();

    let (b_engine, b_base) = device_paths("b");
    let b_anchor = anchor_path_for(&b_base.join("sync_manifest.json"));
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut Script { typed: Some(format!("{} none", key_fingerprint(&key))), ..Script::default() }, POLL, WAIT).await }
    });

    let offer = wait_for_offer(&a).await;
    run_grant(&a, &a_engine, &mut Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() }).await.unwrap();

    let error = pairing_error(b_task.await.unwrap());
    assert!(matches!(error, PairingError::NoneWithHistory), "{error:?}");
    assert!(!b_engine.is_initialized(), "nothing is written when the hub already holds history and the old device showed none");
    assert!(!b_anchor.exists());
}

#[tokio::test]
async fn none_is_refused_when_the_hub_holds_versions_its_key_cannot_open() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a"), hub.approved("dev-b"));
    let (a_engine, key) = a_device_with_a_key("a-other-vault");
    let (other, other_base) = device_paths("other-other-vault");
    other.init_fresh().unwrap();
    std::fs::create_dir_all(other_base.join("vault")).unwrap();
    std::fs::write(other_base.join("vault").join("note.md"), "hello").unwrap();
    other.arca_enable(false, 1).await.unwrap();
    other.arca_sync(&hub.store("dev-other-vault"), 2).await.unwrap();

    let (b_engine, b_base) = device_paths("b-other-vault");
    let b_anchor = anchor_path_for(&b_base.join("sync_manifest.json"));
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut Script { typed: Some(format!("{} none", key_fingerprint(&key))), ..Script::default() }, POLL, WAIT).await }
    });

    let offer = wait_for_offer(&a).await;
    run_grant(&a, &a_engine, &mut Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() }).await.unwrap();

    let error = pairing_error(b_task.await.unwrap());
    assert!(matches!(error, PairingError::NoneWithHistory), "{error:?}");
    assert!(!b_engine.is_initialized());
    assert!(!b_anchor.exists());
}

#[tokio::test]
async fn a_typed_head_code_that_points_to_a_manifest_the_key_cannot_open_is_refused() {
    let hub = hub().await;
    let (a, b) = (hub.approved("dev-a-grant"), hub.approved("dev-b"));
    let (a_engine, a_base) = device_paths("a-foreign-manifest");
    a_engine.init_fresh().unwrap();
    let key_a = a_engine.export_vault_key().unwrap();
    std::fs::create_dir_all(a_base.join("vault")).unwrap();
    std::fs::write(a_base.join("vault").join("note.md"), "from a").unwrap();
    a_engine.arca_enable(false, 1).await.unwrap();
    let hub_a = hub.store("dev-a-push");
    a_engine.arca_sync(&hub_a, 2).await.unwrap();

    // A manifest of another vault with its own key, put in the same hub store: it has a valid id/bytes but no key of this vault opens it.
    let (foreign, foreign_base) = device_paths("foreign-manifest");
    foreign.init_fresh().unwrap();
    std::fs::create_dir_all(foreign_base.join("vault")).unwrap();
    std::fs::write(foreign_base.join("vault").join("note.md"), "from another vault").unwrap();
    foreign.arca_enable(false, 3).await.unwrap();
    let local = arca_core::disk::DiskStore::open(store_path_for(&foreign_base.join("sync_manifest.json"))).unwrap();
    let ids = local.list(arca_core::object::ObjectKind::Manifest).await.unwrap();
    let foreign_id = ids[0];
    let foreign_bytes = local.get(&foreign_id).await.unwrap().unwrap();
    hub_a.put(&foreign_id, &foreign_bytes).await.unwrap();

    let (b_engine, b_base) = device_paths("b-foreign-manifest");
    let typed = format!("{} {}", key_fingerprint(&key_a), head_code(&foreign_id));
    let b_task = tokio::spawn({
        let b_engine = b_engine.clone();
        async move { run_offer(&b, "dev-b", &b_engine, &mut Script { typed: Some(typed), ..Script::default() }, POLL, WAIT).await }
    });
    let offer = wait_for_offer(&a).await;
    run_grant(&a, &a_engine, &mut Script { pick: Some(0), typed: Some(offer.code()), ..Script::default() }).await.unwrap();

    let error = pairing_error(b_task.await.unwrap());
    assert!(matches!(error, PairingError::HeadMismatch), "{error:?}");
    assert!(!b_engine.is_initialized());
    assert!(!anchor_path_for(&b_base.join("sync_manifest.json")).exists());
}
