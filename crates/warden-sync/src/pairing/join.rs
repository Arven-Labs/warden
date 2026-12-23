use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use futures_util::stream::{self, StreamExt};
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Message;
use warden_truthid::crypto::{ecies_decrypt, generate_ecies_keypair};
use warden_truthid::lan::candidate_hosts;

use super::protocol::{code_proof, derive_code_key, KeyMaterialPayload, V1Message, PAIRING_PORTS, PAIRING_TIMEOUT};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
const SWEEP_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const CONCURRENCY: usize = 50;

pub struct JoinedKeyMaterial {
    pub vault_key: [u8; 32],
    pub owner_address: Option<String>,
}

/// How long the joiner keeps sweeping, and how long it waits for one reply of a host.
#[derive(Debug, Clone, Copy)]
pub struct JoinLimits {
    pub session_timeout: Duration,
    pub reply_timeout: Duration,
}

impl Default for JoinLimits {
    fn default() -> Self {
        Self { session_timeout: PAIRING_TIMEOUT, reply_timeout: Duration::from_secs(5) }
    }
}

/// Sweeps every local network for a `PairingHost` listening with this `code`, joins it, and
/// returns the vault key it hands over.
pub async fn join(code: &str) -> anyhow::Result<JoinedKeyMaterial> {
    join_with_hosts(code, candidate_hosts()?).await
}

/// Same as `join`, but sweeps only `hosts` — used by tests to avoid sweeping the real LAN, same
/// reasoning as `warden_truthid::requester::PendingPin::run_with_hosts`.
pub async fn join_with_hosts(code: &str, hosts: Vec<Ipv4Addr>) -> anyhow::Result<JoinedKeyMaterial> {
    let addresses =
        hosts.iter().flat_map(|host| PAIRING_PORTS.iter().map(move |port| SocketAddr::from((*host, *port)))).collect();
    join_with_addresses(code, addresses, JoinLimits::default()).await
}

/// Same as `join`, on exactly these addresses and with chosen limits — used by tests.
pub async fn join_with_addresses(code: &str, addresses: Vec<SocketAddr>, limits: JoinLimits) -> anyhow::Result<JoinedKeyMaterial> {
    let code_key = derive_code_key(code)?;
    let proof = code_proof(&code_key);
    let deadline = Instant::now() + limits.session_timeout;

    loop {
        let mut attempts = stream::iter(addresses.clone())
            .map(|address| try_join_one(address, proof.clone()))
            .buffer_unordered(CONCURRENCY);
        while let Some(outcome) = attempts.next().await {
            if let Some(material) = outcome? {
                return Ok(material);
            }
        }

        if Instant::now() >= deadline {
            anyhow::bail!("pairing timed out — no device answered with this code on the local network");
        }
        tokio::time::sleep(SWEEP_RETRY_INTERVAL).await;
    }
}

/// One connect+Hello+KeyMaterial+Ack attempt against a single address. `Ok(None)` covers
/// every "this wasn't it" outcome (nothing listening, wrong code, malformed reply) — none of
/// those should abort the sweep, since a different host on the LAN might still be the real host.
async fn try_join_one(address: SocketAddr, proof: String) -> anyhow::Result<Option<JoinedKeyMaterial>> {
    let url = format!("ws://{address}");
    let Ok(Ok((ws_stream, _))) = tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(&url)).await
    else {
        return Ok(None);
    };
    let (mut sink, mut stream) = ws_stream.split();

    let ecies = generate_ecies_keypair();
    let hello = V1Message::Hello {
        v: 1,
        code_proof: proof,
        joiner_ecies_pub: ecies.public_hex.clone(),
        joiner_device_name: device_name(),
    };
    if sink.send(Message::Text(serde_json::to_string(&hello)?.into())).await.is_err() {
        return Ok(None);
    }

    let Ok(Some(Ok(Message::Text(text)))) = tokio::time::timeout(CONNECT_TIMEOUT, stream.next()).await else {
        return Ok(None);
    };
    let material = match serde_json::from_str::<V1Message>(&text) {
        Ok(V1Message::KeyMaterial { payload_b64, .. }) => {
            let encrypted = BASE64.decode(payload_b64.as_bytes())?;
            let plaintext = ecies_decrypt(&encrypted, &ecies.secret)?;
            let payload: KeyMaterialPayload = serde_json::from_slice(&plaintext)?;
            payload
        }
        _ => return Ok(None),
    };

    let ack = V1Message::Ack { ok: true };
    let _ = sink.send(Message::Text(serde_json::to_string(&ack)?.into())).await;

    let vault_key: [u8; 32] = BASE64
        .decode(material.vault_key_b64.as_bytes())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("pairing host sent a vault key that isn't 32 bytes"))?;

    Ok(Some(JoinedKeyMaterial { vault_key, owner_address: material.owner_address }))
}

fn device_name() -> String {
    std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")).unwrap_or_else(|_| "warden-device".to_string())
}
