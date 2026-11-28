#![allow(clippy::expect_used, clippy::unwrap_used)]

use noli_client::{BundledServers, LocalSocket, Transport};
use std::sync::Arc;

#[tokio::test]
async fn owned_transport_refuses_an_unrelated_listener_without_stopping_it() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("server.sock");
    let mut listener = noli_platform::ipc::LocalListener::bind(noli_platform::ipc::Endpoint::new(&socket)).unwrap();
    let local = LocalSocket::owned(
        root.path().to_owned(),
        root.path().join("data"),
        Arc::new(BundledServers::new(root.path().join("missing"))),
    );
    let error = local.prepare(&|_| {}).await.unwrap_err();
    assert_eq!(error.code, "server_in_use");
    local.shutdown().await;
    // Shutdown must leave the unrelated server's socket reachable.
    let connection = noli_platform::ipc::connect(&noli_platform::ipc::Endpoint::new(&socket)).await.unwrap();
    let _accepted = listener.accept().await.unwrap();
    drop(connection);
}

#[tokio::test]
async fn shutdown_before_start_is_terminal_and_cannot_spawn_a_child() {
    let root = tempfile::tempdir().unwrap();
    let local = LocalSocket::owned(
        root.path().join("server"),
        root.path().join("data"),
        Arc::new(BundledServers::new(root.path().join("missing"))),
    );
    local.shutdown().await;
    local.shutdown().await;
    let error = local.prepare(&|_| {}).await.unwrap_err();
    assert_eq!(error.code, "stopped");
    assert!(!root.path().join("server").exists());
}
