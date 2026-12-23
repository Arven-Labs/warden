//! A host on the LAN that accepts the PUT and then answers the GET with a well-formed envelope
//! whose blob does not decrypt must be skipped like any other host: the sweep keeps going until
//! the deadline, and the error is the timeout, not a decryption error.

use std::net::Ipv4Addr;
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
    let spoof = Router::new()
        .route("/session/{id}/content", put(|| async { axum::http::StatusCode::OK }))
        .route("/session/{id}", get(|| async { axum::Json(serde_json::json!({ "blob": "Z2FyYmFnZQ==" })) }));
    let listener = bind_spoof().await;
    tokio::spawn(async move {
        axum::serve(listener, spoof).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let pending = PendingPin::begin("Warden", Duration::from_secs(1)).unwrap();
    let err = pending.run_with_hosts(b"x", vec![Ipv4Addr::LOCALHOST]).await.unwrap_err();

    assert_eq!(err.to_string(), "timed out waiting for the phone's pin result");
}
