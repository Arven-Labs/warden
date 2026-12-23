use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use warden_sync::manifest::{generate_secrets, SyncManifest};
use warden_sync::pairing::{join_with_addresses, join_with_hosts, HostLimits, JoinLimits, PairingHost};

#[tokio::test]
async fn correct_code_completes_the_handshake_and_hands_over_the_vault_key() {
    let secrets = generate_secrets();
    let manifest = SyncManifest {
        owner_address: Some("wallet-abc".to_string()),
        last_tx_id: Some("tx-1".to_string()),
        ..Default::default()
    };

    let host = PairingHost::start(&secrets, &manifest).await.unwrap();
    let typed = format!("  {}  ", host.code().to_lowercase());
    let host_task = tokio::spawn(host.wait_for_join());

    let joined = join_with_hosts(&typed, vec![Ipv4Addr::LOCALHOST]).await.unwrap();

    host_task.await.unwrap().unwrap();
    assert_eq!(joined.vault_key, secrets.vault_key);
    assert_eq!(joined.owner_address.as_deref(), Some("wallet-abc"));
}

#[tokio::test]
async fn wrong_code_is_rejected_and_the_host_keeps_listening_for_a_retry() {
    let secrets = generate_secrets();
    let manifest = SyncManifest::default();
    let host = PairingHost::start_on(&secrets, &manifest, 0, HostLimits::default()).await.unwrap();
    let code = host.code().to_string();
    let address = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), host.local_addr().unwrap().port());
    let host_task = tokio::spawn(host.wait_for_join());

    let wrong = if code == "ZZZZZZZZZZZZ" { "YYYYYYYYYYYY" } else { "ZZZZZZZZZZZZ" };
    let limits = JoinLimits { session_timeout: Duration::from_secs(1), ..JoinLimits::default() };
    assert!(join_with_addresses(wrong, vec![address], limits).await.is_err(), "a wrong code got a key");
    assert!(!host_task.is_finished(), "the host stopped listening after a wrong code");

    let joined = join_with_addresses(&code, vec![address], JoinLimits::default()).await.unwrap();
    host_task.await.unwrap().unwrap();
    assert_eq!(joined.vault_key, secrets.vault_key);
}
