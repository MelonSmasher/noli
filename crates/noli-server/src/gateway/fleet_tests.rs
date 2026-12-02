//! Real paired server ingress carries encrypted credentials, never inference.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use base64::Engine;
use futures::StreamExt;
use noli_gateway::auth::{CredentialVault, SecretMaterial, SecretRef};
use noli_gateway::caller::{Component, TokenScope};
use noli_gateway::canonical::{GatewayError, StreamEvent, WireProtocol};
use noli_gateway::exec::ClientChunk;
use noli_gateway::replica::{Domain, domains};
use noli_gateway::{AccountStore, Channel, ProviderFamily};
use noli_ui_api::gateway::{KeySecret, ProviderKind, SyncChoice};
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

use super::super::auth::tests::support::mock_upstream::{MockUpstream, Reply};
use super::super::internal::RoleOrModel;
use super::super::rpc_catalog::fixture;
use crate::auth::{Authenticator, NoTokens};
use crate::hub::Hub;
use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};

const WAIT: Duration = Duration::from_secs(20);
const MODEL: &str = "remote-model";
const CANARY: &str = "sk-ant-api03-FLEETCANARY-0123456789abcdef";
const ACCOUNT: &str = "01990000-0000-7000-8000-00000000000b";
const PROMPT: &str = "paired-locality-inference";

type Routes = Arc<Mutex<BTreeMap<String, PathBuf>>>;
type Capture = Arc<Mutex<Vec<u8>>>;
type Pairing = Arc<Mutex<Option<(Vec<String>, Vec<String>)>>>;
/// Incoming controller id → its current Mesh grant generation (default `GENERATION`).
type Generations = Arc<Mutex<BTreeMap<String, String>>>;
const GENERATION: &str = "generation-1";

#[derive(Default)]
struct FleetQuota(std::sync::atomic::AtomicUsize);
#[async_trait::async_trait]
impl noli_gateway::quota::probe::NativeQuotaClient for FleetQuota {
    async fn quota(&self, _: &noli_gateway::provider::AccountCtx, cancel: &CancellationToken) -> Result<serde_json::Value, noli_gateway::provider::ProviderError> {
        if cancel.is_cancelled() { return Err(noli_gateway::provider::ProviderError::Cancelled); }
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(serde_json::json!({"ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":37,"windowDurationMins":300,"resetsAt":(crate::reactor::now_ms()+3_600_000)/1000},"credits":{"hasCredits":true,"unlimited":false,"balance":"12"},"planType":"plus"},"rateLimitsByLimitId":null}))
    }
}

struct Node {
    dir: tempfile::TempDir,
    runtime: Arc<Runtime>,
    controller: String,
    capture: Capture,
    pairing: Pairing,
    generations: Generations,
    network: Arc<Mutex<CancellationToken>>,
    dials: Arc<std::sync::atomic::AtomicUsize>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    shutdown: CancellationToken,
}

impl Node {
    async fn start(name: &str, controller: char, routes: &Routes) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let paths = crate::paths::ServerPaths::new(dir.path().join("srv"), data.clone());
        paths.create().unwrap();
        let core = Arc::new(noli_core::Core::open_in_memory().unwrap());
        let hub = Hub::install(&core).unwrap();
        let secrets = || Arc::new(crate::secrets::FileStore::new(data.join("secrets.json")));
        let gateway = super::super::GatewayService::open_with_pricing_feed(
            &data,
            secrets(),
            "http://127.0.0.1:0/prices".into(),
        )
        .unwrap();
        let runtime = Runtime::with_factory_and_gateway(
            core.clone(),
            RuntimeConfig {
                identity: ServerIdentity {
                    server_id: name.into(),
                    server_version: "0".into(),
                    started_ms: 0,
                },
                data_dir: data.clone(),
                host: noli_host::Host::local(),
                launcher: Arc::new(noli_adapter_omp::LocalLauncher {
                    binary: None,
                    path: None,
                }),
                omp_path: None,
                secrets: secrets(),
                live: Arc::new(|_, _| {}),
            },
            Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())),
            Some(gateway),
        )
        .unwrap();
        let shutdown = CancellationToken::new();
        let auth = Authenticator::for_current_user(Arc::new(NoTokens)).unwrap();
        let shared = Arc::new(crate::rpc::Shared {
            runtime: runtime.clone(),
            core,
            hub,
            sessions: crate::rpc::Sessions::new(auth.tokens().clone()),
            descriptor: crate::descriptor(name, &auth),
            auth,
            inflight: Arc::default(),
            limits: noli_wire::Limits::DEFAULT,
            shutdown: shutdown.clone(),
        });
        let ingress = crate::mesh::MeshListener::bind(&paths).unwrap();
        let mut tasks = vec![tokio::spawn(async move {
            let _ = crate::rpc::serve(ingress, shared).await;
        })];
        let controller: String = std::iter::repeat_n(controller, 64).collect();
        routes
            .lock()
            .insert(controller.clone(), crate::mesh::ingress_path(&paths));
        let capture = Capture::default();
        let control = dir.path().join("fake-mesh.sock");
        let pairing = Arc::new(Mutex::new(None));
        let generations = Generations::default();
        let network = Arc::new(Mutex::new(CancellationToken::new()));
        let dials = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        tasks.push(tokio::spawn(fake_mesh(
            UnixListener::bind(&control).unwrap(),
            controller.clone(),
            routes.clone(),
            capture.clone(),
            pairing.clone(),
            generations.clone(),
            network.clone(),
            dials.clone(),
        )));
        *runtime.native_mesh.lock() = Some(noli_mesh::MeshClient::new(control));
        Self {
            dir,
            runtime,
            controller,
            capture,
            pairing,
            generations,
            network,
            dials,
            tasks,
            shutdown,
        }
    }

    fn gateway(&self) -> &super::super::GatewayService {
        &self.runtime.gateway
    }

    async fn authorize(&self, peer: &Node, label: &str) {
        self.runtime
            .native_settings
            .authorize(
                peer.controller.clone(),
                peer.runtime.native_settings.identity().await.unwrap(),
                "fleet".into(),
                label.into(),
                true,
            )
            .await
            .unwrap();
    }

    /// This host's own decision that the incoming desktop controller `peer`
    /// may replicate, as recorded when its pairing is approved (noli#205).
    async fn allow_replica(&self, peer: &Node) {
        let generation = self.generations.lock().get(&peer.controller).cloned().unwrap_or_else(|| GENERATION.into());
        self.runtime.native_settings.gateway_replica_decide(&peer.controller, Some(generation)).await.unwrap();
    }

    fn start_replica(&self) {
        self.gateway().attach_runtime(Arc::downgrade(&self.runtime));
        self.gateway()
            .start_replica(Weak::clone(&Arc::downgrade(&self.runtime)));
    }

    fn start_replica_with_tick(&self, tick: Duration) {
        self.gateway().attach_runtime(Arc::downgrade(&self.runtime));
        self.gateway().start_replica_with_tick(Arc::downgrade(&self.runtime), tick);
    }
    fn install_telemetry(&self, native: Arc<FleetQuota>) -> Arc<super::super::telemetry::Telemetry> {
        let replica = self.gateway().replica().unwrap();
        let auth = self.gateway().auth().unwrap();
        let probe = noli_gateway::quota::probe::ProbeWorker::new(self.gateway().store().unwrap().clone(),
            auth.accounts.access.clone(), auth.accounts.settings.clone(), native).unwrap();
        let worker = Arc::new(super::super::telemetry::Telemetry::new(self.gateway().store().unwrap().clone(), Arc::new(probe), Arc::downgrade(replica), Some(auth.clone())));
        replica.telemetry.set(Arc::downgrade(&worker)).unwrap();
        worker
    }


    fn messages(&self) -> usize {
        let bytes = self.capture.lock();
        bytes.windows(b"gateway.sync".len()).filter(|value| *value == b"gateway.sync").count()
    }

    fn dial_count(&self) -> usize {
        self.dials.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn policy(&self, value: usize) {
        self.gateway().replica().unwrap().transaction(move |db, membership, signer| {
            noli_gateway::policy::replicate::append(db, membership, signer, "fleet".into(), "/schedule".into(),
                noli_gateway::replica::DesiredValue::Set(serde_json::json!(if value.is_multiple_of(2) { "take_turns" } else { "fastest" })), crate::reactor::now_ms())?;
            Ok(())
        }).await.unwrap();
        self.wake();
    }

    async fn policy_receipts(&self) -> usize {
        let count: i64 = self.gateway().replica().unwrap().transaction(|db, membership, _| {
            Ok(db.query_row("SELECT count(*) FROM replica_ops o JOIN replica_applied r ON r.author=o.author AND r.seq=o.seq AND r.domain=o.domain WHERE o.group_id=?1 AND o.domain=?2 AND o.key='/schedule'",
                rusqlite::params![membership.group, Domain::Policy.as_str()], |row| row.get(0))?)
        }).await.unwrap();
        usize::try_from(count).unwrap()
    }

    fn projected_policy(&self) -> noli_gateway::policy::ScheduleMode {
        self.gateway().store().unwrap().policy().unwrap().policy.schedule
    }
    async fn usage(&self, request: &str) {
        use noli_gateway::replica::usage::{Attribution, RequestRecord, RequestValue};
        let value = RequestValue {
            origin: self.gateway().machine().unwrap().to_string(), request_id: request.into(),
            record: RequestRecord {
                created_ms: crate::reactor::now_ms(), finished_ms: crate::reactor::now_ms(),
                caller: Attribution { machine: self.gateway().machine().unwrap().to_string(),
                    project: None, fleet_project: None, thread: None, task: None, component: None },
                model: MODEL.into(), status: noli_gateway::ledger::RequestStatus::Succeeded, attempts: 1,
            },
        };
        self.gateway().replica().unwrap().append(Domain::Usage, format!("request:{request}"), serde_json::to_value(value).unwrap()).await.unwrap();
    }

    async fn usage_receipts(&self, request: &str) -> usize {
        let key = format!("request:{request}");
        let count: i64 = self.gateway().replica().unwrap().transaction(move |db, membership, _| {
            Ok(db.query_row("SELECT count(*) FROM replica_ops o JOIN replica_applied r ON r.author=o.author AND r.seq=o.seq AND r.domain=o.domain WHERE o.group_id=?1 AND o.domain=?2 AND o.key=?3",
                rusqlite::params![membership.group, Domain::Usage.as_str(), key], |row| row.get(0))?)
        }).await.unwrap();
        usize::try_from(count).unwrap()
    }


    fn wake(&self) {
        if let Ok(replica) = self.gateway().replica() {
            replica.wake();
        }
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.runtime.shutdown().await;
        for task in self.tasks {
            task.abort();
        }
        drop(self.dir);
    }
}

/// Waits until `watcher`'s retained session is parked on `owner`'s watch and
/// `owner` holds that watch with nothing to send, then returns the message
/// and dial counts `(watcher, owner, watcher dials, owner dials)`. Both stay
/// parked, with no new park, message or dial, for a short confirmation, so a
/// wake already queued at the first sample is not mistaken for quiet. A
/// silent interval alone is not quiet: on a busy disk bootstrap can pause for
/// longer than any fixed interval and resume afterwards.
async fn quiescent(watcher: &Node, owner: &Node) -> (usize, usize, usize, usize) {
    let state = || (
        (watcher.messages(), owner.messages(), watcher.dial_count(), owner.dial_count()),
        watcher.gateway().replica().unwrap().session_parks.snapshot(),
        owner.gateway().replica().unwrap().watch_parks.snapshot(),
    );
    tokio::time::timeout(WAIT, async {
        loop {
            let before = state();
            if before.1.1 > 0 && before.2.1 > 0 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if state() == before { return before.0; }
            } else {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }).await.expect("watching peer and owner park with nothing to exchange")
}

/// The fake helper: `dial` opens the peer's ingress with this node's
/// authenticated controller preface; everything else is unsupported.
#[allow(clippy::too_many_arguments)]
async fn fake_mesh(listener: UnixListener, controller: String, routes: Routes, capture: Capture, pairing: Pairing, generations: Generations, network: Arc<Mutex<CancellationToken>>, dials: Arc<std::sync::atomic::AtomicUsize>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let controller = controller.clone();
        let routes = routes.clone();
        let capture = capture.clone();
        let pairing = pairing.clone();
        let generations = generations.clone();
        let network = network.lock().child_token();
        let dials = dials.clone();
        tokio::spawn(async move {
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            if !matches!(stream.read_line(&mut line).await, Ok(n) if n > 0) {
                return;
            }
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            if request["op"] == "status" {
                let peers: Vec<_> = routes.lock().keys().filter(|id| *id != &controller).cloned().collect();
                let (servers, controllers) = pairing.lock().clone().unwrap_or_else(|| (peers.clone(), peers));
                let generations = generations.lock().clone();
                let status = noli_mesh::MeshStatus {
                    enabled: true, state: "online".into(), auth_url: None, error: None,
                    instance_id: controller.clone(), name: controller.clone(), peers: vec![], pairings: vec![], context_api: 0,
                    servers: servers.iter().map(|id| noli_mesh::PairedServer { instance_id: id.clone(), peer_id: id.clone(), name: id.clone() }).collect(),
                    controllers: controllers.iter().map(|id| noli_mesh::Controller { controller_id: id.clone(), name: id.clone(), created_ms: 0,
                        generation: generations.get(id).cloned().unwrap_or_else(|| GENERATION.into()) }).collect(),
                };
                let response = serde_json::json!({"ok": true, "value": status});
                let _ = stream.get_mut().write_all(format!("{response}\n").as_bytes()).await;
                return;
            }
            if request["op"] == "dial" { dials.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }
            let target = (request["op"] == "dial")
                .then(|| request["instance_id"].as_str().map(str::to_owned))
                .flatten()
                .and_then(|id| routes.lock().get(&id).cloned());
            let mut stream = stream.into_inner();
            let Some(target) = target else {
                let _ = stream
                    .write_all(b"{\"ok\":false,\"error\":\"unsupported in this test\"}\n")
                    .await;
                return;
            };
            let Ok(mut peer) = UnixStream::connect(&target).await else {
                let _ = stream
                    .write_all(b"{\"ok\":false,\"error\":\"offline\"}\n")
                    .await;
                return;
            };
            if peer.write_all(
                format!("{{\"version\":1,\"controller_id\":\"{controller}\"}}\n").as_bytes(),
            ).await.is_err() {
                return;
            }
            if stream.write_all(b"{\"ok\":true,\"value\":null}\n").await.is_err() {
                return;
            }
            tokio::select! { _ = network.cancelled() => {}, _ = splice(stream, peer, capture) => {} }
        });
    }
}

#[tokio::test]
async fn empty_watch_reads_pairing_once_and_rechecks_helper_revocation() {
    use std::sync::atomic::Ordering;
    let routes = Routes::default();
    let a = Node::start("ipc-a", 'a', &routes).await;
    let b = Node::start("ipc-b", 'b', &routes).await;
    a.authorize(&b, "b").await;
    b.authorize(&a, "a").await;
    let service = crate::gateway::replica::ReplicaService::new(a.gateway().store().unwrap().clone(), a.runtime.native_settings.clone(), CancellationToken::new(), Arc::downgrade(&a.runtime));
    let source = crate::gateway::replica::ReplicaService::new(b.gateway().store().unwrap().clone(), b.runtime.native_settings.clone(), CancellationToken::new(), Weak::new());
    let envelope = source.handshake(a.controller.clone()).await.unwrap();
    let payload = noli_ui_api::GatewaySyncPayload(serde_json::json!({ "gateway_watch": 1, "after": null, "envelope": envelope }));
    service.exchange(b.controller.clone(), payload.clone()).await.unwrap();
    for _ in 0..3 { service.apply_pending().await.unwrap(); }
    let publications = service.publications.each_ref().map(|count| count.load(Ordering::Relaxed));
    let before = (service.mesh_status_reads.load(Ordering::Relaxed), a.gateway().store().unwrap().job_counts());
    let epoch = a.runtime.native_settings.gateway_pairing_epoch().await;
    let servers = std::collections::BTreeSet::from([b.controller.clone()]);
    let controllers = BTreeMap::from([(
        b.controller.clone(),
        crate::native_settings::MeshGrant {
            generation: GENERATION.into(),
        },
    )]);
    let writer = a.runtime.native_settings.writer().await;
    let unchanged = futures::FutureExt::now_or_never(a.runtime.native_settings.gateway_reconcile_pairs(&servers, &controllers, epoch));
    assert!(unchanged.is_some_and(|result| result.is_ok()), "unchanged pairing never waits on the settings writer");
    drop(writer);
    service.exchange(b.controller.clone(), payload.clone()).await.unwrap();
    service.apply_pending().await.unwrap();
    assert_eq!(service.publications.each_ref().map(|count| count.load(Ordering::Relaxed)), publications);
    assert_eq!(service.mesh_status_reads.load(Ordering::Relaxed) - before.0, 1);
    assert_eq!(a.gateway().store().unwrap().job_counts().0, before.1.0, "empty watch queues no writer");
    eprintln!("empty watch: mesh_status_reads=1, writer_jobs=0");
    // Helper-side revocation is visible on the very next exchange, not a TTL.
    *a.pairing.lock() = Some((vec![], vec![]));
    assert!(service.exchange(b.controller.clone(), payload).await.is_err());
    assert!(a.runtime.native_settings.gateway_membership().check_peer(&b.controller).is_err());
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn review_gateway_policy_publication_tracks_installed_account_and_catalog() {
    use crate::gateway::{Lifecycle, StateKey, replica::ReplicaService, secrets_sync::SecretSync};
    use noli_gateway::accounts::SecretSyncScope;
    use noli_ui_api::gateway::GatewayItem;
    let routes = Routes::default();
    let a = Node::start("policy-view-a", 'a', &routes).await;
    let b = Node::start("policy-view-b", 'b', &routes).await;
    a.authorize(&b, "B").await;
    b.authorize(&a, "A").await;
    let install = |node: &Node| {
        let service = node.gateway();
        service.attach_runtime(Arc::downgrade(&node.runtime));
        let replica = Arc::new(ReplicaService::new(service.store().unwrap().clone(), node.runtime.native_settings.clone(), service.cancellation(), Arc::downgrade(&node.runtime)));
        let auth = service.auth().unwrap();
        let sync = Arc::new(SecretSync::new(Arc::downgrade(&replica), auth.accounts.clone(), service.vault().unwrap().clone()));
        auth.accounts.access.set_gate(sync.clone());
        replica.secrets.set(sync).unwrap();
        service.replica.set(replica.clone()).unwrap();
        // Drive real secret replication explicitly, without unrelated discovery
        // or accounting publishers racing the policy publication assertion.
        *service.lifecycle.lock() = Lifecycle::Running;
        replica
    };
    let source = install(&a);
    let target = install(&b);
    source.heard_from(&b.controller).await;
    target.heard_from(&a.controller).await;
    source.secrets.get().unwrap().tick().await.unwrap();
    target.secrets.get().unwrap().tick().await.unwrap();
    target.transaction(|db, membership, signer| {
        noli_gateway::policy::replicate::append(db, membership, signer, "fleet".into(), "/roles/default".into(),
            noli_gateway::replica::DesiredValue::Set(serde_json::json!({"primary":"claude","effort":null,"fallbacks":[]})), crate::reactor::now_ms())?;
        Ok(())
    }).await.unwrap();
    target.apply_pending().await.unwrap();
    let published = b.gateway().subscribe();
    let preview = || {
        let snapshot = published.borrow();
        let Some(GatewayItem::Policy(view)) = snapshot.get(&StateKey::Policy) else { panic!("policy must be published"); };
        view.preview.iter().find(|role| role.role_label == "default").unwrap().clone()
    };
    assert!(preview().account_label.is_empty());
    let account = a.gateway().auth().unwrap().accounts.save(ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None },
        "Peer installed account".into(), SecretSyncScope::Fleet, SecretMaterial::ApiKey(CANARY.to_owned().into()), None).await.unwrap();
    for _ in 0..3 {
        source.secrets.get().unwrap().tick().await.unwrap();
        target.secrets.get().unwrap().tick().await.unwrap();
        let envelope = source.handshake(b.controller.clone()).await.unwrap();
        let response = target.exchange(a.controller.clone(), noli_ui_api::GatewaySyncPayload(serde_json::to_value(envelope).unwrap())).await.unwrap();
        let response = source.exchange(b.controller.clone(), response).await.unwrap();
        target.exchange(a.controller.clone(), response).await.unwrap();
        source.apply_pending().await.unwrap();
        target.apply_pending().await.unwrap();
    }
    assert!(b.gateway().store().unwrap().get(&account.id).is_some(), "signed secret sync installs the peer account");
    assert!(b.gateway().vault().unwrap().get(&SecretRef::for_account(&account.id)).await.unwrap().is_some());
    assert!(preview().account_label.is_empty(), "no catalog model is available yet");
    let policy = b.gateway().store().unwrap().policy_revision();
    b.gateway().store().unwrap().save_catalog_snapshot(&account.id, crate::reactor::now_ms(), Some(vec![fixture::model("claude")])).unwrap();
    target.apply_pending().await.unwrap();
    assert_eq!(b.gateway().store().unwrap().policy_revision(), policy, "catalog publication must not depend on a policy mutation");
    assert_eq!(preview().account_label, "Peer installed account");
    let mut renamed = b.gateway().store().unwrap().get(&account.id).unwrap();
    renamed.label = "Renamed installed account".into();
    b.gateway().store().unwrap().upsert(renamed).unwrap();
    target.apply_pending().await.unwrap();
    assert_eq!(preview().account_label, "Renamed installed account");
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn gateway_late_catalog_commit_seeds_and_publishes_default_role() {
    use noli_ui_api::gateway::GatewayItem;

    let node = Node::start("late-catalog", 'a', &Routes::default()).await;
    *node.runtime.native_mesh.lock() = None;
    let gateway = node.gateway();
    gateway.start_publications_for_test();
    let store = gateway.store().unwrap();
    let account = fixture::account("late-account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    store.upsert(account.clone()).unwrap();
    node.start_replica_with_tick(Duration::from_secs(3600));
    let mut maintenance = gateway.replica().unwrap().maintenance_events.subscribe();
    tokio::time::timeout(Duration::from_secs(5), maintenance.wait_for(|events| events.1 > 0))
        .await
        .expect("the initial account-only maintenance pass did not finish")
        .unwrap();
    assert!(store.policy().unwrap().policy.roles.is_empty());

    // The initial replica pass saw the account, but discovery had not yet
    // committed its results. No PolicyGet or other RPC may seed the role.
    let mut published = gateway.subscribe();
    let started = std::time::Instant::now();
    store.save_catalog_snapshot(
        &account.id,
        crate::reactor::now_ms(),
        Some(vec![fixture::model("late-model")]),
    ).unwrap();
    let catalog = super::super::omp_projection::picker(gateway);
    assert!(catalog.models.iter().any(|model| model.id == "noli-anthropic/late-model"));
    tokio::time::timeout(Duration::from_secs(3), published.wait_for(|snapshot| {
        matches!(snapshot.get(&super::super::StateKey::Policy), Some(GatewayItem::Policy(view))
            if view.policy.roles.get("default").is_some_and(|route| route.primary == "late-model"))
    }))
    .await
    .unwrap_or_else(|_| panic!("the model arrived but no default role was published after {:?}", started.elapsed()))
    .unwrap();
    let catalog = super::super::omp_projection::picker(gateway);
    assert!(catalog.roles.iter().any(|role| role.name == "default" && role.model == "noli-anthropic/late-model"));
    node.stop().await;
}

#[tokio::test(start_paused = true)]
async fn review_gateway_run_coalesces_usage_notifications_in_one_window() {
    use crate::gateway::replica::{ReplicaService, run};
    let routes = Routes::default();
    let node = Node::start("publication-window", 'a', &routes).await;
    *node.runtime.native_mesh.lock() = None;
    let cancel = CancellationToken::new();
    let replica = Arc::new(ReplicaService::new(node.gateway().store().unwrap().clone(), node.runtime.native_settings.clone(), cancel.clone(), Arc::downgrade(&node.runtime)));
    let mut events = replica.maintenance_events.subscribe();
    let worker = tokio::spawn(run(replica.clone(), Arc::downgrade(&node.runtime), Duration::from_secs(3600)));
    while events.borrow_and_update().0 < 1 { events.changed().await.unwrap(); }
    tokio::time::advance(Duration::from_millis(100)).await;
    while events.borrow_and_update().1 < 1 { events.changed().await.unwrap(); }
    let before = *events.borrow_and_update();
    node.gateway().store().unwrap().usage_changed().notify_one();
    while events.borrow_and_update().0 == before.0 { events.changed().await.unwrap(); }
    for index in 0..32 {
        if index != 0 { node.gateway().store().unwrap().usage_changed().notify_one(); }
        tokio::time::advance(Duration::from_millis(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(events.borrow().1, before.1);
    }
    tokio::time::advance(Duration::from_millis(35)).await;
    tokio::task::yield_now().await;
    assert_eq!(events.borrow().1, before.1, "the window is still open at 99 ms");
    tokio::time::advance(Duration::from_millis(1)).await;
    while events.borrow_and_update().1 == before.1 { events.changed().await.unwrap(); }
    assert_eq!(*events.borrow(), (before.0 + 1, before.1 + 1));
    tokio::time::advance(Duration::from_millis(200)).await;
    tokio::task::yield_now().await;
    assert_eq!(*events.borrow(), (before.0 + 1, before.1 + 1), "covered Notify permits cannot schedule a second window");
    eprintln!("32 usage notifications across 100 ms: maintenance_passes=1, follow_up_windows=0");
    cancel.cancel();
    worker.await.unwrap();
    tokio::time::resume();
    node.stop().await;
}

async fn splice(a: UnixStream, b: UnixStream, capture: Capture) {
    async fn copy(
        mut from: tokio::net::unix::OwnedReadHalf,
        mut to: tokio::net::unix::OwnedWriteHalf,
        capture: Capture,
    ) {
        let mut buffer = vec![0; 16 * 1024];
        loop {
            match from.read(&mut buffer).await {
                Ok(0) | Err(_) => {
                    let _ = to.shutdown().await;
                    return;
                }
                Ok(n) => {
                    capture.lock().extend_from_slice(&buffer[..n]);
                    if to.write_all(&buffer[..n]).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
    let (ar, aw) = a.into_split();
    let (br, bw) = b.into_split();
    tokio::join!(copy(ar, bw, capture.clone()), copy(br, aw, capture));
}

fn scope() -> TokenScope {
    TokenScope {
        models: None,
        budget_usd_micros: None,
        expires_ms: i64::MAX,
    }
}

async fn complete(node: &Node) -> Vec<ClientChunk> {
    let body = serde_json::to_vec(&serde_json::json!({
        "model": MODEL,
        "stream": false,
        "messages": [{"role": "user", "content": PROMPT}],
    }))
    .unwrap();
    let request = noli_gateway::protocol::parse_request(WireProtocol::OpenAiChat, &body, None)
        .unwrap();
    let stream = node
        .gateway()
        .client(node.gateway().machine().unwrap().clone())
        .complete(
            Component::ThreadTitle,
            "locality-test".into(),
            RoleOrModel::Model(MODEL.into()),
            request,
        )
        .unwrap();
    tokio::time::timeout(WAIT, stream.items.collect())
        .await
        .expect("local gateway completes")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_serve_grants_and_offer_never_expose_or_forward_peer_inference() {
    use axum::http::{Method, StatusCode};
    let routes = Routes::default();
    let a = Node::start("locality-a", 'a', &routes).await;
    let b = Node::start("locality-b", 'b', &routes).await;
    a.authorize(&b, "Machine B").await;
    b.authorize(&a, "Machine A").await;
    let upstream = MockUpstream::start().await;
    upstream.repeat(
        Method::GET,
        "/v1/models",
        Reply::json(StatusCode::OK, &serde_json::json!({"data": [{"id": MODEL}]})),
    );
    upstream.repeat(
        Method::POST,
        "/v1/chat/completions",
        Reply::json(StatusCode::OK, &serde_json::json!({
            "id": "local-peer-response", "model": MODEL,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "local peer works"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 3, "total_tokens": 6},
        })),
    );
    let added = super::super::rpc_keys::handle_add(
        b.gateway(),
        KeySecret::new(CANARY.into()),
        ProviderKind::OpenAiCompatible,
        Some("Private on B".into()),
        Some(upstream.base_url()),
        SyncChoice::ThisMachine,
        None,
    )
    .await
    .unwrap();
    let account_id = noli_gateway::ids::AccountId::new(&added.id);
    a.start_replica();
    b.start_replica();
    super::super::executor::install(a.gateway()).unwrap();
    super::super::executor::install(b.gateway()).unwrap();
    for (node, peer) in [(&a, &b), (&b, &a)] {
        let transport = peer.controller.clone();
        node.gateway().replica().unwrap().heard_from(&transport).await;
        node.gateway()
            .replica()
            .unwrap()
            .transaction(move |db, membership, _| {
                // Persisted installations can retain historical Serve grants.
                domains::set_grant(db, membership, &transport, Domain::Serve, true, 1)?;
                assert!(domains::has_grant(db, &transport, Domain::Serve)?);
                let published: i64 = db.query_row(
                    "SELECT count(*) FROM replica_ops WHERE author=?1 AND domain=?2",
                    rusqlite::params![membership.local_author, Domain::Serve.as_str()],
                    |row| row.get(0),
                )?;
                assert_eq!(published, 0, "current gateways must not publish ServeOffer");
                Ok(())
            })
            .await
            .unwrap();
    }
    // Inject a genuinely signed historical offer, then wait until the real
    // authenticated Mesh exchange has durably received it on A.
    let legacy_offer = b.gateway().replica().unwrap().append(
        Domain::Serve,
        "offer".into(),
        serde_json::json!({"models": [{
            "selector": MODEL, "label": "Private on B", "family": ProviderFamily::OpenAiCompatible,
            "protocol": WireProtocol::OpenAiChat, "capabilities": {
                "context_window": 128000, "max_output_tokens": 16384,
                "tools": true, "parallel_tools": false, "reasoning": false,
                "efforts": [], "effort_mapping": null, "controls": null,
                "image_in": false, "file_in": false, "audio_in": false,
                "image_out": false, "structured_output": false, "prompt_cache": false,
            },
        }]}),
    ).await.unwrap();
    tokio::time::timeout(WAIT, async {
        loop {
            let id = legacy_offer.id.clone();
            let received = a.gateway().replica().unwrap().transaction(move |db, _, _| {
                Ok(noli_gateway::replica::journal::operation(db, &id)?.is_some())
            }).await.unwrap();
            if received { break; }
            a.wake();
            b.wake();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("legacy offer reaches paired gateway");
    let received_offer = legacy_offer.id.clone();
    a.gateway().replica().unwrap().transaction(move |db, _, _| {
        let applied: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM replica_applied WHERE domain=?1 AND author=?2 AND seq=?3)",
            rusqlite::params![Domain::Serve.as_str(), received_offer.author, i64::try_from(received_offer.seq).unwrap()],
            |row| row.get(0),
        )?;
        assert!(!applied, "legacy offers must not become serving authority");
        Ok(())
    }).await.unwrap();
    let now = crate::reactor::now_ms();
    let a_catalog = a.gateway().catalog().unwrap().snapshot(now).unwrap();
    assert!(a_catalog.models().is_empty(), "peer offer exposed a remote model");
    assert!(a_catalog.projection(&scope(), now).unwrap().providers.is_empty());
    assert!(a.gateway().store().unwrap().get(&account_id).is_none());
    assert!(a.gateway().vault().unwrap().get(&SecretRef::for_account(&account_id)).await.unwrap().is_none());
    assert!(b.gateway().catalog().unwrap().snapshot(now).unwrap().models().iter().any(|model| model.id == MODEL && model.available));
    assert!(upstream.requests().iter().all(|request| request.method != Method::POST));
    let unavailable = complete(&a).await;
    assert!(unavailable.iter().any(|chunk| matches!(chunk,
        ClientChunk::Event(StreamEvent::Error(GatewayError::ModelNotFound { .. }))
    )), "remote-only inference must fail in A's real local executor");
    assert!(upstream.requests().iter().all(|request| request.method != Method::POST), "A reached B's upstream");
    let local = complete(&b).await;
    assert!(local.iter().any(|chunk| matches!(chunk,
        ClientChunk::Event(StreamEvent::ContentBlock {
            content: noli_gateway::canonical::ContentPart::Text { text, .. }, ..
        }) if text == "local peer works"
    )), "B's real local executor must return its non-streaming completion");
    assert!(!local.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))));
    let posts: Vec<_> = upstream.requests().into_iter().filter(|request| request.method == Method::POST).collect();
    assert_eq!(posts.len(), 1, "only B's own gateway may use its upstream");
    assert_eq!(posts[0].path, "/v1/chat/completions");
    assert!(posts[0].headers.get("authorization").is_some_and(|value| value.as_bytes() == format!("Bearer {CANARY}").as_bytes()));
    let encoded = base64::engine::general_purpose::STANDARD.encode(CANARY);
    for node in [&a, &b] {
        let bytes = node.capture.lock();
        assert!(!bytes.is_empty(), "paired Mesh exchange was not exercised");
        for needle in [CANARY.as_bytes(), encoded.as_bytes(), PROMPT.as_bytes()] {
            assert!(!bytes.windows(needle.len()).any(|value| value == needle), "credentials or inference crossed Mesh");
        }
    }
    b.gateway().replica().unwrap().transaction(|db, membership, _| {
        let count: i64 = db.query_row(
            "SELECT count(*) FROM replica_ops WHERE author=?1 AND domain=?2",
            rusqlite::params![membership.local_author, Domain::Serve.as_str()],
            |row| row.get(0),
        )?;
        assert_eq!(count, 1, "only the injected legacy offer may exist");
        Ok(())
    }).await.unwrap();
    a.stop().await;
    b.stop().await;
}

/// Real server ingress and authenticated Mesh tunnels; no native settings grant.
#[tokio::test]
async fn automatic_paired_credentials() {
    use noli_gateway::accounts::SecretSyncScope;
    let routes = Routes::default();
    let a = Node::start("automatic-a", 'a', &routes).await;
    let b = Node::start("automatic-b", 'b', &routes).await;
    *a.pairing.lock() = Some((vec![b.controller.clone()], vec![]));
    *b.pairing.lock() = Some((vec![], vec![a.controller.clone()]));
    b.allow_replica(&a).await;
    let mut account = fixture::account(ACCOUNT, ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    account.sync = SecretSyncScope::Fleet;
    account.origin = a.gateway().machine().unwrap().clone();
    a.gateway().store().unwrap().upsert(account.clone()).unwrap();
    a.gateway().vault().unwrap().put(&SecretRef::for_account(&account.id), &SecretMaterial::ApiKey(CANARY.to_owned().into())).await.unwrap();
    let local = fixture::account("01990000-0000-7000-8000-00000000000c", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    a.gateway().store().unwrap().upsert(local.clone()).unwrap();
    a.gateway().vault().unwrap().put(&SecretRef::for_account(&local.id), &SecretMaterial::ApiKey("LOCAL_ONLY_CANARY".to_owned().into())).await.unwrap();
    a.start_replica();
    b.start_replica();
    tokio::time::timeout(WAIT, async {
        loop {
            if b.gateway().store().unwrap().get(&account.id).is_some() { break; }
            a.wake(); b.wake();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("fleet account automatically reaches paired machine");
    let material = b.gateway().vault().unwrap().get(&SecretRef::for_account(&account.id)).await.unwrap();
    assert!(matches!(material, Some(SecretMaterial::ApiKey(value)) if value.as_str() == CANARY));
    assert!(b.gateway().store().unwrap().get(&local.id).is_none());
    assert!(a.runtime.native_settings.status().await.group_id.is_none());
    assert!(b.runtime.native_settings.status().await.group_id.is_none());
    // Credential additions after pairing must publish without restarting either server.
    let auth = a.gateway().auth().unwrap();
    let added = auth.accounts.save(ProviderFamily::OpenAiCompatible,
        Channel::Custom { base_url:"http://127.0.0.1:17317/v1".parse().unwrap() },
        "Shared tunnel".into(), SecretSyncScope::Fleet,
        SecretMaterial::ApiKey("ADDED_FLEET_CANARY".to_owned().into()), None).await.unwrap();
    let private = auth.accounts.save(ProviderFamily::OpenAiCompatible,
        Channel::Custom { base_url:"http://127.0.0.1:17317/v1".parse().unwrap() },
        "Private tunnel".into(), SecretSyncScope::ThisMachine,
        SecretMaterial::ApiKey("ADDED_PRIVATE_CANARY".to_owned().into()), None).await.unwrap();
    auth.publish_accounts().await.unwrap();
    tokio::time::timeout(WAIT, async {
        while b.gateway().store().unwrap().get(&added.id).is_none() {
            a.wake(); b.wake();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("new fleet credential reaches paired machine without restart");
    assert!(matches!(b.gateway().vault().unwrap().get(&SecretRef::for_account(&added.id)).await.unwrap(),
        Some(SecretMaterial::ApiKey(value)) if value.as_str() == "ADDED_FLEET_CANARY"));
    assert!(b.gateway().store().unwrap().get(&private.id).is_none());
    let reopened = crate::native_settings::NativeSettingsStore::open(&a.dir.path().join("data"), a.runtime.native_settings.identity().await.unwrap().instance_id).unwrap();
    assert!(reopened.status().await.group_id.is_none());
    assert!(reopened.gateway_membership_status().await.peers.iter().any(|peer| peer.authorized && peer.instance_id == b.controller));
    // A newly paired third machine catches up to an existing credential.
    let c = Node::start("automatic-c", 'c', &routes).await;
    *c.pairing.lock() = Some((vec![a.controller.clone()], vec![]));
    *a.pairing.lock() = Some((vec![b.controller.clone()], vec![c.controller.clone()]));
    a.allow_replica(&c).await;
    c.start_replica();
    tokio::time::timeout(WAIT, async {
        while c.gateway().store().unwrap().get(&account.id).is_none() {
            c.wake(); a.wake();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("newly paired machine catches up");
    // Offline is not revoked. Publish while the tunnel is unavailable, then reconnect.
    let ingress = routes.lock().remove(&a.controller).unwrap();
    let mut later = fixture::account("01990000-0000-7000-8000-00000000000d", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    later.sync = SecretSyncScope::Fleet;
    later.origin = a.gateway().machine().unwrap().clone();
    // Material before the row, as `accounts.save` writes it: the row's commit can wake A's
    // secret pass, which skips a row without material until another sync input changes.
    a.gateway().vault().unwrap().put(&SecretRef::for_account(&later.id), &SecretMaterial::ApiKey("RECONNECT_CANARY".to_owned().into())).await.unwrap();
    a.gateway().store().unwrap().upsert(later.clone()).unwrap();
    // Publish while C cannot dial A; a wake alone does not await publication.
    auth.publish_accounts().await.unwrap();
    routes.lock().insert(a.controller.clone(), ingress);
    tokio::time::timeout(Duration::from_secs(70), async {
        while c.gateway().store().unwrap().get(&later.id).is_none() {
            a.wake(); c.wake(); tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("reconnected pairing catches up");
    // A peer that was just removed must not bootstrap, even on an existing tunnel.
    *a.pairing.lock() = Some((vec![b.controller.clone()], vec![]));
    let connection = noli_client::ServerConnection::start(
        noli_client::Machine { id: a.controller.clone(), label: "A".into(), name_override: None, hostname: None,
            transport: noli_client::TransportSpec::Mesh { instance_id: a.controller.clone() } },
        Arc::new(noli_client::MeshTunnel::new(c.runtime.native_mesh.lock().clone().unwrap(), a.controller.clone())),
        noli_client::ConnectOptions::new(noli_wire::ClientInfo { name: "revoked smoke".into(), version: "0".into(), device: "c".into(), kind: None }),
    );
    let bootstrap = serde_json::json!({"paired_credentials":1,"identity":c.runtime.native_settings.identity().await.unwrap(),"group":"gateway.paired.v1"});
    assert!(connection.call(noli_ui_api::UiCommand::GatewaySync { payload: noli_ui_api::GatewaySyncPayload(bootstrap) }, None).await.is_err());
    connection.shutdown().await;
    c.stop().await;
    assert!(!a.capture.lock().windows(CANARY.len()).any(|bytes| bytes == CANARY.as_bytes()));
    assert!(!b.capture.lock().windows(CANARY.len()).any(|bytes| bytes == CANARY.as_bytes()));
    a.stop().await; b.stop().await;
}

/// Idle maintenance ticks must not dial or exchange unchanged replicas.
#[tokio::test]
async fn idle_paired_gateways_do_not_self_schedule_mesh_exchanges() {
    joined_change_smoke(Duration::from_millis(100), Duration::from_secs(1)).await;
}

/// Real server RPC/tunnel traffic across the former ten-second exchange tick.
/// WebSocket liveness pings remain enabled and are deliberately not replica traffic.
#[tokio::test]
#[ignore = "explicit joined Mesh message-count smoke across the old replica tick"]
async fn joined_replica_change_only_runtime_smoke() {
    joined_change_smoke(Duration::from_secs(10), Duration::from_secs(12)).await;
}

async fn joined_change_smoke(tick: Duration, idle: Duration) {
    let routes = Routes::default();
    let a = Node::start("idle-a", 'a', &routes).await;
    let b = Node::start("idle-b", 'b', &routes).await;
    *a.pairing.lock() = Some((vec![b.controller.clone()], vec![]));
    *b.pairing.lock() = Some((vec![], vec![a.controller.clone()]));
    b.allow_replica(&a).await;
    a.start_replica_with_tick(tick);
    b.start_replica_with_tick(tick);
    tokio::time::timeout(WAIT, async {
        while a.messages() == 0 { tokio::time::sleep(Duration::from_millis(25)).await; }
    }).await.expect("authenticated joined bootstrap exchanges RPC messages");
    // Finite bootstrap and acknowledgement drain.
    let baseline = quiescent(&a, &b).await;
    // A wake with no content mutation cannot create a replica exchange.
    a.wake(); b.wake();
    tokio::time::sleep(idle).await;
    assert_eq!((a.messages(), b.messages(), a.dial_count(), b.dial_count()), baseline,
        "unchanged peers do not redial or exchange on maintenance ticks or empty wakes");
    // B has only an incoming controller grant; A's retained watch must deliver
    // B's real mutation without A polling or B opening an unauthorized reverse dial.
    b.policy(42).await;
    tokio::time::timeout(WAIT, async {
        while a.projected_policy() != noli_gateway::policy::ScheduleMode::TakeTurns {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("incoming peer change reaches active retained session");
    assert_eq!((a.dial_count(), b.dial_count()), (baseline.2, baseline.3));
    assert!(a.messages() > baseline.0, "positive control: actual change exchanges messages");
    let after = quiescent(&a, &b).await;
    tokio::time::sleep(idle).await;
    assert_eq!((a.messages(), b.messages(), a.dial_count(), b.dial_count()), after,
        "durable acknowledgement returns the changed peer to quiet");
    println!("MESH_CHANGE_ONLY_SMOKE_OK: idle_ms={} unchanged_messages=0 unchanged_dials=0 changed_messages={} retained_dials=0 ack_quiet=true", idle.as_millis(), after.0 - baseline.0);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locally_disabled_telemetry_keeps_authenticated_policy_and_usage_watch_alive() {
    disabled_telemetry_watch(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn metadata_only_plan_republication_fences_old_telemetry_until_one_fresh_probe() {
    disabled_telemetry_watch(true).await;
}

async fn disabled_telemetry_watch(metadata_advance: bool) {
    use noli_gateway::accounts::SecretSyncScope;
    use noli_gateway::auth::OAuthTokenSet;
    use noli_ui_api::gateway::{PolicyEdit, PolicyScope};
    use rusqlite::OptionalExtension;
    let routes = Routes::default();
    let a = Node::start("telemetry-watch-a", 'a', &routes).await;
    let b = Node::start("telemetry-watch-b", 'b', &routes).await;
    *a.pairing.lock() = Some((vec![], vec![]));
    *b.pairing.lock() = Some((vec![], vec![]));
    a.start_replica_with_tick(Duration::from_millis(50));
    b.start_replica_with_tick(Duration::from_millis(50));
    let native = Arc::new(FleetQuota::default());
    let local = a.install_telemetry(native.clone()); let remote = b.install_telemetry(native.clone());
    let mut extra = BTreeMap::from([("account_id".into(), "public-fixture-account".into())]);
    // Stable-head catch-up is distinct from encrypted metadata publication:
    // a newly reported plan intentionally advances the authenticated head.
    if !metadata_advance { extra.insert("plan".into(), "plus".into()); }
    let record = b.gateway().auth().unwrap().accounts.save(ProviderFamily::OpenAi, Channel::Subscription,
        "Retained watch quota fixture".into(), SecretSyncScope::Fleet, SecretMaterial::OAuth(OAuthTokenSet { scopes: Default::default(), access: "public-quota-fixture".to_owned().into(), refresh: None, expires_ms: i64::MAX, id_token: None,
        extra, }), None).await.unwrap();
    let field = format!("/accounts/{}/enabled", record.id.as_str());
    super::super::rpc_policy::handle_set(a.gateway(), a.gateway().effective_policy().unwrap().revision,
        PolicyScope::ThisMachine, PolicyEdit::Set { field: field.clone(), value: serde_json::json!(false) }).await.unwrap();
    *b.pairing.lock() = Some((vec![], vec![a.controller.clone()]));
    b.allow_replica(&a).await;
    *a.pairing.lock() = Some((vec![b.controller.clone()], vec![]));
    a.wake(); b.wake();
    tokio::time::timeout(WAIT, async {
        while a.gateway().store().unwrap().get(&record.id).is_none() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("signed fleet credential reaches the authenticated watching peer");
    assert!(!local.enabled(&record).unwrap());
    assert!(remote.enabled(&record).unwrap());
    // The initial authenticated watch settles.
    let baseline = quiescent(&a, &b).await;
    let context = b.gateway().replica().unwrap().telemetry_context(record.id.clone()).await.unwrap();
    let generation = context.generation.clone().unwrap();
    // A parked A -> B watch does not establish B -> A telemetry readiness.
    // The disabled watcher must still answer an authenticated owner Inspect.
    let session = tokio::time::timeout(
        WAIT,
        b.gateway().replica().unwrap().telemetry_pin(
            &a.controller,
            record.id.clone(),
            Some(generation.clone()),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(
        WAIT,
        b.gateway().replica().unwrap().telemetry_send(
            &a.controller,
            &session,
            noli_ui_api::GatewaySyncPayload(serde_json::json!({
                "account_telemetry":1, "account_id":record.id, "generation":generation,
                "action":{"kind":"inspect"}
            })),
        ),
    )
    .await
    .unwrap()
    .expect("authenticated Inspect establishes the owner's telemetry capability");
    let inspection = tokio::time::timeout(
        WAIT,
        b.gateway().replica().unwrap().telemetry_send(
            &a.controller,
            &session,
            noli_ui_api::GatewaySyncPayload(serde_json::json!({
                "account_telemetry":1, "account_id":record.id, "generation":generation,
                "action":{"kind":"inspect_recovery"}
            })),
        ),
    )
    .await
    .unwrap()
    .expect("disabled watcher answers the owner's authenticated Inspect");
    assert_eq!(inspection.0["account_telemetry"], 1);
    assert_eq!(inspection.0["author"], context.peers[&a.controller]);
    assert_eq!(inspection.0["eligible"], false, "local disable vetoes the watcher as a probe participant");
    assert!(inspection.0["result"].is_null(), "disabled watcher exposes no cached provider snapshot");
    // A real maintenance pass holds the account permit (secrets_sync `pass` →
    // `lock_account`). The owner's capability negotiation is a permit-taking
    // write on the watcher, so a pass overlapping it correctly defers the
    // probe (busy peer → blocked turn). Fence only this one explicit owner
    // step; the watch, churn and metadata checks below run with maintenance.
    let local_maintenance = a.gateway().replica().unwrap().secrets.get().unwrap().hold_maintenance_for_test().await;
    let remote_maintenance = b.gateway().replica().unwrap().secrets.get().unwrap().hold_maintenance_for_test().await;
    tokio::time::timeout(WAIT, remote.step(&record, crate::reactor::now_ms() - 10, &CancellationToken::new())).await.unwrap().unwrap();
    drop(remote_maintenance);
    drop(local_maintenance);
    let id = record.id.to_string();
    let completed: Option<Option<String>> = b.gateway().store().unwrap().read_blocking(move |db| {
        db.query_row("SELECT result_json FROM gateway_telemetry WHERE account_id=?1", [id], |row| row.get(0))
            .optional().map_err(|_| noli_gateway::store::StoreError::Closed)
    }).unwrap();
    let completed = completed.expect("eligible owner durably reserves the probe")
        .expect("reserved owner publishes a completed probe result");
    let completed: serde_json::Value = serde_json::from_str(&completed).unwrap();
    assert!(completed["snapshot"].is_object(), "completed owner result contains a provider snapshot, not a fetch-failure cooldown");
    assert_eq!(native.0.load(std::sync::atomic::Ordering::SeqCst), 1, "the eligible owner performs one native quota call; the disabled watcher performs none");
    let remote_reader = noli_gateway::quota::QuotaReader::new(b.gateway().store().unwrap().clone());
    assert_eq!(remote_reader.windows(&record.id, crate::reactor::now_ms()).unwrap().iter().map(|window| window.window.used_bp).collect::<Vec<_>>(), [Some(3700)],
        "the provider probe must publish its quota snapshot before watch catch-up");
    if !metadata_advance {
        assert!(!b.gateway().replica().unwrap().telemetry_revision(&a.controller).await.unwrap().is_empty(),
            "the completed snapshot must be available to the credential-authorized watcher");
    }
    assert_eq!(completed["generation"], serde_json::to_value(&generation).unwrap());
    assert_eq!(a.dial_count(), baseline.2, "disabled watching peer neither inspects nor reconnects during the provider probe");
    // The eligible owner's quota transport can use multiple authenticated
    // tunnels. Pin the post-probe baseline, not an incidental tunnel count.
    let retained_dials = (a.dial_count(), b.dial_count());
    b.policy(42).await;
    b.usage("disabled-telemetry-retained-watch").await;
    tokio::time::timeout(WAIT, async {
        while a.projected_policy() != noli_gateway::policy::ScheduleMode::TakeTurns
            || a.usage_receipts("disabled-telemetry-retained-watch").await != 1
        { tokio::time::sleep(Duration::from_millis(25)).await; }
    }).await.expect("disabled telemetry cannot tear down unrelated policy/usage watch");
    assert_eq!((a.dial_count(), b.dial_count()), retained_dials, "disabled catch-up neither inspects nor reconnects");
    let reader = noli_gateway::quota::QuotaReader::new(a.gateway().store().unwrap().clone());
    assert!(reader.windows(&record.id, crate::reactor::now_ms()).unwrap().is_empty());
    let quiet = quiescent(&a, &b).await;
    a.wake(); b.wake();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!((a.messages(), b.messages(), a.dial_count(), b.dial_count()), quiet, "disabled result cannot cause repeated reconnect churn");
    if metadata_advance {
        tokio::time::timeout(WAIT, async {
            while a.gateway().store().unwrap().get(&record.id).unwrap().plan.as_deref() != Some("plus") {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.expect("provider-reported plan still propagates through encrypted credential metadata");
    }
    // All live watch/churn and encrypted metadata propagation checks ran with
    // maintenance enabled. Drain its passes before this explicit write-bearing
    // catch-up phase; a readable snapshot alone does not mean the credential
    // permit is free of an unrelated vault sweep. No credential lock is held.
    let local_maintenance = a.gateway().replica().unwrap().secrets.get().unwrap().hold_maintenance_for_test().await;
    let remote_maintenance = b.gateway().replica().unwrap().secrets.get().unwrap().hold_maintenance_for_test().await;
    super::super::rpc_policy::handle_set(a.gateway(), a.gateway().effective_policy().unwrap().revision,
        PolicyScope::ThisMachine, PolicyEdit::Inherit { field }).await.unwrap();
    assert!(local.enabled(&record).unwrap());
    let context = a.gateway().replica().unwrap().telemetry_context(record.id.clone()).await.unwrap();
    assert!(context.peers.contains_key(&b.controller), "re-enabled watcher retains the owner's credential authorization");
    assert!(remote.enabled(&record).unwrap(), "watcher re-enable cannot disable the owner");
    let session = a.gateway().replica().unwrap().telemetry_pin(&b.controller, record.id.clone(), context.generation.clone()).await.unwrap();
    let inspect = a.gateway().replica().unwrap().telemetry_send(&b.controller, &session, noli_ui_api::GatewaySyncPayload(serde_json::json!({
        "account_telemetry":1, "account_id":record.id, "generation":context.generation, "action":{"kind":"inspect"}
    }))).await.unwrap();
    assert_eq!(inspect.0["eligible"], true, "re-enabled watcher receives an eligible owner reply");
    if metadata_advance {
        let current = b.gateway().replica().unwrap().telemetry_context(record.id.clone()).await.unwrap().generation.unwrap();
        assert_eq!(current.author, generation.author);
        assert_eq!(current.version.epoch, generation.version.epoch);
        assert!(current.version.sequence > generation.version.sequence, "metadata publication advances the exact signed-envelope fence");
        assert!(inspect.0["result"].is_null(), "old-generation result cannot be returned under a newer encrypted head");
        a.gateway().replica().unwrap().telemetry_catchup(&b.controller).await.unwrap();
        assert!(reader.windows(&record.id, crate::reactor::now_ms()).unwrap().is_empty(), "re-enable cannot re-sign or adopt old-generation telemetry");
        assert!(a.gateway().replica().unwrap().telemetry_adopt(record.id.clone(), Some(generation), completed["owner"].as_str().unwrap().into(),
            noli_ui_api::GatewaySyncPayload(completed), crate::reactor::now_ms()).await.is_err(), "explicit stale-generation adoption remains rejected");
        tokio::time::timeout(WAIT, local.step(&record, crate::reactor::now_ms() - 10, &CancellationToken::new())).await.unwrap().unwrap();
        tokio::time::timeout(WAIT, remote.step(&record, crate::reactor::now_ms() - 10, &CancellationToken::new())).await.unwrap().unwrap();
        assert_eq!(native.0.load(std::sync::atomic::Ordering::SeqCst), 1, "metadata publication and re-enable retain the real completion cooldown");
        remote.expire_cooldown_for_test(&record.id).unwrap();
        // Pick the actual eligible coordinator, not a fixture author assumption.
        let local_context = a.gateway().replica().unwrap().telemetry_context(record.id.clone()).await.unwrap();
        let remote_context = b.gateway().replica().unwrap().telemetry_context(record.id.clone()).await.unwrap();
        let coordinator = if local_context.local < remote_context.local { &local } else { &remote };
        tokio::time::timeout(WAIT, coordinator.step(&record, crate::reactor::now_ms() - 10, &CancellationToken::new())).await.unwrap().unwrap();
        assert_eq!(native.0.load(std::sync::atomic::Ordering::SeqCst), 2, "exactly one fresh native probe replaces the old-generation result after cooldown expiry");
        a.gateway().replica().unwrap().telemetry_catchup(&b.controller).await.unwrap();
    } else {
        assert_eq!(
            context.generation.as_ref(),
            Some(&generation),
            "local re-enable preserves the exact credential head"
        );
        assert!(
            completed["snapshot"]["recovery"].is_object(),
            "the retained OpenAI probe is signed in the recovery-capable domain"
        );
        assert!(
            inspect.0["result"].is_null(),
            "capability inspection never discloses a native signed result"
        );
        let capability = a.gateway().replica().unwrap().telemetry_send(&b.controller, &session, noli_ui_api::GatewaySyncPayload(serde_json::json!({
            "account_telemetry":1, "account_id":record.id, "generation":context.generation, "action":{"kind":"inspect"}
        }))).await.unwrap();
        assert_eq!(capability.0["account_telemetry"], 1);
        assert_eq!(capability.0["author"], context.peers[&b.controller]);
        assert_eq!(capability.0["eligible"], true);
        assert!(capability.0["result"].is_null(), "capability negotiation never discloses the signed sample");
        let inspect = a.gateway().replica().unwrap().telemetry_send(&b.controller, &session, noli_ui_api::GatewaySyncPayload(serde_json::json!({
            "account_telemetry":1, "account_id":record.id, "generation":context.generation, "action":{"kind":"inspect_recovery"}
        }))).await.unwrap();
        assert_eq!(inspect.0["account_telemetry"], 1);
        assert_eq!(inspect.0["author"], context.peers[&b.controller]);
        assert_eq!(inspect.0["eligible"], true);
        assert!(!inspect.0["result"].is_null(), "the retained owner's signed snapshot survives watcher re-enable");
        assert_eq!(inspect.0["result"], completed, "re-enable returns the original owner, generation, signature and snapshot unchanged");
        a.gateway().replica().unwrap().telemetry_catchup(&b.controller).await.unwrap();
    }
    drop(remote_maintenance);
    drop(local_maintenance);
    // The final state is observed after real maintenance and the watch resume.
    quiescent(&a, &b).await;
    assert_eq!(reader.windows(&record.id, crate::reactor::now_ms()).unwrap().iter().map(|window| window.window.used_bp).collect::<Vec<_>>(), [Some(3700)],
        "locally eligible catch-up adopts a snapshot under the current authenticated generation");
    assert_eq!(native.0.load(std::sync::atomic::Ordering::SeqCst), if metadata_advance { 2 } else { 1 }, "catch-up never adds another native probe");
    a.stop().await; b.stop().await;
}

/// B can only answer A's authenticated dial. Persist more than four pages while
/// A is offline, add another mutation during catch-up, then inspect receipts.
#[tokio::test]
async fn authorized_reconnect_catches_up_paginated_offline_and_concurrent_changes() {
    let routes = Routes::default();
    let a = Node::start("reconnect-a", 'a', &routes).await;
    let b = Node::start("reconnect-b", 'b', &routes).await;
    *a.pairing.lock() = Some((vec![], vec![]));
    *b.pairing.lock() = Some((vec![], vec![]));
    a.start_replica_with_tick(Duration::from_millis(50));
    b.start_replica_with_tick(Duration::from_millis(50));
    b.policy(0).await;
    assert_eq!(a.policy_receipts().await, 0, "pre-dial history exists only on its origin");
    *b.pairing.lock() = Some((vec![], vec![a.controller.clone()]));
    b.allow_replica(&a).await;
    *a.pairing.lock() = Some((vec![b.controller.clone()], vec![]));
    a.wake(); b.wake();
    tokio::time::timeout(WAIT, async {
        while a.policy_receipts().await != 1 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.unwrap();
    // Stop only A's network tunnels/dial target, not either persisted gateway.
    let ingress = routes.lock().remove(&b.controller).unwrap();
    a.network.lock().cancel();
    let count = noli_gateway::replica::exchange::MAX_PAGE_OPS * 4 + 17;
    for value in 0..count { b.policy(value).await; }
    assert!(a.policy_receipts().await < count + 1, "offline history is genuinely withheld");
    routes.lock().insert(b.controller.clone(), ingress);
    *a.network.lock() = CancellationToken::new();
    tokio::time::timeout(Duration::from_secs(70), async {
        while a.policy_receipts().await <= 1 { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("reconnected dial begins applying pages");
    b.policy(count).await;
    tokio::time::timeout(Duration::from_secs(70), async {
        while a.policy_receipts().await != count + 2 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("reconnect drains all persisted pages and concurrent tail");
    assert_eq!(a.projected_policy(), b.projected_policy());
    assert!(a.dial_count() > 1, "new authenticated dial exercised");
    let before = quiescent(&a, &b).await.0;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(a.messages(), before, "catch-up acknowledgements settle without a safety sync");
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn legacy_peer_watch_rejection_polls_bounded_deltas_and_catches_incoming_only_changes() {
    let routes = Routes::default();
    let a = Node::start("legacy-a", 'a', &routes).await;
    let b = Node::start("legacy-b", 'b', &routes).await;
    *a.pairing.lock() = Some((vec![], vec![]));
    *b.pairing.lock() = Some((vec![], vec![]));
    a.start_replica_with_tick(Duration::from_millis(50));
    b.start_replica_with_tick(Duration::from_millis(50));
    assert_eq!(super::super::replica::LEGACY_DELTA_INTERVAL, Duration::from_secs(300));
    let legacy_interval = Duration::from_secs(3);
    for node in [&a, &b] {
        node.gateway().replica().unwrap().legacy_interval_seconds.store(legacy_interval.as_secs(), std::sync::atomic::Ordering::Relaxed);
    }
    b.gateway().replica().unwrap().watch_disabled.store(true, std::sync::atomic::Ordering::Release);
    *b.pairing.lock() = Some((vec![], vec![a.controller.clone()]));
    b.allow_replica(&a).await;
    *a.pairing.lock() = Some((vec![b.controller.clone()], vec![]));
    a.wake(); b.wake();
    tokio::time::timeout(WAIT, async {
        while b.runtime.native_settings.gateway_membership_status().await.peers.is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.unwrap();
    // Quiet is A's legacy session parked with nothing to send, not a silent
    // interval: on a busy disk bootstrap can pause longer than any interval.
    let legacy = a.gateway().replica().unwrap().clone();
    let parked = |after: u64| { let legacy = legacy.clone(); async move {
        tokio::time::timeout(WAIT * 3, async {
            loop {
                let (entries, parked) = legacy.legacy_parks.snapshot();
                if entries > after && parked == 1 { return entries; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("A's legacy session parks with nothing to send")
    } };
    // The session left its park before the counter moved, so a park seen
    // after the counter moved is the first since that deadline's poll began.
    let polled = |polls: usize| { let legacy = legacy.clone(); async move {
        tokio::time::timeout(WAIT * 3, async {
            loop {
                if legacy.legacy_polls.load(std::sync::atomic::Ordering::SeqCst) > polls && legacy.legacy_parks.snapshot().1 == 1 { return; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("the bounded legacy deadline polls and the session parks again");
    } };
    let mut parks = parked(0).await;
    // Empty wakes at every layer, including the change signal the session
    // itself wakes on: it consumes them and parks again without exchanging.
    // Only its bounded deadline may exchange; a window it fell into is
    // repeated, so the result does not depend on how long the window took.
    for window in 0.. {
        assert!(window < 20, "every window held a bounded deadline poll");
        let (baseline, polls) = (a.messages(), legacy.legacy_polls.load(std::sync::atomic::Ordering::SeqCst));
        a.wake(); b.wake();
        legacy.signal_unchanged();
        parks = parked(parks).await;
        if legacy.legacy_polls.load(std::sync::atomic::Ordering::SeqCst) != polls { continue; }
        assert_eq!(a.messages(), baseline, "legacy fallback cannot exchange on empty wakes before its bounded deadline");
        break;
    }
    assert!(!a.capture.lock().windows(b"gateway_usage_checkpoints".len()).any(|bytes| bytes==b"gateway_usage_checkpoints"), "old peers never receive checkpoint wrappers");
    let peer = b.controller.clone();
    assert!(!a.gateway().store().unwrap().read_blocking(move |db| Ok(noli_gateway::replica::compaction::capable(db,&peer).unwrap())).unwrap(), "old capability rejection is durable");
    a.policy(42).await;
    tokio::time::timeout(WAIT, async {
        while b.policy_receipts().await != 1 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("ordinary codec still receives changed policy");
    assert_eq!(b.projected_policy(), noli_gateway::policy::ScheduleMode::TakeTurns);
    let dials = (a.dial_count(), b.dial_count());
    let bootstraps = {
        let bytes = a.capture.lock();
        bytes.windows(b"paired_credentials".len()).filter(|value| *value == b"paired_credentials").count()
    };
    assert_eq!(dials.1, 0, "incoming-only B has no authorized replication reverse dial");
    parked(0).await;
    let (before, polls) = (a.messages(), legacy.legacy_polls.load(std::sync::atomic::Ordering::SeqCst));
    polled(polls).await;
    assert!(a.messages() > before, "legacy peers alone receive bounded empty frontier polls");
    assert_eq!((a.dial_count(), b.dial_count()), dials, "legacy polls reuse the retained tunnel");
    // More than one page originates only on B. A has no local mutation that
    // could wake the old change-only fallback, and B cannot reverse dial.
    let count = noli_gateway::replica::exchange::MAX_PAGE_OPS + 17;
    for value in 0..count { b.policy(value).await; }
    b.usage("legacy-incoming-only").await;
    let expected = b.policy_receipts().await;
    // The first deadline polled after B's changes discovers them and drains
    // every page before the session parks again, without another deadline.
    polled(legacy.legacy_polls.load(std::sync::atomic::Ordering::SeqCst)).await;
    assert_eq!(a.policy_receipts().await, expected, "legacy timer discovers B-only policy and drains every page immediately");
    assert_eq!(a.usage_receipts("legacy-incoming-only").await, 1, "legacy timer discovers B-only usage");
    assert_eq!(a.projected_policy(), b.projected_policy());
    assert_eq!((a.dial_count(), b.dial_count()), dials);
    {
        let bytes = a.capture.lock();
        assert_eq!(bytes.windows(b"paired_credentials".len()).filter(|value| *value == b"paired_credentials").count(), bootstraps,
            "idle polling and remote changes never repeat bootstrap");
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compacted_usage_bootstraps_before_tail_over_retained_mesh_session() {
    use noli_gateway::{ledger::aggregate::{Machines,Query,UsageSource,bundle_totals},replica::usage::{Attribution,RequestRecord,RequestValue,FleetUsageSource}};
    let routes=Routes::default();
    let a=Node::start("checkpoint-a",'a',&routes).await;
    let b=Node::start("checkpoint-b",'b',&routes).await;
    *a.pairing.lock()=Some((vec![b.controller.clone()],vec![]));
    *b.pairing.lock()=Some((vec![],vec![a.controller.clone()]));
    b.allow_replica(&a).await;
    a.start_replica_with_tick(Duration::from_millis(50));
    b.start_replica_with_tick(Duration::from_millis(50));
    tokio::time::timeout(WAIT,async {
        loop {
            let peer=b.controller.clone();
            let ready=a.gateway().store().unwrap().read_blocking(move |db|Ok(noli_gateway::replica::compaction::capable(db,&peer).unwrap())).unwrap();
            if ready {break;}
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("both sides negotiate checkpoint support");
    let origin=a.gateway().machine().unwrap().to_string();
    let old=RequestValue {origin:origin.clone(),request_id:"checkpoint-old".into(),record:RequestRecord {created_ms:10,finished_ms:20,caller:Attribution {machine:origin.clone(),project:None,fleet_project:None,thread:None,task:None,component:None},model:MODEL.into(),status:noli_gateway::ledger::RequestStatus::Succeeded,attempts:0}};
    a.gateway().replica().unwrap().append(Domain::Usage,"request:checkpoint-old".into(),serde_json::to_value(old).unwrap()).await.unwrap();
    tokio::time::timeout(WAIT,async {
        while a.usage_receipts("checkpoint-old").await!=1 || b.usage_receipts("checkpoint-old").await!=1 {tokio::time::sleep(Duration::from_millis(25)).await;}
    }).await.unwrap();
    for node in [&a,&b] {node.gateway().store().unwrap().retain_usage(crate::reactor::now_ms(),200).await.unwrap();}
    a.gateway().replica().unwrap().compact_usage().await.unwrap();
    tokio::time::timeout(WAIT,async {
        loop {
            let ready=a.gateway().store().unwrap().read_blocking(|db|Ok(db.query_row("SELECT COUNT(*) FROM replica_checkpoint_frontier",[],|r|r.get::<_,i64>(0)).unwrap()>0)).unwrap();
            if ready {break;}
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("caught-up member stores and acknowledges signed checkpoint");
    for node in [&a,&b] {node.gateway().replica().unwrap().compact_usage().await.unwrap();}
    for node in [&a,&b] {
        assert_eq!(node.gateway().store().unwrap().read_blocking(|db|Ok(db.query_row("SELECT COUNT(*) FROM replica_ops WHERE domain='gateway.usage'",[],|r|r.get::<_,i64>(0)).unwrap())).unwrap(),0);
    }
    a.usage("checkpoint-tail").await;
    let c=Node::start("checkpoint-c",'c',&routes).await;
    *a.pairing.lock()=Some((vec![b.controller.clone()],vec![c.controller.clone()]));
    a.allow_replica(&c).await;
    *c.pairing.lock()=Some((vec![a.controller.clone()],vec![]));
    c.start_replica_with_tick(Duration::from_millis(50));a.wake();
    tokio::time::timeout(WAIT,async {
        while c.usage_receipts("checkpoint-tail").await!=1 {tokio::time::sleep(Duration::from_millis(25)).await;}
    }).await.expect("fresh node installs checkpoint base before receiving dependent tail");
    assert_eq!(c.gateway().store().unwrap().read_blocking(|db|Ok(db.query_row("SELECT COUNT(*) FROM replica_usage_bases",[],|r|r.get::<_,i64>(0)).unwrap())).unwrap(),1);
    let local=c.gateway().machine().unwrap().to_string();
    let totals=c.gateway().store().unwrap().read_blocking(move |db| {
        let source=FleetUsageSource::new(local);
        let q=Query {from_ms:i64::MIN,to_ms:i64::MAX,machines:Machines::Fleet,accounts:None,models:None,thread_id:None,component:None};
        Ok(source.bundles(db,&q).unwrap().into_iter().map(|bundle|bundle_totals(&bundle).requests).sum::<u64>())
    }).unwrap();
    assert_eq!(totals,2);
    assert_eq!(c.usage_receipts("checkpoint-old").await,0,"covered raw payload was not replayed");
    c.stop().await;a.stop().await;b.stop().await;
}

/// An authenticated Mesh session from `from` to the server `to`, as a client
/// app (not a replica worker) opens it.
fn dial(from: &Node, to: &Node, client: &str) -> noli_client::ServerConnection {
    noli_client::ServerConnection::start(
        noli_client::Machine { id: to.controller.clone(), label: client.into(), name_override: None, hostname: None,
            transport: noli_client::TransportSpec::Mesh { instance_id: to.controller.clone() } },
        Arc::new(noli_client::MeshTunnel::new(from.runtime.native_mesh.lock().clone().unwrap(), to.controller.clone())),
        noli_client::ConnectOptions::new(noli_wire::ClientInfo { name: client.into(), version: "0".into(), device: client.into(), kind: None }),
    )
}

async fn sync(connection: &noli_client::ServerConnection, payload: serde_json::Value) -> Result<serde_json::Value, noli_ui_api::UiError> {
    match connection.call(noli_ui_api::UiCommand::GatewaySync { payload: noli_ui_api::GatewaySyncPayload(payload) }, None).await? {
        noli_ui_api::UiCommandResult::GatewaySync(payload) => Ok(payload.0),
        other => panic!("unexpected gateway.sync result {other:?}"),
    }
}

/// One well-formed request of every `gateway.sync` payload kind.
fn sync_payloads(identity: &crate::native_sync::NativeSyncIdentity, group: &str, sender: &str) -> Vec<(&'static str, serde_json::Value)> {
    use serde_json::json;
    let envelope = json!({"protocol": noli_gateway::replica::exchange::PROTOCOL, "group": group, "sender": sender,
        "frontier": {}, "authors": {}, "operations": [], "more": false});
    vec![
        ("credential bootstrap", json!({"paired_credentials": 1, "identity": identity, "group": group})),
        ("replica watch", json!({"gateway_watch": 1, "after": null, "envelope": envelope})),
        ("native watch", json!({"native_watch": 1, "watch": {"gateway_watch": 1, "after": null, "envelope": envelope}, "native_after": null})),
        ("native watch capabilities", json!({"native_watch_capabilities": 1, "omp_sync_exchange": 1})),
        ("compaction capability", json!({"gateway_compaction_capabilities": 1})),
        ("usage checkpoints", json!({"gateway_usage_checkpoints": 1, "frontier": {}, "stored": {}, "checkpoints": []})),
        ("telemetry", json!({"account_telemetry": 1, "account_id": ACCOUNT, "generation": null, "action": {"kind": "inspect"}})),
        ("journal page", envelope),
    ]
}

fn fleet_account(node: &Node) -> noli_gateway::accounts::AccountRecord {
    let mut account = fixture::account(ACCOUNT, ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    account.sync = noli_gateway::accounts::SecretSyncScope::Fleet;
    account.origin = node.gateway().machine().unwrap().clone();
    node.gateway().store().unwrap().upsert(account.clone()).unwrap();
    account
}

async fn replicas(node: &Node) -> Vec<noli_ui_api::gateway::FleetReplicaView> {
    use noli_ui_api::gateway::{GatewayRequest, GatewayResponse};
    match node.runtime.execute(noli_ui_api::UiCommand::Gateway { request: GatewayRequest::FleetReplicas }).await.unwrap() {
        noli_ui_api::UiCommandResult::Gateway(GatewayResponse::FleetReplicas(views)) => views,
        other => panic!("unexpected fleet.replicas result {other:?}"),
    }
}

async fn decide(node: &Node, peer: &Node, replicate: bool) -> Vec<noli_ui_api::gateway::FleetReplicaView> {
    use noli_ui_api::gateway::{GatewayRequest, GatewayResponse};
    let request = GatewayRequest::FleetReplica { peer: peer.controller.clone(), replicate };
    match node.runtime.execute(noli_ui_api::UiCommand::Gateway { request }).await.unwrap() {
        noli_ui_api::UiCommandResult::Gateway(GatewayResponse::FleetReplica(views)) => views,
        other => panic!("unexpected fleet.replica result {other:?}"),
    }
}

fn basis(views: &[noli_ui_api::gateway::FleetReplicaView], peer: &Node) -> noli_ui_api::gateway::FleetReplicaBasis {
    views.iter().find(|view| view.peer == peer.controller).expect("paired peer is listed").basis
}

/// Authorized membership as (peer, authorized) pairs; delivery diagnostics excluded.
async fn members(node: &Node) -> Vec<(String, bool)> {
    node.runtime.native_settings.gateway_membership_status().await.peers.into_iter().map(|peer| (peer.instance_id, peer.authorized)).collect()
}

fn contains(capture: &Capture, needle: &[u8]) -> bool {
    capture.lock().windows(needle.len()).any(|bytes| bytes == needle)
}

/// noli#205 negative controls: a paired, still-authorized controller-only peer
/// (a phone) keeps using the server, but every `gateway.sync` payload kind is
/// refused before any state change and no credential reaches it. An approved
/// desktop controller paired the same way keeps replicating.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn controller_only_peer_is_refused_every_gateway_sync_payload() {
    use noli_ui_api::gateway::FleetReplicaBasis;
    let routes = Routes::default();
    let a = Node::start("host-a", 'a', &routes).await;
    let b = Node::start("desktop-b", 'b', &routes).await;
    // Mesh identities are hex key fingerprints; the ingress rejects anything else.
    let p = Node::start("phone-e", 'e', &routes).await;
    *a.pairing.lock() = Some((vec![], vec![b.controller.clone(), p.controller.clone()]));
    *b.pairing.lock() = Some((vec![a.controller.clone()], vec![]));
    *p.pairing.lock() = Some((vec![a.controller.clone()], vec![]));
    a.allow_replica(&b).await;
    let account = fleet_account(&a);
    a.gateway().vault().unwrap().put(&SecretRef::for_account(&account.id), &SecretMaterial::ApiKey(CANARY.to_owned().into())).await.unwrap();
    a.start_replica();
    b.start_replica();
    tokio::time::timeout(WAIT, async {
        while b.gateway().store().unwrap().get(&account.id).is_none() {
            a.wake(); b.wake();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("positive control: the approved desktop controller replicates");
    let views = replicas(&a).await;
    assert_eq!((basis(&views, &b), basis(&views, &p)), (FleetReplicaBasis::HostApproved, FleetReplicaBasis::ControllerOnly));
    let replica = a.gateway().replica().unwrap().clone();
    let before = (members(&a).await, a.runtime.native_settings.gateway_group().await,
        a.runtime.native_settings.status().await.group_id, replica.retained_peer_ids());
    assert!(before.0.contains(&(b.controller.clone(), true)));

    let phone = dial(&p, &a, "Noli Mobile");
    // Controlling the server is unaffected: server and thread reads succeed.
    let info = phone.call(noli_ui_api::UiCommand::ServerInfo, None).await;
    assert!(matches!(info, Ok(noli_ui_api::UiCommandResult::ServerInfo(_))), "server.info: {info:?}");
    let threads = phone.call(noli_ui_api::UiCommand::ThreadsListArchived { before: None, limit: Some(10) }, None).await;
    assert!(threads.is_ok(), "threads.list_archived: {threads:?}");
    let group = before.1.clone().expect("the desktop pairing formed a group");
    let identity = p.runtime.native_settings.identity().await.unwrap();
    for (kind, payload) in sync_payloads(&identity, &group, &p.controller) {
        let error = sync(&phone, payload).await.expect_err(kind);
        assert_eq!((error.code.as_str(), error.class), ("gateway.sync_not_allowed", noli_ui_api::ErrorClass::Auth), "{kind} must be refused as not allowed, not merely invalid");
    }
    // The host's own decision cannot be made by the controller it governs.
    let request = noli_ui_api::gateway::GatewayRequest::FleetReplica { peer: p.controller.clone(), replicate: true };
    let error = phone.call(noli_ui_api::UiCommand::Gateway { request }, None).await.expect_err("host-local decision");
    assert_eq!(error.code, "gateway.host_local");
    phone.shutdown().await;

    let after = (members(&a).await, a.runtime.native_settings.gateway_group().await,
        a.runtime.native_settings.status().await.group_id, replica.retained_peer_ids());
    assert_eq!(after, before, "membership, groups and retained peers are unchanged");
    assert!(!after.0.iter().any(|(peer, _)| peer == &p.controller), "a controller-only peer is never listed as a member");
    let peer = p.controller.clone();
    assert!(!a.gateway().store().unwrap().read_blocking(move |db| Ok(noli_gateway::replica::compaction::capable(db, &peer).unwrap())).unwrap(),
        "a refused capability offer records nothing");
    assert_eq!(basis(&replicas(&a).await, &p), FleetReplicaBasis::ControllerOnly);
    let host = a.runtime.native_settings.identity().await.unwrap();
    assert!(!contains(&p.capture, host.public_key.as_bytes()), "no bootstrap reply carried the host's sync identity to the phone");
    for capture in [&a.capture, &b.capture, &p.capture] {
        assert!(!contains(capture, CANARY.as_bytes()));
    }
    // Same codec, approved peer: the refusals above are about eligibility.
    let desktop = dial(&b, &a, "desktop");
    assert!(sync(&desktop, serde_json::json!({"native_watch_capabilities": 1, "omp_sync_exchange": 1})).await.is_ok());
    assert!(sync(&desktop, serde_json::json!({"gateway_compaction_capabilities": 1})).await.is_ok());
    desktop.shutdown().await;
    p.stop().await; b.stop().await; a.stop().await;
}

/// noli#205: the host's decision covers one Mesh grant. A controller
/// replicates only once this host allows it, a re-paired grant needs a new
/// decision, and withdrawing it revokes membership at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_replica_decision_binds_the_grant_and_withdrawal_revokes_membership() {
    use noli_ui_api::gateway::FleetReplicaBasis;
    let routes = Routes::default();
    let a = Node::start("decision-a", 'a', &routes).await;
    let d = Node::start("decision-d", 'd', &routes).await;
    *a.pairing.lock() = Some((vec![], vec![d.controller.clone()]));
    *d.pairing.lock() = Some((vec![a.controller.clone()], vec![]));
    let account = fleet_account(&a);
    a.gateway().vault().unwrap().put(&SecretRef::for_account(&account.id), &SecretMaterial::ApiKey(CANARY.to_owned().into())).await.unwrap();
    a.start_replica();
    let connection = dial(&d, &a, "decision");
    let identity = d.runtime.native_settings.identity().await.unwrap();
    let bootstrap = serde_json::json!({"paired_credentials": 1, "identity": identity, "group": "gateway.paired.v1"});
    assert_eq!(sync(&connection, bootstrap.clone()).await.unwrap_err().code, "gateway.sync_not_allowed", "newly paired controllers do not replicate");
    assert_eq!(basis(&replicas(&a).await, &d), FleetReplicaBasis::ControllerOnly);

    assert_eq!(basis(&decide(&a, &d, true).await, &d), FleetReplicaBasis::HostApproved);
    sync(&connection, bootstrap.clone()).await.expect("the host-approved controller bootstraps");
    assert!(members(&a).await.contains(&(d.controller.clone(), true)));
    d.start_replica();
    tokio::time::timeout(WAIT, async {
        while d.gateway().store().unwrap().get(&account.id).is_none() {
            a.wake(); d.wake();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("the approved controller receives the fleet credential");

    // Revoked and paired again: same controller id, new grant generation.
    a.generations.lock().insert(d.controller.clone(), "generation-2".into());
    // The first exchange to see the new grant drops the old decision and moves the pairing
    // epoch, so one racing it (D's own worker) may fail generically before the refusal settles.
    let code = tokio::time::timeout(WAIT, async {
        loop {
            let code = sync(&connection, bootstrap.clone()).await.unwrap_err().code;
            if code != "gateway.sync_authorization" { return code; }
        }
    }).await.expect("the re-paired controller's refusal settles");
    assert_eq!(code, "gateway.sync_not_allowed");
    assert!(members(&a).await.contains(&(d.controller.clone(), false)), "the old decision no longer covers the new grant");
    assert_eq!(basis(&replicas(&a).await, &d), FleetReplicaBasis::ControllerOnly);

    decide(&a, &d, true).await;
    sync(&connection, bootstrap.clone()).await.expect("a fresh decision admits the new grant");
    assert!(members(&a).await.contains(&(d.controller.clone(), true)));
    assert_eq!(basis(&decide(&a, &d, false).await, &d), FleetReplicaBasis::ControllerOnly);
    assert!(members(&a).await.contains(&(d.controller.clone(), false)), "withdrawal revokes before returning");
    assert!(!a.gateway().replica().unwrap().retained_peer_ids().contains(&d.controller));
    assert_eq!(sync(&connection, bootstrap).await.unwrap_err().code, "gateway.sync_not_allowed");
    // When this host also controls D, outgoing pairing decides; an incoming
    // decision would change nothing, so it is refused with an explanation.
    *a.pairing.lock() = Some((vec![d.controller.clone()], vec![d.controller.clone()]));
    let request = noli_ui_api::gateway::GatewayRequest::FleetReplica { peer: d.controller.clone(), replicate: false };
    let error = a.runtime.execute(noli_ui_api::UiCommand::Gateway { request }).await.expect_err("outgoing pairing decides");
    assert_eq!(error.to_ui("").code, "gateway.replica_outgoing");
    assert_eq!(basis(&replicas(&a).await, &d), FleetReplicaBasis::OutgoingServer);
    connection.shutdown().await;
    d.stop().await; a.stop().await;
}

/// noli#142: a desktop controls a headless host that never allowed it to
/// sync. Both sides show the refusal, never fleet sync on, and each logs it
/// once while the desktop keeps retrying. The host's own decision then turns
/// fleet sync on without pairing again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_fleet_sync_is_shown_on_both_sides_until_the_host_allows_it() {
    use noli_ui_api::gateway::{FleetReplicaBasis, FleetReplicaView};
    let routes = Routes::default();
    let host = Node::start("headless-host", 'a', &routes).await;
    let desktop = Node::start("desktop", 'd', &routes).await;
    // Directional pairing: the host only ever is controlled.
    *host.pairing.lock() = Some((vec![], vec![desktop.controller.clone()]));
    *desktop.pairing.lock() = Some((vec![host.controller.clone()], vec![]));
    let account = fleet_account(&host);
    host.gateway().vault().unwrap().put(&SecretRef::for_account(&account.id), &SecretMaterial::ApiKey(CANARY.to_owned().into())).await.unwrap();
    let state = |views: &[FleetReplicaView], peer: &Node| views.iter().find(|view| view.peer == peer.controller).map(|view| (view.basis, view.refused));
    let warnings = |node: &Node| node.gateway().replica().unwrap().refusal_warnings.load(std::sync::atomic::Ordering::SeqCst);
    host.start_replica();
    desktop.start_replica();
    tokio::time::timeout(WAIT, async {
        while state(&replicas(&desktop).await, &host) != Some((FleetReplicaBasis::OutgoingServer, true))
            || state(&replicas(&host).await, &desktop) != Some((FleetReplicaBasis::ControllerOnly, true))
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("the desktop and the host both show the refused fleet sync");
    // Another refused attempt is recorded, not logged again.
    let connection = dial(&desktop, &host, "desktop");
    let identity = desktop.runtime.native_settings.identity().await.unwrap();
    let bootstrap = serde_json::json!({"paired_credentials": 1, "identity": identity, "group": "gateway.paired.v1"});
    assert_eq!(sync(&connection, bootstrap).await.unwrap_err().code, "gateway.sync_not_allowed");
    connection.shutdown().await;
    assert_eq!((warnings(&host), warnings(&desktop)), (1, 1), "each side logs the refusal once");
    assert!(desktop.gateway().store().unwrap().get(&account.id).is_none());

    assert_eq!(state(&decide(&host, &desktop, true).await, &desktop), Some((FleetReplicaBasis::HostApproved, false)));
    tokio::time::timeout(WAIT, async {
        while desktop.gateway().store().unwrap().get(&account.id).is_none() {
            host.wake(); desktop.wake();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("the desktop's next retry replicates the fleet credential");
    let material = desktop.gateway().vault().unwrap().get(&SecretRef::for_account(&account.id)).await.unwrap();
    assert!(matches!(material, Some(SecretMaterial::ApiKey(value)) if value.as_str() == CANARY), "the credential itself arrives, not only its account");
    assert_eq!(state(&replicas(&desktop).await, &host), Some((FleetReplicaBasis::OutgoingServer, false)));
    assert_eq!((warnings(&host), warnings(&desktop)), (1, 1));
    desktop.stop().await; host.stop().await;
}
