//! Registry membership comes only from outgoing helper grants, never discovery.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use noli_client::{
    BundledServers, ClientInfo, ConnectOptions, Controller, MeshClient, MeshPeer, MeshRequest,
    MeshStatus, MeshTick, PairedServer, Pool, PoolConfig, PoolEvent, Registry, StreamEvent, THIS_DEVICE,
};

/// The consumer every test opens streams for.
const UI: &str = "main";

/// The streams [`UI`] was told were cancelled, reading and acknowledging
/// every batch that is ready.
async fn cancelled(pool: &Pool) -> Vec<u64> {
    let mut applied = 0;
    let mut out = Vec::new();
    while let Ok(Some(batch)) =
        tokio::time::timeout(std::time::Duration::from_millis(200), pool.next_batch(UI, applied)).await
    {
        applied = batch.seq;
        out.extend(batch.envelopes.iter().filter_map(|envelope| {
            matches!(envelope.event, StreamEvent::Ended { end: StreamEnd::Cancelled })
                .then_some(envelope.stream_id)
        }));
    }
    out
}
use noli_ui_api::StreamRequest;
use noli_wire::StreamEnd;
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Helper {
    state: Arc<Mutex<MeshStatus>>,
    statuses: Arc<std::sync::atomic::AtomicUsize>,
    gates: Arc<Gates>,
    task: tokio::task::JoinHandle<()>,
    path: std::path::PathBuf,
}

/// How the helper answers once it has applied a Forget.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ForgetReply { Ok, Fail, Hang }

/// Test controls for racing a status probe against a pairing mutation.
struct Gates {
    /// The next status request snapshots the grants, then waits for this.
    hold_status: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// Signalled once that held status has taken its snapshot.
    status_taken: tokio::sync::Notify,
    forget: Mutex<ForgetReply>,
    /// Signalled once a Forget has been applied.
    forgot: tokio::sync::Notify,
}

impl Helper {
    fn start(directory: &std::path::Path) -> Self {
        let path = directory.join("mesh.sock");
        let mut listener = noli_platform::ipc::LocalListener::bind(noli_platform::ipc::Endpoint::new(&path)).unwrap();
        let state = Arc::new(Mutex::new(MeshStatus::disabled()));
        let statuses = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gates = Arc::new(Gates {
            hold_status: Mutex::new(None), status_taken: tokio::sync::Notify::new(),
            forget: Mutex::new(ForgetReply::Ok), forgot: tokio::sync::Notify::new(),
        });
        let (shared, counted, controls) = (Arc::clone(&state), Arc::clone(&statuses), Arc::clone(&gates));
        let task = tokio::spawn(async move {
            loop {
                let stream = listener.accept().await.unwrap();
                let (shared, counted, controls) = (Arc::clone(&shared), Arc::clone(&counted), Arc::clone(&controls));
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    let request: MeshRequest = serde_json::from_str(&line).unwrap();
                    let response = match request {
                        MeshRequest::Status => {
                            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            let snapshot = serde_json::json!({"ok": true, "value": &*shared.lock()});
                            let held = controls.hold_status.lock().take();
                            if let Some(release) = held {
                                controls.status_taken.notify_one();
                                let _ = release.await;
                            }
                            snapshot
                        }
                        MeshRequest::Forget { instance_id } => {
                            shared
                                .lock()
                                .servers
                                .retain(|server| server.instance_id != instance_id);
                            controls.forgot.notify_one();
                            let reply = *controls.forget.lock();
                            match reply {
                                ForgetReply::Ok => serde_json::json!({"ok": true, "value": null}),
                                ForgetReply::Fail => serde_json::json!({"ok": false, "error": "grant removed; cleanup failed"}),
                                ForgetReply::Hang => std::future::pending().await,
                            }
                        }
                        MeshRequest::Logout => {
                            *shared.lock() = MeshStatus::disabled();
                            serde_json::json!({"ok": true, "value": null})
                        }
                        MeshRequest::Dial { .. } => {
                            serde_json::json!({"ok": false, "error": "paired server offline"})
                        }
                        _ => panic!("unexpected control request"),
                    };
                    let mut bytes = serde_json::to_vec(&response).unwrap();
                    bytes.push(b'\n');
                    let _ = reader.get_mut().write_all(&bytes).await;
                });
            }
        });
        Self { state, statuses, gates, task, path }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn paired() -> PairedServer {
    PairedServer {
        instance_id: "a".repeat(64),
        peer_id: "node-a".into(),
        name: "Worker".into(),
    }
}

fn start_pool(
    root: &std::path::Path,
    socket: std::path::PathBuf,
    events: Arc<Mutex<Vec<PoolEvent>>>,
) -> Arc<Pool> {
    let pool = Pool::start(
        Registry::load(root.join("machines.json")).unwrap(),
        PoolConfig {
            bundles: Arc::new(BundledServers::new(root.join("missing-bundles"))),
            options: ConnectOptions::new(ClientInfo { name: "test".into(), version: "0".into(), device: "test".into(), kind: None }),
            local_server_dir: root.join("server"),
            local_data_dir: root.join("data"),
            mesh: MeshClient::new(socket),
        },
        Arc::new(move |event| events.lock().push(event)),
    );
    pool.attach(UI);
    pool
}

#[tokio::test]
async fn discovery_and_incoming_grants_do_not_authorize_outgoing_machines() {
    let directory = tempfile::tempdir().unwrap();
    let helper = Helper::start(directory.path());
    {
        let mut state = helper.state.lock();
        state.peers.push(MeshPeer {
            peer_id: "node-a".into(),
            instance_id: "a".repeat(64),
            name: "Worker".into(),
            online: true,
            paired: false,
        });
        state.controllers.push(Controller {
            controller_id: "a".repeat(64),
            name: "Worker".into(),
            created_ms: 0,
            generation: "g".into(),
        });
    }
    let pool = start_pool(directory.path(), helper.path.clone(), Arc::default());
    pool.sync_mesh().await.unwrap();
    assert_eq!(pool.machines().len(), 1);
    let error = pool.add("Worker", "a".repeat(64)).await.unwrap_err();
    assert_eq!(error.code, "mesh.not_paired");
    helper.state.lock().servers.push(paired());
    let machine = pool.add("Build", "a".repeat(64)).await.unwrap();
    assert_eq!(machine.machine.name_override.as_deref(), Some("Build"));
    pool.sync_mesh().await.unwrap();
    assert_eq!(pool.machines().len(), 2);
    pool.shutdown().await;
}

#[tokio::test]
async fn outgoing_sync_persists_ids_rename_keeps_stream_and_forget_closes_it() {
    let directory = tempfile::tempdir().unwrap();
    let helper = Helper::start(directory.path());
    helper.state.lock().servers.push(paired());
    let events = Arc::new(Mutex::new(Vec::new()));
    let pool = start_pool(directory.path(), helper.path.clone(), Arc::clone(&events));
    pool.sync_mesh().await.unwrap();
    let machine = pool
        .machines()
        .into_iter()
        .find(|machine| machine.machine.id != THIS_DEVICE)
        .unwrap();
    let id = machine.machine.id;
    let stream = pool
        .open(UI, &id, StreamRequest::Shell { after: None })
        .unwrap();
    pool.update(&id, "Build box").await.unwrap();
    pool.sync_mesh().await.unwrap();
    assert_eq!(
        pool.machines()
            .iter()
            .find(|view| view.machine.id == id)
            .unwrap()
            .machine
            .label,
        "Build box"
    );
    assert!(!cancelled(&pool).await.contains(&stream));
    pool.mesh_request(MeshRequest::Forget {
        instance_id: "a".repeat(64),
    })
    .await
    .unwrap();
    assert_eq!(pool.machines().len(), 1);
    assert!(
        pool.open(UI, &id, StreamRequest::Shell { after: None })
            .is_err()
    );
    assert!(cancelled(&pool).await.contains(&stream));
    assert_eq!(
        Registry::load(directory.path().join("machines.json"))
            .unwrap()
            .machines()
            .len(),
        1
    );
    helper.state.lock().servers.push(paired());
    pool.sync_mesh().await.unwrap();
    assert!(
        pool.machines()
            .iter()
            .any(|machine| machine.machine.id == id)
    );
    pool.shutdown().await;
}

#[tokio::test]
async fn external_forget_ends_streams_and_missing_helper_preserves_local_access() {
    let directory = tempfile::tempdir().unwrap();
    let helper = Helper::start(directory.path());
    helper.state.lock().servers.push(paired());
    let events = Arc::new(Mutex::new(Vec::new()));
    let pool = start_pool(directory.path(), helper.path.clone(), Arc::clone(&events));
    pool.sync_mesh().await.unwrap();
    let id = pool
        .machines()
        .into_iter()
        .find(|view| view.machine.id != THIS_DEVICE)
        .unwrap()
        .machine
        .id;
    let stream = pool
        .open(UI, &id, StreamRequest::Shell { after: None })
        .unwrap();
    helper.state.lock().servers.clear();
    pool.sync_mesh().await.unwrap();
    assert!(cancelled(&pool).await.contains(&stream));
    helper.task.abort();
    tokio::task::yield_now().await;
    let error = pool.sync_mesh().await.unwrap_err();
    assert_eq!(error.code, "mesh.unavailable");
    assert_eq!(pool.machines()[0].machine.id, THIS_DEVICE);
    let stream = pool
        .open(UI, THIS_DEVICE, StreamRequest::Shell { after: None })
        .unwrap();
    pool.close(UI, THIS_DEVICE, stream);
    pool.shutdown().await;
}

#[tokio::test]
async fn pool_rejects_raw_dial_before_contacting_helper() {
    let directory = tempfile::tempdir().unwrap();
    let pool = start_pool(
        directory.path(),
        directory.path().join("missing.sock"),
        Arc::default(),
    );
    let error = pool
        .mesh_request(MeshRequest::Dial {
            instance_id: "a".repeat(64),
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, "mesh.dial_internal");
    pool.shutdown().await;
}

#[tokio::test]
async fn forgetting_notifies_and_stops_streams_even_when_registry_cannot_be_saved() {
    for explicit_forget in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let helper = Helper::start(directory.path());
        helper.state.lock().servers.push(paired());
        let events = Arc::new(Mutex::new(Vec::new()));
        let pool = start_pool(directory.path(), helper.path.clone(), Arc::clone(&events));
        pool.sync_mesh().await.unwrap();
        let id = pool
            .machines()
            .into_iter()
            .find(|view| view.machine.id != THIS_DEVICE)
            .unwrap()
            .machine
            .id;
        let stream = pool
            .open(UI, &id, StreamRequest::Shell { after: None })
            .unwrap();
        let path = directory.path().join("machines.json");
        let saved = directory.path().join("saved.json");
        std::fs::rename(&path, &saved).unwrap();
        std::fs::create_dir(&path).unwrap();
        events.lock().clear();
        if explicit_forget {
            assert!(
                pool.mesh_request(MeshRequest::Forget {
                    instance_id: "a".repeat(64)
                })
                .await
                .is_err()
            );
        } else {
            helper.state.lock().servers.clear();
            assert!(pool.sync_mesh().await.is_err());
        }
        assert!(
            pool.open(UI, &id, StreamRequest::Shell { after: None })
                .is_err()
        );
        assert!(cancelled(&pool).await.contains(&stream));
        let visible = events.lock().iter().rev().map(|event| match event {
            PoolEvent::Machines(machines) => machines
                .iter()
                .map(|view| view.machine.id.clone())
                .collect::<Vec<_>>(),
        }).next();
        assert_eq!(
            visible,
            Some(vec![THIS_DEVICE.to_owned()]),
            "forgotten machine must disappear from the UI even when disk persistence fails"
        );
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&saved, &path).unwrap();
        pool.sync_mesh().await.unwrap();
        assert_eq!(Registry::load(&path).unwrap().machines().len(), 1);
        pool.shutdown().await;
    }
}

#[tokio::test]
async fn logout_removes_all_remote_machines_and_streams_but_keeps_local() {
    let directory = tempfile::tempdir().unwrap();
    let helper = Helper::start(directory.path());
    helper.state.lock().servers = vec![
        paired(),
        PairedServer {
            instance_id: "b".repeat(64),
            peer_id: "node-b".into(),
            name: "Second worker".into(),
        },
    ];
    let events = Arc::new(Mutex::new(Vec::new()));
    let pool = start_pool(directory.path(), helper.path.clone(), Arc::clone(&events));
    pool.sync_mesh().await.unwrap();
    let streams: Vec<_> = pool
        .machines()
        .iter()
        .filter(|view| view.machine.id != THIS_DEVICE)
        .map(|view| {
            let id = view.machine.id.clone();
            let stream = pool
                .open(UI, &id, StreamRequest::Shell { after: None })
                .unwrap();
            (id, stream)
        })
        .collect();
    assert_eq!(streams.len(), 2);
    pool.mesh_request(MeshRequest::Logout).await.unwrap();
    assert_eq!(
        pool.machines()
            .iter()
            .map(|view| view.machine.id.as_str())
            .collect::<Vec<_>>(),
        vec![THIS_DEVICE]
    );
    let ended = cancelled(&pool).await;
    for (id, stream) in streams {
        assert!(
            pool.open(UI, &id, StreamRequest::Shell { after: None })
                .is_err()
        );
        assert!(ended.contains(&stream));
    }
    assert_eq!(
        Registry::load(directory.path().join("machines.json"))
            .unwrap()
            .machines()
            .iter()
            .map(|machine| machine.id.as_str())
            .collect::<Vec<_>>(),
        vec![THIS_DEVICE]
    );
    pool.shutdown().await;
}

#[tokio::test]
async fn valid_multibyte_peer_name_does_not_block_outgoing_sync() {
    let directory = tempfile::tempdir().unwrap();
    let helper = Helper::start(directory.path());
    let mut unicode = paired();
    unicode.name = "界".repeat(80);
    helper.state.lock().servers.push(unicode.clone());
    let pool = start_pool(directory.path(), helper.path.clone(), Arc::default());
    pool.sync_mesh().await.unwrap();
    let peer = pool
        .machines()
        .into_iter()
        .find(|view| view.machine.id != THIS_DEVICE)
        .unwrap();
    assert_eq!(peer.machine.label, unicode.name);
    assert_eq!(
        Registry::load(directory.path().join("machines.json"))
            .unwrap()
            .get(&peer.machine.id)
            .unwrap()
            .label,
        unicode.name
    );
    pool.shutdown().await;
}

/// PERFORMANCE.md section 6: idle means idle. Without a helper the tick makes
/// no request; with unchanged grants it makes only the status probe and
/// neither rewrites the registry nor reconciles; failures back off.
#[tokio::test]
async fn mesh_tick_does_nothing_when_the_helper_is_absent_or_grants_are_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("mesh.sock");
    let pool = start_pool(directory.path(), socket.clone(), Arc::default());
    let registry = directory.path().join("machines.json");
    let snapshot = || noli_platform::fs::Stamp::of_path(&registry, true).ok().map(|stamp| (stamp.id, stamp.modified, std::fs::read(&registry).unwrap()));
    let before = snapshot();
    for _ in 0..3 {
        assert_eq!(pool.mesh_tick().await, MeshTick::Unavailable);
    }
    assert_eq!(snapshot(), before, "no helper: no registry work");

    let helper = Helper::start(directory.path());
    helper.state.lock().servers.push(paired());
    assert_eq!(pool.mesh_tick().await, MeshTick::Reconciled);
    assert_eq!(pool.machines().len(), 2);
    let reconciled = snapshot();
    let probes = helper.statuses.load(std::sync::atomic::Ordering::SeqCst);
    for _ in 0..5 {
        assert_eq!(pool.mesh_tick().await, MeshTick::Unchanged);
    }
    // Discovery churn is not a grant change.
    helper.state.lock().peers.push(MeshPeer {
        peer_id: "node-b".into(), instance_id: "b".repeat(64), name: "Other".into(), online: true, paired: false,
    });
    assert_eq!(pool.mesh_tick().await, MeshTick::Unchanged);
    assert_eq!(helper.statuses.load(std::sync::atomic::Ordering::SeqCst), probes + 6, "one status probe per tick");
    assert_eq!(snapshot(), reconciled, "unchanged grants: the registry is not rewritten");
    assert_eq!(pool.machines().len(), 2);

    // A grant change reconciles at once.
    helper.state.lock().servers.clear();
    assert_eq!(pool.mesh_tick().await, MeshTick::Reconciled);
    assert_eq!(pool.machines().len(), 1);

    // A stopped helper leaves its socket: one failure, then backoff without requests.
    drop(helper);
    tokio::task::yield_now().await;
    assert_eq!(pool.mesh_tick().await, MeshTick::Failed);
    assert_eq!(pool.mesh_tick().await, MeshTick::BackingOff);
    pool.shutdown().await;
}

/// A probe that read the grants before a Forget committed must never reapply
/// them, whether the Forget is cancelled after the helper committed it or the
/// helper reports an error after committing.
#[tokio::test]
async fn a_stale_probe_cannot_reapply_grants_after_a_cancelled_or_failed_forget() {
    for reply in [ForgetReply::Hang, ForgetReply::Fail] {
        let directory = tempfile::tempdir().unwrap();
        let helper = Helper::start(directory.path());
        helper.state.lock().servers.push(paired());
        let pool = start_pool(directory.path(), helper.path.clone(), Arc::default());
        pool.sync_mesh().await.unwrap();
        assert_eq!(pool.machines().len(), 2);
        let remote = pool.machines().into_iter().find(|view| view.machine.id != THIS_DEVICE).unwrap().machine.id;

        // A probe snapshots the grants (still paired) and is held.
        let (release, held) = tokio::sync::oneshot::channel();
        *helper.gates.hold_status.lock() = Some(held);
        let probe = tokio::spawn({ let pool = Arc::clone(&pool); async move { pool.sync_mesh().await } });
        helper.gates.status_taken.notified().await;

        // The Forget commits in the helper, then is cancelled or fails.
        *helper.gates.forget.lock() = reply;
        let forget = tokio::spawn({
            let (pool, remote) = (Arc::clone(&pool), remote.clone());
            async move { pool.remove(&remote).await }
        });
        helper.gates.forgot.notified().await;
        if reply == ForgetReply::Hang {
            forget.abort();
            assert!(forget.await.unwrap_err().is_cancelled());
        } else {
            assert!(forget.await.unwrap().is_err());
        }

        // The stale probe is released: it must retry, not restore the grant.
        release.send(()).unwrap();
        let status = probe.await.unwrap().unwrap();
        assert!(status.servers.is_empty(), "the probe retried after the mutation");
        assert_eq!(pool.machines().len(), 1, "a forgotten server is never reconnected");
        assert!(!Registry::load(directory.path().join("machines.json")).unwrap().machines().iter().any(|m| m.id == remote));
        pool.shutdown().await;
    }
}
