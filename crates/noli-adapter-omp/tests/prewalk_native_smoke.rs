//! Real official SDK + adapter handshake + loopback streaming + native write.
//! NOLI_PREWALK_OMP_SDK=/absolute/sdk/package cargo test -p noli-adapter-omp --test prewalk_native_smoke native_prewalk_keeps_main_through_handshake_and_resume -- --ignored --exact --nocapture
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::{path::PathBuf, sync::Arc, time::Duration};
use futures::StreamExt;
use noli_adapter_omp::{LaunchCommand, Launcher, OmpAdapter, OmpConfig};
use noli_protocol::{Agent, AgentError, AgentEvent, ApprovalPolicy, ExtEvent, Operation, OperationResult, SessionConfig, TurnId};
use serde_json::{Value, json};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, process::{Child, Command}, sync::mpsc};

#[derive(Debug)]
struct NativeLauncher { sdk: PathBuf, home: PathBuf, bridge: PathBuf, isolation: PathBuf }
#[async_trait::async_trait]
impl Launcher for NativeLauncher {
    async fn launch(&self, launch: LaunchCommand) -> Result<Child, AgentError> {
        Command::new("bun").arg(self.sdk.join("src/cli.ts")).env_clear()
            .env("HOME", &self.home).env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("PI_CODING_AGENT_DIR", self.home.join(".omp/agent"))
            .env("PI_CONFIG_DIR", ".omp").env("NOLI_OMP_SDK_ROOT", &self.sdk).env("NOLI_BRIDGE_DIR", &self.bridge)
            .env("NOLI_PREWALK_FIXTURE_PORT", std::fs::read_to_string(self.bridge.join("port")).unwrap())
            .current_dir(launch.working_dir).args(launch.args)
            .args(["--no-skills", "--no-rules", "--no-lsp", "--no-prewalk", "--tools", "todo,write,read,edit", "-e"])
            .arg(&self.isolation).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn()
            .map_err(|error| AgentError::Internal { message: error.to_string() })
    }
}

#[tokio::test]
#[ignore = "requires explicit official NOLI_PREWALK_OMP_SDK and bun; uses no real provider credentials"]
async fn native_prewalk_keeps_main_through_handshake_and_resume() {
    let sdk = PathBuf::from(std::env::var_os("NOLI_PREWALK_OMP_SDK").expect("explicit official SDK required"));
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let bridge = scratch.path().join("bridge");
    std::fs::create_dir_all(home.join(".omp/agent")).unwrap();
    std::fs::create_dir(&bridge).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(bridge.join("port"), port.to_string()).unwrap();
    let (tx, mut requests) = mpsc::unbounded_channel::<String>();
    let provider = tokio::spawn(async move {
        let mut planning_requests = 0;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let mut bytes = Vec::new();
            let end = loop {
                let mut buffer = [0; 4096];
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0, "request ended before headers");
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") { break end + 4 }
            };
            let headers = String::from_utf8_lossy(&bytes[..end]);
            assert!(headers.starts_with("POST /v1/chat/completions "));
            let length = headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
            }).unwrap();
            assert!(length < 4 * 1024 * 1024);
            while bytes.len() - end < length {
                let mut buffer = [0; 4096];
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0); bytes.extend_from_slice(&buffer[..count]);
            }
            let body: Value = serde_json::from_slice(&bytes[end..end + length]).unwrap();
            assert_eq!(body["stream"], true);
            let model = body["model"].as_str().unwrap().to_owned();
            let tool = if model == "planning" {
                planning_requests += 1;
                match planning_requests {
                    1 => Some(("todo", json!({"op":"init","items":["Write native-prewalk.txt"]}))),
                    2 => Some(("write", json!({"path":"native-prewalk.txt","content":"native implementation action\n"}))),
                    _ => panic!("unexpected planning request after one-shot handoff"),
                }
            } else { assert!(matches!(model.as_str(), "implementation" | "replacement")); None };
            tx.send(model.clone()).unwrap();
            let delta = match tool {
                Some((name, args)) => json!({"role":"assistant","tool_calls":[{"index":0,"id":format!("native-{planning_requests}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}]}),
                None => json!({"role":"assistant","content":"NATIVE PREWALK COMPLETE"}),
            };
            let finish = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
            let chunk = |delta: Value, finish: Value| json!({"id":"native-prewalk","object":"chat.completion.chunk","created":1,"model":model,"choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string();
            let stream = format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n", chunk(delta, Value::Null), chunk(json!({}), json!(finish)));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await.unwrap();
            socket.write_all(stream.as_bytes()).await.unwrap(); socket.shutdown().await.unwrap();
        }
    });
    let model = |id| json!({"id":id,"name":id,"reasoning":false,"input":["text"],"supportsTools":true,
        "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":65536,"maxTokens":8192,
        "compat":{"supportsStore":false,"supportsDeveloperRole":false}});
    std::fs::write(home.join(".omp/agent/models.yml"), json!({"providers":{"noli-native-prewalk":{
        "baseUrl":format!("http://127.0.0.1:{port}/v1"),"api":"openai-completions","auth":"none","models":[model("planning"),model("implementation"),model("replacement")]}}}).to_string()).unwrap();
    std::fs::write(home.join(".omp/agent/config.yml"), "modelRoles:\n  default: noli-native-prewalk/implementation\n  smol: noli-native-prewalk/implementation\nmemory:\n  backend: off\nadvisor:\n  enabled: false\nautolearn:\n  enabled: false\ncompaction:\n  enabled: false\ncontextPromotion:\n  enabled: false\nretry:\n  enabled: false\n  modelFallback: false\nproviders:\n  cacheWarming: off\ntodo:\n  reminders: false\n").unwrap();
    std::fs::write(bridge.join("prewalk.json"), json!({"enabled":true,"target":"noli-native-prewalk/planning","thinking":"off","revision":"native-cycle"}).to_string()).unwrap();
    std::fs::write(bridge.join("context-controls.json"), json!({"auto_compaction":false,"extended_context":false}).to_string()).unwrap();
    let isolation = scratch.path().join("isolation.ts");
    std::fs::write(&isolation, r#"const original=globalThis.fetch;
const port=process.env.NOLI_PREWALK_FIXTURE_PORT;
globalThis.fetch=Object.assign((input,init)=>{const url=new URL(input instanceof Request?input.url:String(input));if(url.protocol!=='http:'||url.hostname!=='127.0.0.1'||url.port!==port)throw new Error('Native Prewalk fixture denied external transport');return original(input,init);},{preconnect(){},clearPreconnect(){}});
export default function(){}"#).unwrap();
    let adapter = OmpAdapter::with_launcher(Arc::new(NativeLauncher { sdk, home, bridge, isolation }), OmpConfig { ready_timeout: Duration::from_secs(30), state_timeout: Duration::from_secs(30) });
    let mut events = adapter.events();
    let config = SessionConfig { working_dir: scratch.path().into(), env: Vec::new(), approval: ApprovalPolicy::Never,
        model: Some("noli-native-prewalk/implementation".into()), thinking: Some("off".into()) };
    let OperationResult::Started { handle, .. } = adapter.execute(Operation::Start { config: config.clone() }).await.unwrap() else { panic!("native start") };
    let OperationResult::Status { state } = adapter.execute(Operation::Status).await.unwrap() else { panic!("native status") };
    assert_eq!(state.model.unwrap().id, "noli-native-prewalk/planning", "post-hook handshake must not overwrite temporary planning");
    for turn in 0..2 {
        adapter.execute(Operation::Send { turn: TurnId::new(format!("native-{turn}")), text: "Complete the scripted native write and respond.".into(), images: vec![] }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(45), async {
            while let Some(event) = events.next().await {
                if let AgentEvent::TurnEnded { error, .. } = event { assert!(error.is_none()); return }
            }
            panic!("native process ended before turn completion");
        }).await.unwrap();
    }
    let mut first_models = Vec::new();
    while let Ok(model) = requests.try_recv() { first_models.push(model); }
    assert_eq!(first_models, ["planning", "planning", "implementation", "implementation"]);
    assert_eq!(std::fs::read_to_string(scratch.path().join("native-prewalk.txt")).unwrap(), "native implementation action\n");
    adapter.execute(Operation::Stop).await.unwrap();
    let mut latest = config;
    latest.model = Some("noli-native-prewalk/replacement".into());
    adapter.execute(Operation::Resume { config: latest, handle, history_since: None, history_before: Vec::new() }).await.unwrap();
    let OperationResult::Status { state } = adapter.execute(Operation::Status).await.unwrap() else { panic!("resumed status") };
    assert_eq!(state.model.unwrap().id, "noli-native-prewalk/replacement", "completed one-shot resume must use latest edited main without replanning");
    adapter.execute(Operation::Send { turn: TurnId::new("native-resume"), text: "Respond without repeating completed work.".into(), images: vec![] }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(45), async {
        while let Some(event) = events.next().await {
            match event {
                AgentEvent::Ext { ext: ExtEvent::OmpStatus { key, text: Some(_) } } if key == "noli.prewalk-implementation" => panic!("resumed consumed cycle must not rearm"),
                AgentEvent::TurnEnded { error, .. } => { assert!(error.is_none()); return },
                _ => {},
            }
        }
        panic!("resumed native process ended before turn completion");
    }).await.unwrap();
    assert_eq!(requests.try_recv().unwrap(), "replacement");
    assert!(requests.try_recv().is_err());
    adapter.execute(Operation::Stop).await.unwrap(); provider.abort();
    println!("NATIVE_PREWALK_ADAPTER_SMOKE_OK planning2 implementation2 resumedLatestMain");
}

