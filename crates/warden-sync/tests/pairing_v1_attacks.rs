//! P226: the two attacks written in the v1 wire format, to show that they work on the v1 code. This file leaves with the fix:
//! `pairing_v2.rs` has the v2 version of each.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use warden_sync::manifest::{generate_secrets, SyncManifest};
use warden_sync::pairing::{join_with_addresses, HostLimits, JoinLimits, PairingHost};
use warden_truthid::crypto::{ecies_encrypt, generate_ecies_keypair};

fn local(port: u16) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)
}

fn quick() -> JoinLimits {
    JoinLimits { session_timeout: Duration::from_secs(1), reply_timeout: Duration::from_secs(1) }
}

#[tokio::test]
async fn a_replayed_v1_proof_gets_no_key_material() {
    // The attacker answers first and only collects the proof.
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let collector = listener.local_addr().unwrap();
    let collected = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let Message::Text(text) = ws.next().await.unwrap().unwrap() else { panic!("not a text frame") };
        serde_json::from_str::<Value>(&text).unwrap()
    });

    let secrets = generate_secrets();
    let host = PairingHost::start_on(&secrets, &SyncManifest::default(), 0, HostLimits::default()).await.unwrap();
    let code = host.code().to_string();
    let address = local(host.local_addr().unwrap().port());
    let task = tokio::spawn(host.wait_for_join());
    let _ = join_with_addresses(&code, vec![collector], quick()).await;
    let mut hello = collected.await.unwrap();
    hello["joinerEciesPub"] = json!(generate_ecies_keypair().public_hex);

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{address}")).await.unwrap();
    ws.send(Message::Text(hello.to_string().into())).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(3), ws.next()).await;
    task.abort();
    let text = match reply {
        Ok(Some(Ok(Message::Text(text)))) => text.to_string(),
        _ => String::new(),
    };
    assert!(!text.contains("keyMaterial"), "the replayed proof got the key: {text}");
}

#[tokio::test]
async fn a_v1_host_without_the_code_is_not_adopted() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let rogue = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { continue };
            let Some(Ok(Message::Text(text))) = ws.next().await else { continue };
            let Ok(hello) = serde_json::from_str::<Value>(&text) else { continue };
            let Some(joiner_pub) = hello["joinerEciesPub"].as_str() else { continue };
            let payload = json!({"vaultKeyB64": BASE64.encode([7u8; 32]), "ownerAddress": null}).to_string();
            let encrypted = ecies_encrypt(payload.as_bytes(), joiner_pub).unwrap();
            let reply = json!({"type": "keyMaterial", "v": 1, "payloadB64": BASE64.encode(encrypted)});
            let _ = ws.send(Message::Text(reply.to_string().into())).await;
            let _ = ws.next().await;
        }
    });

    let joined = join_with_addresses("ABCD2345", vec![rogue], quick()).await;
    assert!(joined.is_err(), "a host that does not know the code gave this device its key");
}
