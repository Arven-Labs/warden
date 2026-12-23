use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::Deserialize;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use warden_truthid::crypto::ecies_encrypt;

use crate::manifest::{SyncManifest, SyncSecrets};

use super::protocol::{
    generate_lan_code, key_material_input, mac, next_text, send, session_keys, start_host, transcript, v1_proof_matches,
    verify_mac, websocket_config, KeyMaterialPayload, PairingMessage, PAIRING_PORTS, PAIRING_TIMEOUT, PROTOCOL_VERSION,
};

const TIMED_OUT: &str =
    "pairing timed out waiting for a device to join (both devices need the same, up-to-date Warden version)";
const CODE_EXPOSED: &str =
    "An outdated Warden tried to pair and exposed this code. Update that device and start pairing again with a new code.";

/// Pause after a failed `accept`, so running out of file descriptors does not spin the loop.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// How long the host waits, for one connection and in all, and how many connections it serves at once.
#[derive(Debug, Clone, Copy)]
pub struct HostLimits {
    pub session_timeout: Duration,
    /// For a whole connection, not for each read: dripping bytes does not extend it.
    pub connection_timeout: Duration,
    pub max_connections: usize,
}

impl Default for HostLimits {
    fn default() -> Self {
        Self { session_timeout: PAIRING_TIMEOUT, connection_timeout: Duration::from_secs(5), max_connections: 16 }
    }
}

/// The device *showing* the code — it already has the vault key, so it's the one anchored and
/// listening; the device the code gets typed into (`join`/`join_with_hosts`) is the one that
/// sweeps the LAN looking for this listener.
pub struct PairingHost {
    code: String,
    listener: TcpListener,
    key_material: KeyMaterialPayload,
    deadline: Instant,
    limits: HostLimits,
}

impl PairingHost {
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The actual bound address — useful for tests that need to talk to this host directly
    /// instead of going through `join`'s LAN sweep.
    pub fn local_addr(&self) -> anyhow::Result<std::net::SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    /// Binds the first free port in `PAIRING_PORTS` and prepares the key material to hand over
    /// once a joiner proves it has the code. Does no accepting yet — call `wait_for_join` for
    /// that.
    pub async fn start(secrets: &SyncSecrets, manifest: &SyncManifest) -> anyhow::Result<Self> {
        for port in PAIRING_PORTS {
            if let Ok(host) = Self::start_on(secrets, manifest, port, HostLimits::default()).await {
                return Ok(host);
            }
        }
        anyhow::bail!("no free port in the pairing range {PAIRING_PORTS:?}")
    }

    /// Same as `start`, on a chosen port (`0` picks a free one) and with chosen limits — used by tests.
    pub async fn start_on(secrets: &SyncSecrets, manifest: &SyncManifest, port: u16, limits: HostLimits) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(("0.0.0.0", port)).await?;
        let key_material =
            KeyMaterialPayload { vault_key_b64: BASE64.encode(secrets.vault_key), owner_address: manifest.owner_address.clone() };

        Ok(Self {
            code: generate_lan_code(),
            listener,
            key_material,
            deadline: Instant::now() + limits.session_timeout,
            limits,
        })
    }

    /// Serves connections, several at once, until one completes the whole exchange with the right
    /// code or the timeout elapses. A wrong code only loses its connection — a mistyped code
    /// shouldn't force restarting the whole flow. An outdated Warden with the right code ends the
    /// session: its proof can be brute-forced by whoever saw it.
    pub async fn wait_for_join(self) -> anyhow::Result<()> {
        let PairingHost { code, listener, key_material, deadline, limits } = self;
        let session = Arc::new(Session { code, key_material, burned: Mutex::new(false) });
        // Dropping the set, on any return, ends the connections still open.
        let mut connections = JoinSet::new();
        let timed_out = tokio::time::sleep(deadline.saturating_duration_since(Instant::now()));
        tokio::pin!(timed_out);

        loop {
            tokio::select! {
                () = &mut timed_out => anyhow::bail!(TIMED_OUT),
                Some(served) = connections.join_next() => match served {
                    Ok(Served::Paired) => return Ok(()),
                    Ok(Served::CodeExposed) => anyhow::bail!(CODE_EXPOSED),
                    Ok(Served::Dropped) | Err(_) => {}
                },
                accepted = listener.accept(), if connections.len() < limits.max_connections => match accepted {
                    Ok((stream, _peer)) => {
                        // Past the session's deadline the set is dropped, which ends the connection too.
                        let limit = limits.connection_timeout;
                        let session = Arc::clone(&session);
                        connections.spawn(async move {
                            match tokio::time::timeout(limit * 1000, serve(stream, &session, limit)).await {
                                Ok(Ok(served)) => served,
                                Ok(Err(_)) | Err(_) => Served::Dropped,
                            }
                        });
                    }
                    Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                },
            }
        }
    }
}

struct Session {
    code: String,
    key_material: KeyMaterialPayload,
    /// Set once the code is known to be exposed; held while the key is sent, so no connection sends it afterwards.
    burned: Mutex<bool>,
}

enum Served {
    Paired,
    CodeExposed,
    Dropped,
}

/// The first frame of a v1 Warden.
#[derive(Deserialize)]
struct V1Hello {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "codeProof")]
    code_proof: String,
}

async fn serve(stream: TcpStream, session: &Session, limit: Duration) -> anyhow::Result<Served> {
    let mut ws = tokio::time::timeout(limit, tokio_tungstenite::accept_async_with_config(stream, Some(websocket_config()))).await??;

    let Some(first) = tokio::time::timeout(limit, next_text(&mut ws)).await? else {
        return Ok(Served::Dropped);
    };
    let Ok(PairingMessage::Hello { v: PROTOCOL_VERSION, pake_a, joiner_ecies_pub }) = serde_json::from_str(&first) else {
        let exposed = serde_json::from_str::<V1Hello>(&first)
            .is_ok_and(|hello| hello.kind == "hello" && v1_proof_matches(&session.code, &hello.code_proof));
        if !exposed {
            return Ok(Served::Dropped);
        }
        *session.burned.lock().await = true;
        return Ok(Served::CodeExposed);
    };

    let pake_a = BASE64.decode(pake_a)?;
    let (state, pake_b) = start_host(&session.code);
    let spake_key = state.finish(&pake_a).map_err(|err| anyhow::anyhow!("SPAKE2: {err:?}"))?;
    let keys = session_keys(&spake_key);
    let transcript = transcript(&pake_a, &pake_b, &joiner_ecies_pub);
    let challenge = PairingMessage::Challenge {
        v: PROTOCOL_VERSION,
        pake_b: BASE64.encode(&pake_b),
        host_confirm: BASE64.encode(mac(&keys.host_confirm, &transcript)),
    };
    send(&mut ws, &challenge).await?;

    let Some(text) = tokio::time::timeout(limit, next_text(&mut ws)).await? else {
        return Ok(Served::Dropped);
    };
    let PairingMessage::Confirm { joiner_confirm } = serde_json::from_str::<PairingMessage>(&text)? else {
        return Ok(Served::Dropped);
    };
    if !verify_mac(&keys.joiner_confirm, &transcript, &BASE64.decode(joiner_confirm)?) {
        return Ok(Served::Dropped);
    }

    let encrypted = ecies_encrypt(&serde_json::to_vec(&session.key_material)?, &joiner_ecies_pub)?;
    let material = PairingMessage::KeyMaterial {
        v: PROTOCOL_VERSION,
        payload_b64: BASE64.encode(&encrypted),
        mac: BASE64.encode(mac(&keys.key_material, &key_material_input(&transcript, &encrypted))),
    };
    {
        let burned = session.burned.lock().await;
        if *burned {
            return Ok(Served::Dropped);
        }
        send(&mut ws, &material).await?;
    }

    let Some(text) = tokio::time::timeout(limit, next_text(&mut ws)).await? else {
        return Ok(Served::Dropped);
    };
    let PairingMessage::Ack { ok: true, ack_mac } = serde_json::from_str::<PairingMessage>(&text)? else {
        return Ok(Served::Dropped);
    };
    if !verify_mac(&keys.ack, &transcript, &BASE64.decode(ack_mac)?) {
        return Ok(Served::Dropped);
    }
    Ok(Served::Paired)
}

#[cfg(test)]
mod tests {
    use warden_truthid::crypto::generate_ecies_keypair;

    use super::super::protocol::start_joiner;
    use super::*;

    /// The window between an outdated Warden exposing the code and `wait_for_join` ending the session: an exchange already
    /// past the confirm must not get the key. `false` is the control.
    #[tokio::test]
    async fn no_key_leaves_once_the_code_is_burned() {
        let mut replies = Vec::new();
        for burned in [false, true] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let session = Session {
                code: "ABCD2345".to_string(),
                key_material: KeyMaterialPayload { vault_key_b64: BASE64.encode([7u8; 32]), owner_address: None },
                burned: Mutex::new(burned),
            };
            let joiner = async move {
                let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{address}")).await.unwrap();
                let ecies = generate_ecies_keypair();
                let (state, pake_a) = start_joiner("ABCD2345");
                let hello = PairingMessage::Hello {
                    v: PROTOCOL_VERSION,
                    pake_a: BASE64.encode(&pake_a),
                    joiner_ecies_pub: ecies.public_hex.clone(),
                };
                send(&mut ws, &hello).await.unwrap();
                let challenge = next_text(&mut ws).await.expect("no challenge");
                let Ok(PairingMessage::Challenge { pake_b, .. }) = serde_json::from_str(&challenge) else {
                    panic!("premise: not a challenge: {challenge}");
                };
                let pake_b = BASE64.decode(pake_b).unwrap();
                let keys = session_keys(&state.finish(&pake_b).unwrap());
                let confirm = mac(&keys.joiner_confirm, &transcript(&pake_a, &pake_b, &ecies.public_hex));
                send(&mut ws, &PairingMessage::Confirm { joiner_confirm: BASE64.encode(confirm) }).await.unwrap();
                next_text(&mut ws).await.map(|reply| reply.contains("keyMaterial"))
            };
            let host = async { serve(listener.accept().await.unwrap().0, &session, Duration::from_secs(5)).await };
            let (_, reply) = tokio::join!(host, joiner);
            replies.push(reply);
        }
        assert_eq!(replies, [Some(true), None], "what the joiner got with the code intact and burned");
    }
}
