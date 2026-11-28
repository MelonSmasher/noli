//! Disposable qualification uses real server RPC/Mesh admission and encrypted
//! credential replication. The ignored official-client case is invoked only by
//! scripts/qualify-native-clients.mjs inside its no-egress mount namespace.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::super::*;
use crate::{runtime::{Runtime, RuntimeConfig, ServerIdentity}, secrets::FileStore};
use async_trait::async_trait;
use noli_gateway::{
    accounts::SecretSyncScope,
    auth::{AccessProvider, RefreshGate, SecretMaterial, native::{NativeCredentialClient, NativeRefreshContext, from_export}, refresh::CredentialObserver},
    ids::{AccountId, MachineId},
    provider::{AccountCtx, Channel, ProviderAdapter, ProviderError, ProviderFamily, native_cli::{NativeAdapter, NativeClientHost, NativeRuntime, NativeRuntimeResolver}},
};
use noli_ui_api::{GatewaySyncPayload, UiCommand, UiCommandResult};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::PathBuf, sync::atomic::{AtomicUsize, Ordering}};
use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader}, net::{UnixListener, UnixStream}};

#[derive(Clone, serde::Deserialize)]
struct SelectedRuntime {
    runtime: PathBuf,
    claude: PathBuf,
    codex: PathBuf,
    sdk: PathBuf,
    #[serde(default)]
    digests: BTreeMap<PathBuf, String>,
}
#[async_trait]
impl NativeRuntimeResolver for SelectedRuntime {
    async fn resolve(&self, family: ProviderFamily, cancel: &CancellationToken) -> Result<NativeRuntime, ProviderError> {
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        let executable = match family {
            ProviderFamily::Anthropic => self.claude.clone(),
            ProviderFamily::OpenAi => self.codex.clone(),
            _ => return Err(ProviderError::Unsupported("native fixture family".into())),
        };
        Ok(NativeRuntime { runtime: self.runtime.clone(), executable, sdk_module: Some(self.sdk.clone()), retention: None })
    }
    async fn verify(&self, family: ProviderFamily, pinned: &NativeRuntime, cancel: &CancellationToken) -> Result<(), ProviderError> {
        let expected = self.resolve(family, cancel).await?;
        if pinned.runtime != expected.runtime || pinned.executable != expected.executable || pinned.sdk_module != expected.sdk_module {
            return Err(ProviderError::Unsupported("qualification pinned runtime changed".into()));
        }
        let paths = [pinned.runtime.clone(), pinned.executable.clone(), pinned.sdk_module.clone().ok_or_else(|| ProviderError::Unsupported("qualification SDK missing".into()))?];
        let digests = self.digests.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            for path in paths {
                if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
                use std::io::Read as _;
                let mut file = std::fs::File::open(&path).map_err(|_| ProviderError::Unsupported("qualification pinned artifact unavailable".into()))?;
                let mut hash = Sha256::new(); let mut buffer = [0; 64 * 1024];
                loop {
                    if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
                    let count = file.read(&mut buffer).map_err(|_| ProviderError::Unsupported("qualification pinned artifact unavailable".into()))?;
                    if count == 0 { break; } hash.update(&buffer[..count]);
                }
                if digests.get(&path) != Some(&format!("{:x}", hash.finalize())) {
                    return Err(ProviderError::Unsupported("qualification pinned artifact modified".into()));
                }
            }
            Ok(())
        }).await.map_err(|_| ProviderError::Cancelled)?
    }
}
impl SelectedRuntime {
    fn unavailable() -> Self {
        Self { runtime: "/nonexistent/native-fixture-runtime".into(), claude: "/nonexistent/claude".into(), codex: "/nonexistent/codex".into(), sdk: "/nonexistent/sdk.mjs".into(), digests: Default::default() }
    }
}

type Routes = Arc<parking_lot::Mutex<BTreeMap<String, PathBuf>>>;
struct Mesh {
    id: String,
    outbound: Arc<parking_lot::Mutex<Vec<String>>>,
    inbound: Arc<parking_lot::Mutex<Vec<String>>>,
    capture: Arc<parking_lot::Mutex<Vec<u8>>>,
    dials: Arc<AtomicUsize>,
    stop: CancellationToken,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}
impl Drop for Mesh {
    fn drop(&mut self) { self.stop.cancel(); for task in &self.tasks { task.abort(); } }
}
struct Node {
    dir: tempfile::TempDir,
    runtime: Arc<Runtime>,
    native: Arc<NativeClientHost>,
    mesh: Mesh,
}
impl Drop for Node {
    fn drop(&mut self) { self.runtime.gateway.shutdown(); }
}
impl Node {
    fn replica(&self) -> &Arc<replica::ReplicaService> { self.runtime.gateway.replica().unwrap() }
    fn accounts(&self) -> &Arc<noli_gateway::auth::lifecycle::AccountManager> { &self.runtime.gateway.auth().unwrap().accounts }
    fn sync(&self) -> &Arc<secrets_sync::SecretSync> { self.replica().secrets.get().unwrap() }
    fn new(name: &str, routes: &Routes, selected: SelectedRuntime) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let id = format!("{:x}", Sha256::digest(name.as_bytes()));
        let paths = crate::paths::ServerPaths::new(dir.path().join("srv"), dir.path().to_owned());
        paths.create().unwrap();
        let core = Arc::new(noli_core::Core::open(&paths.database()).unwrap());
        let hub = crate::hub::Hub::install(&core).unwrap();
        let secrets = Arc::new(FileStore::new(paths.data.join("secrets.json")));
        let gateway = GatewayService::open_with_pricing_feed(&paths.data, secrets.clone(), "http://127.0.0.1:0/pricing".into()).unwrap();
        let vault = gateway.vault().unwrap().clone();
        let native = Arc::new(NativeClientHost::new(paths.data.join("native-profiles"), Arc::new(selected), vault.clone()));
        // Install the same AuthService/NativeClientHost production constructor,
        // selecting only disposable immutable binaries instead of the live resolver.
        let auth = Arc::new(auth::AuthService::new(
            gateway.store().unwrap().clone(), vault,
            Arc::new(auth_store::StoredAccountSettings { store: gateway.store().unwrap().clone(), replica: gateway.replica.clone(), machine: MachineId::new(&id) }),
            MachineId::new(&id), Arc::new(|_| {}), Arc::new(|_| {}), gateway.cancellation(), Default::default(), native.clone(),
        ).unwrap());
        let observer: Arc<dyn CredentialObserver> = native.clone();
        auth.accounts.access.observe_credentials(Arc::downgrade(&observer));
        gateway.machine.set(MachineId::new(&id)).unwrap();
        assert!(gateway.auth.set(auth).is_ok());
        let runtime = Runtime::with_factory_and_gateway(core.clone(), RuntimeConfig {
            identity: ServerIdentity { server_id: id.clone(), server_version: "native-client-qualification".into(), started_ms: 0 },
            data_dir: paths.data.clone(), host: noli_host::Host::local(), omp_path: None,
            launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: Some("/nonexistent/mesh-must-not-start-omp".into()), path: None }),
            secrets, live: Arc::new(|_, _| panic!("mesh qualification cannot emit agent events")),
        }, Arc::new(|_| panic!("mesh qualification cannot launch an agent")), Some(gateway)).unwrap();
        let stop = CancellationToken::new();
        let authenticator = crate::auth::Authenticator::for_current_user(Arc::new(crate::auth::NoTokens)).unwrap();
        let shared = Arc::new(crate::rpc::Shared {
            runtime: runtime.clone(), core, hub, sessions: crate::rpc::Sessions::new(authenticator.tokens().clone()),
            descriptor: crate::descriptor(name, &authenticator), auth: authenticator, inflight: Arc::default(),
            limits: noli_wire::Limits::DEFAULT, shutdown: stop.clone(),
        });
        let listener = crate::mesh::MeshListener::bind(&paths).unwrap();
        let mut tasks = vec![tokio::spawn(async move { crate::rpc::serve(listener, shared).await.unwrap(); })];
        routes.lock().insert(id.clone(), crate::mesh::ingress_path(&paths));
        let outbound = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let inbound = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let capture = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let dials = Arc::new(AtomicUsize::new(0));
        let control = crate::mesh::control_path(&paths);
        crate::mesh::remove_socket(&control);
        let listener = UnixListener::bind(&control).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&control, std::fs::Permissions::from_mode(0o600)).unwrap();
        tasks.push(tokio::spawn(mesh_helper(listener, id.clone(), routes.clone(), outbound.clone(), inbound.clone(), capture.clone(), dials.clone(), stop.clone())));
        runtime.start_native_mesh(noli_mesh::MeshClient::new(control));
        runtime.gateway.attach_runtime(Arc::downgrade(&runtime));
        runtime.gateway.start_replica(Arc::downgrade(&runtime));
        Self { dir, runtime, native, mesh: Mesh { id, outbound, inbound, capture, dials, stop, tasks } }
    }
    async fn usable_native_import(&self, record: &noli_gateway::accounts::AccountRecord) -> AccountCtx {
        let access = self.accounts().access.access(&record.id).await.unwrap();
        let ctx = AccountCtx { record: self.accounts().accounts.get(&record.id).unwrap(), access, proxy: None, headers: Default::default() };
        let api: Arc<dyn ProviderAdapter> = match record.family {
            ProviderFamily::Anthropic => Arc::new(noli_gateway::provider::anthropic::AnthropicAdapter::new().unwrap()),
            ProviderFamily::OpenAi => Arc::new(noli_gateway::provider::openai::OpenAiAdapter::new().unwrap()),
            _ => panic!("unsupported mesh qualification family"),
        };
        let adapter = NativeAdapter::new(api, self.native.clone());
        let models = adapter.discover(&ctx, &CancellationToken::new()).await.unwrap();
        assert!(!models.is_empty(), "imported native credential must authenticate actual official model discovery");
        ctx
    }
}

#[allow(clippy::too_many_arguments)]
async fn mesh_helper(listener: UnixListener, id: String, routes: Routes,
    outbound: Arc<parking_lot::Mutex<Vec<String>>>, inbound: Arc<parking_lot::Mutex<Vec<String>>>,
    capture: Arc<parking_lot::Mutex<Vec<u8>>>, dials: Arc<AtomicUsize>, stop: CancellationToken,
) {
    loop {
        let accepted = tokio::select! { _ = stop.cancelled() => break, stream = listener.accept() => stream };
        let Ok((stream, _)) = accepted else { break; };
        let (id, routes, outbound, inbound, capture, dials, stop) = (id.clone(), routes.clone(), outbound.clone(), inbound.clone(), capture.clone(), dials.clone(), stop.clone());
        tokio::spawn(async move {
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            if !matches!(stream.read_line(&mut line).await, Ok(n) if n > 0 && n < 65536) { return; }
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            if request["op"] == "status" {
                let status = noli_mesh::MeshStatus { enabled: true, state: "online".into(), auth_url: None, error: None,
                    instance_id: id.clone(), name: id.clone(), peers: vec![], pairings: vec![], context_api: 0,
                    servers: outbound.lock().iter().map(|peer| noli_mesh::PairedServer { instance_id: peer.clone(), peer_id: peer.clone(), name: peer.clone() }).collect(),
                    controllers: inbound.lock().iter().map(|peer| noli_mesh::Controller { controller_id: peer.clone(), name: peer.clone(), created_ms: 0, generation: String::new() }).collect() };
                let _ = stream.get_mut().write_all(format!("{}\n", serde_json::json!({"ok":true,"value":status})).as_bytes()).await;
                return;
            }
            if request["op"] != "dial" { return; }
            let target = request["instance_id"].as_str().and_then(|peer| routes.lock().get(peer).cloned());
            let mut stream = stream.into_inner();
            let Some(target) = target else { return; };
            let Ok(mut peer) = UnixStream::connect(target).await else { return; };
            dials.fetch_add(1, Ordering::SeqCst);
            if peer.write_all(format!("{{\"version\":1,\"controller_id\":\"{id}\"}}\n").as_bytes()).await.is_err() { return; }
            if stream.write_all(b"{\"ok\":true,\"value\":null}\n").await.is_err() { return; }
            tokio::select! { _ = stop.cancelled() => {}, _ = splice(stream, peer, capture) => {} }
        });
    }
}
async fn splice(a: UnixStream, b: UnixStream, capture: Arc<parking_lot::Mutex<Vec<u8>>>) {
    async fn copy(mut from: tokio::net::unix::OwnedReadHalf, mut to: tokio::net::unix::OwnedWriteHalf, capture: Arc<parking_lot::Mutex<Vec<u8>>>) {
        let mut bytes = [0; 16384];
        loop {
            match from.read(&mut bytes).await {
                Ok(0) | Err(_) => { let _ = to.shutdown().await; return; }
                Ok(n) => {
                    { let mut capture = capture.lock(); assert!(capture.len() + n <= 16 * 1024 * 1024, "mesh capture bound"); capture.extend_from_slice(&bytes[..n]); }
                    if to.write_all(&bytes[..n]).await.is_err() { return; }
                }
            }
        }
    }
    let (ar, aw) = a.into_split(); let (br, bw) = b.into_split();
    tokio::join!(copy(ar, bw, capture.clone()), copy(br, aw, capture));
}
async fn mesh_rpc(a: &Node, b: &Node, payload: GatewaySyncPayload) -> std::result::Result<GatewaySyncPayload, String> {
    let mesh = a.runtime.native_mesh.lock().clone().unwrap();
    let machine = noli_client::Machine { id: b.mesh.id.clone(), label: b.mesh.id.clone(), name_override: None, hostname: None,
        transport: noli_client::TransportSpec::Mesh { instance_id: b.mesh.id.clone() } };
    let connection = noli_client::ServerConnection::start(machine, Arc::new(noli_client::MeshTunnel::new(mesh, b.mesh.id.clone())),
        noli_client::ConnectOptions::new(noli_wire::ClientInfo { name: "Native client encrypted mesh qualification".into(), version: crate::SERVER_VERSION.into(), device: a.mesh.id.clone(), kind: None }));
    let result = tokio::time::timeout(Duration::from_secs(10), connection.call(UiCommand::GatewaySync { payload }, None)).await;
    connection.shutdown().await;
    match result {
        Ok(Ok(UiCommandResult::GatewaySync(payload))) => Ok(payload),
        _ => Err("Native Mesh RPC denied or timed out".into()),
    }
}
async fn exchange(a: &Node, b: &Node) {
    for turn in 0..3 {
        let payload = if turn == 0 { a.replica().handshake(b.mesh.id.clone()).await.unwrap() }
            else { a.replica().outgoing(b.mesh.id.clone()).await.unwrap() };
        let response = mesh_rpc(a, b, GatewaySyncPayload(serde_json::to_value(payload).unwrap())).await.unwrap();
        a.replica().receive(b.mesh.id.clone(), serde_json::from_value(response.0).unwrap()).await.unwrap();
    }
    a.replica().apply_pending().await.unwrap(); b.replica().apply_pending().await.unwrap();
}
async fn pair(a: &Node, b: &Node) {
    *a.mesh.outbound.lock() = vec![b.mesh.id.clone()]; *b.mesh.inbound.lock() = vec![a.mesh.id.clone()];
    *b.mesh.outbound.lock() = vec![a.mesh.id.clone()]; *a.mesh.inbound.lock() = vec![b.mesh.id.clone()];
    for (sender, receiver) in [(a, b), (b, a)] {
        mesh_rpc(sender, receiver, GatewaySyncPayload(serde_json::to_value(sender.replica().bootstrap().await.unwrap()).unwrap())).await.unwrap();
    }
    for _ in 0..2 { a.sync().tick().await.unwrap(); b.sync().tick().await.unwrap(); exchange(a, b).await; }
}
fn assert_absent(bytes: &[u8], secrets: &[&str]) {
    for secret in secrets { assert!(!bytes.windows(secret.len()).any(|window| window == secret.as_bytes()), "plaintext native credential/session escaped encrypted credential transport"); }
}
async fn revoke(a: &Node, b: &Node, record: &noli_gateway::accounts::AccountRecord) {
    // Remove the real pairing observations exposed by the synthetic mesh
    // helper. Gateway automatic replica grants belong to gateway_sync, not
    // the separately opted-in settings-sync grants revoked by settings.revoke.
    a.mesh.outbound.lock().clear(); a.mesh.inbound.lock().clear();
    b.mesh.outbound.lock().clear(); b.mesh.inbound.lock().clear();
    a.replica().reconcile_pairs().await.unwrap();
    b.replica().reconcile_pairs().await.unwrap();
    a.sync().tick().await.unwrap(); b.sync().tick().await.unwrap();
    assert!(!b.sync().may_access(&record.id));
    assert!(!b.sync().may_refresh(&record.id));
    assert!(b.accounts().access.access(&record.id).await.is_err());
    let payload = GatewaySyncPayload(serde_json::to_value(a.replica().bootstrap().await.unwrap()).unwrap());
    assert!(mesh_rpc(a, b, payload).await.is_err(), "revoked native peer must fail real RPC admission");
}

#[tokio::test]
async fn native_envelope_secret_and_session_boundaries_survive_mesh_revocation() {
    let routes = Routes::default();
    let a = Node::new("native-security-a", &routes, SelectedRuntime::unavailable());
    let b = Node::new("native-security-b", &routes, SelectedRuntime::unavailable());
    pair(&a, &b).await;
    let export = serde_json::json!({"format":"claude-code","data":{"claudeAiOauth":{
        "accessToken":"synthetic-native-security-access","refreshToken":"synthetic-native-security-refresh", "expiresAt":4102444800000i64,"scopes":["user:inference"]
    }}});
    let tokens = from_export(ProviderFamily::Anthropic, &export, None).unwrap();
    let record = a.accounts().save(ProviderFamily::Anthropic, Channel::Subscription, "Synthetic native security".into(), SecretSyncScope::Fleet, SecretMaterial::OAuth(tokens), None).await.unwrap();
    let private_session = "PRIVATE_NATIVE_SESSION_MUST_NOT_REPLICATE";
    std::fs::create_dir_all(a.dir.path().join("native-profiles/session")).unwrap();
    std::fs::write(a.dir.path().join("native-profiles/session/history.jsonl"), private_session).unwrap();
    exchange(&a, &b).await; b.sync().tick().await.unwrap();
    let Some(SecretMaterial::OAuth(imported)) = b.accounts().vault.get(&record.secret).await.unwrap() else { panic!("encrypted native credential was not activated"); };
    assert_eq!(noli_gateway::auth::native::export(ProviderFamily::Anthropic, &imported).unwrap(), export);
    let secrets = ["synthetic-native-security-access", "synthetic-native-security-refresh", private_session];
    assert_absent(&a.mesh.capture.lock(), &secrets); assert_absent(&b.mesh.capture.lock(), &secrets);
    assert!(!b.dir.path().join("native-profiles/session/history.jsonl").exists());
    assert!(!b.sync().may_refresh(&record.id), "recipient is not a second refresh owner");
    revoke(&a, &b, &record).await;
    assert!(b.accounts().vault.get(&record.secret).await.unwrap().is_none(), "revocation removes synchronized native credentials, not just UI state");
}

#[tokio::test]
#[ignore = "real official clients; invoke only via scripts/qualify-native-clients.mjs"]
async fn official_login_crosses_encrypted_mesh_and_native_refresh_fences_revoked_peer() {
    qualify_official_mesh(ProviderFamily::OpenAi).await;
}

#[tokio::test]
#[ignore = "real official Claude client; invoke only via scripts/qualify-native-clients.mjs"]
async fn adversarial_claude_official_login_mesh_refresh_and_revocation() {
    qualify_official_mesh(ProviderFamily::Anthropic).await;
}

async fn qualify_official_mesh(family: ProviderFamily) {
    assert_eq!(std::env::var("NOLI_SYNTHETIC_NAMESPACE").as_deref(), Ok("1"));
    let path = std::env::var_os("NOLI_NATIVE_QUALIFICATION_CONFIG").expect("qualification configuration required");
    let selected: SelectedRuntime = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    for path in [&selected.runtime, &selected.claude, &selected.codex, &selected.sdk] { assert!(path.is_absolute()); }
    println!("native_mesh_stage:starting_servers");
    let routes = Routes::default();
    let a = Node::new("native-official-a", &routes, selected.clone());
    let b = Node::new("native-official-b", &routes, selected);
    assert!(mesh_rpc(&a, &b, GatewaySyncPayload(serde_json::to_value(a.replica().bootstrap().await.unwrap()).unwrap())).await.is_err(), "unpaired servers cannot exchange credentials");
    pair(&a, &b).await;
    let cancel = CancellationToken::new();
    println!("native_mesh_stage:official_login");
    let login_started_ms = crate::reactor::now_ms();
    let tokens = a.native.login(family, &AccountId::new("synthetic-official-login"), Default::default(), Arc::new(|_| {}), &cancel).await.expect("real official native login must complete");
    let access_canary = tokens.access.to_string();
    let refresh_canary = tokens.refresh.as_deref().unwrap().to_owned();
    let issued_expiry_ms = tokens.expires_ms;
    let (record, _) = a.accounts().save_login(family, Channel::Subscription, "Synthetic official login".into(), SecretSyncScope::Fleet, SecretMaterial::OAuth(tokens), None, &cancel).await.unwrap().unwrap();
    exchange(&a, &b).await; b.sync().tick().await.unwrap();
    println!("native_mesh_stage:recipient_native_import");
    assert_ne!(a.dir.path(), b.dir.path());
    assert_ne!(a.mesh.id, b.mesh.id);
    a.usable_native_import(&record).await;
    if family == ProviderFamily::Anthropic {
        a.sync().tick().await.unwrap(); exchange(&a, &b).await; b.sync().tick().await.unwrap();
    }
    let stale = b.usable_native_import(&record).await;
    assert!(a.sync().may_refresh(&record.id));
    assert!(!b.sync().may_refresh(&record.id));
    let Some(SecretMaterial::OAuth(follower_before)) = b.accounts().vault.get(&record.secret).await.unwrap() else { panic!("synchronized native credential required"); };
    let nonowner = b.sync().clone();
    let account = record.id.clone();
    assert!(b.native.refresh(&record, &follower_before, true, NativeRefreshContext {
        proxy: None, valid: Arc::new(move || nonowner.may_refresh(&account)),
    }, &cancel).await.is_err(), "the actual nonowner lease gate must deny direct native token rotation");
    if family == ProviderFamily::Anthropic {
        // Only the issuer returned a short expires_in. Every profile/vault uses
        // the actual official client's export; no expiry or token is rewritten.
        assert!(issued_expiry_ms > login_started_ms && issued_expiry_ms - login_started_ms < 30_000, "issuer-owned short native login lifetime must be observed");
        let Some(SecretMaterial::OAuth(owner)) = a.accounts().vault.get(&record.secret).await.unwrap() else { panic!("natural renewal must be durable"); };
        assert_ne!(owner.access.as_str(), access_canary.as_str(), "normal near-expiry access must cause actual official renewal");
        assert_ne!(owner.refresh.as_deref().unwrap().as_str(), refresh_canary.as_str(), "official rotating refresh state must be durable");
        assert_eq!(owner.access, follower_before.access, "encrypted replication adopts the exact naturally renewed owner token");
        assert_eq!(owner.refresh, follower_before.refresh);
        assert!(owner.expires_ms > issued_expiry_ms, "the official issuer's renewed lifetime extends expiry");
        assert!(a.accounts().access.force_refresh(&record.id).await.is_err(), "unsupported far-from-expiry forced Claude renewal must fail honestly");
        assert!(b.accounts().access.force_refresh(&record.id).await.is_err(), "a follower cannot manufacture successful forced native rotation");
        let Some(SecretMaterial::OAuth(after)) = a.accounts().vault.get(&record.secret).await.unwrap() else { panic!("unsupported forced rotation cannot fabricate credentials"); };
        assert_eq!(after.access, owner.access);
        assert_eq!(after.refresh, owner.refresh);
        let captured = a.mesh.capture.lock().len() + b.mesh.capture.lock().len();
        assert!(captured > 0);
        let secrets = [access_canary.as_str(), refresh_canary.as_str(), owner.access.as_str(), owner.refresh.as_deref().unwrap().as_str()];
        assert_absent(&a.mesh.capture.lock(), &secrets); assert_absent(&b.mesh.capture.lock(), &secrets);
        println!("native_mesh_stage:peer_revocation");
        revoke(&a, &b, &record).await;
        assert!(b.accounts().vault.get(&record.secret).await.unwrap().is_none());
        let adapter = NativeAdapter::new(Arc::new(noli_gateway::provider::anthropic::AnthropicAdapter::new().unwrap()), b.native.clone());
        assert!(adapter.discover(&stale, &cancel).await.is_err(), "revocation fences previously usable native Claude contexts");
        println!("native_mesh_observed:{}", serde_json::json!({"serverInstances":2,"family":family,"physicalHosts":1,"isolatedLab":true,"productionDeployment":false,
            "transport":"real Noli Mesh control IPC, MeshListener, authenticated RPC and signed encrypted SecretSync",
            "meshDials":a.mesh.dials.load(Ordering::SeqCst)+b.mesh.dials.load(Ordering::SeqCst),"capturedEncryptedBytes":captured,
            "recipientNativeImports":1,"refreshOwnerOnly":true,"naturalOwnerRotation":true,"unsupportedForcedRenewalDenied":true,
            "directNonownerRefreshDenied":true,"revokedPeerDenied":true,"issuerOwnedExpiry":true}));
        return;
    }
    println!("native_mesh_stage:follower_owner_demand");
    b.accounts().access.force_refresh(&record.id).await.expect("a follower must demand renewal from the authenticated lease holder and adopt its rotation");
    let Some(SecretMaterial::OAuth(demanded_owner)) = a.accounts().vault.get(&record.secret).await.unwrap() else { panic!("owner rotation must be durable"); };
    let Some(SecretMaterial::OAuth(demanded_follower)) = b.accounts().vault.get(&record.secret).await.unwrap() else { panic!("demanded owner rotation must reach follower"); };
    assert_ne!(demanded_owner.access, follower_before.access, "the real lease owner must rotate on follower demand");
    assert_eq!(demanded_owner.access, demanded_follower.access, "the requesting follower adopts the exact owner's real access rotation");
    assert_eq!(demanded_owner.refresh, demanded_follower.refresh, "the requesting follower adopts the exact owner's renewable state");
    assert!(a.sync().may_refresh(&record.id));
    assert!(!b.sync().may_refresh(&record.id));
    println!("native_mesh_stage:owner_native_refresh");
    a.accounts().access.force_refresh(&record.id).await.expect("refresh owner must use official native renewal");
    a.sync().tick().await.unwrap(); exchange(&a, &b).await; b.sync().tick().await.unwrap();
    let Some(SecretMaterial::OAuth(rotated)) = b.accounts().vault.get(&record.secret).await.unwrap() else { panic!("official rotated credential did not synchronize"); };
    assert_ne!(rotated.access.as_str(), access_canary, "actual native rotation, not re-export of the same credential");
    assert_ne!(rotated.refresh.as_deref().unwrap().as_str(), refresh_canary.as_str(), "native rotating refresh token propagates");
    let rotated_access = rotated.access.to_string();
    let rotated_refresh = rotated.refresh.as_deref().unwrap().to_owned();
    b.usable_native_import(&record).await;
    println!("native_mesh_stage:rotation_imported");
    let captured = a.mesh.capture.lock().len() + b.mesh.capture.lock().len();
    assert!(captured > 0);
    let secrets = [access_canary.as_str(), refresh_canary.as_str(), demanded_owner.access.as_str(), demanded_owner.refresh.as_deref().unwrap().as_str(), rotated_access.as_str(), rotated_refresh.as_str()];
    assert_absent(&a.mesh.capture.lock(), &secrets); assert_absent(&b.mesh.capture.lock(), &secrets);
    println!("native_mesh_stage:peer_revocation");
    revoke(&a, &b, &record).await;
    assert!(b.accounts().vault.get(&record.secret).await.unwrap().is_none());
    let api: Arc<dyn ProviderAdapter> = match family {
        ProviderFamily::Anthropic => Arc::new(noli_gateway::provider::anthropic::AnthropicAdapter::new().unwrap()),
        ProviderFamily::OpenAi => Arc::new(noli_gateway::provider::openai::OpenAiAdapter::new().unwrap()),
        _ => panic!("unsupported mesh qualification family"),
    };
    let adapter = NativeAdapter::new(api, b.native.clone());
    assert!(adapter.discover(&stale, &cancel).await.is_err(), "a previously usable native profile cannot outlive its revoked vault generation");
    println!("native_mesh_observed:{}", serde_json::json!({
        "serverInstances":2,"transport":"real Noli Mesh control IPC, MeshListener, authenticated RPC and signed encrypted SecretSync",
        "family":family,
        "physicalHosts":1,"isolatedLab":true,"productionDeployment":false,
        "meshDials":a.mesh.dials.load(Ordering::SeqCst)+b.mesh.dials.load(Ordering::SeqCst),
        "capturedEncryptedBytes":captured,"recipientNativeImports":2,"refreshOwnerOnly":true,"followerDemandedOwnerRotation":true,"directNonownerRefreshDenied":true,"revokedPeerDenied":true
    }));
}
