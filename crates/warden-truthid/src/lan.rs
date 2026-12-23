use std::net::Ipv4Addr;
use std::time::Duration;

use crate::crypto::lan_session_token;

const PROBE_TIMEOUT: Duration = Duration::from_millis(800);

/// Floor assumed for the link that carries a pin body: 1 Mbps = 125 bytes per millisecond.
const MIN_UPLOAD_RATE_BYTES_PER_MS: u64 = 125;

/// Cap on the `GET` result body: a phone's result is a small JSON envelope with a base64 blob, and
/// a host on the LAN that answers 200 must not grow the client's memory (50 probes run at once).
const MAX_RESULT_BODY_BYTES: usize = 64 * 1024;

/// Deadline for one `PUT`: the probe budget plus what a 1 Mbps payload floor (125 bytes per
/// millisecond) needs to send `body_len` bytes, rounded up. The 800 ms are shared by connect,
/// response and protocol overhead, so below that floor (or with a connect near the cap) a slow
/// upload can still time out and be counted as "not the phone".
fn upload_timeout(body_len: usize) -> Duration {
    PROBE_TIMEOUT + Duration::from_millis((body_len as u64).div_ceil(MIN_UPLOAD_RATE_BYTES_PER_MS))
}

/// Every host on the /24 of every local, non-loopback IPv4 interface — mirrors the sweep space
/// `sdk/dart/lib/src/internal/lan_sweep_client.dart` builds from `NetworkInterface.list()`.
/// Doesn't filter out virtual/container interfaces as carefully as the Dart client does yet
/// (v1 scope) — if that causes noisy sweeps in practice, tightening this is a cheap follow-up.
pub fn candidate_hosts() -> anyhow::Result<Vec<Ipv4Addr>> {
    let interfaces = if_addrs::get_if_addrs()?;
    let mut hosts = Vec::new();
    for iface in interfaces {
        if iface.is_loopback() {
            continue;
        }
        if let std::net::IpAddr::V4(addr) = iface.ip() {
            let octets = addr.octets();
            for last in 1..=254u8 {
                hosts.push(Ipv4Addr::new(octets[0], octets[1], octets[2], last));
            }
        }
    }
    hosts.sort();
    hosts.dedup();
    Ok(hosts)
}

/// Direct LAN probes only: a redirect from whoever answered must not make the client replay the
/// body or the session code to another address, and the machine's proxy must not see either
/// (same rule as the pairing hub client in `warden-sync`). Only the connect phase is capped here;
/// each request sets its own total deadline (`fetch_result` uses `PROBE_TIMEOUT`, `push_content`
/// `upload_timeout(body.len())`).
fn client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(PROBE_TIMEOUT)
        .build()?)
}

/// Phase 1: `PUT http://{host}:{port}/session/{lan_session_token(session_id)}/content`, raw bytes as the body — no
/// JSON envelope, matching `lan_sweep_client.dart::putSessionContent`. `Ok(true)` means some
/// phone answered 200 (content delivered); `Ok(false)` means this host:port didn't answer (not
/// necessarily an error — the phone may just not be up yet, or not be this host at all). A 404 (a phone whose app predates
/// the code) or any other failure is never retried with the session id: that would hand it to whoever answers.
/// The request deadline grows with `blob.len()` (`upload_timeout`), not just the probe budget.
pub async fn push_content(host: Ipv4Addr, port: u16, session_id: &str, blob: &[u8]) -> anyhow::Result<bool> {
    let url = format!("http://{host}:{port}/session/{}/content", lan_session_token(session_id));
    match client()?.put(&url).timeout(upload_timeout(blob.len())).body(blob.to_vec()).send().await {
        Ok(resp) => Ok(resp.status().is_success()),
        Err(_) => Ok(false),
    }
}

/// Phase 2: `GET http://{host}:{port}/session/{lan_session_token(session_id)}`, expects `200 {"blob": "<base64>"}`,
/// matching `lan_sweep_client.dart::fetchSessionBlob`. `Ok(None)` means this host:port has no
/// result yet (or isn't the phone) — not necessarily an error. As in [`push_content`], nothing is retried with the session id.
/// A 200 whose body is missing, malformed, invalid base64, over `MAX_RESULT_BODY_BYTES`, stalled
/// before the request deadline or cut off mid-body is `Ok(None)` too: one bad responder does not end
/// the sweep. `Err` only comes from building the local HTTP client, never from the host's answer.
pub async fn fetch_result(host: Ipv4Addr, port: u16, session_id: &str) -> anyhow::Result<Option<Vec<u8>>> {
    #[derive(serde::Deserialize)]
    struct Envelope {
        blob: String,
    }

    let url = format!("http://{host}:{port}/session/{}", lan_session_token(session_id));
    let mut resp = match client()?.get(&url).timeout(PROBE_TIMEOUT).send().await {
        Ok(resp) => resp,
        Err(_) => return Ok(None),
    };
    if !resp.status().is_success() {
        return Ok(None);
    }
    let mut body = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > MAX_RESULT_BODY_BYTES {
                    return Ok(None);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => return Err(e.into()),
        }
    }
    let Ok(envelope) = serde_json::from_slice::<Envelope>(&body) else {
        return Ok(None);
    };
    let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &envelope.blob) else {
        return Ok(None);
    };
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, put};
    use axum::Router;

    #[test]
    fn candidate_hosts_runs_without_error_on_this_machine() {
        // Can't assert specific addresses (depends on the machine running the test), but this
        // proves if-addrs enumeration + /24 expansion doesn't panic and excludes loopback.
        let hosts = candidate_hosts().unwrap();
        assert!(!hosts.contains(&Ipv4Addr::new(127, 0, 0, 1)));
    }

    async fn spawn_test_server(router: Router) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        port
    }

    #[tokio::test]
    async fn push_content_delivers_the_raw_body() {
        use std::sync::{Arc, Mutex};

        let received: Arc<Mutex<Option<(String, Vec<u8>)>>> = Arc::new(Mutex::new(None));
        let received_clone = received.clone();
        let router = Router::new().route(
            "/session/{id}/content",
            put(move |uri: axum::http::Uri, body: axum::body::Bytes| {
                let received = received_clone.clone();
                async move {
                    *received.lock().unwrap() = Some((uri.path().to_string(), body.to_vec()));
                    axum::http::StatusCode::OK
                }
            }),
        );
        let port = spawn_test_server(router).await;

        let ok = push_content(Ipv4Addr::LOCALHOST, port, "abc123", b"hello")
            .await
            .unwrap();
        assert!(ok);
        let expected = ("/session/4753825aed41a7010119ab3055ded774/content".to_string(), b"hello".to_vec());
        assert_eq!(*received.lock().unwrap(), Some(expected));
    }

    #[tokio::test]
    async fn fetch_result_decodes_the_base64_envelope() {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked_clone = asked.clone();
        let router = Router::new().route(
            "/session/{id}",
            get(move |uri: axum::http::Uri| {
                asked_clone.lock().unwrap().push(uri.path().to_string());
                async { r#"{"blob":"aGVsbG8="}"# }
            }),
        );
        let port = spawn_test_server(router).await;

        let result = fetch_result(Ipv4Addr::LOCALHOST, port, "abc123")
            .await
            .unwrap();
        assert_eq!(result, Some(b"hello".to_vec()));
        assert_eq!(*asked.lock().unwrap(), ["/session/4753825aed41a7010119ab3055ded774"]);
    }

    /// A phone whose app is too old for the code answers 404 to everything: the paths it was asked.
    async fn spawn_old_phone() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked_clone = asked.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri| {
            asked_clone.lock().unwrap().push(uri.path().to_string());
            async { axum::http::StatusCode::NOT_FOUND }
        });
        (spawn_test_server(router).await, asked)
    }

    #[tokio::test]
    async fn an_old_phone_is_never_offered_the_session_id_with_the_content() {
        let (port, asked) = spawn_old_phone().await;

        let delivered = push_content(Ipv4Addr::LOCALHOST, port, "abc123", b"hello").await.unwrap();

        assert!(!delivered);
        assert_eq!(*asked.lock().unwrap(), ["/session/4753825aed41a7010119ab3055ded774/content"]);
    }

    #[tokio::test]
    async fn an_old_phone_is_never_asked_for_the_result_by_session_id() {
        let (port, asked) = spawn_old_phone().await;

        let result = fetch_result(Ipv4Addr::LOCALHOST, port, "abc123").await.unwrap();

        assert_eq!(result, None);
        assert_eq!(*asked.lock().unwrap(), ["/session/4753825aed41a7010119ab3055ded774"]);
    }

    /// The other way a request fails: no answer within `PROBE_TIMEOUT`.
    #[tokio::test]
    async fn a_host_that_never_answers_is_not_given_the_session_id() {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked_clone = asked.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri| {
            asked_clone.lock().unwrap().push(uri.path().to_string());
            async {
                tokio::time::sleep(PROBE_TIMEOUT * 3).await;
                axum::http::StatusCode::OK
            }
        });
        let port = spawn_test_server(router).await;

        assert!(!push_content(Ipv4Addr::LOCALHOST, port, "abc123", b"hello").await.unwrap());
        assert_eq!(fetch_result(Ipv4Addr::LOCALHOST, port, "abc123").await.unwrap(), None);

        assert_eq!(
            *asked.lock().unwrap(),
            ["/session/4753825aed41a7010119ab3055ded774/content", "/session/4753825aed41a7010119ab3055ded774"]
        );
    }

    #[tokio::test]
    async fn fetch_result_returns_none_when_nothing_is_listening() {
        let result = fetch_result(Ipv4Addr::LOCALHOST, 65500, "abc123")
            .await
            .unwrap();
        assert_eq!(result, None);
    }

    fn assert_not_the_phone(result: anyhow::Result<Option<Vec<u8>>>) {
        match result {
            Ok(None) => {}
            Ok(Some(bytes)) => panic!("a bad answer must count as this host not being the phone, got {} bytes", bytes.len()),
            Err(e) => panic!("a bad answer must count as this host not being the phone, got error: {e}"),
        }
    }

    async fn fetch_with_body(body: &'static str) -> anyhow::Result<Option<Vec<u8>>> {
        let router = Router::new().route("/session/{id}", get(move || async move { body }));
        let port = spawn_test_server(router).await;
        fetch_result(Ipv4Addr::LOCALHOST, port, "abc123").await
    }

    /// A 200 whose body is not a valid envelope is this host not being the phone, not the end of
    /// the exchange: the sweep has to keep looking at the other hosts.
    #[tokio::test]
    async fn fetch_result_ignores_an_invalid_envelope_missing_blob_and_bad_base64() {
        let mut accepted = Vec::new();
        for body in ["not json", "{}", r#"{"blob":"???"}"#] {
            match fetch_with_body(body).await {
                Ok(None) => {}
                Ok(Some(bytes)) => accepted.push(format!("{body:?} -> {} bytes", bytes.len())),
                Err(e) => accepted.push(format!("{body:?} -> {e}")),
            }
        }
        assert!(accepted.is_empty(), "a bad answer must count as this host not being the phone: {accepted:?}");
    }

    #[tokio::test]
    async fn fetch_result_ignores_a_body_over_the_result_cap() {
        let huge = format!(r#"{{"blob":"{}"}}"#, "A".repeat(70_000));
        let router = Router::new().route(
            "/session/{id}",
            get(move || {
                let huge = huge.clone();
                async move { huge }
            }),
        );
        let port = spawn_test_server(router).await;

        assert_not_the_phone(fetch_result(Ipv4Addr::LOCALHOST, port, "abc123").await);
    }

    /// The same oversized body delivered in two chunks that are each under the cap: the cap counts
    /// the accumulated body, not each chunk.
    #[tokio::test]
    async fn fetch_result_ignores_a_body_over_the_result_cap_split_across_chunks() {
        use tokio::io::AsyncWriteExt;

        let body = format!(r#"{{"blob":"{}"}}"#, "A".repeat(70_000));
        let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
        let (first, second) = body.split_at(35_000);
        let (first, second) = (first.to_string(), second.to_string());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(first.as_bytes()).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let _ = socket.write_all(second.as_bytes()).await;
        });

        let started = std::time::Instant::now();
        let result = fetch_result(Ipv4Addr::LOCALHOST, port, "abc123").await;
        assert!(
            started.elapsed() < std::time::Duration::from_millis(700),
            "the split body waited for the request deadline instead of crossing the cap: {:?}",
            started.elapsed()
        );
        assert_not_the_phone(result);
    }

    #[tokio::test]
    async fn fetch_result_accepts_a_body_at_the_result_cap_and_refuses_one_byte_more() {
        assert_eq!(MAX_RESULT_BODY_BYTES, 64 * 1024, "the cap is the documented 64 KiB limit");
        let envelope = r#"{"blob":"aGVsbG8="}"#;
        let at_cap = format!("{envelope}{}", " ".repeat(MAX_RESULT_BODY_BYTES - envelope.len()));
        let path = "/session/{id}";
        let router = Router::new().route(path, get(move || { let at_cap = at_cap.clone(); async move { at_cap } }));
        let port = spawn_test_server(router).await;
        assert_eq!(fetch_result(Ipv4Addr::LOCALHOST, port, "abc123").await.unwrap(), Some(b"hello".to_vec()));

        let over = format!("{envelope} {}", " ".repeat(MAX_RESULT_BODY_BYTES - envelope.len()));
        let router = Router::new().route(path, get(move || { let over = over.clone(); async move { over } }));
        let port = spawn_test_server(router).await;
        assert_not_the_phone(fetch_result(Ipv4Addr::LOCALHOST, port, "abc123").await);
    }

    /// A 200 that sends the headers and then stalls the body past the request deadline counts as
    /// this host not being the phone, and comes back at the deadline — not after the server answers.
    #[tokio::test]
    async fn fetch_result_ignores_a_stalled_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let body = r#"{"blob":"aGVsbG8="}"#;
        let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(2400)).await;
            let _ = socket.write_all(body.as_bytes()).await;
        });

        let started = std::time::Instant::now();
        let result = fetch_result(Ipv4Addr::LOCALHOST, port, "abc123").await;
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1500),
            "the stalled body waited for the server instead of the request deadline: {:?}",
            started.elapsed()
        );
        assert_not_the_phone(result);
    }

    /// The probe budget is not the whole request budget when the PUT carries a large body: a
    /// phone that takes longer than `PROBE_TIMEOUT` to take 512 KiB still gets the push, while a
    /// tiny body with the same 1.4 s answer is still counted as not the phone.
    #[tokio::test]
    async fn a_slow_phone_taking_a_large_body_gets_the_push() {
        let received: std::sync::Arc<std::sync::Mutex<Option<usize>>> = Default::default();
        let received_by_handler = received.clone();
        let router = Router::new().route(
            "/session/{id}/content",
            put(move |body: axum::body::Bytes| {
                let received = received_by_handler.clone();
                async move {
                    *received.lock().unwrap() = Some(body.len());
                    tokio::time::sleep(std::time::Duration::from_millis(1400)).await;
                    axum::http::StatusCode::OK
                }
            }),
        );
        let port = spawn_test_server(router).await;

        let small = push_content(Ipv4Addr::LOCALHOST, port, "abc123", b"x").await.unwrap();
        assert!(!small, "a tiny body with a 1.4 s answer must stay inside the probe budget");

        let blob = vec![0u8; 512 * 1024];
        let delivered = push_content(Ipv4Addr::LOCALHOST, port, "abc123", &blob).await.unwrap();
        assert!(delivered, "a 512 KiB body with a 1.4 s answer was counted as not the phone");
        assert_eq!(*received.lock().unwrap(), Some(512 * 1024), "the whole 512 KiB body reached the phone");
    }

    #[test]
    fn upload_timeout_grows_with_the_body_size() {
        assert_eq!(upload_timeout(0), PROBE_TIMEOUT);
        assert_eq!(upload_timeout(1), PROBE_TIMEOUT + Duration::from_millis(1));
        assert_eq!(upload_timeout(125), PROBE_TIMEOUT + Duration::from_millis(1));
        assert_eq!(upload_timeout(126), PROBE_TIMEOUT + Duration::from_millis(2));
        assert_eq!(upload_timeout(96 * 1024), PROBE_TIMEOUT + Duration::from_millis(787));
        assert_eq!(upload_timeout(512 * 1024), PROBE_TIMEOUT + Duration::from_millis(4195));
    }

    async fn spawn_redirect_pair() -> (
        u16,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        let followed: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let followed_clone = followed.clone();
        let target = Router::new().fallback(
            move |method: axum::http::Method, uri: axum::http::Uri| {
                let followed = followed_clone.clone();
                async move {
                    followed.lock().unwrap().push(format!("{method} {uri}"));
                    (axum::http::StatusCode::OK, r#"{"blob":"aGVsbG8="}"#)
                }
            },
        );
        let target_port = spawn_test_server(target).await;

        let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let seen_clone = seen.clone();
        let redirecting = Router::new().fallback(move |uri: axum::http::Uri| {
            seen_clone.lock().unwrap().push(uri.path().to_string());
            let location = format!("http://127.0.0.1:{target_port}{}", uri.path());
            async move {
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::TEMPORARY_REDIRECT)
                    .header(axum::http::header::LOCATION, location)
                    .body(axum::body::Body::empty())
                    .unwrap()
            }
        });
        let port = spawn_test_server(redirecting).await;
        (port, seen, followed)
    }

    /// A responder that answers with a redirect must not make the client replay the request — or
    /// the session code in its path — to the redirect target.
    #[tokio::test]
    async fn a_redirect_is_not_followed_for_push() {
        let (port, seen, followed) = spawn_redirect_pair().await;

        let delivered = push_content(Ipv4Addr::LOCALHOST, port, "abc123", b"hello").await.unwrap();

        assert!(!delivered, "push reported success through a redirect");
        assert_eq!(*seen.lock().unwrap(), ["/session/4753825aed41a7010119ab3055ded774/content"]);
        let followed = followed.lock().unwrap();
        assert!(followed.is_empty(), "the redirect target received: {followed:?}");
    }

    /// The fetch half: a redirect must not make the client ask the target for the result, nor put
    /// the session code in that request's path.
    #[tokio::test]
    async fn a_redirect_is_not_followed_for_fetch() {
        let (port, seen, followed) = spawn_redirect_pair().await;

        let result = fetch_result(Ipv4Addr::LOCALHOST, port, "abc123").await.unwrap();

        assert_eq!(result, None, "fetch returned a body through a redirect");
        assert_eq!(*seen.lock().unwrap(), ["/session/4753825aed41a7010119ab3055ded774"]);
        let followed = followed.lock().unwrap();
        assert!(followed.is_empty(), "the redirect target received: {followed:?}");
    }
}
