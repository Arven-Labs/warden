//! The LAN sweep talks to the phone directly: a proxy configured for the machine (`HTTP_PROXY`
//! and friends) must not receive the encrypted blob or the session code in the path. This test
//! lives in its own binary because it changes process-wide environment variables.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::routing::{get, put};
use axum::Router;

use warden_truthid::crypto::lan_session_token;
use warden_truthid::lan::{fetch_result, push_content};

async fn spawn(router: Router) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    port
}

#[tokio::test]
async fn push_and_fetch_ignore_the_system_proxy() {
    let phone_hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let push_hits = phone_hits.clone();
    let push = put(move |uri: axum::http::Uri, body: Bytes| {
        let hits = push_hits.clone();
        async move {
            hits.lock().unwrap().push(format!("PUT {} ({})", uri.path(), body.len()));
            axum::http::StatusCode::OK
        }
    });
    let get_hits = phone_hits.clone();
    let fetch = get(move |uri: axum::http::Uri| {
        let hits = get_hits.clone();
        async move {
            hits.lock().unwrap().push(format!("GET {}", uri.path()));
            r#"{"blob":"aGVsbG8="}"#
        }
    });
    let phone = Router::new()
        .route("/session/{id}/content", push)
        .route("/session/{id}", fetch);
    let phone_port = spawn(phone).await;

    let proxy_hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let proxy_hits_clone = proxy_hits.clone();
    let proxy = Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri| {
        let hits = proxy_hits_clone.clone();
        async move {
            hits.lock().unwrap().push(format!("{method} {uri}"));
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        }
    });
    let proxy_port = spawn(proxy).await;

    let proxy_url = format!("http://127.0.0.1:{proxy_port}");
    std::env::remove_var("REQUEST_METHOD");
    std::env::remove_var("NO_PROXY");
    std::env::remove_var("no_proxy");
    std::env::remove_var("ALL_PROXY");
    std::env::remove_var("all_proxy");
    std::env::set_var("HTTP_PROXY", proxy_url.as_str());
    std::env::set_var("http_proxy", proxy_url.as_str());

    let pushed = push_content(Ipv4Addr::LOCALHOST, phone_port, "abc123", b"hello").await.unwrap();
    let fetched = fetch_result(Ipv4Addr::LOCALHOST, phone_port, "abc123").await.unwrap();

    let token = lan_session_token("abc123");
    let expected = vec![
        format!("PUT /session/{token}/content (5)"),
        format!("GET /session/{token}"),
    ];
    let proxy_hits = proxy_hits.lock().unwrap();
    assert!(proxy_hits.is_empty(), "the proxy received: {proxy_hits:?}");
    assert!(pushed, "the phone did not accept the content");
    assert_eq!(fetched, Some(b"hello".to_vec()));
    assert_eq!(*phone_hits.lock().unwrap(), expected);
}
