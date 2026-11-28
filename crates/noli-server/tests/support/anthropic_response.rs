//! Shared fixture launch only: production OmpAdapter owns the session, retries,
//! stream consumption and installed bridge. No request/body replay lives here.
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};
use async_trait::async_trait;
use futures::StreamExt;
use noli_adapter_omp::{GatewayBinding, LaunchCommand, Launcher, OmpAdapter, OmpConfig, ProfileLauncher};
use noli_gateway::catalog::CatalogProjection;
use noli_protocol::{Agent, AgentError, AgentEvent, ApprovalPolicy, Operation, OperationResult, SessionConfig, TurnId};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::process::{Child, Command};

pub struct Input {
    pub release: PathBuf,
    pub bridge: PathBuf,
    pub home: PathBuf,
    pub origin: String,
    pub projection: CatalogProjection,
    pub binding: Arc<dyn GatewayBinding>,
    pub prompt: String,
    pub retry: bool,
    pub abort_after_ms: Option<u64>,
}

#[derive(Debug)]
struct SelectedLauncher {
    profile: ProfileLauncher,
    home: PathBuf,
    bridge: PathBuf,
    isolation: PathBuf,
    origin: String,
    projection: CatalogProjection,
    binding: Arc<dyn GatewayBinding>,
    unix: Arc<Mutex<Vec<String>>>,
}
#[async_trait]
impl Launcher for SelectedLauncher {
    async fn prepare_gateway(&self, directory: &std::path::Path) -> Result<Option<Arc<dyn GatewayBinding>>, AgentError> {
        let providers: BTreeMap<_, _> = self.projection.providers.iter().map(|(name, provider)|
            (name.clone(), json!({"baseUrl":self.origin,"api":provider.api,"models":provider.models,"native_metadata":provider.native_metadata}))).collect();
        let directory = directory.to_owned();
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            std::fs::write(directory.join("gateway-providers.json"), serde_json::to_vec(&json!({"providers":providers})).unwrap())?;
            std::fs::write(directory.join("prewalk.json"), b"{\"enabled\":false,\"target\":\"@plan\",\"thinking\":null,\"revision\":\"response-fixture\"}")?;
            std::fs::write(directory.join("context-controls.json"), b"{\"auto_compaction\":false,\"extended_context\":false}")
        }).await.map_err(|error| AgentError::Transport { message: error.to_string() })?
            .map_err(|error| AgentError::Transport { message: error.to_string() })?;
        Ok(Some(self.binding.clone()))
    }
    async fn launch(&self, mut launch: LaunchCommand) -> Result<Child, AgentError> {
        launch.env.push(("HOME".into(), self.home.to_string_lossy().into_owned()));
        launch.env.push(("USERPROFILE".into(), self.home.to_string_lossy().into_owned()));
        let profile = self.profile.clone();
        let mut launch = tokio::task::spawn_blocking(move || {
            profile.apply(&mut launch)?;
            Ok::<_, AgentError>(launch)
        }).await.map_err(|error| AgentError::Transport { message: error.to_string() })??;
        launch.args.splice(0..0, ["--preload".into(), self.isolation.to_string_lossy().into_owned()]);
        launch.args.extend(["--no-skills".into(), "--no-rules".into(), "--no-lsp".into(), "--no-prewalk".into(),
            "--extension".into(), self.bridge.join("src/index.ts").to_string_lossy().into_owned()]);
        let directory = launch.env.iter().find(|(name, _)| name == "NOLI_BRIDGE_DIR").map(|(_, path)| PathBuf::from(path));
        let child = Command::new(launch.binary.unwrap()).env_clear().envs(launch.env).args(launch.args)
            .current_dir(launch.working_dir).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn()
            .map_err(|error| AgentError::Transport { message: error.to_string() })?;
        if let (Some(directory), Some(pid)) = (directory, child.id()) {
            self.unix.lock().push(directory.join(format!("omp-{pid}.sock")).to_string_lossy().into_owned());
        }
        Ok(child)
    }
}

/// One independently authored task. Every continuation/retry is produced by the
/// selected SDK itself. The fixture never supplies a captured request ordinal.
pub async fn observe(input: Input) -> Value {
    let root = input.home.join("managed-root");
    let agent = root.join("profiles/response-producer/agent");
    let isolation = input.home.join("loopback-preload.mjs");
    let setup_agent = agent.clone();
    let setup_isolation = isolation.clone();
    let setup_origin = input.origin.clone();
    let retry = input.retry;
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&setup_agent).unwrap();
        std::fs::write(setup_agent.join("noli-empty.yml"), "{}\n").unwrap();
        std::fs::write(setup_agent.join("config.yml"), format!("memory:\n  backend: off\nadvisor:\n  enabled: false\nautolearn:\n  enabled: false\ncompaction:\n  enabled: false\ncontextPromotion:\n  enabled: false\nretry:\n  enabled: {}\n  maxRetries: 1\n  baseDelayMs: 100\n  maxDelayMs: 200\n  modelFallback: false\nproviders:\n  cacheWarming: off\n", if retry {"true"} else {"false"})).unwrap();
        std::fs::write(setup_isolation, format!(r#"const original=globalThis.fetch;
const allowed={};
globalThis.fetch=Object.assign((input,init)=>{{const url=new URL(input instanceof Request?input.url:String(input));if(url.origin!==allowed)throw new Error('Response fixture denies external egress');return original(input,init)}},{{preconnect(){{}},clearPreconnect(){{}}}});
globalThis.WebSocket=new Proxy(WebSocket,{{construct(){{throw new Error('Response fixture denies WebSocket egress')}}}});
"#, serde_json::to_string(&setup_origin).unwrap())).unwrap();
    }).await.unwrap();
    let selector = input.projection.providers.iter().find_map(|(name, provider)|
        provider.models.iter().find(|model| model.id == "claude-sonnet-4-6").map(|model| format!("{name}/{}",model.id))).expect("actual catalog projection includes response model");
    let unix = Arc::new(Mutex::new(Vec::new()));
    let binary = input.release.join("omp");
    let launcher = SelectedLauncher { profile: ProfileLauncher { launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
        binary: binary.clone(), sdk_root: input.release.join("sdk/node_modules/@oh-my-pi/pi-coding-agent"), root,
        profile: "response-producer".into(), config_files: vec![], tool_path: Some("/usr/bin:/bin".into()), sdk: false },
        home: input.home.clone(), bridge: input.bridge, isolation, origin: input.origin, projection: input.projection,
        binding: input.binding, unix: unix.clone() };
    let adapter = OmpAdapter::with_launcher(Arc::new(launcher), OmpConfig { ready_timeout: Duration::from_secs(60), state_timeout: Duration::from_secs(30) }).with_registered_bridge();
    let mut events = adapter.events();
    let config = SessionConfig { working_dir: input.home, env: vec![], approval: ApprovalPolicy::Never,
        model: Some(selector), thinking: Some("off".into()) };
    let mut report = json!({"boundary":"selected SDK -> installed bridge -> authenticated listener -> production executor",
        "binary":binary,"prompt":input.prompt,"logical_user_prompts":1,"events":[],"retry_enabled":input.retry});
    let started = std::time::Instant::now();
    let start = adapter.execute(Operation::Start { config }).await;
    match start {
        Ok(value @ OperationResult::Started { .. }) => report["start"] = serde_json::to_value(value).unwrap(),
        other => {
            report["start_error"] = json!(format!("{other:?}"));
            let _ = adapter.execute(Operation::Stop).await;
            return report;
        }
    }
    let turn = TurnId::new("response-task");
    let send = adapter.execute(Operation::Send { turn: turn.clone(), text: input.prompt, images: vec![] }).await;
    report["send"] = json!(format!("{send:?}"));
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    let mut aborted = false;
    let abort_at = tokio::time::Instant::now() + Duration::from_millis(input.abort_after_ms.unwrap_or(120_000));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => { report["observation_deadline"] = json!(true); break; }
            _ = tokio::time::sleep_until(abort_at), if input.abort_after_ms.is_some() && !aborted => {
                aborted = true;
                report["interrupt"] = json!({"elapsed_ms":started.elapsed().as_millis(),"result":format!("{:?}",adapter.execute(Operation::Interrupt).await)});
            }
            event = events.next() => {
                let Some(event) = event else { report["event_eof"] = json!(true); break; };
                let terminal = matches!(&event, AgentEvent::TurnEnded { turn: Some(id), .. } if id == &turn);
                let value = serde_json::to_value(&event).unwrap();
                bytes += serde_json::to_vec(&value).unwrap().len();
                assert!(rows.len() < 4096 && bytes <= 8*1024*1024, "bounded complete selected producer observation");
                rows.push(json!({"elapsed_ms":started.elapsed().as_millis(),"event":value}));
                if terminal { report["terminal_observed"] = json!(true); break; }
            }
        }
    }
    report["events"] = json!(rows);
    report["history"] = match adapter.execute(Operation::ReadHistory { since: None }).await {
        Ok(value) => serde_json::to_value(value).unwrap(), Err(error) => json!({"error":format!("{error:?}")}),
    };
    report["stop"] = json!(format!("{:?}",adapter.execute(Operation::Stop).await));
    report["allowed_unix_paths"] = json!(unix.lock().clone());
    report["duration_ms"] = json!(started.elapsed().as_millis());
    report
}

/// SDK retry precedence is an HTTP-client decision, not a gateway executor
/// retry. Invoke the immutable selected implementation without copying it.
pub async fn observe_http_sdk(release: PathBuf, home: PathBuf, origin: String, subscription: bool, credential: String) -> Value {
    let script = home.join("selected-http-sdk.mjs");
    let owner = release.join("sdk/node_modules/@oh-my-pi/pi-ai/src/providers/anthropic-client.ts");
    let code = format!(r#"import {{AnthropicMessagesClient}} from {};
const origin={};
const original=globalThis.fetch;
const fetch=(input,init)=>{{const url=new URL(input instanceof Request?input.url:String(input));if(url.origin!==origin)throw new Error('HTTP SDK fixture denies external egress');return original(input,init)}};
const client=new AnthropicMessagesClient({{baseURL:origin,apiKey:{},authToken:{},maxRetries:1,timeout:2000,fetch}});
const started=performance.now();
const report={{boundary:'immutable selected AnthropicMessagesClient.messages.create.asResponse; not gateway replay or native application retry',owner:{},max_retries:1}};
try{{const response=await client.messages.create({{model:'claude-sonnet-4-6',max_tokens:64,messages:[{{role:'user',content:'Say exactly fixture-ok'}}],stream:true}}).asResponse();report.status=response.status;report.body=await response.text()}}catch(error){{report.error={{name:error.name,status:error.status,message:String(error.message)}}}}
report.elapsed_ms=performance.now()-started;
console.log(JSON.stringify(report));
"#, serde_json::to_string(&owner).unwrap(), serde_json::to_string(&origin).unwrap(),
        if subscription {"null".into()} else {serde_json::to_string(&credential).unwrap()},
        if subscription {serde_json::to_string(&credential).unwrap()} else {"null".into()}, serde_json::to_string(&owner).unwrap());
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(script, code).unwrap();
    }).await.unwrap();
    let output = Command::new(release.join("omp")).args(["--no-env-file", "run", home.join("selected-http-sdk.mjs").to_str().unwrap()])
        .env_clear().env("BUN_BE_BUN", "1").env("HOME", &home).env("PATH", "/usr/bin:/bin")
        .env("NODE_EXTRA_CA_CERTS", std::env::var_os("NODE_EXTRA_CA_CERTS").unwrap())
        .current_dir(&home).kill_on_drop(true).output().await.unwrap();
    assert!(output.status.success(), "selected HTTP SDK failed: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).expect("actual selected HTTP SDK observation")
}
