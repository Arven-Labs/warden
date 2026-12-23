//! Stands in for a real TruthID mobile app's `RemoteSignerLanServer` — implements the same two
//! single-shot HTTP endpoints (`PUT /session/:id/content`, `GET /session/:id`) so the full
//! `PendingPin` flow (phase 1 push, LAN sweep, phase 2 fetch, ECIES decrypt) can be proven
//! end to end without a real phone. Interop with the *actual* TruthID app remains a separate,
//! accepted gap (see `project/PENDING.md`) — this only proves our own requester and a peer that
//! speaks the documented wire format agree with each other.
//!
//! Bound to `127.0.0.1` on one of the real `LAN_PORTS`, and the requester is pointed at it via
//! `run_with_hosts` instead of the real network sweep (`candidate_hosts`) — sweeping the actual
//! LAN in an automated test would be slow and nondeterministic (hundreds of hosts on whatever
//! network this happens to run on).

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::Path;
use axum::routing::{get, put};
use axum::Router;
use warden_truthid::crypto;

/// The requester sweeps every `LAN_PORTS`, so the fake phone can serve on whichever is free.
async fn bind_fake_phone() -> tokio::net::TcpListener {
    for port in warden_truthid::protocol::LAN_PORTS {
        if let Ok(listener) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            return listener;
        }
    }
    panic!("none of LAN_PORTS is free for the fake phone");
}

/// Spawns a fake phone bound to `127.0.0.1` on the first free `LAN_PORTS` port that: waits for one
/// `PUT .../content`, decrypts it with the phase-1 cipher, checks it matches `expected_content`,
/// then re-encrypts `result_json` with ECIES against the requester's pubkey (read straight out of
/// the pushed session) and serves it on the next `GET` — mirroring the real phone's single-shot
/// endpoints and the fact that phase 2 only starts answering once phase 1 has landed.
///
/// `session_id` is what the real phone reads from the QR. Returns what each request had in place of it in the URL, to be
/// checked after the exchange: an assert in here would only leave the requester waiting.
async fn spawn_fake_phone(session_id: String, expected_content: &'static [u8], result_json: &'static str) -> Arc<Mutex<Vec<String>>> {
    let pushed: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let in_urls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let push_state = pushed.clone();
    let push_urls = in_urls.clone();
    let push_route = put(
        move |Path(in_url): Path<String>, body: axum::body::Bytes| {
            let push_state = push_state.clone();
            let push_urls = push_urls.clone();
            async move {
                push_urls.lock().unwrap().push(in_url);
                *push_state.lock().unwrap() = Some(body.to_vec());
                axum::http::StatusCode::OK
            }
        },
    );

    let get_urls = in_urls.clone();
    let get_route = get(move |Path(in_url): Path<String>| {
        let pushed = pushed.clone();
        let get_urls = get_urls.clone();
        let session_id = session_id.clone();
        async move {
            get_urls.lock().unwrap().push(in_url);
            let content_key = crypto::derive_pin_content_key(&session_id).unwrap();
            loop {
                let maybe_blob = pushed.lock().unwrap().clone();
                if let Some(blob) = maybe_blob {
                    let plaintext = crypto::decrypt_pin_content(&blob, &content_key).unwrap();
                    assert_eq!(plaintext, expected_content);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }

            // The requester's ephemeral pubkey isn't visible to this fake phone from the pushed
            // content alone (the real phone gets it from the QR, out of band) — the test wires
            // it in directly via a shared cell instead, set right after the request is built.
            let requester_pub_hex = REQUESTER_PUB_HEX.lock().unwrap().clone().unwrap();
            let encrypted = crypto::ecies_encrypt(result_json.as_bytes(), &requester_pub_hex).unwrap();
            let blob_b64 =
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &encrypted);
            axum::Json(serde_json::json!({ "blob": blob_b64 }))
        }
    });

    let router = Router::new()
        .route("/session/{id}/content", push_route)
        .route("/session/{id}", get_route);

    let listener = bind_fake_phone().await;
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    // Give the listener a moment to actually accept before the requester starts sweeping.
    tokio::time::sleep(Duration::from_millis(50)).await;
    in_urls
}

static REQUESTER_PUB_HEX: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[tokio::test]
async fn pending_pin_completes_a_full_round_trip_against_a_fake_phone() {
    let content = b"warden vault blob";
    let result_json = r#"{"status":"pinned","cid":"ar://fake-tx-id","contentHash":"0xdead","providersOk":["arweave"],"providersFailed":[]}"#;

    let pending = warden_truthid::PendingPin::begin("Warden", Duration::from_secs(20)).unwrap();
    let qr: serde_json::Value = serde_json::from_str(&pending.qr_payload_json().unwrap()).unwrap();
    assert_eq!(qr["action"], "truthid-pin");
    *REQUESTER_PUB_HEX.lock().unwrap() = Some(qr["ephemeralPubKey"].as_str().unwrap().to_string());

    let session_id = qr["sessionId"].as_str().unwrap().to_string();
    let in_urls = spawn_fake_phone(session_id.clone(), content, result_json).await;

    let result = pending
        .run_with_hosts(content, vec![Ipv4Addr::LOCALHOST])
        .await
        .unwrap();

    assert_eq!(result.status, "pinned");
    assert_eq!(result.cid.as_deref(), Some("ar://fake-tx-id"));
    assert_eq!(result.providers_ok.as_deref(), Some(&["arweave".to_string()][..]));
    // The phase-1 key comes from the session id: it must not be on the wire, in either request.
    assert_eq!(session_id.len(), 32);
    let in_urls = in_urls.lock().unwrap().clone();
    let token = crypto::lan_session_token(&session_id);
    // At least the PUT and the GET: a slow runner makes the requester repeat one.
    assert!(in_urls.len() >= 2 && in_urls.iter().all(|in_url| *in_url == token), "{in_urls:?}");
    assert!(!in_urls.contains(&session_id), "the session id was in a URL");
}
