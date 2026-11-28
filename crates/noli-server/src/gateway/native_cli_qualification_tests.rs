//! Real production Gateway transport under the disposable no-egress qualifier.
//! This is a process fixture, not a provider/HTTP substitute. The controller binds
//! capabilities, forwards real companion messages and gates local runtime readiness.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use async_trait::async_trait;
use noli_gateway::{
    accounts::SecretSyncScope,
    auth::{AccessProvider, SecretMaterial, native::from_export},
    caller::{CallerIdentity, CallerKind, TokenScope},
    ids::MachineId,
    provider::{AccountCtx, Channel, ProviderAdapter, ProviderError, ProviderFamily,
        native_cli::{NativeAdapter, NativeClientHost, NativeRuntime, NativeRuntimeResolver}},
};
use serde_json::{Value, json};
use std::{collections::HashMap, io::Write, path::PathBuf, sync::Arc, time::Duration};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener};
use tokio_util::sync::CancellationToken;

#[derive(Clone, serde::Deserialize)]
struct SelectedRuntime {
    runtime: PathBuf,
    claude: PathBuf,
    codex: PathBuf,
    sdk: PathBuf,
    digests: std::collections::BTreeMap<PathBuf, String>,
    #[serde(skip)]
    unavailable: Arc<std::sync::atomic::AtomicBool>,
}
#[async_trait]
impl NativeRuntimeResolver for SelectedRuntime {
    async fn resolve(&self, family: ProviderFamily, cancel: &CancellationToken) -> Result<NativeRuntime, ProviderError> {
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        if self.unavailable.load(std::sync::atomic::Ordering::Acquire) {
            return Err(ProviderError::Transport("synthetic local runtime unavailable".into()));
        }
        let executable = match family {
            ProviderFamily::Anthropic => self.claude.clone(),
            ProviderFamily::OpenAi => self.codex.clone(),
            _ => return Err(ProviderError::Unsupported("qualification family".into())),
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
            use sha2::{Digest, Sha256};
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
                let actual = format!("{:x}", hash.finalize());
                if digests.get(&path) != Some(&actual) { return Err(ProviderError::Unsupported("qualification pinned artifact modified".into())); }
            }
            Ok(())
        }).await.map_err(|_| ProviderError::Cancelled)?
    }
}
#[derive(serde::Deserialize)]
struct Config {
    selected: SelectedRuntime,
    family: ProviderFamily,
    credentials: Value,
    socket: PathBuf,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "actual official clients; no-egress scripts/qualify-native-clients.mjs only"]
async fn adversarial_official_native_gateway_fixture() {
    assert_eq!(std::env::var("NOLI_SYNTHETIC_NAMESPACE").as_deref(), Ok("1"));
    let config: Config = serde_json::from_slice(&std::fs::read(std::env::var_os("NOLI_NATIVE_QUALIFICATION_CONFIG").unwrap()).unwrap()).unwrap();
    assert!(config.socket.starts_with("/work/"));
    for path in [&config.selected.runtime, &config.selected.claude, &config.selected.codex, &config.selected.sdk] { assert!(path.is_absolute()); }
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_owned();
    let selected = config.selected.clone();
    let (progress, mut progress_events) = tokio::sync::mpsc::channel(32);
    let runtime = tokio::task::spawn_blocking(move || {
        let secrets = Arc::new(crate::secrets::FileStore::new(data.join("secrets.json")));
        let gateway = GatewayService::open_with_pricing_feed(&data, secrets.clone(), "http://127.0.0.1:0/prices".into()).unwrap();
        let machine = MachineId::new("synthetic-native-qualification");
        gateway.machine.set(machine.clone()).unwrap();
        gateway.replica.set(Arc::new(replica::ReplicaService::new(
            gateway.store().unwrap().clone(),
            Arc::new(crate::native_settings::NativeSettingsStore::open(&data, machine.as_str().into()).unwrap()),
            gateway.cancellation(), std::sync::Weak::new(),
        ))).unwrap();
        let native = Arc::new(NativeClientHost::new(data.join("native-private-workers"), Arc::new(selected), gateway.vault().unwrap().clone()));
        let auth = Arc::new(auth::AuthService::new(gateway.store().unwrap().clone(), gateway.vault().unwrap().clone(),
            Arc::new(auth_store::StoredAccountSettings { store: gateway.store().unwrap().clone(), replica: gateway.replica.clone(), machine: machine.clone() }),
            machine, Arc::new(move |item| { if let noli_ui_api::gateway::GatewayItem::Login(login) = item { progress.try_send(login).expect("bounded native login progress"); } }),
            Arc::new(|_| {}), gateway.cancellation(), Default::default(), native).unwrap());
        auth.register_catalog_adapters(gateway.catalog().unwrap()).unwrap();
        assert!(gateway.auth.set(auth).is_ok());
        let runtime = crate::runtime::Runtime::with_factory_and_gateway(Arc::new(noli_core::Core::open_in_memory().unwrap()), crate::runtime::RuntimeConfig {
            identity: crate::runtime::ServerIdentity { server_id: "synthetic-native-qualification".into(), server_version: "qualification".into(), started_ms: 0 },
            data_dir: data, host: noli_host::Host::local(), omp_path: None,
            launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: Some("/runtime/omp".into()), path: None }),
            secrets, live: Arc::new(|_, _| {}),
        }, Arc::new(|_| panic!("controller owns the actual packaged OMP process")), Some(gateway)).unwrap();
        runtime.gateway.attach_runtime(Arc::downgrade(&runtime));
        executor::install(&runtime.gateway).unwrap();
        runtime
    }).await.unwrap();
    let gateway = &runtime.gateway;
    let auth = gateway.auth().unwrap();
    let tokens = from_export(config.family, &config.credentials, None).unwrap();
    let record = auth.accounts.save(config.family, Channel::Subscription, "Synthetic production transport".into(), SecretSyncScope::ThisMachine, SecretMaterial::OAuth(tokens), None).await.unwrap();
    let api: Arc<dyn ProviderAdapter> = match config.family {
        ProviderFamily::Anthropic => Arc::new(noli_gateway::provider::anthropic::AnthropicAdapter::new().unwrap()),
        ProviderFamily::OpenAi => Arc::new(noli_gateway::provider::openai::OpenAiAdapter::new().unwrap()),
        _ => panic!("unsupported fixture family"),
    };
    let adapter = NativeAdapter::new(api, auth.native.clone());
    let access = auth.accounts.access.access(&record.id).await.unwrap();
    let context = AccountCtx { record: record.clone(), access, proxy: None, headers: Default::default() };
    let models = adapter.discover(&context, &CancellationToken::new()).await.unwrap();
    assert!(!models.is_empty(), "actual official discovery must provide the fixture catalog");
    let store = gateway.store().unwrap().clone();
    let account = record.id.clone();
    let discovered = models.clone();
    tokio::task::spawn_blocking(move || { store.save_catalog_snapshot(&account, crate::reactor::now_ms(), Some(discovered)).unwrap(); }).await.unwrap();
    routing::refresh(gateway).await.unwrap();
    let projection_runtime = runtime.clone();
    let projection = tokio::task::spawn_blocking(move || {
        projection_runtime.gateway.router().unwrap().config().catalog.projection(&TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX }, crate::reactor::now_ms()).unwrap()
    }).await.unwrap();
    let listener = listener::GatewayListener::start(Default::default(), gateway.tokens().clone(), gateway.executor.clone(), gateway.cancellation()).unwrap();
    let control = UnixListener::bind(&config.socket).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&config.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    println!("\nnative_gateway_ready:{}", json!({"url":format!("http://{}",listener.addr()), "models":models, "projection":projection, "runtime":config.selected.runtime,
        "transport":"Rust GatewayListener, RequestRegistry, GatewayExecutor, NativeAdapter, NativeClientHost private worker"}));
    std::io::stdout().flush().unwrap();
    let (stream, _) = tokio::time::timeout(Duration::from_secs(30), control.accept()).await.unwrap().unwrap();
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read).lines();
    let mut leases = HashMap::new();
    loop {
        let line = tokio::select! {
            event = progress_events.recv() => {
                let event = event.unwrap();
                write.write_all(format!("{}\n", json!({"event":"login","data":event})).as_bytes()).await.unwrap();
                continue;
            }
            line = tokio::time::timeout(Duration::from_secs(180), read.next_line()) => line.unwrap().unwrap(),
        };
        let Some(line) = line else { break; };
        assert!(line.len() <= 2 * 1024 * 1024, "bounded companion control frame");
        let frame: Value = serde_json::from_str(&line).unwrap();
        let method = frame["method"].as_str().unwrap();
        let params = &frame["params"];
        let root = frame["root"].as_str().unwrap_or_default();
        let result: Result<Value, tokens::AdmissionError> = match method {
            "bind" => {
                let identity = CallerIdentity { machine: MachineId::new("synthetic-native-qualification"), kind: CallerKind::ManagedSession {
                    thread_id: format!("qualification-{root}"), binding_id: format!("binding-{root}"), native_session_id: root.into(),
                }, scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: crate::reactor::now_ms() + 3_600_000 } };
                let lease = gateway.tokens().start_session(identity, None).unwrap();
                let result = json!({"token":lease.token().secret.as_str(),"expires_ms":lease.token().expires_ms});
                leases.insert(root.to_owned(), lease);
                Ok(result)
            }
            "gateway.request.register" => leases.get(root).unwrap().register_request(params["ompSessionId"].as_str().unwrap(), &params["facts"]).map(|reference| json!({"requestReference":reference})),
            "producer.session" | "producer.branch" | "producer.compaction" => leases.get(root).unwrap().producer_event(method, params).map(|_| json!({})),
            "fixture.native_availability" => {
                config.selected.unavailable.store(!params["available"].as_bool().unwrap(), std::sync::atomic::Ordering::Release);
                Ok(json!({}))
            }
            "auth.login" => {
                let provider = if config.family == ProviderFamily::Anthropic { noli_ui_api::gateway::LoginProvider::Claude } else { noli_ui_api::gateway::LoginProvider::Codex };
                auth.login(provider, None, noli_ui_api::gateway::SyncChoice::ThisMachine).await.map(|view| serde_json::to_value(view).unwrap()).map_err(|_| tokens::AdmissionError::Unauthorized)
            }
            "auth.reconnect" => {
                let proxy: noli_gateway::provider::ProxySpec = serde_json::from_value(params["proxy"].clone()).unwrap();
                assert!(matches!(&proxy, noli_gateway::provider::ProxySpec::Url(url) if url.scheme() == "http" && url.host_str() == Some("127.0.0.1")));
                let settings = auth.accounts.settings.clone();
                let account = record.id.clone();
                tokio::task::spawn_blocking(move || {
                    let mut rule = settings.rule(&account).unwrap();
                    rule.proxy = Some(proxy);
                    settings.put_rule(&account, rule).unwrap();
                }).await.unwrap();
                let provider = if config.family == ProviderFamily::Anthropic { noli_ui_api::gateway::LoginProvider::Claude } else { noli_ui_api::gateway::LoginProvider::Codex };
                auth.login(provider, Some(record.id.to_string()), noli_ui_api::gateway::SyncChoice::ThisMachine).await.map(|view| serde_json::to_value(view).unwrap()).map_err(|_| tokens::AdmissionError::Unauthorized)
            }
            "auth.input" => auth.login_input(params["loginId"].as_str().unwrap(), params["code"].as_str().unwrap()).map(|_| json!({})).map_err(|_| tokens::AdmissionError::Unauthorized),
            "auth.cancel" => { auth.cancel_login(params["loginId"].as_str().unwrap()); Ok(json!({})) }
            "stop" => break,
            _ => panic!("unsupported synthetic controller method"),
        };
        let response = match result { Ok(result) => json!({"id":frame["id"],"ok":true,"result":result}), Err(_) => json!({"id":frame["id"],"ok":false,"error":{"code":"unauthorized"}}) };
        write.write_all(format!("{response}\n").as_bytes()).await.unwrap();
    }
    leases.clear();
    gateway.shutdown();
    drop(listener);
    println!("native_gateway_stopped");
}
