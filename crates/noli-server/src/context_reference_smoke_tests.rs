#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Opt-in native smoke driven by canonical Mesh's real TLS loopback fixture.
use super::*;
use super::safety_tests::Fixture;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct MeshFixture {
    source_machine: String,
    destination_machine: String,
    source_control: PathBuf,
    destination_control: PathBuf,
}

#[tokio::test]
async fn native_two_server_scoped_reference_smoke() {
    let Ok(ready) = std::env::var("NOLI_CONTEXT_SMOKE_READY") else { return };
    let ready = PathBuf::from(ready);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let metadata: MeshFixture = loop {
        if let Ok(bytes) = std::fs::read(&ready)
            && let Ok(metadata) = serde_json::from_slice(&bytes) {
            break metadata;
        }
        assert!(tokio::time::Instant::now() < deadline, "canonical Mesh fixture metadata unavailable or incomplete");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let source = Fixture::new_with_server("reference-source");
    let destination = Fixture::new_with_server("reference-destination");
    let source_sup = source.start().await;
    let destination_sup = destination.start().await;
    *source.runtime.native_mesh.lock() = Some(noli_mesh::MeshClient::new(metadata.source_control.clone()));
    *destination.runtime.native_mesh.lock() = Some(noli_mesh::MeshClient::new(metadata.destination_control.clone()));
    let source_ingress = PathBuf::from(format!("{}.context", std::env::var("NOLI_CONTEXT_SMOKE_SOURCE_INGRESS").unwrap()));
    let destination_ingress = PathBuf::from(format!("{}.context", std::env::var("NOLI_CONTEXT_SMOKE_DEST_INGRESS").unwrap()));
    let stop = CancellationToken::new();
    let source_task = tokio::spawn(context_references::serve_ingress(crate::listener::UnixSocketListener::bind(&source_ingress).unwrap(), source.runtime.clone(), stop.clone()));
    let destination_task = tokio::spawn(context_references::serve_ingress(crate::listener::UnixSocketListener::bind(&destination_ingress).unwrap(), destination.runtime.clone(), stop.clone()));
    let prepared = destination.runtime.reference_prepare(&destination.thread).await.unwrap();
    assert_eq!(prepared.machine_id, metadata.destination_machine);
    let grant = source.runtime.reference_delegate(&source.thread, prepared, "local").await.unwrap();
    assert_eq!(grant.source.machine_id, metadata.source_machine);
    let imported = destination.runtime.reference_activate(&destination.thread, &grant.source.machine_id, &grant.reference_id).await.unwrap();
    assert_eq!(imported, grant);
    assert!(destination.runtime.reference_activate(&destination.other, &grant.source.machine_id, &grant.reference_id).await.is_err());
    let source_client = noli_mesh::MeshClient::new(metadata.source_control);
    let destination_client = noli_mesh::MeshClient::new(metadata.destination_control);
    let wrong_identity = source_client.context_request(&grant.destination.machine_id, &serde_json::json!({"op":"inspect","reference_id":grant.reference_id})).await.unwrap_err();
    assert!(matches!(wrong_identity, noli_mesh::MeshError::Rejected(message) if message == "context request denied"), "actual known-peer TLS request without target-issued identity authority must fail");
    let request = |reference_id: &str, before: Option<String>, limit: u32| p::ThreadControlRequest {
        id: "native-smoke-read".into(), session: p::NativeSessionId::new(noli_adapter_fake::FakeAgent::SESSION_ID), tool: "noli_thread_read".into(),
        arguments: serde_json::json!({"reference_id":reference_id,"before":before,"limit":limit}), requester: None,
    };
    assert!(destination.runtime.read_reference(&destination.thread, &destination_sup, &request(&grant.reference_id, None, 1), CancellationToken::new()).await.is_err(), "unsent reference denied");
    let source_binding = source.runtime.core.active_binding(&ThreadId::new(&source.thread)).unwrap().unwrap();
    let source_turn = p::TurnId::new("smoke-source-history");
    use base64::Engine;
    let mut picture = base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a9k8AAAAASUVORK5CYII=").unwrap();
    let mut ancillary = b"tEXtcomment\0".to_vec(); ancillary.resize(256 << 10,b'x');
    let mut crc = u32::MAX;
    for byte in &ancillary { crc ^= u32::from(*byte); for _ in 0..8 { crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1)); } }
    let mut chunk = ((ancillary.len()-4) as u32).to_be_bytes().to_vec();
    chunk.extend_from_slice(&ancillary); chunk.extend_from_slice(&(!crc).to_be_bytes());
    picture.splice(picture.len()-12..picture.len()-12,chunk);
    let picture = base64::engine::general_purpose::STANDARD.encode(picture);
    source.runtime.core.decide(&ThreadId::new(&source.thread), &[
        DecidedEvent::TurnSubmitted { turn_id: source_turn.clone(), binding_id: source_binding.id, text: "actual retained source history".into(), context_source: None, images: vec![ui::ImageAttachment { name:"retained-screenshot.png".into(),mime_type:"image/png".into(),data:picture.clone() }], delivery: ui::PromptDelivery::Prompt, origin: None },
        DecidedEvent::TurnDispatched { turn_id: source_turn },
    ]).unwrap();
    let destination_binding = destination.runtime.core.active_binding(&ThreadId::new(&destination.thread)).unwrap().unwrap();
    let record = serde_json::json!({"version":1,"kind":"thread","mode":"live","label":"Source","text":"","source":{"machineId":"ui-source","serverId":grant.source.server_id,"threadId":grant.source.thread_id,"referenceId":grant.reference_id}});
    let encoded: String = record.to_string().bytes().map(|byte| format!("%{byte:02X}")).collect();
    let turn = p::TurnId::new("smoke-destination-activation");
    destination.runtime.core.decide(&ThreadId::new(&destination.thread), &[
        DecidedEvent::TurnSubmitted { turn_id: turn.clone(), binding_id: destination_binding.id, text: format!("[Source](noli-context:{encoded})"), context_source: None, images: vec![], delivery: ui::PromptDelivery::Prompt, origin: None },
        DecidedEvent::TurnDispatched { turn_id: turn.clone() },
    ]).unwrap();
    destination.runtime.core.record_observed(&ThreadId::new(&destination.thread), &[noli_core::ObservedEvent {
        binding_id: noli_core::BindingId::new(&grant.destination.binding_id), generation: None,
        event: p::AgentEvent::TurnEnded { turn: Some(turn), end: p::TurnEnd::Completed, error: None },
    }]).unwrap();
    let confirmed = destination_client.context_request(&grant.source.machine_id, &serde_json::json!({"op":"confirm","reference_id":grant.reference_id})).await.unwrap();
    assert_eq!(confirmed, serde_json::json!({"confirmed":true}));
    // There is no desktop/controller connection: both runtimes and helpers alone remain.
    let value = destination.runtime.read_reference(&destination.thread, &destination_sup, &request(&grant.reference_id, None, 1), CancellationToken::new()).await.unwrap();
    assert_eq!(value["readOnly"], true);
    assert!(value["items"].to_string().contains("actual retained source history"));
    assert!(value["items"].to_string().contains(&picture),"remote screenshot crosses pinned Mesh 128KiB envelopes losslessly");
    assert!(destination.runtime.read_reference(&destination.thread, &destination_sup, &request(&"f".repeat(64), None, 1), CancellationToken::new()).await.is_err());
    assert!(destination.runtime.read_reference(&destination.thread, &destination_sup, &request(&grant.reference_id, None, 51), CancellationToken::new()).await.is_err());
    let cancelled = CancellationToken::new(); cancelled.cancel();
    assert!(destination.runtime.read_reference(&destination.thread, &destination_sup, &request(&grant.reference_id, None, 1), cancelled).await.is_err());
    let first = destination_client.context_request(&grant.source.machine_id,&serde_json::json!({"op":"read","reference_id":grant.reference_id,"before":context_references::chunk_cursor(None,0,None).unwrap(),"limit":1})).await.unwrap();
    let digest = first["digest"].as_str().unwrap().to_owned();
    assert!(first["total"].as_u64().unwrap()>128<<10);
    let gate = Arc::new(context_references::ReadGate { entered: tokio::sync::Notify::new(), release: tokio::sync::Semaphore::new(0) });
    *source.runtime.reference_read_gate.lock() = Some(gate.clone());
    let held_read = {
        let runtime = destination.runtime.clone();
        let thread = destination.thread.clone();
        let supervisor = destination_sup.clone();
        let request = request(&grant.reference_id, None, 1);
        tokio::spawn(async move { runtime.read_reference(&thread, &supervisor, &request, CancellationToken::new()).await })
    };
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified()).await.unwrap();
    source.runtime.reference_revoke(&source.thread, &grant.reference_id).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(2), held_read).await.unwrap().unwrap().is_err(), "source revoke cancels the held real TLS read");
    gate.release.add_permits(1);
    assert!(destination_client.context_request(&grant.source.machine_id,&serde_json::json!({"op":"read","reference_id":grant.reference_id,"before":context_references::chunk_cursor(None,72<<10,Some(digest)).unwrap(),"limit":1})).await.is_err(),"revocation between authenticated chunks denies remaining screenshot bytes");
    assert!(destination.runtime.read_reference(&destination.thread, &destination_sup, &request(&grant.reference_id, None, 1), CancellationToken::new()).await.is_err());
    assert!(destination_client.dial(&grant.source.machine_id).await.is_err(), "scoped grant must not create RPC pairing");
    source_client.request(noli_mesh::MeshRequest::Disconnect).await.unwrap();
    let offline = destination.runtime.reference_status(&destination.thread, &grant.reference_id).await.unwrap();
    assert_eq!(offline.state, ui::ReferenceState::Unavailable);
    let _ = source_sup;
    stop.cancel();
    source_task.await.unwrap(); destination_task.await.unwrap();
    source.runtime.shutdown().await; destination.runtime.shutdown().await;
    std::fs::write(std::env::var("NOLI_CONTEXT_SMOKE_DONE").unwrap(), b"NATIVE_TWO_SERVER_SCOPED_REFERENCE_OK\n").unwrap();
}
