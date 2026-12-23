use std::time::Duration;

use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Own port range for Warden-device-to-Warden-device pairing — distinct from
/// `warden_truthid::protocol::LAN_PORTS` so a pairing session never collides with a TruthID
/// `pin()` session running on the same LAN at the same time.
pub const PAIRING_PORTS: [u16; 5] = [48070, 48071, 48072, 48073, 48074];

/// Generous — this is a human typing an 8-char code from one screen into another device.
pub const PAIRING_TIMEOUT: Duration = Duration::from_secs(300);

/// No `0/O/1/I/L` — characters that are easy to misread when copying a code by eye.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_LEN: usize = 8;

const PAIRING_HKDF_SALT: &[u8] = b"Warden Pairing";
const PAIRING_HKDF_INFO: &[u8] = b"pairing-auth-v1";
const PROOF_CONTEXT: &[u8] = b"warden-pairing-hello";

pub fn generate_pairing_code() -> String {
    let mut bytes = [0u8; CODE_LEN];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| CODE_ALPHABET[(*b as usize) % CODE_ALPHABET.len()] as char).collect()
}

/// Trims and uppercases a typed code.
pub fn normalize_code(code: &str) -> anyhow::Result<String> {
    Ok(code.trim().to_uppercase())
}

pub(crate) fn derive_code_key(code: &str) -> anyhow::Result<[u8; 32]> {
    let normalized = code.trim().to_uppercase();
    let hk = Hkdf::<Sha256>::new(Some(PAIRING_HKDF_SALT), normalized.as_bytes());
    let mut key = [0u8; 32];
    hk.expand(PAIRING_HKDF_INFO, &mut key).map_err(|_| anyhow::anyhow!("HKDF expand failed"))?;
    Ok(key)
}

pub(crate) fn code_proof(code_key: &[u8; 32]) -> String {
    let mut mac = HmacSha256::new_from_slice(code_key).expect("HMAC accepts a key of any size");
    mac.update(PROOF_CONTEXT);
    hex::encode(mac.finalize().into_bytes())
}

/// The keys of one v2 session, one per use.
pub struct SessionKeys {
    pub host_confirm: [u8; 32],
    pub joiner_confirm: [u8; 32],
    pub key_material: [u8; 32],
    pub ack: [u8; 32],
}

pub fn session_keys(_spake_key: &[u8]) -> SessionKeys {
    SessionKeys { host_confirm: [0; 32], joiner_confirm: [0; 32], key_material: [0; 32], ack: [0; 32] }
}

pub fn transcript(_pake_a: &[u8], _pake_b: &[u8], _joiner_ecies_pub: &str) -> Vec<u8> {
    Vec::new()
}

pub fn key_material_input(_transcript: &[u8], _payload: &[u8]) -> Vec<u8> {
    Vec::new()
}

pub fn mac(_key: &[u8; 32], _data: &[u8]) -> Vec<u8> {
    Vec::new()
}

pub fn verify_mac(_key: &[u8; 32], _data: &[u8], _tag: &[u8]) -> bool {
    false
}

/// The v2 frames. Every byte string is base64.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum PairingMessage {
    Hello { v: u8, pake_a: String, joiner_ecies_pub: String },
    Challenge { v: u8, pake_b: String, host_confirm: String },
    Confirm { joiner_confirm: String },
    KeyMaterial { v: u8, payload_b64: String, mac: String },
    Ack { ok: bool, ack_mac: String },
}

/// The v1 frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum V1Message {
    Hello { v: u8, code_proof: String, joiner_ecies_pub: String, joiner_device_name: String },
    KeyMaterial { v: u8, payload_b64: String },
    Error { reason: String },
    Ack { ok: bool },
}

/// Deliberately carries no `last_tx_id`: the joining device hasn't actually fetched or applied
/// any content yet, so its manifest must start at "nothing applied" — otherwise its first `pull`
/// would see a `last_tx_id` that matches the latest published tx and wrongly conclude it's
/// already up to date, even though its vault is empty. `owner_address` alone is enough for `pull`
/// to discover and fetch the real latest snapshot on its own.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyMaterialPayload {
    pub vault_key_b64: String,
    pub owner_address: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_codes_use_only_the_unambiguous_alphabet() {
        for _ in 0..20 {
            let code = generate_pairing_code();
            assert_eq!(code.len(), CODE_LEN);
            assert!(code.chars().all(|c| CODE_ALPHABET.contains(&(c as u8))));
        }
    }

    /// The v1 proof the host only recognises, against `project/vetores/pairing_v2.py`.
    #[test]
    fn the_v1_proof_matches_the_independent_vector() {
        let key = derive_code_key(" abcd2345 ").unwrap();
        assert_eq!(code_proof(&key), "a02ff217ba18c8ac1a853d96f68abc4e80ee11b7094a5b7f4a690ac341abba26");
    }
}
