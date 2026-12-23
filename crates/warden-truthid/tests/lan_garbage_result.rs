//! A host on the LAN that accepts the PUT and then answers the GET with a 200 that is not a usable
//! result (a blob that does not decrypt, or one encrypted for the requester that is not a
//! `PinResult` JSON) must be skipped like any other host: the sweep keeps going (and retries) until
//! a usable result arrives or the deadline, and the error is the timeout, not a decryption or JSON
//! error.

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
    // Server answers, in order: (1) a blob that does not decrypt; (2) a blob encrypted for the
    // requester that is not PinResult JSON; (3+) a valid pinned result.
    let pub_hex: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let hits: Arc<Mutex<u32>> = Arc::new(Mutex::new(0));
    let get_pub = pub_hex.clone();
    let get_hits = hits.clone();
    let spoof = Router::new()
        .route("/session/{id}/content", put(|| async { axum::http::StatusCode::OK }))
        .route(
            "/session/{id}",
            get(move || {
                let pub_hex = get_pub.clone();
                let hits = get_hits.clone();
                async move {
                    use base64::Engine;
                    let mut hits = hits.lock().unwrap();
                    *hits += 1;
                    let blob = match *hits {
                        1 => "Z2FyYmFnZQ==".to_string(),
                        2 => {
                            let pub_hex = pub_hex.lock().unwrap().clone().unwrap();
                            let encrypted = warden_truthid::crypto::ecies_encrypt(b"not json", &pub_hex).unwrap();
                            base64::engine::general_purpose::STANDARD.encode(encrypted)
                        }
                        _ => {
                            let pub_hex = pub_hex.lock().unwrap().clone().unwrap();
                            let result = r#"{"status":"pinned","cid":"ar://late-phone","contentHash":null,"providersOk":null,"providersFailed":null,"error":null}"#;
                            let encrypted = warden_truthid::crypto::ecies_encrypt(result.as_bytes(), &pub_hex).unwrap();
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

    // No time left: the undecryptable answer is skipped and the exchange ends at the deadline with
    // the timeout message, not a decryption error.
    let pending = PendingPin::begin("Warden", Duration::ZERO).unwrap();
    let err = pending.run_with_hosts(b"x", vec![Ipv4Addr::LOCALHOST]).await.unwrap_err();
    assert_eq!(err.to_string(), "timed out waiting for the phone's pin result");

    // With time: the answer that decrypts to something other than PinResult is skipped, the sweep
    // retries, and the next answer (a valid result) ends the exchange with success.
    let pending = PendingPin::begin("Warden", Duration::from_secs(10)).unwrap();
    let qr: serde_json::Value = serde_json::from_str(&pending.qr_payload_json().unwrap()).unwrap();
    *pub_hex.lock().unwrap() = Some(qr["ephemeralPubKey"].as_str().unwrap().to_string());
    let result = pending.run_with_hosts(b"x", vec![Ipv4Addr::LOCALHOST]).await.unwrap();
    assert_eq!((result.status.as_str(), result.cid.as_deref()), ("pinned", Some("ar://late-phone")));
    assert!(*hits.lock().unwrap() >= 3, "the sweep did not retry after the invalid results");
}
