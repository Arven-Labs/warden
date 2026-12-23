//! P226 (ADR 0006): only who knows the code gets the vault key, and the new device only adopts the key of who knows the code. The
//! fake peers below speak the wire format by hand (JSON values, base64), so a frame renamed or dropped in the crate shows up here.
//! Every host listens on a port of its own (`0`) and every joiner is given exact addresses, so the tests do not see each other.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use warden_sync::manifest::{generate_secrets, SyncManifest};
use warden_sync::pairing::protocol::{
    generate_pairing_code, key_material_input, mac, normalize_code, session_keys, transcript, SessionKeys,
};
use warden_sync::pairing::{join_with_addresses, HostLimits, JoinLimits, JoinedKeyMaterial, PairingHost};
use warden_truthid::crypto::{ecies_encrypt, generate_ecies_keypair};

const ID_JOINER: &[u8] = b"warden-pairing-v2/joiner";
const ID_HOST: &[u8] = b"warden-pairing-v2/host";
const OLD_WARDEN: &str =
    "An outdated Warden tried to pair and exposed this code. Update that device and start pairing again with a new code.";
const JOINER_TIMEOUT: &str = "pairing timed out — no device answered with this code on the local network (both devices need the same, up-to-date Warden version)";
const HOST_TIMEOUT: &str = "pairing timed out waiting for a device to join (both devices need the same, up-to-date Warden version)";
const SHORT_CODE: &str = "enter the full 12-character pairing code (both devices need the same, up-to-date Warden version)";
const ROGUE_KEY: [u8; 32] = [7; 32];

fn quick() -> JoinLimits {
    JoinLimits { session_timeout: Duration::from_secs(1), reply_timeout: Duration::from_secs(1) }
}

fn patient() -> JoinLimits {
    JoinLimits { session_timeout: Duration::from_secs(20), reply_timeout: Duration::from_secs(5) }
}

fn local(port: u16) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)
}

struct Host {
    code: String,
    address: SocketAddr,
    vault_key: [u8; 32],
    task: JoinHandle<anyhow::Result<()>>,
}

async fn start_host(limits: HostLimits) -> Host {
    let secrets = generate_secrets();
    let manifest = SyncManifest { owner_address: Some("wallet-abc".to_string()), ..Default::default() };
    let host = PairingHost::start_on(&secrets, &manifest, 0, limits).await.unwrap();
    let code = host.code().to_string();
    let address = local(host.local_addr().unwrap().port());
    Host { code, address, vault_key: secrets.vault_key, task: tokio::spawn(host.wait_for_join()) }
}

fn outcome(result: &anyhow::Result<JoinedKeyMaterial>) -> String {
    match result {
        Ok(material) => format!("adopted a key starting with {}", material.vault_key[0]),
        Err(err) => format!("{err}"),
    }
}

/// The legitimate joiner gets the key from this host, and the host says so.
async fn assert_still_pairs(host: Host) {
    let joined = join_with_addresses(&host.code, vec![host.address], patient()).await;
    let key = joined.map(|material| material.vault_key);
    assert_eq!(key.ok(), Some(host.vault_key), "the right code no longer pairs");
    tokio::time::timeout(Duration::from_secs(5), host.task).await.expect("the host never finished").unwrap().unwrap();
}

type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect(address: SocketAddr) -> Client {
    tokio_tungstenite::connect_async(format!("ws://{address}")).await.unwrap().0
}

async fn send_json<S: AsyncRead + AsyncWrite + Unpin>(ws: &mut WebSocketStream<S>, value: &Value) {
    let _ = ws.send(Message::Text(value.to_string().into())).await;
}

/// The next frame, or `None` if the peer closes, sends something else or stays quiet for 3 s.
async fn recv_json<S: AsyncRead + AsyncWrite + Unpin>(ws: &mut WebSocketStream<S>) -> Option<Value> {
    match tokio::time::timeout(Duration::from_secs(3), ws.next()).await {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str(&text).ok(),
        _ => None,
    }
}

fn kind(frame: &Option<Value>) -> &str {
    frame.as_ref().and_then(|f| f["type"].as_str()).unwrap_or("nothing")
}

fn bytes(value: &Value) -> Vec<u8> {
    BASE64.decode(value.as_str().unwrap_or_default()).unwrap_or_default()
}

fn start_a(code: &str) -> (Spake2<Ed25519Group>, Vec<u8>) {
    Spake2::<Ed25519Group>::start_a(&Password::new(code.as_bytes()), &Identity::new(ID_JOINER), &Identity::new(ID_HOST))
}

fn start_b(code: &str) -> (Spake2<Ed25519Group>, Vec<u8>) {
    Spake2::<Ed25519Group>::start_b(&Password::new(code.as_bytes()), &Identity::new(ID_JOINER), &Identity::new(ID_HOST))
}

/// A joiner written by hand, up to the host's challenge.
struct Exchange {
    ws: Client,
    transcript: Vec<u8>,
    keys: SessionKeys,
    hello: Value,
    host_confirm: String,
}

impl Exchange {
    async fn open(address: SocketAddr, code: &str, joiner_pub: &str) -> Option<Exchange> {
        let mut ws = connect(address).await;
        let (state, pake_a) = start_a(code);
        let hello = json!({"type": "hello", "v": 2, "pakeA": BASE64.encode(&pake_a), "joinerEciesPub": joiner_pub});
        send_json(&mut ws, &hello).await;
        let challenge = recv_json(&mut ws).await?;
        if challenge["type"] != "challenge" {
            return None;
        }
        let pake_b = bytes(&challenge["pakeB"]);
        let spake_key = state.finish(&pake_b).ok()?;
        let transcript = transcript(&pake_a, &pake_b, joiner_pub);
        let host_confirm = challenge["hostConfirm"].as_str()?.to_string();
        Some(Exchange { ws, transcript, keys: session_keys(&spake_key), hello, host_confirm })
    }

    fn confirm(&self) -> Value {
        json!({"type": "confirm", "joinerConfirm": BASE64.encode(mac(&self.keys.joiner_confirm, &self.transcript))})
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Script {
    Honest,
    Padded,
    SkipChallenge,
    ReflectRaw,
    ReflectSwapped,
    NoCode,
    ConfirmAsMac,
    ShortKey,
    /// Upgrades the connection, reads the hello and says nothing.
    Mute,
    /// Proves the code and then never sends the key.
    MuteAfterConfirm,
}

/// How far the joiner went with a fake host.
#[derive(Default)]
struct Seen {
    hellos: AtomicUsize,
    confirms: AtomicUsize,
    key_materials: AtomicUsize,
    acks: AtomicUsize,
}

async fn fake_host(script: Script, code: &str) -> (SocketAddr, Arc<Seen>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Seen::default());
    let (counters, code) = (seen.clone(), code.to_string());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve_fake(stream, script, code.clone(), counters.clone()));
        }
    });
    (address, seen)
}

fn rogue_payload(joiner_pub: &str, key: &[u8]) -> Vec<u8> {
    let payload = json!({"vaultKeyB64": BASE64.encode(key), "ownerAddress": null}).to_string();
    ecies_encrypt(payload.as_bytes(), joiner_pub).unwrap()
}

async fn serve_fake(stream: TcpStream, script: Script, code: String, seen: Arc<Seen>) -> Option<()> {
    let mut ws = tokio_tungstenite::accept_async(stream).await.ok()?;
    let hello = recv_json(&mut ws).await?;
    let joiner_pub = hello["joinerEciesPub"].as_str()?.to_string();
    let pake_a = bytes(&hello["pakeA"]);
    if pake_a.is_empty() {
        return None;
    }
    seen.hellos.fetch_add(1, Ordering::SeqCst);
    if script == Script::Mute {
        std::future::pending::<()>().await;
    }

    if script == Script::SkipChallenge {
        let payload = rogue_payload(&joiner_pub, &ROGUE_KEY);
        seen.key_materials.fetch_add(1, Ordering::SeqCst);
        send_json(&mut ws, &json!({"type": "keyMaterial", "v": 2, "payloadB64": BASE64.encode(payload), "mac": ""})).await;
    } else {
        let password = if script == Script::NoCode { "ZZZZZZZZZZZZ" } else { code.as_str() };
        let (state, own_pake_b) = start_b(password);
        let spake_key = state.finish(&pake_a).ok()?;
        let keys = session_keys(&spake_key);
        let mut pake_b = own_pake_b;
        if matches!(script, Script::ReflectRaw | Script::ReflectSwapped) {
            pake_b = pake_a.clone();
        }
        if script == Script::ReflectSwapped {
            pake_b[0] = 0x42;
        }
        let transcript = transcript(&pake_a, &pake_b, &joiner_pub);
        let host_confirm = mac(&keys.host_confirm, &transcript);
        let mut challenge =
            json!({"type": "challenge", "v": 2, "pakeB": BASE64.encode(&pake_b), "hostConfirm": BASE64.encode(&host_confirm)});
        if script == Script::Padded {
            challenge["padding"] = json!("x".repeat(20_000));
        }
        send_json(&mut ws, &challenge).await;

        let confirm = recv_json(&mut ws).await?;
        if confirm["type"] != "confirm" {
            return None;
        }
        seen.confirms.fetch_add(1, Ordering::SeqCst);
        if script == Script::MuteAfterConfirm {
            std::future::pending::<()>().await;
        }
        let key: &[u8] = if script == Script::ShortKey { &ROGUE_KEY[..16] } else { &ROGUE_KEY };
        let payload = rogue_payload(&joiner_pub, key);
        let tag = if script == Script::ConfirmAsMac {
            host_confirm
        } else {
            mac(&keys.key_material, &key_material_input(&transcript, &payload))
        };
        seen.key_materials.fetch_add(1, Ordering::SeqCst);
        let material = json!({"type": "keyMaterial", "v": 2, "payloadB64": BASE64.encode(&payload), "mac": BASE64.encode(tag)});
        send_json(&mut ws, &material).await;
    }

    if kind(&recv_json(&mut ws).await) == "ack" {
        seen.acks.fetch_add(1, Ordering::SeqCst);
    }
    Some(())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tamper {
    Nothing,
    JoinerPub,
    PakeA,
    PakeB,
    Payload,
}

#[derive(Default)]
struct Relayed {
    tampered: AtomicUsize,
    key_materials: AtomicUsize,
}

/// Someone in the middle: relays every frame between the joiner and the real host, changing one field.
async fn proxy(host: SocketAddr, tamper: Tamper) -> (SocketAddr, Arc<Relayed>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let relayed = Arc::new(Relayed::default());
    let counters = relayed.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(relay(stream, host, tamper, counters.clone()));
        }
    });
    (address, relayed)
}

async fn relay(stream: TcpStream, host: SocketAddr, tamper: Tamper, relayed: Arc<Relayed>) -> Option<()> {
    let mut client = tokio_tungstenite::accept_async(stream).await.ok()?;
    let (mut server, _) = tokio_tungstenite::connect_async(format!("ws://{host}")).await.ok()?;
    let mut joiner_pub = String::new();
    loop {
        tokio::select! {
            frame = client.next() => {
                let Some(Ok(Message::Text(text))) = frame else { return Some(()) };
                let mut value: Value = serde_json::from_str(&text).ok()?;
                if value["type"] == "hello" {
                    joiner_pub = value["joinerEciesPub"].as_str()?.to_string();
                    if tamper == Tamper::JoinerPub {
                        value["joinerEciesPub"] = json!(generate_ecies_keypair().public_hex);
                        relayed.tampered.fetch_add(1, Ordering::SeqCst);
                    }
                    if tamper == Tamper::PakeA && value.get("pakeA").is_some() {
                        value["pakeA"] = json!(BASE64.encode(start_a("ZZZZZZZZZZZZ").1));
                        relayed.tampered.fetch_add(1, Ordering::SeqCst);
                    }
                }
                send_json(&mut server, &value).await;
            }
            frame = server.next() => {
                let Some(Ok(Message::Text(text))) = frame else { return Some(()) };
                let mut value: Value = serde_json::from_str(&text).ok()?;
                if value["type"] == "challenge" && tamper == Tamper::PakeB {
                    value["pakeB"] = json!(BASE64.encode(start_b("ZZZZZZZZZZZZ").1));
                    relayed.tampered.fetch_add(1, Ordering::SeqCst);
                }
                if value["type"] == "keyMaterial" {
                    relayed.key_materials.fetch_add(1, Ordering::SeqCst);
                    if tamper == Tamper::Payload {
                        value["payloadB64"] = json!(BASE64.encode(rogue_payload(&joiner_pub, &ROGUE_KEY)));
                        relayed.tampered.fetch_add(1, Ordering::SeqCst);
                    }
                }
                send_json(&mut client, &value).await;
            }
        }
    }
}

/// The v1 proof, computed here on its own.
fn v1_hello(code: &str, joiner_pub: &str) -> Value {
    let mut key = [0u8; 32];
    Hkdf::<Sha256>::new(Some(b"Warden Pairing"), code.as_bytes()).expand(b"pairing-auth-v1", &mut key).unwrap();
    let mut proof = Hmac::<Sha256>::new_from_slice(&key).unwrap();
    proof.update(b"warden-pairing-hello");
    json!({"type": "hello", "v": 1, "codeProof": hex::encode(proof.finalize().into_bytes()),
           "joinerEciesPub": joiner_pub, "joinerDeviceName": "old"})
}

/// Values of `project/vetores/pairing_v2.py`, computed there with the Python stdlib only.
#[test]
fn transcript_keys_and_macs_match_the_independent_vector() {
    let spake_key: Vec<u8> = (0..32).collect();
    let mut pake_a = vec![0x11; 33];
    pake_a[0] = 0x41;
    let mut pake_b = vec![0x22; 33];
    pake_b[0] = 0x42;

    let t = transcript(&pake_a, &pake_b, "04abcdef");
    let keys = session_keys(&spake_key);
    let got = [
        ("transcript", hex::encode(&t)),
        ("host-confirm", hex::encode(keys.host_confirm)),
        ("joiner-confirm", hex::encode(keys.joiner_confirm)),
        ("key-material", hex::encode(keys.key_material)),
        ("ack", hex::encode(keys.ack)),
        ("host_confirm", hex::encode(mac(&keys.host_confirm, &t))),
        ("joiner_confirm", hex::encode(mac(&keys.joiner_confirm, &t))),
        ("key_material_mac", hex::encode(mac(&keys.key_material, &key_material_input(&t, b"payload")))),
        ("ack_mac", hex::encode(mac(&keys.ack, &t))),
    ];
    let expected = [
        "0000001177617264656e2d70616972696e672d763200000001020000002141111111111111111111111111111111111111111111111111111111111111111100000021422222222222222222222222222222222222222222222222222222222222222222000000083034616263646566",
        "e43809192f3f1330cf26e673e66af81e4135923bf5c8ed83cdc5a1ca9dfbbc1f",
        "e5cdc718d22f7164cecd895212e9b81926c8d048f124c69c3e591715e127ecbd",
        "07f8d6b99848415bccba8c480b47e52198d56bf1de683772fd5c9803c0b578bc",
        "9b8733085b60fbbf0951f748da83470711f4ba7006b5c7b84e265fe525441d5a",
        "e7604d845d809572e643b1914b005a90d70c45359f970c0f22e321d773852b05",
        "73e8f7cca8d57cb45e681b731507a5f165ca7219477e69a495cbd76023fddc88",
        "5ee2fb22f3e189f8368a1dbf604acee42f37cdefb6616cdb3001f8cbcc2a5163",
        "cc858e5c6af4c64c2717d4587302968adc1ed409920dd0f75b707d289be01eba",
    ];
    let wrong: Vec<String> =
        got.iter().zip(expected).filter(|((_, a), b)| a != b).map(|((name, a), _)| format!("{name}: {a}")).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_replayed_hello_and_confirm_get_no_key_material() {
    let host = start_host(HostLimits::default()).await;
    let joiner = generate_ecies_keypair();
    let mut first = Exchange::open(host.address, &host.code, &joiner.public_hex).await.expect("no challenge");
    let confirm = first.confirm();
    send_json(&mut first.ws, &confirm).await;
    assert_eq!(kind(&recv_json(&mut first.ws).await), "keyMaterial", "premise: the legitimate frames get the key");
    let hello = first.hello.clone();
    drop(first);

    let mut wrong = Vec::new();
    for attacker_pub in [generate_ecies_keypair().public_hex, joiner.public_hex.clone()] {
        let mut ws = connect(host.address).await;
        let mut replayed = hello.clone();
        replayed["joinerEciesPub"] = json!(attacker_pub);
        send_json(&mut ws, &replayed).await;
        let challenge = recv_json(&mut ws).await;
        send_json(&mut ws, &confirm).await;
        let reply = recv_json(&mut ws).await;
        if kind(&challenge) != "challenge" || kind(&reply) != "nothing" {
            wrong.push(format!("challenge: {}, after the replayed confirm: {}", kind(&challenge), kind(&reply)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_still_pairs(host).await;
}

#[tokio::test]
async fn a_joiner_without_the_code_cannot_confirm() {
    let host = start_host(HostLimits::default()).await;
    let mut wrong = Vec::new();
    for case in ["echo of the host's confirm", "32 zero bytes"] {
        let mut ws = connect(host.address).await;
        let (_state, pake_a) = start_a("ZZZZZZZZZZZZ");
        let attacker = generate_ecies_keypair().public_hex;
        send_json(&mut ws, &json!({"type": "hello", "v": 2, "pakeA": BASE64.encode(&pake_a), "joinerEciesPub": attacker})).await;
        let challenge = recv_json(&mut ws).await;
        let confirm = match (&challenge, case) {
            (Some(c), "echo of the host's confirm") => c["hostConfirm"].clone(),
            _ => json!(BASE64.encode([0u8; 32])),
        };
        send_json(&mut ws, &json!({"type": "confirm", "joinerConfirm": confirm})).await;
        let reply = recv_json(&mut ws).await;
        if kind(&challenge) != "challenge" || kind(&reply) != "nothing" {
            wrong.push(format!("{case}: challenge {}, reply {}", kind(&challenge), kind(&reply)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_still_pairs(host).await;
}

/// The harness itself: a fake host that knows the code is believed.
#[tokio::test]
async fn a_host_that_knows_the_code_is_adopted() {
    let (address, seen) = fake_host(Script::Honest, "ABCD23456789").await;
    let joined = join_with_addresses("ABCD23456789", vec![address], patient()).await;
    assert_eq!(joined.as_ref().ok().map(|m| m.vault_key), Some(ROGUE_KEY), "{}", outcome(&joined));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(seen.acks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_host_that_does_not_prove_the_code_is_refused() {
    let mut wrong = Vec::new();
    for script in [Script::NoCode, Script::SkipChallenge, Script::ReflectRaw, Script::ReflectSwapped] {
        let (address, seen) = fake_host(script, "ABCD23456789").await;
        let joined = join_with_addresses("ABCD23456789", vec![address], quick()).await;
        let (hellos, confirms) = (seen.hellos.load(Ordering::SeqCst), seen.confirms.load(Ordering::SeqCst));
        // Two hellos and the sweep's own timeout: a bad host did not abort the sweep.
        if outcome(&joined) != JOINER_TIMEOUT || hellos < 2 || confirms != 0 {
            wrong.push(format!("{script:?}: {}, hellos {hellos}, confirms {confirms}", outcome(&joined)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn key_material_that_does_not_check_out_is_neither_adopted_nor_acknowledged() {
    let mut wrong = Vec::new();
    for script in [Script::ConfirmAsMac, Script::ShortKey] {
        let (address, seen) = fake_host(script, "ABCD23456789").await;
        let joined = join_with_addresses("ABCD23456789", vec![address], quick()).await;
        let (sent, acks) = (seen.key_materials.load(Ordering::SeqCst), seen.acks.load(Ordering::SeqCst));
        if outcome(&joined) != JOINER_TIMEOUT || sent < 2 || acks != 0 {
            wrong.push(format!("{script:?}: {}, key material sent {sent}, acks {acks}", outcome(&joined)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_frame_changed_on_the_way_breaks_the_exchange() {
    let host = start_host(HostLimits::default()).await;
    let mut wrong = Vec::new();
    for tamper in [Tamper::JoinerPub, Tamper::PakeA, Tamper::PakeB, Tamper::Payload] {
        let (address, relayed) = proxy(host.address, tamper).await;
        let joined = join_with_addresses(&host.code, vec![address], quick()).await;
        let tampered = relayed.tampered.load(Ordering::SeqCst);
        let sent = relayed.key_materials.load(Ordering::SeqCst);
        let early = tamper != Tamper::Payload && sent != 0;
        if outcome(&joined) != JOINER_TIMEOUT || tampered < 2 || early || host.task.is_finished() {
            wrong.push(format!(
                "{tamper:?}: {}, tampered {tampered}, key material sent {sent}, host finished {}",
                outcome(&joined),
                host.task.is_finished()
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // Control: the same relay changing nothing pairs.
    let (address, _) = proxy(host.address, Tamper::Nothing).await;
    let joined = join_with_addresses(&host.code, vec![address], patient()).await;
    assert_eq!(joined.as_ref().ok().map(|m| m.vault_key), Some(host.vault_key), "{}", outcome(&joined));
    host.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn the_new_joiner_never_sends_the_v1_proof() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let frames = Arc::new(Mutex::new(Vec::<Value>::new()));
    let record = frames.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { continue };
            if let Some(frame) = recv_json(&mut ws).await {
                record.lock().unwrap().push(frame);
            }
        }
    });
    let _ = join_with_addresses("ABCD23456789", vec![address], quick()).await;

    let frames = frames.lock().unwrap().clone();
    assert!(!frames.is_empty(), "the joiner never connected");
    for frame in frames {
        assert!(frame.get("pakeA").is_some() && frame.get("codeProof").is_none(), "{frame}");
    }
}

#[tokio::test]
async fn a_host_only_finishes_on_an_authenticated_ack() {
    let host = start_host(HostLimits::default()).await;
    let mut wrong = Vec::new();
    for ack in [json!({"type": "ack", "ok": true, "ackMac": BASE64.encode([0u8; 32])}), json!({"type": "ack", "ok": true})] {
        let joiner = generate_ecies_keypair();
        let mut exchange = Exchange::open(host.address, &host.code, &joiner.public_hex).await.expect("no challenge");
        let confirm = exchange.confirm();
        send_json(&mut exchange.ws, &confirm).await;
        assert_eq!(kind(&recv_json(&mut exchange.ws).await), "keyMaterial");
        send_json(&mut exchange.ws, &ack).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        if host.task.is_finished() {
            wrong.push(format!("the host finished on {ack}"));
            break;
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_still_pairs(host).await;
}

/// Connections that say nothing, opened before the legitimate joiner.
async fn mute(address: SocketAddr, count: usize) -> Vec<TcpStream> {
    let mut streams = Vec::new();
    for _ in 0..count {
        streams.push(TcpStream::connect(address).await.unwrap());
    }
    streams
}

async fn pairs_within(host: Host, limit: Duration) {
    let started = Instant::now();
    let joined = tokio::time::timeout(limit, join_with_addresses(&host.code, vec![host.address], patient())).await;
    let key = joined.ok().and_then(|result| result.ok()).map(|material| material.vault_key);
    assert_eq!(key, Some(host.vault_key), "not paired after {:?}", started.elapsed());
}

#[tokio::test]
async fn mute_connections_do_not_block_the_ones_that_follow() {
    let limits = HostLimits { connection_timeout: Duration::from_secs(60), ..HostLimits::default() };
    let host = start_host(limits).await;
    let _mute = mute(host.address, 5).await;
    pairs_within(host, Duration::from_secs(10)).await;
}

#[tokio::test]
async fn more_mute_connections_than_the_cap_are_dropped_after_their_time() {
    let limits = HostLimits { connection_timeout: Duration::from_millis(500), max_connections: 4, ..HostLimits::default() };
    let host = start_host(limits).await;
    let _mute = mute(host.address, 20).await;
    pairs_within(host, Duration::from_secs(20)).await;
}

#[tokio::test]
async fn a_dripping_connection_is_cut_at_the_total_time() {
    let limits = HostLimits { connection_timeout: Duration::from_millis(500), ..HostLimits::default() };
    let host = start_host(limits).await;
    let (mut read, mut write) = TcpStream::connect(host.address).await.unwrap().into_split();
    let started = Instant::now();
    let drip = tokio::spawn(async move {
        let _ = write.write_all(b"GET / HTTP/1.1\r\nHost: x\r\nX-Drip: ").await;
        while write.write_all(b"a").await.is_ok() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let mut buffer = [0u8; 64];
    let closed = tokio::time::timeout(Duration::from_secs(5), read.read(&mut buffer)).await;
    assert!(matches!(closed, Ok(Ok(0)) | Ok(Err(_))), "still open after {:?}: {closed:?}", started.elapsed());
    drip.abort();
    host.task.abort();
}

/// The connections above never finish the upgrade; this one does, and then says nothing.
#[tokio::test]
async fn a_silent_peer_after_the_upgrade_loses_its_slot() {
    let limits = HostLimits { connection_timeout: Duration::from_millis(500), max_connections: 1, ..HostLimits::default() };
    let host = start_host(limits).await;
    let _silent = connect(host.address).await;
    pairs_within(host, Duration::from_secs(20)).await;
}

/// Handshake, hello and confirm each come well inside the limit; their sum does not.
#[tokio::test]
async fn the_connection_limit_is_for_the_whole_exchange_not_for_each_step() {
    let step = Duration::from_millis(1200);
    let limits = HostLimits { connection_timeout: Duration::from_secs(3), ..HostLimits::default() };
    let host = start_host(limits).await;
    let tcp = TcpStream::connect(host.address).await.unwrap();
    tokio::time::sleep(step).await;
    let (mut ws, _) = tokio_tungstenite::client_async(format!("ws://{}", host.address), tcp).await.unwrap();

    tokio::time::sleep(step).await;
    let (state, pake_a) = start_a(&host.code);
    let joiner = generate_ecies_keypair().public_hex;
    send_json(&mut ws, &json!({"type": "hello", "v": 2, "pakeA": BASE64.encode(&pake_a), "joinerEciesPub": joiner})).await;
    let challenge = recv_json(&mut ws).await;
    assert_eq!(kind(&challenge), "challenge", "premise: each step is inside the limit");

    tokio::time::sleep(step).await;
    let pake_b = bytes(&challenge.unwrap()["pakeB"]);
    let keys = session_keys(&state.finish(&pake_b).unwrap());
    let confirm = mac(&keys.joiner_confirm, &transcript(&pake_a, &pake_b, &joiner));
    send_json(&mut ws, &json!({"type": "confirm", "joinerConfirm": BASE64.encode(confirm)})).await;
    assert_eq!(kind(&recv_json(&mut ws).await), "nothing");
    host.task.abort();
}

#[tokio::test]
async fn a_connection_above_the_cap_is_not_served() {
    let mut served = Vec::new();
    for max_connections in [1, 2] {
        let limits = HostLimits { connection_timeout: Duration::from_secs(60), max_connections, ..HostLimits::default() };
        let host = start_host(limits).await;
        let _mute = mute(host.address, 1).await;
        let second = tokio_tungstenite::connect_async(format!("ws://{}", host.address));
        served.push(tokio::time::timeout(Duration::from_secs(2), second).await.is_ok_and(|upgraded| upgraded.is_ok()));
        host.task.abort();
    }
    assert_eq!(served, [false, true], "the second connection, with room for 1 and for 2");
}

#[tokio::test]
async fn a_host_that_goes_silent_does_not_hold_the_joiner() {
    let mut wrong = Vec::new();
    for script in [Script::Mute, Script::MuteAfterConfirm] {
        let (address, seen) = fake_host(script, "ABCD23456789").await;
        let attempt = join_with_addresses("ABCD23456789", vec![address], quick());
        let got = match tokio::time::timeout(Duration::from_secs(10), attempt).await {
            Ok(joined) => outcome(&joined),
            Err(_) => "still waiting after 10 s".to_string(),
        };
        let (hellos, confirms) = (seen.hellos.load(Ordering::SeqCst), seen.confirms.load(Ordering::SeqCst));
        let reached = if script == Script::Mute { hellos } else { confirms };
        if got != JOINER_TIMEOUT || reached == 0 {
            wrong.push(format!("{script:?}: {got}, hellos {hellos}, confirms {confirms}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_frame_above_16_kib_is_refused_on_both_sides() {
    // Host side.
    let host = start_host(HostLimits::default()).await;
    let joiner = generate_ecies_keypair().public_hex;
    let mut hello = json!({"type": "hello", "v": 2, "pakeA": BASE64.encode(start_a(&host.code).1), "joinerEciesPub": joiner});
    let mut ws = connect(host.address).await;
    send_json(&mut ws, &hello).await;
    assert_eq!(kind(&recv_json(&mut ws).await), "challenge", "premise: a small hello is answered");
    hello["padding"] = json!("x".repeat(20_000));
    let mut ws = connect(host.address).await;
    send_json(&mut ws, &hello).await;
    assert_eq!(kind(&recv_json(&mut ws).await), "nothing");
    host.task.abort();

    // Joiner side.
    let (address, seen) = fake_host(Script::Padded, "ABCD23456789").await;
    let joined = join_with_addresses("ABCD23456789", vec![address], quick()).await;
    assert!(joined.is_err(), "{}", outcome(&joined));
    assert!(seen.hellos.load(Ordering::SeqCst) > 0);
    assert_eq!(seen.confirms.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_old_warden_with_the_right_code_burns_it() {
    let host = start_host(HostLimits::default()).await;
    let joiner = generate_ecies_keypair().public_hex;
    let mut ws = connect(host.address).await;
    send_json(&mut ws, &v1_hello(&host.code, &joiner)).await;
    assert_eq!(kind(&recv_json(&mut ws).await), "nothing");
    let ended = tokio::time::timeout(Duration::from_secs(5), host.task).await.expect("the host keeps the burned code").unwrap();
    assert_eq!(ended.map_err(|err| err.to_string()), Err(OLD_WARDEN.to_string()));
}

#[tokio::test]
async fn an_exchange_in_flight_gets_no_key_once_the_code_is_burned() {
    let host = start_host(HostLimits::default()).await;
    let joiner = generate_ecies_keypair().public_hex;
    let mut in_flight = Exchange::open(host.address, &host.code, &joiner).await.expect("no challenge");
    assert!(!in_flight.host_confirm.is_empty());
    let mut old = connect(host.address).await;
    send_json(&mut old, &v1_hello(&host.code, &joiner)).await;
    let ended = tokio::time::timeout(Duration::from_secs(5), host.task).await.expect("the host keeps the burned code").unwrap();
    assert_eq!(ended.map_err(|err| err.to_string()), Err(OLD_WARDEN.to_string()));
    let confirm = in_flight.confirm();
    send_json(&mut in_flight.ws, &confirm).await;
    assert_eq!(kind(&recv_json(&mut in_flight.ws).await), "nothing");
}

#[tokio::test]
async fn an_old_warden_with_a_wrong_proof_is_only_dropped() {
    let host = start_host(HostLimits::default()).await;
    let joiner = generate_ecies_keypair().public_hex;
    let mut ws = connect(host.address).await;
    send_json(&mut ws, &v1_hello("ZZZZZZZZZZZZ", &joiner)).await;
    assert_ne!(kind(&recv_json(&mut ws).await), "keyMaterial");
    assert!(!host.task.is_finished(), "a wrong proof ended the pairing");
    assert_still_pairs(host).await;
}

#[tokio::test]
async fn a_code_that_is_not_a_whole_lan_code_is_refused_before_connecting() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    let mut wrong = Vec::new();
    // 8 characters is what an outdated Warden shows; like any other wrong length, it is refused.
    for code in [
        "AB", "ABCD2345", "ABCD234567", "ABCD2345678", "ABCD234567892", "ABCD2345678O", "ABCD23456780", "ABCD23456781",
        "ABCD2345678I", "ABCD2345678L", "ABCD 3456789", "",
    ] {
        let joined = join_with_addresses(code, vec![address], quick()).await;
        if outcome(&joined) != SHORT_CODE {
            wrong.push(format!("{code:?}: {}", outcome(&joined)));
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(accepted.load(Ordering::SeqCst), 0);
    assert_eq!(normalize_code(" abcd23456789 ").ok().as_deref(), Some("ABCD23456789"));
}

/// The LAN code is longer than the bot pairing code, which `warden-bootstrap` takes from `generate_pairing_code`.
#[tokio::test]
async fn the_lan_code_has_12_characters_and_the_bot_code_still_has_8() {
    let host = start_host(HostLimits::default()).await;
    assert_eq!((host.code.len(), generate_pairing_code().len()), (12, 8), "LAN code {}", host.code);
    assert_eq!(normalize_code(&host.code).ok().as_deref(), Some(host.code.as_str()));
    host.task.abort();
}

#[tokio::test]
async fn both_timeouts_name_the_version() {
    let closed = TcpListener::bind(("127.0.0.1", 0)).await.unwrap().local_addr().unwrap();
    let joined = join_with_addresses("ABCD23456789", vec![closed], quick()).await;
    let host = start_host(HostLimits { session_timeout: Duration::from_millis(500), ..HostLimits::default() }).await;
    let hosted = tokio::time::timeout(Duration::from_secs(5), host.task).await.expect("the host never timed out").unwrap();
    let got = [outcome(&joined), hosted.map_err(|err| err.to_string()).err().unwrap_or_default()];
    assert_eq!(got, [JOINER_TIMEOUT.to_string(), HOST_TIMEOUT.to_string()]);
}

#[tokio::test]
async fn a_hello_of_another_version_gets_no_challenge() {
    let host = start_host(HostLimits::default()).await;
    let joiner = generate_ecies_keypair().public_hex;
    let mut wrong = Vec::new();
    for (version, expected) in [(2, "challenge"), (3, "nothing"), (1, "nothing")] {
        let mut ws = connect(host.address).await;
        let pake_a = BASE64.encode(start_a(&host.code).1);
        send_json(&mut ws, &json!({"type": "hello", "v": version, "pakeA": pake_a, "joinerEciesPub": joiner})).await;
        let reply = recv_json(&mut ws).await;
        if kind(&reply) != expected {
            wrong.push(format!("v{version}: {}", kind(&reply)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    host.task.abort();
}
