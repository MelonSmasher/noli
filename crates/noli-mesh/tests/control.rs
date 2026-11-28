//! The private IPC boundary: strict envelopes, finite reads and byte-exact dial.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use noli_mesh::{MeshClient, MeshError, MeshRequest, MeshStatus};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use noli_platform::ipc::{Endpoint, LocalListener};

fn listener() -> (tempfile::TempDir, LocalListener, MeshClient) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("mesh.sock");
    let listener = LocalListener::bind(Endpoint::new(&path)).unwrap();
    (directory, listener, MeshClient::new(path))
}

async fn answer(mut listener: LocalListener, bytes: Vec<u8>) {
    let stream = listener.accept().await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let _: MeshRequest = serde_json::from_str(&line).unwrap();
    let _ = reader.get_mut().write_all(&bytes).await;
}

#[tokio::test]
async fn dial_leaves_immediately_following_bytes_unread_and_is_bidirectional() {
    let (_directory, listener, client) = self::listener();
    let server = tokio::spawn(async move {
        let mut listener = listener;
        let stream = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<MeshRequest>(&line).unwrap(),
            MeshRequest::Dial {
                instance_id: "a".repeat(64)
            }
        );
        let mut stream = reader.into_inner();
        stream
            .write_all(b"{\"ok\":true,\"value\":null}\nHTTP/raw\0bytes")
            .await
            .unwrap();
        let mut request = [0; 4];
        stream.read_exact(&mut request).await.unwrap();
        assert_eq!(&request, b"PING");
    });
    let mut stream = client.dial(&"a".repeat(64)).await.unwrap();
    let mut bytes = [0; b"HTTP/raw\0bytes".len()];
    stream.read_exact(&mut bytes).await.unwrap();
    assert_eq!(&bytes, b"HTTP/raw\0bytes");
    stream.write_all(b"PING").await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn status_round_trips_and_requests_have_one_line() {
    let (_directory, listener, client) = self::listener();
    let expected = MeshStatus::disabled();
    let mut bytes =
        serde_json::to_vec(&serde_json::json!({"ok": true, "value": expected})).unwrap();
    bytes.push(b'\n');
    let server = tokio::spawn(answer(listener, bytes));
    assert_eq!(client.status().await.unwrap(), expected);
    server.await.unwrap();
}

/// The exact shape Mesh Core 0.2.0-rc.1 (`mesh/helper.go` Status) reports for a
/// tailnet that requires flow logs. `state_reset` is only ever set for mobile
/// protected state, but an additive helper field must not break decoding.
#[tokio::test]
async fn policy_requires_logs_status_keeps_the_helpers_actionable_error() {
    let message = "This tailnet requires Tailscale network flow logs, which need client log uploads. \
        Noli never uploads Tailscale logs, so it cannot connect to this tailnet. Ask the tailnet admin to turn off \
        network flow logging, then disconnect and reconnect, or log out and use a different tailnet.";
    let helper = serde_json::json!({
        "enabled": true, "state": "policy_requires_logs", "auth_url": null, "error": message,
        "instance_id": "a".repeat(64), "name": "noli-host", "peers": [], "servers": [],
        "controllers": [], "pairings": [], "context_api": 1, "state_reset": "keys_lost",
    });
    let mut bytes = serde_json::to_vec(&serde_json::json!({"ok": true, "value": helper})).unwrap();
    bytes.push(b'\n');
    let (_directory, listener, client) = self::listener();
    let server = tokio::spawn(answer(listener, bytes));
    let status = client.status().await.unwrap();
    server.await.unwrap();
    assert!(status.policy_requires_logs());
    assert!(status.enabled);
    assert_eq!(status.auth_url, None);
    assert_eq!(status.error.as_deref(), Some(message));
    // Negative controls: other states, including a generic error, are not the policy refusal.
    for state in ["online", "starting", "needs_login", "error", "disabled"] {
        assert!(!MeshStatus { state: state.into(), ..status.clone() }.policy_requires_logs());
    }
}

#[tokio::test]
async fn malformed_envelopes_and_incomplete_lines_fail_closed() {
    for bytes in [
        b"{}\n".as_slice(),
        b"{\"ok\":true}\n",
        b"{\"ok\":true,\"error\":\"not a value\"}\n",
        b"{\"ok\":false,\"value\":null}\n",
        b"{\"ok\":true,\"value\":null,\"extra\":0}\n",
        b"{\"ok\":true,\"value\":null,\"error\":null}\n",
        b"{\"ok\":false,\"ok\":true,\"value\":null}\n",
        b"{\"ok\":false,\"error\":\"bad\\nmessage\"}\n",
        b"{\"ok\":true,\"value\":null}",
        b"not-json\n",
    ] {
        let (_directory, listener, client) = self::listener();
        let server = tokio::spawn(answer(listener, bytes.to_vec()));
        assert!(matches!(
            client.request(MeshRequest::Status).await,
            Err(MeshError::InvalidResponse)
        ));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn rejects_oversized_or_untyped_responses() {
    let (_directory, listener, client) = self::listener();
    let server = tokio::spawn(answer(listener, vec![b' '; (1 << 20) + 1]));
    assert!(matches!(
        client.request(MeshRequest::Status).await,
        Err(MeshError::ResponseTooLarge)
    ));
    server.await.unwrap();
    let (_directory, listener, client) = self::listener();
    let server = tokio::spawn(answer(listener, b"{\"ok\":true,\"value\":{}}\n".to_vec()));
    assert!(matches!(
        client.status().await,
        Err(MeshError::InvalidResponse)
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn rejected_dial_is_not_a_stream() {
    let (_directory, listener, client) = self::listener();
    let server = tokio::spawn(answer(
        listener,
        b"{\"ok\":false,\"error\":\"server not paired\"}\n".to_vec(),
    ));
    assert!(
        matches!(client.dial(&"a".repeat(64)).await, Err(MeshError::Rejected(message)) if message == "server not paired")
    );
    server.await.unwrap();
    let (_directory, listener, client) = self::listener();
    let server = tokio::spawn(answer(listener, b"{\"ok\":true,\"value\":42}\n".to_vec()));
    assert!(matches!(
        client.dial(&"a".repeat(64)).await,
        Err(MeshError::InvalidResponse)
    ));
    server.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn stalled_control_connection_is_bounded_by_timeout() {
    let (_directory, listener, client) = self::listener();
    let server = tokio::spawn(async move {
        let mut listener = listener;
        let _stream = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    assert!(matches!(
        client.request(MeshRequest::Status).await,
        Err(MeshError::Timeout)
    ));
    server.abort();
}

#[test]
fn requests_reject_arbitrary_addresses_and_unknown_fields() {
    assert!(
        serde_json::from_str::<MeshRequest>(
            r#"{"op":"pair_start","peer_id":"node","address":"127.0.0.1"}"#
        )
        .is_err()
    );
    assert!(serde_json::from_str::<MeshRequest>(r#"{"op":"dial","address":"127.0.0.1"}"#).is_err());
}

// Unix only: the helper's SSH stream relies on half-close (EOF one way while
// the other still writes), which named pipes do not have. SSH over the mesh
// is not available on Windows yet.
#[cfg(unix)]
#[tokio::test]
async fn ssh_operations_are_private_typed_and_preserve_immediate_bytes() {
    let (_directory, listener, client) = self::listener();
    let instance = "a".repeat(64);
    let expected = instance.clone();
    let server = tokio::spawn(async move {
        let mut listener = listener;
        for op in ["ssh_info", "ssh_dial"] {
            let stream = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&line).unwrap(),
                serde_json::json!({"op":op,"instance_id":expected})
            );
            assert!(serde_json::from_str::<MeshRequest>(&line).is_err());
            if op == "ssh_info" {
                reader
                    .get_mut()
                    .write_all(b"{\"ok\":true,\"value\":{\"host_key\":\"public fixture\"}}\n")
                    .await
                    .unwrap();
            } else {
                reader
                    .get_mut()
                    .write_all(b"{\"ok\":true,\"value\":null}\nSSH-2.0-fixture\r\n\0\xff")
                    .await
                    .unwrap();
                let mut data = Vec::new();
                reader.read_to_end(&mut data).await.unwrap();
                assert_eq!(data, b"client bytes\0\xff");
                reader.get_mut().write_all(b"after EOF").await.unwrap();
            }
        }
    });
    assert_eq!(
        client.ssh_info(&instance).await.unwrap().host_key,
        "public fixture"
    );
    let mut stream = client.dial_ssh(&instance).await.unwrap();
    stream.write_all(b"client bytes\0\xff").await.unwrap();
    stream.shutdown().await.unwrap();
    let mut data = Vec::new();
    stream.read_to_end(&mut data).await.unwrap();
    assert_eq!(data, b"SSH-2.0-fixture\r\n\0\xffafter EOF");
    server.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn ssh_setup_timeout_is_bounded() {
    for info in [false, true] {
        let (_directory, listener, client) = self::listener();
        let server = tokio::spawn(async move {
            let mut listener = listener;
            let _stream = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let error = if info {
            client.ssh_info(&"a".repeat(64)).await.unwrap_err()
        } else {
            client.dial_ssh(&"a".repeat(64)).await.unwrap_err()
        };
        assert!(matches!(error, MeshError::Timeout));
        server.abort();
    }
}
