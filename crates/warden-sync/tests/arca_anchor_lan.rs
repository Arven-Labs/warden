//! The pairing anchor (P215) and the paths that do not go through the arca cycle: a new key by `init_fresh` or by the LAN pairing
//! drops a leftover anchor, and a device whose anchor is pending does not hand its key over by LAN.
//!
//! Only one `#[tokio::test]` here, on purpose: the LAN pairing binds one of the real `LAN_PORTS`.

use std::net::Ipv4Addr;
use std::path::PathBuf;

use warden_sync::arca_mode::{anchor_path_for, AnchorError};
use warden_sync::SyncEngine;

fn device(name: &str) -> (SyncEngine, PathBuf) {
    let base = std::env::temp_dir().join(format!(
        "warden-sync-anchor-{name}-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(base.join("vault")).unwrap();
    let manifest = base.join("sync_manifest.json");
    let engine = SyncEngine::new(base.join("vault"), base.join("config.toml"), base.join("sync_secrets.json"), manifest.clone());
    (engine, anchor_path_for(&manifest))
}

#[tokio::test]
async fn a_leftover_anchor_is_dropped_with_a_new_key_and_a_pending_one_stops_the_lan_pairing() {
    let mut wrong: Vec<&str> = Vec::new();

    let (fresh, fresh_anchor) = device("fresh");
    std::fs::write(&fresh_anchor, b"left over").unwrap();
    fresh.init_fresh().unwrap();
    if fresh_anchor.exists() {
        wrong.push("init_fresh kept a leftover anchor");
    }

    std::fs::write(&fresh_anchor, b"of this pairing").unwrap();
    assert!(fresh.init_fresh().is_err(), "premise: the device already has a key");
    if !fresh_anchor.exists() {
        wrong.push("a refused init_fresh dropped the anchor");
    }
    match fresh.pairing_host().await {
        Err(error) if error.downcast_ref::<AnchorError>() == Some(&AnchorError::Pending) => {}
        _ => wrong.push("a device with a pending anchor hosted a LAN pairing"),
    }

    let (host_device, _) = device("host");
    host_device.init_fresh().unwrap();
    let (joiner, joiner_anchor) = device("joiner");
    std::fs::write(&joiner_anchor, b"left over").unwrap();
    let host = host_device.pairing_host().await.unwrap();
    let code = host.code().to_string();
    let host_task = tokio::spawn(host.wait_for_join());
    joiner.pairing_join_with_hosts(&code, vec![Ipv4Addr::LOCALHOST]).await.unwrap();
    host_task.await.unwrap().unwrap();
    if joiner_anchor.exists() {
        wrong.push("the LAN pairing kept a leftover anchor");
    }

    assert!(wrong.is_empty(), "{wrong:#?}");
}
