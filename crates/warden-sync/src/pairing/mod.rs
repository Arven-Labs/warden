//! Warden-device-to-Warden-device pairing (code + LAN, no camera) — how the vault-encryption key
//! (`crate::manifest::SyncSecrets::vault_key`) spreads from the first device that generated it to
//! every other install of Warden the user owns. Distinct from `warden_truthid`'s QR pairing with
//! the TruthID phone app, which pays for and publishes to Arweave but never sees this key.
//!
//! The code is the password of a PAKE (SPAKE2): nothing that goes over the LAN lets anyone test a
//! guess of it offline, and each side proves it knows it before the other sends or adopts a key
//! (ADR 0006). A Warden from before that protocol does not pair with one that has it.

pub mod host;
pub mod join;
pub mod protocol;

pub use host::{HostLimits, PairingHost};
pub use join::{join, join_with_addresses, join_with_hosts, JoinLimits, JoinedKeyMaterial};
