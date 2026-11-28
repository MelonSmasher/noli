//! Self-tests for the shared loopback mocks in `tests/support`: every scripted
//! reply, fault, recording and shutdown path observed
//! from a real HTTP or WebSocket client over 127.0.0.1.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[allow(dead_code)]
mod support;

use std::time::Duration;

use axum::body::Bytes;
use axum::http::{Method, StatusCode, header};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use support::mock_upstream::{MockUpstream, Outcome, Reply, SseEvent, WsFrame, WsStep};
use support::{ConnectionId, WAIT};
use tokio::time::Instant;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

/// Credential-shaped canary that must never appear in `Debug` output.
const CANARY: &str = "sk-canary-0123456789";

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(WAIT)
        .build()
        .unwrap()
}

/// Reads response chunks until `len` bytes arrived or the body ends/fails.
async fn read_at_least(response: &mut reqwest::Response, len: usize) -> Vec<u8> {
    let mut seen = Vec::new();
    while seen.len() < len {
        match response.chunk().await {
            Ok(Some(chunk)) => seen.extend_from_slice(&chunk),
            Ok(None) | Err(_) => break,
        }
    }
    seen
}

fn sse_text(events: &[(Option<&str>, &str)]) -> String {
    let mut out = String::new();
    for (event, data) in events {
        if let Some(event) = event {
            out.push_str(&format!("event: {event}\n"));
        }
        for line in data.split('\n') {
            out.push_str(&format!("data: {line}\n"));
        }
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------- upstream

#[tokio::test]
async fn binds_ephemeral_loopback_and_tracks_connections() {
    let upstream = MockUpstream::start().await;
    let addr = upstream.server().addr();
    assert!(addr.ip().is_loopback());
    assert_ne!(addr.port(), 0);
    assert_eq!(upstream.base_url(), format!("http://{addr}"));
    assert_eq!(upstream.server().url("/v1"), format!("http://{addr}/v1"));
    assert_eq!(upstream.server().ws_url("/v1"), format!("ws://{addr}/v1"));

    let before = Instant::now();
    // Keep the client alive so its pooled keep-alive connection stays open.
    let http = client();
    let response = http
        .get(upstream.server().url("/nothing"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({ "error": "mock_upstream: unscripted request" })
    );

    let connections = upstream.server().connections();
    assert_eq!(connections.len(), 1);
    let connection = connections[0];
    assert_eq!(connection.id, ConnectionId(0));
    assert!(connection.peer.ip().is_loopback());
    assert!(connection.opened_at >= before);
    assert_eq!(connection.closed_at, None);
    assert_eq!(upstream.server().open_connections(), 1);
    assert_eq!(upstream.requests()[0].connection, connection.id);

    upstream.shutdown().await;
    assert_eq!(upstream.server().open_connections(), 0);
    let closed = upstream.server().connections()[0]
        .closed_at
        .expect("closed by shutdown");
    assert!(closed >= connection.opened_at);
}

#[tokio::test]
async fn records_requests_without_leaking_secrets_in_debug() {
    let upstream = MockUpstream::start().await;
    upstream.push(
        Method::POST,
        "/v1/messages",
        Reply::json(StatusCode::OK, &json!({ "id": "msg_1" })).header("x-request-id", "req-1"),
    );
    let before = Instant::now();
    let response = client()
        .post(upstream.server().url("/v1/messages?beta=true"))
        .header(header::AUTHORIZATION, format!("Bearer {CANARY}"))
        .header("x-api-key", CANARY)
        .json(&json!({ "model": "m", "prompt": CANARY }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-request-id"], "req-1");
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({ "id": "msg_1" })
    );

    let recorded = upstream.wait_requests(1).await.remove(0);
    assert_eq!(recorded.index, 0);
    assert_eq!(recorded.method, Method::POST);
    assert_eq!(recorded.path, "/v1/messages");
    assert_eq!(recorded.query.as_deref(), Some("beta=true"));
    assert_eq!(
        recorded.header("authorization"),
        Some(format!("Bearer {CANARY}").as_str())
    );
    assert_eq!(recorded.headers["x-api-key"], CANARY);
    assert_eq!(recorded.json(), json!({ "model": "m", "prompt": CANARY }));
    assert_eq!(
        recorded.body,
        Bytes::from(serde_json::to_vec(&json!({ "model": "m", "prompt": CANARY })).unwrap())
    );
    assert!(recorded.received_at >= before);
    assert!(recorded.ws_received.is_empty());
    assert_eq!(upstream.wait_end(0).await.outcome, Outcome::Completed);

    let debug = format!("{recorded:?} {upstream:?}");
    assert!(!debug.contains(CANARY), "Debug leaked a secret: {debug}");
    assert!(debug.contains("authorization"));
}

#[tokio::test]
async fn queued_replies_then_repeat_then_fallback_with_status_faults() {
    let upstream = MockUpstream::start().await;
    let path = "/v1/chat/completions";
    upstream.push(
        Method::POST,
        path,
        Reply::json(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({ "error": { "type": "rate_limit" } }),
        )
        .header("retry-after", "7"),
    );
    upstream.push(
        Method::POST,
        path,
        Reply::json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "boom" }),
        ),
    );
    upstream.repeat(
        Method::POST,
        path,
        Reply::bytes(StatusCode::OK, "text/plain", "steady"),
    );
    upstream.fallback(
        Reply::bytes(StatusCode::OK, "text/html", "<html>bad gateway</html>")
            .status(StatusCode::BAD_GATEWAY)
            .header("content-type", "text/html; charset=utf-8"),
    );
    let http = client();
    let url = upstream.server().url(path);

    let first = http.post(&url).send().await.unwrap();
    assert_eq!(first.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(first.headers()[header::RETRY_AFTER], "7");
    assert_eq!(
        first.json::<Value>().await.unwrap()["error"]["type"],
        "rate_limit"
    );
    assert_eq!(
        http.post(&url).send().await.unwrap().status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    for _ in 0..2 {
        let steady = http.post(&url).send().await.unwrap();
        assert_eq!(steady.status(), StatusCode::OK);
        assert_eq!(steady.text().await.unwrap(), "steady");
    }
    // Same path, other method: not scripted, so the fallback answers.
    let other = http.get(&url).send().await.unwrap();
    assert_eq!(other.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(
        other.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    assert_eq!(other.text().await.unwrap(), "<html>bad gateway</html>");
    assert_eq!(upstream.requests().len(), 5);
}

#[tokio::test]
async fn streams_sse_and_chunked_bodies_with_gaps() {
    let upstream = MockUpstream::start().await;
    let events = [
        (Some("message_start"), r#"{"type":"message_start"}"#),
        (None, "line1\nline2"),
        (None, "[DONE]"),
    ];
    upstream.push(
        Method::POST,
        "/v1/messages",
        Reply::sse(events.iter().map(|&(event, data)| match event {
            Some(event) => SseEvent::named(event, data),
            None => SseEvent::data(data),
        }))
        .chunk_gap(Duration::from_millis(40)),
    );
    upstream.push(
        Method::POST,
        "/v1/stream",
        Reply::chunked(
            "application/x-ndjson",
            [
                Bytes::from_static(b"{\"a\":1}\n"),
                Bytes::from_static(b"{\"b\":2}\n"),
            ],
        ),
    );
    let http = client();

    let started = Instant::now();
    let response = http
        .post(upstream.server().url("/v1/messages"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert_eq!(response.text().await.unwrap(), sse_text(&events));
    assert!(
        started.elapsed() >= Duration::from_millis(80),
        "two 40 ms gaps between three events"
    );
    assert_eq!(upstream.wait_end(0).await.outcome, Outcome::Completed);

    let response = http
        .post(upstream.server().url("/v1/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/x-ndjson"
    );
    assert_eq!(response.text().await.unwrap(), "{\"a\":1}\n{\"b\":2}\n");
    assert_eq!(upstream.wait_end(1).await.outcome, Outcome::Completed);
}

#[tokio::test]
async fn delays_headers() {
    let upstream = MockUpstream::start().await;
    upstream.push(
        Method::GET,
        "/slow",
        Reply::json(StatusCode::OK, &json!({})).delay(Duration::from_millis(150)),
    );
    let started = Instant::now();
    let response = client()
        .get(upstream.server().url("/slow"))
        .send()
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(150));
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn cuts_a_stream_mid_body() {
    let upstream = MockUpstream::start().await;
    upstream.push(
        Method::POST,
        "/v1/responses",
        Reply::sse([
            SseEvent::data("one"),
            SseEvent::data("two"),
            SseEvent::data("three"),
        ])
        .cut_after(1),
    );
    let mut response = client()
        .post(upstream.server().url("/v1/responses"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let first = sse_text(&[(None, "one")]);
    let mut seen = read_at_least(&mut response, first.len()).await;
    assert_eq!(seen, first.as_bytes());
    // The body must fail rather than end cleanly, and nothing more arrives.
    let rest = loop {
        match response.chunk().await {
            Ok(Some(chunk)) => seen.extend_from_slice(&chunk),
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        }
    };
    assert!(rest.is_err(), "a cut stream must not end cleanly");
    assert_eq!(seen, first.as_bytes());

    let end = upstream.wait_end(0).await;
    assert_eq!(end.outcome, Outcome::Cut);
    let connection = upstream.requests()[0].connection;
    assert!(upstream.server().wait_connection_closed(connection).await >= end.at);
}

/// Cancels an in-flight client request and proves the upstream saw its
/// connection close promptly afterwards.
async fn assert_cancel_closes(upstream: &MockUpstream, request: tokio::task::JoinHandle<()>) {
    let recorded = upstream.wait_requests(1).await.remove(0);
    assert_eq!(recorded.end, None, "still running before the cancel");
    let cancelled_at = Instant::now();
    request.abort();
    let _ = request.await;

    let end = upstream.wait_end(0).await;
    assert_eq!(end.outcome, Outcome::Abandoned);
    assert!(end.at >= cancelled_at);
    let closed = upstream
        .server()
        .wait_connection_closed(recorded.connection)
        .await;
    assert!(closed >= cancelled_at);
    assert!(
        closed - cancelled_at < Duration::from_secs(2),
        "close took {:?}",
        closed - cancelled_at
    );
    assert_eq!(upstream.server().open_connections(), 0);
}

#[tokio::test]
async fn client_cancel_closes_a_hung_request() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::POST, "/v1/messages", Reply::hang());
    let url = upstream.server().url("/v1/messages");
    let request = tokio::spawn(async move {
        let _ = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(url)
            .send()
            .await;
        panic!("a hung request must not complete");
    });
    assert_cancel_closes(&upstream, request).await;
}

#[tokio::test]
async fn client_cancel_closes_a_delayed_request() {
    let upstream = MockUpstream::start().await;
    upstream.push(
        Method::GET,
        "/slow",
        Reply::json(StatusCode::OK, &json!({})).delay(Duration::from_secs(30)),
    );
    let url = upstream.server().url("/slow");
    let request = tokio::spawn(async move {
        let _ = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(url)
            .send()
            .await;
        panic!("a 30 s delay must not complete");
    });
    assert_cancel_closes(&upstream, request).await;
}

#[tokio::test]
async fn client_cancel_closes_a_hung_stream() {
    let upstream = MockUpstream::start().await;
    upstream.push(
        Method::POST,
        "/v1/messages",
        Reply::sse([
            SseEvent::named("ping", "{}"),
            SseEvent::named("never", "{}"),
        ])
        .hang_after(1),
    );
    let url = upstream.server().url("/v1/messages");
    let (first_tx, first_rx) = tokio::sync::oneshot::channel();
    let request = tokio::spawn(async move {
        let mut response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(url)
            .send()
            .await
            .unwrap();
        let first = sse_text(&[(Some("ping"), "{}")]);
        first_tx
            .send(read_at_least(&mut response, first.len()).await == first.as_bytes())
            .unwrap();
        let _ = response.chunk().await;
        panic!("a hung stream must not deliver more");
    });
    assert!(
        tokio::time::timeout(WAIT, first_rx).await.unwrap().unwrap(),
        "first event arrives before the hang"
    );
    assert_cancel_closes(&upstream, request).await;
}

#[tokio::test]
async fn websocket_script_runs_and_records_client_frames() {
    let upstream = MockUpstream::start().await;
    upstream.push(
        Method::GET,
        "/v1/responses",
        Reply::websocket([
            WsStep::Delay(Duration::from_millis(50)),
            WsStep::Send(WsFrame::Text("hello".to_owned())),
            WsStep::Expect,
            WsStep::Send(WsFrame::Binary(Bytes::from_static(b"\x01\x02"))),
            WsStep::Expect,
            WsStep::Close {
                code: 1000,
                reason: "done".to_owned(),
            },
        ])
        .header("x-codex-turn", "1"),
    );
    let started = Instant::now();
    let (mut ws, response) = connect_async(upstream.server().ws_url("/v1/responses"))
        .await
        .unwrap();
    assert_eq!(response.headers()["x-codex-turn"], "1");
    // This frame arrives during Delay and must still satisfy the next Expect.
    ws.send(Message::text(CANARY)).await.unwrap();

    match ws.next().await.unwrap().unwrap() {
        Message::Text(text) => assert_eq!(text.as_str(), "hello"),
        other => panic!("expected text, got {other:?}"),
    }
    assert!(started.elapsed() >= Duration::from_millis(50));
    match ws.next().await.unwrap().unwrap() {
        Message::Binary(bytes) => assert_eq!(&bytes[..], b"\x01\x02"),
        other => panic!("expected binary, got {other:?}"),
    }
    ws.send(Message::binary(Bytes::from_static(b"\x03")))
        .await
        .unwrap();
    match ws.next().await.unwrap().unwrap() {
        Message::Close(Some(frame)) => {
            assert_eq!(u16::from(frame.code), 1000);
            assert_eq!(frame.reason.as_str(), "done");
        }
        other => panic!("expected close, got {other:?}"),
    }
    // Reading on flushes the client's close reply and ends at the server's EOF.
    while ws.next().await.is_some_and(|message| message.is_ok()) {}

    let end = upstream.wait_end(0).await;
    assert_eq!(end.outcome, Outcome::Completed);
    let recorded = upstream.requests().remove(0);
    assert_eq!(recorded.path, "/v1/responses");
    assert_eq!(recorded.header("upgrade"), Some("websocket"));
    assert_eq!(
        recorded.ws_received,
        [
            WsFrame::Text(CANARY.to_owned()),
            WsFrame::Binary(Bytes::from_static(b"\x03"))
        ]
    );
    let debug = format!("{recorded:?}");
    assert!(!debug.contains(CANARY), "Debug leaked a frame: {debug}");
    upstream
        .server()
        .wait_connection_closed(recorded.connection)
        .await;
}

#[tokio::test]
async fn websocket_cut_drops_without_close_frame() {
    let upstream = MockUpstream::start().await;
    upstream.push(
        Method::GET,
        "/ws",
        Reply::websocket([
            WsStep::Send(WsFrame::Text("partial".to_owned())),
            WsStep::Cut,
        ]),
    );
    let (mut ws, _) = connect_async(upstream.server().ws_url("/ws"))
        .await
        .unwrap();
    assert!(matches!(ws.next().await, Some(Ok(Message::Text(text))) if text.as_str() == "partial"));
    let after = ws.next().await;
    assert!(
        !matches!(after, Some(Ok(_))),
        "a cut must not deliver a frame or close, got {after:?}"
    );
    assert_eq!(upstream.wait_end(0).await.outcome, Outcome::Cut);
}

#[tokio::test]
async fn websocket_without_upgrade_is_rejected() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::GET, "/ws", Reply::websocket([]));
    let response = client()
        .get(upstream.server().url("/ws"))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    assert_eq!(upstream.wait_end(0).await.outcome, Outcome::Completed);
}

#[tokio::test]
async fn client_drop_closes_a_hung_websocket() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::GET, "/ws", Reply::websocket([WsStep::Hang]));
    let (mut ws, _) = connect_async(upstream.server().ws_url("/ws"))
        .await
        .unwrap();
    ws.send(Message::text("still here")).await.unwrap();
    let recorded = upstream.wait_requests(1).await.remove(0);
    let dropped_at = Instant::now();
    drop(ws);

    let end = upstream.wait_end(0).await;
    assert_eq!(end.outcome, Outcome::Abandoned);
    assert!(end.at >= dropped_at);
    assert!(
        upstream
            .server()
            .wait_connection_closed(recorded.connection)
            .await
            >= dropped_at
    );
    assert_eq!(
        upstream.requests()[0].ws_received,
        [WsFrame::Text("still here".to_owned())]
    );
}

#[tokio::test]
async fn client_drop_interrupts_a_delayed_websocket() {
    let upstream = MockUpstream::start().await;
    upstream.push(
        Method::GET,
        "/ws",
        Reply::websocket([WsStep::Delay(Duration::from_secs(30))]),
    );
    let (ws, _) = connect_async(upstream.server().ws_url("/ws"))
        .await
        .unwrap();
    let recorded = upstream.wait_requests(1).await.remove(0);
    let dropped_at = Instant::now();
    drop(ws);

    let (end, closed_at) = tokio::time::timeout(Duration::from_secs(1), async {
        let end = upstream.wait_end(0).await;
        let closed_at = upstream
            .server()
            .wait_connection_closed(recorded.connection)
            .await;
        (end, closed_at)
    })
    .await
    .expect("client disconnect must interrupt the 30-second script delay");
    assert_eq!(end.outcome, Outcome::Abandoned);
    assert!(end.at >= dropped_at);
    assert!(closed_at >= dropped_at);
}

#[tokio::test]
async fn shutdown_ends_hangs_and_closes_every_connection() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::POST, "/hang", Reply::hang());
    upstream.push(Method::GET, "/ws", Reply::websocket([WsStep::Hang]));
    let url = upstream.server().url("/hang");
    let hung = tokio::spawn(async move {
        client()
            .post(url)
            .send()
            .await
            .map(|response| response.status())
    });
    let (mut ws, _) = connect_async(upstream.server().ws_url("/ws"))
        .await
        .unwrap();
    upstream.wait_requests(2).await;

    upstream.shutdown().await;
    assert_eq!(upstream.server().open_connections(), 0);
    assert!(
        upstream
            .server()
            .connections()
            .iter()
            .all(|connection| connection.closed_at.is_some())
    );
    assert_eq!(
        hung.await.unwrap().unwrap(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(!matches!(
        ws.next().await,
        Some(Ok(Message::Text(_) | Message::Binary(_)))
    ));
    for index in 0..2 {
        assert_eq!(upstream.wait_end(index).await.outcome, Outcome::Abandoned);
    }
    assert!(
        tokio::net::TcpStream::connect(upstream.server().addr())
            .await
            .is_err(),
        "listener closed"
    );
}

#[tokio::test]
async fn drop_stops_the_server() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::POST, "/hang", Reply::hang());
    let addr = upstream.server().addr();
    let url = upstream.server().url("/hang");
    let hung = tokio::spawn(async move {
        client()
            .post(url)
            .send()
            .await
            .map(|response| response.status())
    });
    upstream.wait_requests(1).await;
    drop(upstream);

    assert_eq!(
        tokio::time::timeout(WAIT, hung)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        StatusCode::SERVICE_UNAVAILABLE,
        "dropping the mock releases hung requests"
    );
    let deadline = Instant::now() + WAIT;
    while tokio::net::TcpStream::connect(addr).await.is_ok() {
        assert!(
            Instant::now() < deadline,
            "listener still accepting after drop"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
