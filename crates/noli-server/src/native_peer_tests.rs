//! Disposable runtime proof for the retained native peer worker. The local
//! helper replaces only Mesh routing; RPC admission, stores and workers are real.
//! Built only for tests or the opt-in snapshot-profile smoke executable.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

const WAIT: Duration = Duration::from_secs(30);
type Routes = Arc<Mutex<BTreeMap<String, PathBuf>>>;

struct Node {
    _dir: Option<tempfile::TempDir>,
    runtime: Arc<Runtime>,
    id: String,
    ingress: PathBuf,
    outbound: Arc<Mutex<Vec<String>>>,
    inbound: Arc<Mutex<Vec<String>>>,
    network: Arc<Mutex<CancellationToken>>,
    dials: Arc<AtomicUsize>,
    capture: Arc<Mutex<Vec<u8>>>,
    stop: CancellationToken,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Node {
    async fn start(name: &str, digit: char, routes: &Routes) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::paths::ServerPaths::new(dir.path().join("srv"), dir.path().join("data"));
        let id: String = std::iter::repeat_n(digit, 64).collect();
        Self::start_at(name, id, paths, Some(dir), routes, false).await
    }

    async fn start_at(
        name: &str,
        id: String,
        paths: crate::paths::ServerPaths,
        dir: Option<tempfile::TempDir>,
        routes: &Routes,
        local_socket: bool,
    ) -> Self {
        paths.create().unwrap();
        let core = Arc::new(noli_core::Core::open(&paths.database()).unwrap());
        let hub = crate::hub::Hub::install(&core).unwrap();
        let secrets = Arc::new(crate::secrets::FileStore::new(
            paths.data.join("secrets.json"),
        ));
        let gateway = GatewayService::open_with_pricing_feed(
            &paths.data,
            secrets.clone(),
            "http://127.0.0.1:0/pricing".into(),
        )
        .unwrap();
        let runtime = Runtime::with_factory_and_gateway(
            core.clone(),
            crate::runtime::RuntimeConfig {
                identity: crate::runtime::ServerIdentity {
                    server_id: name.into(),
                    server_version: "smoke".into(),
                    started_ms: 0,
                },
                data_dir: paths.data.clone(),
                host: noli_host::Host::local(),
                launcher: Arc::new(noli_adapter_omp::LocalLauncher {
                    binary: None,
                    path: None,
                }),
                omp_path: None,
                secrets,
                live: Arc::new(|_, _| {}),
            },
            Arc::new(|launcher| {
                Arc::new(
                    noli_adapter_omp::OmpAdapter::with_launcher(
                        launcher,
                        noli_adapter_omp::OmpConfig::default(),
                    )
                    .with_registered_bridge(),
                )
            }),
            Some(gateway),
        )
        .unwrap();
        let stop = CancellationToken::new();
        let auth = crate::auth::Authenticator::for_current_user(Arc::new(crate::auth::NoTokens)).unwrap();
        let shared = Arc::new(crate::rpc::Shared {
            runtime: runtime.clone(),
            core,
            hub,
            sessions: crate::rpc::Sessions::new(auth.tokens().clone()),
            descriptor: crate::descriptor(name, &auth),
            auth,
            inflight: Arc::default(),
            limits: noli_wire::Limits::DEFAULT,
            shutdown: stop.clone(),
        });
        let listener = crate::mesh::MeshListener::bind(&paths).unwrap();
        let mesh_shared = shared.clone();
        let mut tasks = vec![tokio::spawn(async move {
            crate::rpc::serve(listener, mesh_shared).await.unwrap();
        })];
        if local_socket {
            let listener = crate::listener::UnixSocketListener::bind(&paths.socket()).unwrap();
            tasks.push(tokio::spawn(async move {
                crate::rpc::serve(listener, shared).await.unwrap();
            }));
        }
        let ingress = crate::mesh::ingress_path(&paths);
        routes.lock().insert(id.clone(), ingress.clone());
        let outbound = Arc::new(Mutex::new(Vec::new()));
        let inbound = Arc::new(Mutex::new(Vec::new()));
        let network = Arc::new(Mutex::new(CancellationToken::new()));
        let dials = Arc::new(AtomicUsize::new(0));
        let capture = Arc::new(Mutex::new(Vec::new()));
        let control = crate::mesh::control_path(&paths);
        crate::mesh::remove_socket(&control);
        let helper_listener = UnixListener::bind(&control).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&control, std::fs::Permissions::from_mode(0o600)).unwrap();
        tasks.push(tokio::spawn(helper(
            helper_listener,
            id.clone(),
            routes.clone(),
            outbound.clone(),
            inbound.clone(),
            network.clone(),
            dials.clone(),
            capture.clone(),
        )));
        runtime.start_native_mesh(noli_mesh::MeshClient::new(control));
        runtime.gateway.attach_runtime(Arc::downgrade(&runtime));
        runtime
            .gateway
            .start_replica_with(Arc::downgrade(&runtime), Duration::from_millis(50));
        Self {
            _dir: dir,
            runtime,
            id,
            ingress,
            outbound,
            inbound,
            network,
            dials,
            capture,
            stop,
            tasks,
        }
    }

    fn replica(&self) -> &Arc<ReplicaService> {
        self.runtime.gateway.replica().unwrap()
    }
    fn exchanges(&self) -> usize {
        self.replica().native_exchanges.load(Ordering::Relaxed)
    }
    fn dials(&self) -> usize {
        self.dials.load(Ordering::Relaxed)
    }
    fn messages(&self) -> usize {
        self.capture
            .lock()
            .windows(b"gateway.sync".len())
            .filter(|part| *part == b"gateway.sync")
            .count()
    }
    async fn authorize(&self, peer: &Self) {
        self.runtime
            .native_settings
            .authorize(
                peer.id.clone(),
                peer.runtime.native_settings.identity().await.unwrap(),
                "native-smoke".into(),
                peer.id.clone(),
                true,
            )
            .await
            .unwrap();
    }
    async fn preference(&self, seconds: u32) {
        use noli_ui_api::{
            PreferenceChange, PreferenceEdit, PreferenceKey, PreferenceScope, PreferenceValue,
            PreferencesApply,
        };
        let snapshot = self.runtime.get_preferences().await.unwrap();
        self.runtime
            .apply_preferences(PreferencesApply {
                expected: snapshot.revision,
                scope: PreferenceScope::Fleet,
                edits: vec![PreferenceEdit {
                    key: PreferenceKey::RefreshIntervalSecs,
                    change: PreferenceChange::Set(PreferenceValue::RefreshIntervalSecs(seconds)),
                }],
            })
            .await
            .unwrap();
        assert_eq!(
            self.runtime
                .core()
                .settings()
                .unwrap()
                .0
                .refresh_interval_secs,
            seconds
        );
    }
    async fn publish(&self, profile: &str, path: &str, text: &str) {
        self.runtime
            .native_settings
            .content_publish(
                profile,
                noli_ui_api::NativeResourceKind::Rules,
                format!("agent/rules/{path}"),
                text.into(),
                &format!("{:x}", Sha256::digest(text.as_bytes())),
            )
            .await
            .unwrap();
    }
    async fn has_content(&self, profile: &str, path: &str, text: &str) -> bool {
        let path = format!("agent/rules/{path}");
        let state = self
            .runtime
            .native_settings
            .content_status(profile)
            .await
            .unwrap();
        state["items"].as_array().unwrap().iter().any(|item| {
            item["path"] == path
                && item["candidates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|candidate| candidate["content"] == text)
        })
    }
    async fn policy(&self) {
        self.replica()
            .transaction(|db, membership, signer| {
                noli_gateway::policy::replicate::append(
                    db,
                    membership,
                    signer,
                    "fleet".into(),
                    "/schedule".into(),
                    noli_gateway::replica::DesiredValue::Set(json!("take_turns")),
                    1,
                )?;
                Ok(())
            })
            .await
            .unwrap();
        self.replica().wake();
    }
    async fn stop(self) {
        self.stop.cancel();
        self.network.lock().cancel();
        self.runtime.shutdown().await;
        for task in self.tasks {
            task.abort();
        }
    }
}

/// Private controls for the opt-in Pool-owned browser fixture. Preference edits
/// use the production DTO and Runtime; the browser itself reads A over RPC.
#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum FixtureRequest {
    Status,
    Partition,
    Reconnect,
    PeerEdit { request: noli_ui_api::PreferencesApply },
    Revoke,
    Authorize,
    Shutdown,
}

fn fixture_paths() -> std::io::Result<(PathBuf, crate::paths::ServerPaths)> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let invalid = || std::io::Error::other("Use the isolated preference browser fixture environment");
    if std::env::var("NOLI_NATIVE_PEER_FIXTURE").as_deref() != Ok("1")
        || std::env::var("NOLI_SECRET_STORE").as_deref() != Ok("file")
    {
        return Err(invalid());
    }
    let root = PathBuf::from(std::env::var_os("NOLI_SMOKE_ROOT").ok_or_else(invalid)?).canonicalize()?;
    let temporary = std::env::temp_dir().canonicalize()?;
    let system_temporary = PathBuf::from("/tmp").canonicalize()?;
    if (!root.starts_with(&temporary) && !root.starts_with(&system_temporary))
        || !root.file_name().is_some_and(|name| name.to_string_lossy().starts_with("noli-preferences-runtime-"))
    {
        return Err(invalid());
    }
    let metadata = std::fs::metadata(&root)?;
    if metadata.uid() != nix::unistd::getuid().as_raw() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(invalid());
    }
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(invalid)?).canonicalize()?;
    let paths = crate::paths::ServerPaths::from_env()?;
    if !home.starts_with(&root)
        || paths.dir.canonicalize()? != root.join("server")
        || paths.data.canonicalize()? != root.join("data")
    {
        return Err(invalid());
    }
    // Reject symlinked peer directories before any helper changes permissions.
    for name in ["peer-server", "peer-data"] {
        let path = root.join(name);
        match path.symlink_metadata() {
            Ok(metadata) if !metadata.is_dir() || metadata.file_type().is_symlink() => return Err(invalid()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok((root, paths))
}

async fn fixture_status(a: &Node, b: &Node, routes: &Routes) -> std::io::Result<Value> {
    let local = a.runtime.get_preferences().await.map_err(std::io::Error::other)?;
    let peer = b.runtime.get_preferences().await.map_err(std::io::Error::other)?;
    let partitioned = !routes.lock().contains_key(&b.id);
    Ok(json!({
        "pid": std::process::id(), "local_id": a.id, "peer_id": b.id,
        "partitioned": partitioned,
        "local": local, "peer": peer,
        "local_identity": a.runtime.native_settings.identity().await.map_err(std::io::Error::other)?,
        "peer_identity": b.runtime.native_settings.identity().await.map_err(std::io::Error::other)?,
        "local_dials": a.dials(), "peer_dials": b.dials(),
        "local_exchanges": a.exchanges(), "peer_exchanges": b.exchanges(),
        "gateway_messages": a.messages()
    }))
}

async fn fixture_action(
    request: FixtureRequest,
    root: &std::path::Path,
    a: &Node,
    b: &Node,
    routes: &Routes,
) -> std::io::Result<Value> {
    match request {
        FixtureRequest::Status | FixtureRequest::Shutdown => {}
        FixtureRequest::Partition => {
            crate::paths::write_atomic(&root.join("fixture-partitioned"), b"partitioned\n", 0o600)?;
            routes.lock().remove(&b.id);
            a.network.lock().cancel();
            tokio::time::timeout(WAIT, async {
                loop {
                    if a.runtime.native_settings.status().await.peers.iter()
                        .any(|peer| peer.instance_id == b.id && peer.status == "offline")
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }).await.map_err(|_| std::io::Error::other("Actual retained peer did not become offline"))?;
        }
        FixtureRequest::Reconnect => {
            match std::fs::remove_file(root.join("fixture-partitioned")) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            *a.network.lock() = CancellationToken::new();
            routes.lock().insert(b.id.clone(), b.ingress.clone());
            a.replica().wake();
            b.replica().wake();
        }
        FixtureRequest::PeerEdit { request } => {
            let snapshot = b.runtime.apply_preferences(request).await.map_err(std::io::Error::other)?;
            return Ok(serde_json::to_value(snapshot)?);
        }
        FixtureRequest::Revoke => {
            b.runtime.native_settings.revoke(&a.id).await.map_err(std::io::Error::other)?;
        }
        FixtureRequest::Authorize => {
            a.authorize(b).await;
            b.authorize(a).await;
        }
    }
    fixture_status(a, b, routes).await
}

/// Runs only as the executable child of the real client Pool. The owner pipe,
/// instance locks, RPC admission, signed stores and replica worker are real.
/// Both node directories remain in the isolated root after controlled restarts.
///
/// `fixture-control.sock` is same-user, mode 0600. Each JSON line has an `op`:
/// `status`, `partition`, `reconnect`, `peer_edit`, `revoke`, `authorize`, or
/// `shutdown`. `peer_edit` also has a `request` containing `PreferencesApply`;
/// its expected revision comes from `status.value.peer.revision`. Responses
/// are `{ok:true,value:...}` or `{ok:false,error:...}`. Status returns actual
/// snapshots, public identities and transport counters, never browser state.
/// Revocation is B revoking A, without changing Gateway pairing. Partition
/// state and signed authorization survive restart. `authorize` is an explicit
/// new grant, not a restart side effect. This does not certify enrolled Mesh
/// transport or packaged application behavior.
pub async fn run_browser_fixture() -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let (root, paths) = fixture_paths()?;
    paths.create()?;
    let local_lock = crate::instance::InstanceLock::acquire(&paths).map_err(std::io::Error::other)?;
    let peer_paths = crate::paths::ServerPaths::new(root.join("peer-server"), root.join("peer-data"));
    peer_paths.create()?;
    let peer_lock = crate::instance::InstanceLock::acquire(&peer_paths).map_err(std::io::Error::other)?;
    let local_name = crate::paths::server_id(&paths)?;
    let peer_name = crate::paths::server_id(&peer_paths)?;
    let routes = Routes::default();
    let a = Node::start_at(&local_name, format!("{:x}", Sha256::digest(local_name.as_bytes())), paths.clone(), None, &routes, true).await;
    let b = Node::start_at(&peer_name, format!("{:x}", Sha256::digest(peer_name.as_bytes())), peer_paths.clone(), None, &routes, false).await;
    let authorized = root.join("fixture-authorized");
    if !authorized.exists() {
        a.authorize(&b).await;
        b.authorize(&a).await;
        crate::paths::write_atomic(&authorized, b"authorized\n", 0o600)?;
    }
    if root.join("fixture-partitioned").exists() {
        routes.lock().remove(&b.id);
        a.network.lock().cancel();
    }
    connect(&a, &b).await;
    // Browser consumers need the real startup probe, not only Core snapshots.
    tokio::try_join!(a.runtime.probe_server(false), b.runtime.probe_server(false))
        .map_err(std::io::Error::other)?;
    let control = root.join("fixture-control.sock");
    crate::mesh::remove_socket(&control);
    let listener = UnixListener::bind(&control)?;
    std::fs::set_permissions(&control, std::fs::Permissions::from_mode(0o600))?;
    let (owner_gone, mut owner_closed) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut input = std::io::stdin().lock();
        let mut buffer = [0_u8; 64];
        while matches!(input.read(&mut buffer), Ok(n) if n > 0) {}
        let _ = owner_gone.send(());
    });
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    eprintln!("{}", json!({"fixture_ready": control, "pid": std::process::id(), "root": root}));
    loop {
        let accepted = tokio::select! {
            _ = &mut owner_closed => break,
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            accepted = listener.accept() => accepted,
        };
        let (stream, _) = accepted?;
        if stream.peer_cred()?.uid() != nix::unistd::getuid().as_raw() {
            continue;
        }
        // Owner loss also cancels a stalled private control request.
        let shutdown = tokio::select! {
            _ = &mut owner_closed => break,
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            shutdown = async {
                // Private controls are bounded JSON lines, never public RPC.
                let mut reader = BufReader::new(stream).take(1024 * 1024 + 1);
                let mut line = String::new();
                let read = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await;
                let request = match read {
                    Ok(Ok(n)) if n <= 1024 * 1024 && line.ends_with('\n') => serde_json::from_str::<FixtureRequest>(&line),
                    _ => return false,
                };
                let shutdown = matches!(&request, Ok(FixtureRequest::Shutdown));
                let result = match request {
                    Ok(request) => fixture_action(request, &root, &a, &b, &routes).await,
                    Err(error) => Err(std::io::Error::other(error)),
                };
                let response = match result {
                    Ok(value) => json!({"ok": true, "value": value}),
                    Err(error) => json!({"ok": false, "error": error.to_string()}),
                };
                let mut stream = reader.into_inner().into_inner();
                let _ = tokio::time::timeout(Duration::from_secs(5), stream.write_all(format!("{response}\n").as_bytes())).await;
                shutdown
            } => shutdown,
        };
        if shutdown {
            break;
        }
    }
    drop(listener);
    a.stop().await;
    b.stop().await;
    for paths in [&paths, &peer_paths] {
        for socket in [paths.socket(), crate::mesh::ingress_path(paths), crate::mesh::control_path(paths)] {
            crate::mesh::remove_socket(&socket);
        }
    }
    crate::mesh::remove_socket(&control);
    drop(peer_lock);
    drop(local_lock);
    Ok(())
}
// Only this process-local helper knows the isolated ingress paths. It supplies
// the same authenticated controller preface that the supervised helper supplies.
#[allow(clippy::too_many_arguments)]
async fn helper(
    listener: UnixListener,
    id: String,
    routes: Routes,
    outbound: Arc<Mutex<Vec<String>>>,
    inbound: Arc<Mutex<Vec<String>>>,
    network: Arc<Mutex<CancellationToken>>,
    dials: Arc<AtomicUsize>,
    capture: Arc<Mutex<Vec<u8>>>,
) {
    while let Ok((stream, _)) = listener.accept().await {
        let (id, routes, outbound, inbound, dials, capture) = (
            id.clone(),
            routes.clone(),
            outbound.clone(),
            inbound.clone(),
            dials.clone(),
            capture.clone(),
        );
        let cancel = network.lock().child_token();
        tokio::spawn(async move {
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            if !matches!(stream.read_line(&mut line).await, Ok(n) if n > 0) {
                return;
            }
            let request: Value = serde_json::from_str(&line).unwrap();
            if request["op"] == "status" {
                let status = noli_mesh::MeshStatus {
                    enabled: true,
                    state: "online".into(),
                    auth_url: None,
                    error: None,
                    instance_id: id.clone(),
                    name: id.clone(),
                    peers: vec![],
                    pairings: vec![],
                    context_api: 0,
                    servers: outbound
                        .lock()
                        .iter()
                        .map(|peer| noli_mesh::PairedServer {
                            instance_id: peer.clone(),
                            peer_id: peer.clone(),
                            name: peer.clone(),
                        })
                        .collect(),
                    controllers: inbound
                        .lock()
                        .iter()
                        .map(|peer| noli_mesh::Controller {
                            controller_id: peer.clone(),
                            name: peer.clone(),
                            created_ms: 0,
                            generation: GENERATION.into(),
                        })
                        .collect(),
                };
                let _ = stream
                    .get_mut()
                    .write_all(format!("{}\n", json!({"ok":true,"value":status})).as_bytes())
                    .await;
                return;
            }
            if request["op"] != "dial" {
                return;
            }
            dials.fetch_add(1, Ordering::Relaxed);
            let target = request["instance_id"]
                .as_str()
                .and_then(|peer| routes.lock().get(peer).cloned());
            let mut stream = stream.into_inner();
            let Some(target) = target else {
                let _ = stream
                    .write_all(b"{\"ok\":false,\"error\":\"isolated peer offline\"}\n")
                    .await;
                return;
            };
            let Ok(mut peer) = UnixStream::connect(target).await else {
                return;
            };
            if peer
                .write_all(format!("{{\"version\":1,\"controller_id\":\"{id}\"}}\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
            if stream
                .write_all(b"{\"ok\":true,\"value\":null}\n")
                .await
                .is_err()
            {
                return;
            }
            tokio::select! { _ = cancel.cancelled() => {}, _ = splice(stream, peer, capture) => {} }
        });
    }
}

async fn splice(a: UnixStream, b: UnixStream, capture: Arc<Mutex<Vec<u8>>>) {
    async fn copy(
        mut from: tokio::net::unix::OwnedReadHalf,
        mut to: tokio::net::unix::OwnedWriteHalf,
        capture: Arc<Mutex<Vec<u8>>>,
    ) {
        let mut bytes = [0; 16384];
        loop {
            match from.read(&mut bytes).await {
                Ok(0) | Err(_) => {
                    let _ = to.shutdown().await;
                    return;
                }
                Ok(n) => {
                    capture.lock().extend_from_slice(&bytes[..n]);
                    if to.write_all(&bytes[..n]).await.is_err() {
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

/// The fake helper's grant generation for every incoming controller.
const GENERATION: &str = "generation-1";

/// A pairs to B; B's owner allows A, a desktop, to replicate (noli#205).
async fn connect(a: &Node, b: &Node) {
    *b.inbound.lock() = vec![a.id.clone()];
    b.runtime.native_settings.gateway_replica_decide(&a.id, Some(GENERATION.into())).await.unwrap();
    *a.outbound.lock() = vec![b.id.clone()];
    a.replica().wake();
    b.replica().wake();
}

async fn until(mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("retained worker converges before deadline");
}

async fn settle(a: &Node, b: &Node) {
    tokio::time::timeout(WAIT, async {
        loop {
            let before = (a.exchanges(), b.exchanges(), a.messages());
            tokio::time::sleep(Duration::from_millis(750)).await;
            if before == (a.exchanges(), b.exchanges(), a.messages()) {
                return;
            }
        }
    })
    .await
    .expect("native acknowledgements settle");
}

/// A's retained session parked on the watch B holds with nothing to send: park
/// counts for both sides and A's captured message count, read twice to be
/// stable. Both parked means every request A sent has been captured and B owes
/// no reply, so an idle window measured from here sees only new traffic. A
/// quiet interval (`settle`) cannot prove that on a loaded machine (#274).
async fn parked(a: &Node, b: &Node) -> ((u64, usize), (u64, usize), usize) {
    tokio::time::timeout(WAIT, async {
        loop {
            let observed = (a.replica().session_parks.snapshot(), b.replica().watch_parks.snapshot(), a.messages());
            if observed.0.1 > 0 && observed.1.1 > 0
                && (a.replica().session_parks.snapshot(), b.replica().watch_parks.snapshot(), a.messages()) == observed
            {
                return observed;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the retained v1 watch parks")
}

/// The same park, message count and exchange counts across a sleep. A wake or
/// reply already in flight when the park was first read (such as B's watch
/// answering the native revision B just merged) runs during the sleep and
/// changes the snapshot, so an unchanged one proves both peers idle before an
/// idle assertion. A quiet interval alone does not on a loaded machine (#274).
async fn quiescent(a: &Node, b: &Node) {
    tokio::time::timeout(WAIT, async {
        loop {
            let idle = (parked(a, b).await, a.exchanges(), b.exchanges());
            tokio::time::sleep(Duration::from_millis(250)).await;
            if (parked(a, b).await, a.exchanges(), b.exchanges()) == idle {
                return;
            }
        }
    })
    .await
    .expect("the retained pair goes idle");
}

async fn modern() -> Value {
    let routes = Routes::default();
    let a = Node::start("native-smoke-a", 'a', &routes).await;
    let b = Node::start("native-smoke-b", 'b', &routes).await;
    connect(&a, &b).await;
    until(async || {
        !a.runtime
            .native_settings
            .gateway_membership_status()
            .await
            .peers
            .is_empty()
    })
    .await;
    settle(&a, &b).await;
    let initial_dials = a.dials();
    assert_eq!(
        a.exchanges(),
        0,
        "Gateway pairing is not native authorization"
    );
    assert!(a.runtime.native_settings.encode_for(&b.id).await.is_err());
    assert!(b.runtime.native_settings.encode_for(&a.id).await.is_err());
    a.authorize(&b).await;
    b.authorize(&a).await;
    a.preference(300).await;
    until(async || b.runtime.core().settings().unwrap().0.refresh_interval_secs == 300).await;
    a.publish("profile.one", "local.md", "Local retained worker wake.\n")
        .await;
    a.publish(
        "profile.two",
        "cross-profile.md",
        "Causal history spans profiles.\n",
    )
    .await;
    until(async || {
        b.has_content(
            "profile.two",
            "cross-profile.md",
            "Causal history spans profiles.\n",
        )
        .await
    })
    .await;
    assert!(
        b.has_content("profile.one", "local.md", "Local retained worker wake.\n")
            .await
    );
    b.preference(420).await;
    b.publish(
        "profile.two",
        "remote.md",
        "Incoming-only remote watch wake.\n",
    )
    .await;
    until(async || {
        a.runtime.core().settings().unwrap().0.refresh_interval_secs == 420
            && a.has_content(
                "profile.two",
                "remote.md",
                "Incoming-only remote watch wake.\n",
            )
            .await
    })
    .await;
    assert_eq!(
        b.dials(),
        0,
        "incoming-only peer cannot hide missing remote watch wakes with reverse dialing"
    );
    settle(&a, &b).await;
    assert_eq!(
        a.dials(),
        initial_dials,
        "local and remote mutations use the original retained connection"
    );
    let idle = parked(&a, &b).await;
    let before = (
        a.exchanges(),
        b.exchanges(),
        a.dials(),
        b.dials(),
        a.messages(),
    );
    tokio::time::sleep(Duration::from_secs(11)).await;
    let after = (
        a.exchanges(),
        b.exchanges(),
        a.dials(),
        b.dials(),
        a.messages(),
    );
    assert_eq!(
        before, after,
        "more than one old polling interval stays quiet"
    );
    assert_eq!(parked(&a, &b).await, idle, "the same watch stayed parked throughout");

    // Interrupt the actual retained connection while both durable stores live.
    routes.lock().remove(&b.id);
    a.network.lock().cancel();
    until(async || {
        a.runtime
            .native_settings
            .status()
            .await
            .peers
            .iter()
            .any(|peer| peer.instance_id == b.id && peer.status == "offline")
    })
    .await;
    b.preference(540).await;
    b.publish(
        "profile.one",
        "offline.md",
        "Reconnect must catch this durable edit.\n",
    )
    .await;
    assert_ne!(
        a.runtime.core().settings().unwrap().0.refresh_interval_secs,
        540
    );
    routes.lock().insert(b.id.clone(), b.ingress.clone());
    *a.network.lock() = CancellationToken::new();
    until(async || {
        a.runtime.core().settings().unwrap().0.refresh_interval_secs == 540
            && a.has_content(
                "profile.one",
                "offline.md",
                "Reconnect must catch this durable edit.\n",
            )
            .await
    })
    .await;
    assert!(
        a.dials() > before.2,
        "catch-up uses a reconnected authenticated worker"
    );
    settle(&a, &b).await;
    b.runtime.native_settings.revoke(&a.id).await.unwrap();
    settle(&a, &b).await;
    b.policy().await;
    until(async || {
        a.runtime
            .gateway
            .store()
            .unwrap()
            .policy()
            .unwrap()
            .policy
            .schedule
            == noli_gateway::policy::ScheduleMode::TakeTurns
    })
    .await;
    let revoked_exchanges = a.exchanges();
    a.publish(
        "profile.one",
        "revoked.md",
        "Must not arrive after revocation.\n",
    )
    .await;
    a.preference(660).await;
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(a.exchanges(), revoked_exchanges);
    assert!(
        !b.has_content(
            "profile.one",
            "revoked.md",
            "Must not arrive after revocation.\n"
        )
        .await
    );
    assert_eq!(
        b.runtime.core().settings().unwrap().0.refresh_interval_secs,
        540
    );
    assert!(b.runtime.native_settings.encode_for(&a.id).await.is_err());
    b.authorize(&a).await;
    until(async || {
        b.has_content(
            "profile.one",
            "revoked.md",
            "Must not arrive after revocation.\n",
        )
        .await
            && b.runtime.core().settings().unwrap().0.refresh_interval_secs == 660
    })
    .await;
    settle(&a, &b).await;
    let report = json!({"case":"modern", "local_and_remote_wake":true, "mutation_redials":before.2-initial_dials, "complete_cross_profile_content":true, "core_preference_projection":true, "reconnect_catchup":true, "revocation_and_reauthorization":true, "gateway_survives_native_revocation":true, "idle_seconds":11, "idle_native_exchanges":after.0-before.0, "idle_redials":after.2-before.2, "idle_gateway_messages":after.4-before.4, "native_exchanges_total":a.exchanges(), "dials_total":a.dials(), "reverse_dials":b.dials()});
    a.stop().await;
    b.stop().await;
    report
}

async fn unsupported(legacy: bool) -> Value {
    let routes = Routes::default();
    let a = Node::start("unsupported-a", 'c', &routes).await;
    let b = Node::start("unsupported-b", 'd', &routes).await;
    b.replica()
        .native_watch_disabled
        .store(true, Ordering::Relaxed);
    b.replica().watch_disabled.store(legacy, Ordering::Relaxed);
    a.replica().legacy_interval_seconds.store(3, Ordering::Relaxed);
    b.replica().legacy_interval_seconds.store(3, Ordering::Relaxed);
    a.authorize(&b).await;
    b.authorize(&a).await;
    connect(&a, &b).await;
    until(async || {
        a.runtime
            .native_settings
            .status()
            .await
            .peers
            .iter()
            .any(|peer| peer.status == "unsupported" && peer.error.is_some())
    })
    .await;
    a.preference(300).await;
    a.publish(
        "profile.one",
        "unsupported.md",
        "No native polling fallback.\n",
    )
    .await;
    settle(&a, &b).await;
    // The v1 idle window starts from the parked watch, not a quiet interval.
    let idle = if legacy { None } else { Some(parked(&a, &b).await) };
    let dials = a.dials();
    let messages = a.messages();
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(a.exchanges(), 0);
    assert_eq!(a.dials(), dials);
    assert!(
        !b.has_content(
            "profile.one",
            "unsupported.md",
            "No native polling fallback.\n"
        )
        .await
    );
    if legacy {
        assert!(
            a.messages() > messages,
            "existing Gateway legacy timer remains"
        );
    } else {
        assert_eq!(
            a.messages(),
            messages,
            "v1 watch stays parked without native fallback"
        );
        assert_eq!(Some(parked(&a, &b).await), idle, "the same v1 watch stayed parked throughout");
    }
    // Exercise real Gateway mutation/replay even though native state is unsupported.
    b.policy().await;
    until(async || {
        a.runtime
            .gateway
            .store()
            .unwrap()
            .policy()
            .unwrap()
            .policy
            .schedule
            == noli_gateway::policy::ScheduleMode::TakeTurns
    })
    .await;
    let report = json!({"case":if legacy {"legacy_gateway"} else {"v1_watch"}, "unsupported_reported":true, "native_exchanges":a.exchanges(), "idle_redials":a.dials()-dials, "gateway_remote_replay":true, "native_fallback":false});
    a.stop().await;
    b.stop().await;
    report
}

/// Runs the production retained peer worker over disposable local Mesh ingress.
/// This does not certify a tailnet deployment or the packaged application.
pub async fn run_smoke() -> Value {
    let modern = modern().await;
    println!("{modern}");
    let old_watch = unsupported(false).await;
    println!("{old_watch}");
    let legacy = unsupported(true).await;
    println!("{legacy}");
    json!({"native_peer_smoke":"passed", "transport":"isolated local Mesh helper", "cases":[modern, old_watch, legacy]})
}

/// Exercises the retained worker after visible replacement followed by a
/// reported durability failure. Neither peer gets an unrelated mutation wake.
pub async fn run_content_fault_smoke() -> Value {
    let routes = Routes::default();
    let a = Node::start("content-fault-a", 'e', &routes).await;
    let b = Node::start("content-fault-b", 'f', &routes).await;
    a.authorize(&b).await;
    b.authorize(&a).await;
    connect(&a, &b).await;
    a.publish(
        "faults",
        "control.md",
        "Positive control reaches the real peer.\n",
    )
    .await;
    until(async || {
        b.has_content(
            "faults",
            "control.md",
            "Positive control reaches the real peer.\n",
        )
        .await
    })
    .await;
    quiescent(&a, &b).await;
    let dials = (a.dials(), b.dials());
    for (origin, consumer, direction) in [(&a, &b, "local"), (&b, &a, "remote")] {
        let store = &origin.runtime.native_settings;
        let mut revision = store.replication_revision();
        let before = (a.exchanges(), b.exchanges());
        let text = "A failed pre-rename attempt must stay private.\n";
        let path = format!("agent/rules/{direction}-before.md");
        store.content.persist_fault.store(1, Ordering::SeqCst);
        let error = store
            .content_publish(
                "faults",
                noli_ui_api::NativeResourceKind::Rules,
                &path,
                text.into(),
                &format!("{:x}", Sha256::digest(text.as_bytes())),
            )
            .await
            .unwrap_err();
        assert!(error.contains("Cannot persist"));
        assert!(
            !revision.has_changed().unwrap(),
            "pre-rename failure is not a replication change"
        );
        assert!(
            !origin
                .has_content("faults", &format!("{direction}-before.md"), text)
                .await
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            (a.exchanges(), b.exchanges()),
            before,
            "pre-rename error cannot exchange unchanged state"
        );

        let text = "Adopted post-rename content must wake the retained peer.\n";
        let path = format!("agent/rules/{direction}-after.md");
        store.content.persist_fault.store(2, Ordering::SeqCst);
        let error = store
            .content_publish(
                "faults",
                noli_ui_api::NativeResourceKind::Rules,
                &path,
                text.into(),
                &format!("{:x}", Sha256::digest(text.as_bytes())),
            )
            .await
            .unwrap_err();
        assert!(
            error.contains("directory durability could not be confirmed"),
            "the caller must still receive the durability error"
        );
        assert!(
            origin
                .has_content("faults", &format!("{direction}-after.md"), text)
                .await,
            "visible committed state is adopted, not rolled back"
        );
        let disk: Value = serde_json::from_slice(
            &std::fs::read(origin._dir.as_ref().unwrap().path().join("data/native-settings/content.json")).unwrap(),
        )
        .unwrap();
        assert!(
            disk["operations"]
                .as_object()
                .unwrap()
                .values()
                .any(|op| op["path"] == path)
        );
        tokio::time::timeout(Duration::from_secs(3), async {
            while !consumer.has_content("faults", &format!("{direction}-after.md"), text).await {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.expect("adopted post-rename content must reach the retained consumer without an unrelated wake");
        assert!(revision.has_changed().unwrap());
        quiescent(&a, &b).await;
        revision.borrow_and_update();
        store
            .merge_content_from(
                &consumer.id,
                consumer
                    .runtime
                    .native_settings
                    .encode_content_for(&origin.id)
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            !revision.has_changed().unwrap(),
            "duplicate receipt does not invent another operation revision"
        );
    }
    let exchanges = (a.exchanges(), b.exchanges());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!((a.exchanges(), b.exchanges()), exchanges);
    assert_eq!((a.dials(), b.dials()), dials);
    let report = json!({"native_content_fault_smoke":"passed", "pre_rename_failures":2, "post_rename_errors_preserved":2, "retained_consumers_updated":2, "local_and_remote_wake":true, "duplicate_wakes":0, "idle_native_exchanges":0, "redials":0});
    a.stop().await;
    b.stop().await;
    report
}

#[cfg(test)]
#[tokio::test]
async fn native_content_fault_retained_consumers() {
    run_content_fault_smoke().await;
}

#[cfg(test)]
#[tokio::test]
async fn native_peer_retained_runtime_smoke() {
    run_smoke().await;
}

#[cfg(test)]
#[test]
fn native_watch_keeps_closed_v1_codecs_unchanged() {
    let envelope = json!({"protocol":1,"group":"fleet","sender":"peer","frontier":{},"authors":{},"operations":[],"more":false});
    let mut reply =
        json!({"gateway_watch":1,"revision":"x","envelope":envelope,"telemetry_revision":"x"});
    assert!(
        serde_json::from_value::<WatchReply>(reply.clone()).is_ok(),
        "positive control accepts the closed v1 reply"
    );
    reply["native_revision"] = json!(1);
    assert!(serde_json::from_value::<WatchReply>(reply).is_err());
    let mut request = json!({"gateway_watch":1,"after":null,"envelope":envelope});
    assert!(serde_json::from_value::<WatchRequest>(request.clone()).is_ok());
    request["native_after"] = json!(1);
    assert!(serde_json::from_value::<WatchRequest>(request).is_err());
    assert!(
        serde_json::from_value::<NativeWatchCapabilities>(
            json!({"native_watch_capabilities":1,"omp_sync_exchange":1,"extra":true})
        )
        .is_err()
    );
}

#[cfg(test)]
#[tokio::test]
async fn native_content_notifies_only_durable_changes() {
    let dir = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(&dir.path().join("a"), "a".into()).unwrap();
    let b = NativeSettingsStore::open(&dir.path().join("b"), "b".into()).unwrap();
    a.authorize(
        "b".into(),
        b.identity().await.unwrap(),
        "fleet".into(),
        "b".into(),
        true,
    )
    .await
    .unwrap();
    b.authorize(
        "a".into(),
        a.identity().await.unwrap(),
        "fleet".into(),
        "a".into(),
        true,
    )
    .await
    .unwrap();
    let mut a_revision = a.replication_revision();
    let mut b_revision = b.replication_revision();
    let text = "Durable authored rule.\n";
    let hash = format!("{:x}", Sha256::digest(text.as_bytes()));
    a.content_publish(
        "first",
        noli_ui_api::NativeResourceKind::Rules,
        "agent/rules/rule.md",
        text.into(),
        &hash,
    )
    .await
    .unwrap();
    assert!(a_revision.has_changed().unwrap());
    a_revision.borrow_and_update();
    b.merge_content_from("a", a.encode_content_for("b").await.unwrap())
        .await
        .unwrap();
    assert!(b_revision.has_changed().unwrap());
    b_revision.borrow_and_update();
    b.merge_content_from("a", a.encode_content_for("b").await.unwrap())
        .await
        .unwrap();
    assert!(
        !b_revision.has_changed().unwrap(),
        "duplicate merge does not wake the worker"
    );
    assert!(
        a.content_publish(
            "second",
            noli_ui_api::NativeResourceKind::Rules,
            "agent/rules/rule.md",
            text.into(),
            "stale"
        )
        .await
        .is_err()
    );
    assert!(
        !a_revision.has_changed().unwrap(),
        "failed publication does not notify"
    );
    use std::os::unix::fs::PermissionsExt;
    let content_path = dir.path().join("a/native-settings/content.json");
    std::fs::set_permissions(&content_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        a.content_publish(
            "second",
            noli_ui_api::NativeResourceKind::Rules,
            "agent/rules/rule.md",
            text.into(),
            &hash
        )
        .await
        .is_err()
    );
    assert!(
        !a_revision.has_changed().unwrap(),
        "a failed durable commit cannot publish a revision"
    );
    std::fs::set_permissions(&content_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    a.content_remove(
        "first",
        noli_ui_api::NativeResourceKind::Rules,
        "agent/rules/rule.md",
        true,
    )
    .await
    .unwrap();
    assert!(a_revision.has_changed().unwrap());
}

/// Writes an icon operation the way builds before pairing-based icons did.
async fn legacy_icon(node: &Node, machine: &str, icon: noli_ui_api::MachineIcon) {
    let store = &node.runtime.native_settings;
    let key = crate::noli_preferences::encode_key(&noli_ui_api::PreferenceKey::MachineIcon { machine: machine.into() }).unwrap();
    let _writer = store.writer().await;
    let guard = store.state.clone().lock_owned().await;
    let mut next = guard.clone();
    next.sync.append(crate::noli_preferences::PROFILE, &key, crate::native_sync::DesiredValue::Set(json!({"field": "machine_icon", "value": icon}))).unwrap();
    drop(store.publish_async(guard, next).await.unwrap());
}

async fn set_icon(node: &Node, machine: &str, icon: noli_ui_api::MachineIcon) {
    use noli_ui_api::{PreferenceChange, PreferenceEdit, PreferenceKey, PreferenceScope, PreferenceValue, PreferencesApply};
    let store = &node.runtime.native_settings;
    store.preferences_apply(PreferencesApply {
        expected: store.preferences_snapshot().await.unwrap().revision,
        scope: PreferenceScope::Fleet,
        edits: vec![PreferenceEdit { key: PreferenceKey::MachineIcon { machine: machine.into() }, change: PreferenceChange::Set(PreferenceValue::MachineIcon(Some(icon))) }],
    }).await.unwrap();
}

async fn icon(node: &Node, machine: &str) -> Option<noli_ui_api::PreferenceValue> {
    let key = noli_ui_api::PreferenceKey::MachineIcon { machine: machine.into() };
    node.runtime.native_settings.preferences_snapshot().await.unwrap().entries.into_iter().find(|entry| entry.key == key).map(|entry| entry.effective)
}

async fn icon_peer_status(node: &Node, peer: &Node) -> Option<String> {
    node.runtime.native_settings.preferences_snapshot().await.unwrap().machine_icon_sync.peers.into_iter()
        .find(|item| item.instance_id == peer.id && item.authorized).map(|item| item.status)
}

/// noli#358: an icon chosen on A for a third machine reaches B, and B's choice
/// reaches A, through Mesh pairing alone. Settings sync is never authorized.
#[tokio::test]
async fn machine_icons_ride_pairing_in_both_directions_without_settings_sync() {
    use noli_ui_api::{MachineIcon, PreferenceValue};
    let routes = Routes::default();
    let a = Node::start("icon-fleet-a", 'e', &routes).await;
    let b = Node::start("icon-fleet-b", 'f', &routes).await;
    connect(&a, &b).await;
    until(async || icon_peer_status(&a, &b).await.is_some() && icon_peer_status(&b, &a).await.is_some()).await;
    set_icon(&a, "machine-c", MachineIcon::Star).await;
    until(async || icon(&b, "machine-c").await == Some(PreferenceValue::MachineIcon(Some(MachineIcon::Star)))).await;
    until(async || icon_peer_status(&a, &b).await.as_deref() == Some("applied")).await;
    // B only serves A's watch; its change reaches A through the watch revision.
    set_icon(&b, "machine-c", MachineIcon::Cloud).await;
    until(async || icon(&a, "machine-c").await == Some(PreferenceValue::MachineIcon(Some(MachineIcon::Cloud)))).await;
    for node in [&a, &b] {
        assert!(node.runtime.native_settings.status().await.group_id.is_none(), "settings sync stays unauthorized");
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn machine_icon_fleet_reports_peers_that_cannot_receive_icons() {
    use noli_ui_api::MachineIcon;
    let routes = Routes::default();
    let a = Node::start("icon-old-a", '1', &routes).await;
    let b = Node::start("icon-old-b", '2', &routes).await;
    b.replica().machine_icon_fleet_disabled.store(true, Ordering::Relaxed);
    connect(&a, &b).await;
    until(async || icon_peer_status(&a, &b).await.is_some()).await;
    set_icon(&a, "machine-c", MachineIcon::Star).await;
    until(async || icon_peer_status(&a, &b).await.as_deref() == Some("unsupported")).await;
    assert_eq!(icon(&b, "machine-c").await, None, "the old peer never receives the icon journal");
    a.stop().await;
    b.stop().await;
}

#[cfg(test)]
#[tokio::test]
async fn machine_icon_exchange_never_sends_new_journal_to_old_callers() {
    use noli_ui_api::{MachineIcon, PreferenceKey};
    let routes = Routes::default();
    let a = Node::start("icon-inbound-a", 'a', &routes).await;
    let b = Node::start("icon-inbound-b", 'b', &routes).await;
    a.authorize(&b).await;
    b.authorize(&a).await;
    let store = &a.runtime.native_settings;
    legacy_icon(&a, &a.runtime.identity().server_id, MachineIcon::Linux).await;
    b.preference(300).await;
    let before_operations = store.state.lock().await.sync.operations.len();
    let legacy = json!({
        "settings": b.runtime.native_settings.encode_for(&a.id).await.unwrap(),
        "content": b.runtime.native_settings.encode_content_for(&a.id).await.unwrap(),
    });
    let error = a.runtime.native_sync_exchange(&b.id, legacy.clone()).await.unwrap_err();
    assert_eq!(error.to_ui("").code, "sync.unsupported");
    assert!(store.status().await.peers.iter().any(|peer| peer.status == "unsupported"));
    assert_eq!(store.state.lock().await.sync.operations.len(), before_operations, "legacy receipt must remain queued too");
    let mut modern = legacy;
    modern["machine_icon_preferences"] = 1.into();
    let response = a.runtime.native_sync_exchange(&b.id, modern).await.unwrap();
    b.runtime.native_sync_receive(&a.id, response).await.unwrap();
    let key = crate::noli_preferences::encode_key(&PreferenceKey::MachineIcon { machine: a.runtime.identity().server_id.clone() }).unwrap();
    assert!(b.runtime.native_settings.state.lock().await.sync.operations.values().any(|op| op.key == key), "capable peers keep legacy history verifiable");
    a.stop().await;
    b.stop().await;
}

#[cfg(test)]
#[tokio::test]
async fn machine_icon_probe_keeps_legacy_native_worker_queued_without_sending() {
    use noli_ui_api::{MachineIcon, PreferenceKey};
    let routes = Routes::default();
    let a = Node::start("icon-outbound-a", 'c', &routes).await;
    let b = Node::start("icon-outbound-b", 'd', &routes).await;
    b.replica().machine_icons_disabled.store(true, Ordering::Relaxed);
    a.authorize(&b).await;
    b.authorize(&a).await;
    let store = &a.runtime.native_settings;
    legacy_icon(&a, "icon-outbound-a", MachineIcon::Server).await;
    connect(&a, &b).await;
    until(async || store.status().await.peers.iter().any(|peer| peer.status == "unsupported")).await;
    assert_eq!(a.exchanges(), 0, "the old peer must not receive the signed journal");
    assert!(store.encode_for_capabilities(&b.id, true).await.unwrap().is_some(), "queued data remains available to upgraded peers");
    assert!(!b.runtime.native_settings.preferences_snapshot().await.unwrap().entries.iter().any(|entry| matches!(entry.key, PreferenceKey::MachineIcon { .. })));
    a.stop().await;
    b.stop().await;
}
