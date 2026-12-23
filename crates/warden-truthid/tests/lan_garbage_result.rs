//! A host on the LAN that accepts the PUT and then answers the GET with a 200 that is not a usable
//! result (a blob that does not decrypt, or one that decrypts to something other than a
//! `PinResult`) must be skipped like any other host: the sweep keeps going until the deadline, and
//! the error is the timeout, not a decryption or JSON error.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::routing::{get, put};
use axum::Router;
use warden_truthid::PendingPin;

async fn bind_spoof() -> tokio::net::TcpListener {
    for port in warden_truthid::protocol::LAN_PORTS {
        if let Ok(listener) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            return listener;
        }
    }
    panic!("none of LAN_PORTS is free for the spoof");
}

#[tokio::test]
async fn a_garbage_result_from_a_host_does_not_end_the_exchange() {
    // `None` answers a well-formed envelope whose blob does not decrypt; `Some(pub_hex)` answers a
    // blob encrypted for the requester that is not valid `PinResult` JSON.
    let mode: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let get_mode = mode.clone();
    let spoof = Router::new()
        .route("/session/{id}/content", put(|| async { axum::http::StatusCode::OK }))
        .route(
            "/session/{id}",
            get(move || {
                let mode = get_mode.clone();
                async move {
                    let blob = match mode.lock().unwrap().clone() {
                        None => "Z2FyYmFnZQ==".to_string(),
                        Some(pub_hex) => {
                            use base64::Engine;
                            let encrypted = warden_truthid::crypto::ecies_encrypt(b"not json", &pub_hex).unwrap();
                            base64::engine::general_purpose::STANDARD.encode(encrypted)
                        }
                    };
                    axum::Json(serde_json::json!({ "blob": blob }))
                }
            }),
        );
    let listener = bind_spoof().await;
    tokio::spawn(async move {
        axum::serve(listener, spoof).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let pending = PendingPin::begin("Warden", Duration::from_secs(1)).unwrap();
    let err = pending.run_with_hosts(b"x", vec![Ipv4Addr::LOCALHOST]).await.unwrap_err();
    assert_eq!(err.to_string(), "timed out waiting for the phone's pin result");

    let pending = PendingPin::begin("Warden", Duration::from_secs(1)).unwrap();
    let qr: serde_json::Value = serde_json::from_str(&pending.qr_payload_json().unwrap()).unwrap();
    *mode.lock().unwrap() = Some(qr["ephemeralPubKey"].as_str().unwrap().to_string());
    let err = pending.run_with_hosts(b"x", vec![Ipv4Addr::LOCALHOST]).await.unwrap_err();
    assert_eq!(err.to_string(), "timed out waiting for the phone's pin result");
}
