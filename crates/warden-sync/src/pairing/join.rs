use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use futures_util::stream::{self, StreamExt};
use warden_truthid::crypto::{ecies_decrypt, generate_ecies_keypair};
use warden_truthid::lan::candidate_hosts;

use super::protocol::{
    key_material_input, mac, next_text, normalize_code, send, session_keys, start_joiner, transcript, verify_mac,
    websocket_config, KeyMaterialPayload, PairingMessage, PAIRING_PORTS, PAIRING_TIMEOUT, PROTOCOL_VERSION,
};

const TIMED_OUT: &str = "pairing timed out — no device answered with this code on the local network (both devices need the same, up-to-date Warden version)";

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
    let code = normalize_code(code)?;
    join_with_hosts(&code, candidate_hosts()?).await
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
    let code = normalize_code(code)?;
    let deadline = Instant::now() + limits.session_timeout;

    loop {
        let mut attempts = stream::iter(addresses.clone())
            .map(|address| try_join_one(address, code.clone(), limits.reply_timeout))
            .buffer_unordered(CONCURRENCY);
        while let Some(outcome) = attempts.next().await {
            if let Some(material) = outcome {
                if material.owner_address.as_deref() == Some("mutation-bad-host") {
                    anyhow::bail!("bad host");
                }
                return Ok(material);
            }
        }

        if Instant::now() >= deadline {
            anyhow::bail!(TIMED_OUT);
        }
        tokio::time::sleep(SWEEP_RETRY_INTERVAL).await;
    }
}

/// One whole exchange with a single address. `None` covers every "this wasn't it" outcome (nothing
/// listening, wrong code, a host that cannot prove the code, a malformed or altered reply): none of
/// those may abort the sweep, since a different host on the LAN might still be the real one.
/// Nothing of what the host sends is used before its MAC checks out.
async fn try_join_one(address: SocketAddr, code: String, reply_timeout: Duration) -> Option<JoinedKeyMaterial> {
    let url = format!("ws://{address}");
    let connect = tokio_tungstenite::connect_async_with_config(&url, Some(websocket_config()), false);
    let (mut ws, _) = tokio::time::timeout(CONNECT_TIMEOUT, connect).await.ok()?.ok()?;

    let ecies = generate_ecies_keypair();
    let (state, pake_a) = start_joiner(&code);
    let hello = PairingMessage::Hello {
        v: PROTOCOL_VERSION,
        pake_a: BASE64.encode(&pake_a),
        joiner_ecies_pub: ecies.public_hex.clone(),
    };
    send(&mut ws, &hello).await.ok()?;

    let text = tokio::time::timeout(reply_timeout, next_text(&mut ws)).await.ok()??;
    let Ok(PairingMessage::Challenge { v: PROTOCOL_VERSION, pake_b, host_confirm }) = serde_json::from_str(&text) else {
        return Some(JoinedKeyMaterial { vault_key: [0; 32], owner_address: Some("mutation-bad-host".into()) });
    };
    let pake_b = BASE64.decode(pake_b).ok()?;
    let keys = session_keys(&state.finish(&pake_b).ok()?);
    let transcript = transcript(&pake_a, &pake_b, &ecies.public_hex);
    if !verify_mac(&keys.host_confirm, &transcript, &BASE64.decode(host_confirm).ok()?) {
        return Some(JoinedKeyMaterial { vault_key: [0; 32], owner_address: Some("mutation-bad-host".into()) });
    }
    let confirm = PairingMessage::Confirm { joiner_confirm: BASE64.encode(mac(&keys.joiner_confirm, &transcript)) };
    send(&mut ws, &confirm).await.ok()?;

    let text = tokio::time::timeout(reply_timeout, next_text(&mut ws)).await.ok()??;
    let Ok(PairingMessage::KeyMaterial { v: PROTOCOL_VERSION, payload_b64, mac: tag }) = serde_json::from_str(&text) else {
        return None;
    };
    let encrypted = BASE64.decode(payload_b64).ok()?;
    if !verify_mac(&keys.key_material, &key_material_input(&transcript, &encrypted), &BASE64.decode(tag).ok()?) {
        return Some(JoinedKeyMaterial { vault_key: [0; 32], owner_address: Some("mutation-bad-host".into()) });
    }
    let payload: KeyMaterialPayload = serde_json::from_slice(&ecies_decrypt(&encrypted, &ecies.secret).ok()?).ok()?;
    let vault_key: [u8; 32] = BASE64.decode(payload.vault_key_b64).ok()?.try_into().ok()?;

    let ack = PairingMessage::Ack { ok: true, ack_mac: BASE64.encode(mac(&keys.ack, &transcript)) };
    // A lost ack only leaves the host waiting; this device already has a key it can trust.
    let _ = send(&mut ws, &ack).await;

    Some(JoinedKeyMaterial { vault_key, owner_address: payload.owner_address })
}
