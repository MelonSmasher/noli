//! Real official OMP regression, using only a credential-free loopback model.
//! NOLI_PASSIVE_OMP_BINARY=/absolute/path/to/omp cargo test -p noli-adapter-omp --test passive_context_smoke installed_runtime_preserves_passive_context -- --ignored --exact --nocapture
//! NOLI_OMP_SDK_ROOT=/absolute/sdk/package cargo test -p noli-adapter-omp --test passive_context_smoke installed_runtime_defers_prewalk_until_run_end -- --ignored --exact --nocapture
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::{path::{Path, PathBuf}, process::Stdio, time::Duration};
use serde_json::{Value, json};
use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines}, net::TcpListener,
    process::{Child, ChildStdin, ChildStdout, Command}, sync::{mpsc, oneshot}, task::JoinHandle};

const PASSIVE: &str = "NOLI_UNRESOLVED_PASSIVE_CONTEXT";
const TRIGGER: &str = "NOLI_TRIGGERING_HIDDEN_CONTINUATION";
const USER: &str = "NOLI_GENUINE_QUEUED_USER";

// This fixture only produces messages through the real public session API. It
// does not replace tools, queues, settlement, RPC, or any native implementation.
const FIXTURE: &str = r#"
export default function(pi) {
  let sent = false;
  pi.on("session_start", (_event, ctx) => {
    if (process.env.NOLI_SMOKE_MESSAGE_KIND !== "child" || ctx.agent.kind !== "sub") return;
    const session = pi.pi.AgentRegistry.global().get(ctx.agent.id)?.session;
    if (!session) throw new Error("Child fixture could not resolve native session");
    session.subscribe(event => {
      if (!sent || event.type !== "agent_end") return;
      process.stdout.write(JSON.stringify({type:"noli_smoke_child_queue", agentId:ctx.agent.id,
        queued:session.queuedMessageCount, streaming:session.isStreaming,
        admitted:session.hasAdmittedSubmission, runActive:session.isRunActive, wakeSources:session.wakeSources ?? null}) + "\n");
    });
  });
  pi.on("tool_result", async (event, ctx) => {
    if (sent || event.isError) return;
    const kind = process.env.NOLI_SMOKE_MESSAGE_KIND;
    if (kind === "child") {
      if (ctx.agent.kind !== "sub" || event.toolName !== "read") return;
    } else if (!kind || event.toolName !== "todo" || event.input?.op !== "view") return;
    const session = pi.pi.AgentRegistry.global().get(ctx.agent.id)?.session;
    if (!session) throw new Error("Smoke fixture could not resolve native session");
    sent = true;
    await session.sendCustomMessage({customType: "noli-smoke-context",
      content: kind === "child" ? "CHILD_PASSIVE_CONTEXT" : kind === "trigger" ? "NOLI_TRIGGERING_HIDDEN_CONTINUATION" : "NOLI_UNRESOLVED_PASSIVE_CONTEXT",
      display: false}, {deliverAs: "nextTurn", triggerTurn: kind === "trigger"});
  });
}
"#;

// Exercise the installed SDK's real manager, run lifecycle and model setter.
// A private filesystem latch releases a genuine owned background job; no SDK
// predicates, event methods, queues or model calls are replaced.
const PREWALK_RUN_FIXTURE: &str = r#"
import { existsSync, watch } from "node:fs";
import { join } from "node:path";
export default function(pi) {
  let registered = false;
  const snapshot = (session, event) => process.stdout.write(JSON.stringify({
    type: "noli_smoke_run", event, runActive: session.isRunActive,
    wakeSources: session.wakeSources ?? null, model: session.model?.id,
    pending: session.getPrewalkState()?.target.id ?? null,
  }) + "\n");
  pi.on("session_start", (_event, ctx) => {
    if (ctx.agent.kind !== "main") return;
    const session = pi.pi.AgentRegistry.global().get(ctx.agent.id)?.session;
    if (!session?.asyncJobManager) throw new Error("Official async job manager required");
    session.subscribe(event => {
      if (["agent_pause", "agent_end", "model_changed"].includes(event.type)) snapshot(session, event.type);
    });
    snapshot(session, "session_start");
  });
  pi.on("tool_result", (event, ctx) => {
    if (registered || ctx.agent.kind !== "main" || event.isError || event.toolName !== "todo") return;
    registered = true;
    const session = pi.pi.AgentRegistry.global().get(ctx.agent.id).session;
    session.asyncJobManager.register("eval", "Private run-end latch", ({signal}) => new Promise((resolve, reject) => {
      const directory = process.env.NOLI_SMOKE_RUN_DIR;
      const release = join(directory, "release");
      const cleanup = () => { watcher.close(); signal.removeEventListener("abort", abort); };
      const check = () => { if (existsSync(release)) { cleanup(); resolve("NOLI_REAL_BACKGROUND_DONE"); } };
      const abort = () => { cleanup(); reject(signal.reason); };
      const watcher = watch(directory, check);
      signal.addEventListener("abort", abort, {once:true});
      if (signal.aborted) abort(); else check();
    }), {ownerId:ctx.agent.id});
    snapshot(session, "job_registered");
  });
}
"#;

struct Request { body: Value, reply: oneshot::Sender<Value> }
struct Provider { requests: mpsc::Receiver<Request>, task: JoinHandle<()> }
impl Drop for Provider { fn drop(&mut self) { self.task.abort(); } }
impl Provider {
    async fn next(&mut self) -> Request {
        loop {
            let request = tokio::time::timeout(Duration::from_secs(20), self.requests.recv()).await
                .expect("loopback provider received no request within twenty seconds")
                .expect("loopback provider stopped");
            let tools = request.body["tools"].as_array();
            let system = request.body["messages"].as_array().and_then(|messages| messages.iter()
                .find(|message| message["role"] == "system")).and_then(|message| message["content"].as_str());
            if tools.is_none_or(Vec::is_empty) && system.is_some_and(|system|
                system.contains("Label the delegated work in the next user message:")) {
                eprintln!("SMOKE_AUXILIARY: answering official task-label request");
                answer(request, "<title>Read native child fixture</title>");
                continue;
            }
            eprintln!("SMOKE_PROVIDER_REQUEST model={} tools={}", request.body["model"],
                tools.map(|tools| tools.iter().map(|tool| tool["function"]["name"].clone()).collect::<Vec<_>>())
                    .map_or_else(|| "none".to_owned(), |tools| json!(tools).to_string()));
            return request;
        }
    }
}
async fn spawn_provider() -> (String, Provider) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (tx, requests) = mpsc::channel(8);
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let end = loop {
                let mut buffer = [0; 4096];
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0, "provider request ended before headers");
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") { break end + 4; }
            };
            let headers = String::from_utf8_lossy(&bytes[..end]);
            assert!(headers.starts_with("POST /v1/chat/completions "));
            let length = headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
            }).expect("content-length");
            assert!(length < 4 * 1024 * 1024, "unexpectedly large smoke request");
            while bytes.len() - end < length {
                let mut buffer = [0; 4096];
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0, "provider request ended before body");
                bytes.extend_from_slice(&buffer[..count]);
            }
            let body: Value = serde_json::from_slice(&bytes[end..end + length]).unwrap();
            assert_eq!(body["model"], "stable");
            let (reply, response) = oneshot::channel();
            if tx.send(Request { body, reply }).await.is_err() { break; }
            let Ok(delta) = response.await else { break; };
            let finish = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
            let chunk = |delta: Value, finish: Value| json!({"id":"passive-smoke","object":"chat.completion.chunk",
                "created":1,"model":"stable","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string();
            let stream = format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                chunk(delta, Value::Null), chunk(json!({}), json!(finish)));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await.unwrap();
            socket.write_all(stream.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    });
    (base, Provider { requests, task })
}
fn answer(request: Request, text: &str) {
    request.reply.send(json!({"role":"assistant","content":text})).unwrap();
}
fn todo(request: Request, call: &str, args: Value) {
    assert!(request.body["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "todo"),
        "official todo must be enabled");
    request.reply.send(json!({"role":"assistant","tool_calls":[{"index":0,"id":call,"type":"function",
        "function":{"name":"todo","arguments":args.to_string()}}]})).unwrap();
}
fn contains(request: &Value, marker: &str) -> bool { request["messages"].to_string().contains(marker) }

struct Runtime {
    child: Child, stdin: ChildStdin, lines: Lines<BufReader<ChildStdout>>, id: usize, events: Vec<Value>,
    _scratch: tempfile::TempDir,
}
impl Runtime {
    async fn start(binary: &Path, base: &str, extension: bool, kind: Option<&str>) -> Self {
        Self::start_with_prewalk(binary, base, extension, kind, None).await
    }
    async fn start_with_prewalk(binary: &Path, base: &str, extension: bool, kind: Option<&str>, sdk: Option<&Path>) -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().join("home");
        let agent = home.join(".omp/agent");
        let project = scratch.path().join("project");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let model = |id: &str| json!({"id":id,"name":"Private scripted smoke",
            "reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},
            "contextWindow":32768,"maxTokens":1024});
        let provider = if sdk.is_some() { "noli-passive-smoke" } else { "passive-smoke" };
        let models = if sdk.is_some() { vec![model("stable"), model("planning")] } else { vec![model("stable")] };
        std::fs::write(agent.join("models.yml"), json!({"providers":{(provider):{"baseUrl":base,
            "api":"openai-completions","auth":"none","models":models}}}).to_string()).unwrap();
        std::fs::write(agent.join("config.yml"), format!("tools:\n  approvalMode: yolo\ntodo:\n  enabled: true\ntask:\n  structured: true\nasync:\n  enabled: {}\n", sdk.is_some())).unwrap();
        std::fs::create_dir_all(agent.join("agents")).unwrap();
        std::fs::write(agent.join("agents/passive-child.md"), "---\nname: passive-child\ndescription: Credential-free native passive context regression child\nmodel: passive-smoke/stable\nblocking: true\ntools: read,yield\n---\nRead child.txt and yield the requested result.\n").unwrap();
        std::fs::write(project.join("child.txt"), "CHILD_NATIVE_READ_OK\n").unwrap();
        let fixture = scratch.path().join("fixture.ts");
        std::fs::write(&fixture, FIXTURE).unwrap();
        let mut command = Command::new(binary);
        if let Some(sdk) = sdk {
            // Match the adapter's official source-SDK launch. Importing source
            // setting handles into the standalone dist CLI creates a second
            // registry whose numeric cache slots do not belong to that session.
            command.arg(sdk.join("src/cli.ts"));
        }
        command.env_clear().env("HOME", &home)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("PI_CONFIG_DIR", ".omp").env("OMP_CONFIG_DIR", ".omp")
            .env("PI_CODING_AGENT_DIR", &agent).env("OMP_CODING_AGENT_DIR", &agent)
            .env("XDG_CONFIG_HOME", home.join(".config")).env("XDG_CACHE_HOME", home.join(".cache"))
            .env("TMPDIR", scratch.path()).current_dir(&project)
            .args(["--mode", "rpc", "--model", &format!("{provider}/stable"), "--tools", "todo,task",
                "--no-extensions", "--no-skills", "--no-rules", "--no-lsp", "--no-title", "--no-prewalk", "--auto-approve"]);
        if extension {
            let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/passive-context.ts");
            assert!(source.is_absolute() && source.is_file(), "Noli extension source missing");
            command.arg("--extension").arg(source);
        }
        if let Some(kind) = kind { command.arg("--extension").arg(&fixture).env("NOLI_SMOKE_MESSAGE_KIND", kind); }
        if let Some(sdk) = sdk {
            let bridge = scratch.path().join("bridge");
            std::fs::create_dir_all(&bridge).unwrap();
            std::fs::write(bridge.join("prewalk.json"), json!({"enabled":false,
                "target":"noli-passive-smoke/planning","revision":"off","thinking":"off"}).to_string()).unwrap();
            std::fs::write(&fixture, PREWALK_RUN_FIXTURE).unwrap();
            command.arg("--extension").arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/prewalk.ts"))
                .arg("--extension").arg(&fixture)
                .env("NOLI_OMP_SDK_ROOT", sdk).env("NOLI_BRIDGE_DIR", &bridge).env("NOLI_SMOKE_RUN_DIR", &bridge);
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut runtime = Self { child, stdin, lines, id: 0, events: Vec::new(), _scratch: scratch };
        eprintln!("SMOKE_STAGE: waiting for installed runtime ready (prewalk={})", sdk.is_some());
        loop { if runtime.frame().await["type"] == "ready" { break; } }
        runtime.rpc(json!({"type":"negotiate_protocol","protocolVersion":2})).await;
        runtime.rpc(json!({"type":"set_event_filter","events":null,"messageUpdates":"full"})).await;
        runtime
    }
    async fn frame(&mut self) -> Value {
        loop {
            let line = match tokio::time::timeout(Duration::from_secs(20), self.lines.next_line()).await {
                Ok(Ok(Some(line))) => line,
                result => {
                    let status = self.child.try_wait();
                    panic!("installed OMP frame wait failed: {result:?}; child={status:?}; recent events={}", self.event_summary());
                }
            };
            let Ok(frame) = serde_json::from_str::<Value>(&line) else { continue; };
            assert_ne!(frame["type"], "rpc_chunk", "smoke exceeds unchunked fixture limit");
            self.events.push(frame.clone());
            return frame;
        }
    }
    fn event_summary(&self) -> Value {
        json!(self.events.iter().rev().take(16).map(|event| json!({
            "type":event["type"], "event":event["event"], "command":event["command"],
            "success":event["success"], "source":event["source"], "message":event["message"].as_str(),
            "model":event["model"], "runActive":event["runActive"], "wakeSources":event["wakeSources"],
            "isTerminal":event["isTerminal"], "willContinue":event["willContinue"]
        })).collect::<Vec<_>>())
    }
    async fn observation(&mut self, label: &str, matches: impl Fn(&Value) -> bool) -> Value {
        eprintln!("SMOKE_STAGE: {label}");
        let observed = tokio::time::timeout(Duration::from_secs(20), async {
            // Private native observations write directly to stdout, whereas the
            // RPC writer is buffered. A model_changed observation can therefore
            // precede the wire agent_end even though the native run already ended.
            if let Some(event) = self.events.iter().find(|event| matches(event)) { return event.clone(); }
            loop { let frame = self.frame().await; if matches(&frame) { return frame; } }
        }).await;
        observed.unwrap_or_else(|_| panic!("{label} timed out; recent events={}", self.event_summary()))
    }
    async fn model_request(&mut self, provider: &mut Provider, label: &str) -> Request {
        eprintln!("SMOKE_STAGE: {label}");
        let request = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                tokio::select! {
                    request = provider.next() => return request,
                    _ = self.frame() => {}
                }
            }
        }).await;
        request.unwrap_or_else(|_| panic!("{label} timed out; recent events={}", self.event_summary()))
    }
    async fn rpc(&mut self, mut command: Value) -> Value {
        self.id += 1;
        let id = format!("smoke-{}", self.id);
        command["id"] = json!(id);
        let mut bytes = serde_json::to_vec(&command).unwrap();
        bytes.push(b'\n');
        self.stdin.write_all(&bytes).await.unwrap();
        eprintln!("SMOKE_RPC: {} ({id})", command["type"]);
        loop {
            let frame = self.frame().await;
            if frame["type"] == "response" && frame["id"] == id {
                assert_eq!(frame["success"], true, "RPC command failed: {frame}");
                return frame["data"].clone();
            }
        }
    }
    async fn prompt(&mut self, message: &str) { self.rpc(json!({"type":"prompt","message":message})).await; }
    async fn end(&mut self) {
        loop {
            let frame = self.frame().await;
            if frame["type"] == "agent_end" && frame["isTerminal"] != false { break; }
        }
    }
    async fn settled(&mut self) {
        let state = self.rpc(json!({"type":"get_state"})).await;
        assert_eq!(state["isStreaming"], false, "{state}");
        assert_eq!(state["queuedMessageCount"], 0, "{state}");
        assert_eq!(state["isSettled"], true, "{state}");
    }
    async fn stop(mut self) {
        self.child.kill().await.unwrap();
        self.child.wait().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires NOLI_PASSIVE_OMP_BINARY pointing to an existing official OMP CLI"]
async fn installed_runtime_preserves_passive_context() {
    let binary = PathBuf::from(std::env::var_os("NOLI_PASSIVE_OMP_BINARY").expect("explicit installed binary required"));
    assert!(binary.is_absolute() && binary.is_file());
    tokio::time::timeout(Duration::from_secs(240), async {
        // Baseline: the real failed todo leaves an invisible native nextTurn
        // message, not a queued user, after the assistant has stopped.
        let (base, mut provider) = spawn_provider().await;
        let mut native = Runtime::start(&binary, &base, false, None).await;
        native.prompt("BASELINE_FAIL_TODO").await;
        todo(provider.next().await, "baseline-fail", json!({"op":"start","task":"does-not-exist"}));
        answer(provider.next().await, "BASELINE_DONE");
        native.end().await;
        assert!(native.events.iter().any(|e| e["type"] == "message_end" && e["message"]["toolName"] == "todo" && e["message"]["isError"] == true));
        let state = native.rpc(json!({"type":"get_state"})).await;
        assert_eq!(state["isStreaming"], false);
        let baseline_count = state["queuedMessageCount"].as_u64().unwrap();
        assert!(baseline_count <= 1, "unexpected native baseline queue: {state}");
        assert_eq!(state["isSettled"], baseline_count == 0);
        println!("PASSIVE_CONTEXT_NATIVE_BASELINE queuedMessageCount={baseline_count} isSettled={}", state["isSettled"]);
        assert_eq!(state["queuedMessages"]["steering"], json!([]));
        assert_eq!(state["queuedMessages"]["followUp"], json!([]));
        native.stop().await;
        drop(provider);

        // A successful native todo in the same turn invalidates its preceding
        // error reminder; it must not reappear at the next explicit prompt.
        let (base, mut provider) = spawn_provider().await;
        let mut corrected = Runtime::start(&binary, &base, true, None).await;
        corrected.prompt("FAIL_THEN_REPAIR_TODO").await;
        todo(provider.next().await, "repair-fail", json!({"op":"start","task":"does-not-exist"}));
        todo(provider.next().await, "repair-success", json!({"op":"view"}));
        answer(provider.next().await, "REPAIRED_DONE");
        corrected.end().await;
        assert!(corrected.events.iter().any(|e| e["type"] == "message_end"
            && e["message"]["toolCallId"] == "repair-fail" && e["message"]["isError"] == true),
            "repair scenario did not exercise a real native todo failure");
        assert!(corrected.events.iter().any(|e| e["type"] == "message_end"
            && e["message"]["toolCallId"] == "repair-success" && e["message"]["isError"] != true),
            "repair scenario did not exercise a real native todo success");
        corrected.settled().await;
        corrected.prompt("AFTER_REPAIR_EXPLICIT_PROMPT").await;
        let next = provider.next().await;
        assert!(!contains(&next.body, "todo failed, so todo progress is not visible to the user"),
            "obsolete reminder reached provider");
        answer(next, "AFTER_REPAIR_DONE");
        corrected.end().await;
        let history = corrected.rpc(json!({"type":"get_messages"})).await;
        assert!(!history.to_string().contains("todo-error-reminder"), "obsolete reminder persisted in native history");
        corrected.stop().await;
        drop(provider);

        // Unresolved native todo context settles now, but is durably delivered
        // on the next explicit user turn, alongside an independent passive FIFO.
        let (base, mut provider) = spawn_provider().await;
        let mut corrected = Runtime::start(&binary, &base, true, Some("passive")).await;
        corrected.prompt("UNRESOLVED_PASSIVE_FIRST").await;
        todo(provider.next().await, "passive-view", json!({"op":"view"}));
        todo(provider.next().await, "unresolved-fail", json!({"op":"start","task":"does-not-exist"}));
        let final_request = provider.next().await;
        assert!(!contains(&final_request.body, PASSIVE), "passive context delivered before explicit prompt");
        answer(final_request, "UNRESOLVED_DONE");
        corrected.end().await;
        corrected.settled().await;
        corrected.prompt("UNRESOLVED_PASSIVE_EXPLICIT").await;
        let next = provider.next().await;
        assert!(contains(&next.body, PASSIVE), "unresolved passive context lost before provider dispatch");
        assert!(contains(&next.body, "todo failed, so todo progress is not visible to the user"),
            "unresolved native todo reminder lost before provider dispatch");
        answer(next, "PASSIVE_DELIVERED");
        corrected.end().await;
        let history = corrected.rpc(json!({"type":"get_messages"})).await;
        assert!(history.to_string().contains("todo-error-reminder"), "unresolved native todo reminder lost");
        assert!(history.to_string().contains(PASSIVE), "passive context missing from durable native history");
        corrected.settled().await;
        corrected.stop().await;
        drop(provider);

        // Passive context created during a real tool step must also reach an
        // actually dequeued user batch, not only an explicit idle prompt.
        let (base, mut provider) = spawn_provider().await;
        let mut corrected = Runtime::start(&binary, &base, true, Some("passive")).await;
        corrected.prompt("QUEUE_USER_FIRST").await;
        todo(provider.next().await, "queued-passive-view", json!({"op":"view"}));
        let held = provider.next().await;
        assert!(!contains(&held.body, PASSIVE), "passive context delivered before user queue admission");
        corrected.rpc(json!({"type":"follow_up","message":USER})).await;
        let state = corrected.rpc(json!({"type":"get_state"})).await;
        assert_eq!(state["isStreaming"], true);
        assert!(state["queuedMessageCount"].as_u64().unwrap() > 0);
        assert_eq!(state["isSettled"], false);
        assert!(state["queuedMessages"]["followUp"].to_string().contains(USER));
        answer(held, "QUEUE_FIRST_DONE");
        let next = provider.next().await;
        assert!(contains(&next.body, USER), "genuine queued user was swallowed");
        assert!(contains(&next.body, PASSIVE), "passive context missing from dequeued user provider batch");
        answer(next, "QUEUED_USER_DELIVERED");
        corrected.end().await;
        corrected.settled().await;
        corrected.stop().await;
        drop(provider);

        // triggerTurn:true remains owned by native continuation machinery.
        let (base, mut provider) = spawn_provider().await;
        let mut corrected = Runtime::start(&binary, &base, true, Some("trigger")).await;
        corrected.prompt("TRIGGER_FIRST").await;
        todo(provider.next().await, "trigger-view", json!({"op":"view"}));
        let held = provider.next().await;
        let state = corrected.rpc(json!({"type":"get_state"})).await;
        assert_eq!(state["isSettled"], false);
        assert!(state["isStreaming"] == true || state["queuedMessageCount"].as_u64().unwrap() > 0);
        if contains(&held.body, TRIGGER) {
            answer(held, "TRIGGER_DELIVERED");
        } else {
            answer(held, "TRIGGER_FIRST_DONE");
            let next = provider.next().await;
            assert!(contains(&next.body, TRIGGER), "triggering hidden continuation lost");
            answer(next, "TRIGGER_DELIVERED");
        }
        corrected.end().await;
        corrected.settled().await;
        corrected.stop().await;
        drop(provider);

        // Real child factories inherit the extension. Its real read completion
        // sends passive text through the same public native message API.
        let (base, mut provider) = spawn_provider().await;
        let mut corrected = Runtime::start(&binary, &base, true, Some("child")).await;
        corrected.prompt("ROOT_NATIVE_PASSIVE_CHILD").await;
        let root = provider.next().await;
        let task = root.body["tools"].as_array().unwrap().iter()
            .find(|t| t["function"]["name"] == "task").expect("official native task tool");
        let item = json!({"name":"PassiveChild","agent":"passive-child",
            "task":"CHILD_NATIVE_PASSIVE_READ: read child.txt then yield CHILD_PASSIVE_DONE",
            "solutionSpace":"Scripted native read followed by yield",
            "outputSchema":{"type":"object","properties":{"result":{"type":"string"}},
                "required":["result"],"additionalProperties":false},"schemaMode":"strict"});
        let arguments = if task["function"]["parameters"]["properties"].get("tasks").is_some() {
            json!({"context":"Authorized private native passive context regression", "tasks":[item]})
        } else { item };
        root.reply.send(json!({"role":"assistant","tool_calls":[{"index":0,"id":"native-child-task",
            "type":"function","function":{"name":"task","arguments":arguments.to_string()}}]})).unwrap();
        let child = provider.next().await;
        assert!(contains(&child.body, "CHILD_NATIVE_PASSIVE_READ"), "provider request did not reach real child");
        assert!(child.body["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "read"),
            "native child read tool missing from request: {}", child.body);
        child.reply.send(json!({"role":"assistant","tool_calls":[{"index":0,"id":"native-child-read",
            "type":"function","function":{"name":"read","arguments":json!({"path":"child.txt"}).to_string()}}]})).unwrap();
        let child = provider.next().await;
        assert!(child.body["messages"].as_array().unwrap().iter().any(|m|
            m["role"] == "tool" && m["tool_call_id"] == "native-child-read"
                && m["content"].to_string().contains("CHILD_NATIVE_READ_OK")), "child native read missing");
        assert!(!contains(&child.body, "CHILD_PASSIVE_CONTEXT"), "child passive context prematurely delivered");
        assert!(child.body["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "yield"));
        child.reply.send(json!({"role":"assistant","tool_calls":[{"index":0,"id":"native-child-yield",
            "type":"function","function":{"name":"yield","arguments":json!({"data":{"result":"CHILD_PASSIVE_DONE"}}).to_string()}}]})).unwrap();
        let parent = provider.next().await;
        assert!(contains(&parent.body, "CHILD_PASSIVE_DONE"), "native child result never reached root");
        answer(parent, "ROOT_CHILD_PASSIVE_DONE");
        corrected.end().await;
        corrected.settled().await;
        let observed = corrected.events.iter().find(|event| event["type"] == "noli_smoke_child_queue")
            .expect("real child never emitted passive queue observation");
        assert_eq!(observed["queued"], 0, "child passive context leaked into native queue: {observed}");
        assert_eq!(observed["runActive"], false, "child run did not end: {observed}");
        assert!(observed["wakeSources"].is_null(), "child retained wake sources: {observed}");
        corrected.stop().await;
        println!("PASSIVE_CONTEXT_NATIVE_SMOKE_OK: baseline, repair, explicit delivery, queued user, triggering continuation, native child");
    }).await.expect("official OMP passive-context regression exceeded four minutes");
}

#[tokio::test]
#[ignore = "requires official NOLI_OMP_SDK_ROOT and bun; uses no real provider credentials"]
async fn installed_runtime_defers_prewalk_until_run_end() {
    let sdk = PathBuf::from(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("explicit official SDK root required"));
    assert!(sdk.is_absolute() && sdk.join("src/cli.ts").is_file());
    tokio::time::timeout(Duration::from_secs(120), async {
        let (base, mut provider) = spawn_provider().await;
        let mut runtime = Runtime::start_with_prewalk(Path::new("bun"), &base, false, None, Some(&sdk)).await;
        // Both real session_start and session_switch must accept OMP19's API.
        let switched = runtime.rpc(json!({"type":"new_session"})).await;
        assert_eq!(switched["cancelled"], false);
        // The transition hook cannot await its own run-idle boundary. Give the
        // lifetime-bounded policy poll time to finish the disabled adoption.
        tokio::time::sleep(Duration::from_millis(600)).await;
        runtime.prompt("PRIVATE_RUN_END_SMOKE: view todo, then stop while the owned job runs").await;
        let first = runtime.model_request(&mut provider, "waiting for initial native todo request").await;
        assert_eq!(first.body["model"], "stable");
        todo(first, "run-end-todo", json!({"op":"view"}));
        let after_todo = runtime.model_request(&mut provider, "waiting for native continuation after todo").await;
        answer(after_todo, "PRIVATE_PAUSED_RUN");
        let paused = runtime.observation("waiting for genuine native agent_pause", |frame|
            frame["type"] == "noli_smoke_run" && frame["event"] == "agent_pause").await;
        assert_eq!(paused["runActive"], true);
        assert!(!paused["wakeSources"]["jobs"].as_array().unwrap().is_empty(), "real owned job must keep run open: {paused}");
        let bridge = runtime._scratch.path().join("bridge");
        std::fs::write(bridge.join("prewalk.json"), json!({"enabled":true,
            "target":"noli-passive-smoke/planning","revision":"planning","thinking":"off"}).to_string()).unwrap();
        // Allow two real 500ms policy polls while the SDK reports a paused run.
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let state = runtime.rpc(json!({"type":"get_state"})).await;
        assert_eq!(state["model"]["id"], "stable", "prewalk switched during a paused run: {state}");
        assert!(!runtime.events.iter().any(|event| event["type"] == "noli_smoke_run"
            && event["event"] == "model_changed" && event["model"] == "planning"));
        std::fs::write(bridge.join("release"), "release").unwrap();
        let resumed = runtime.model_request(&mut provider, "waiting for released background job continuation").await;
        assert_eq!(resumed.body["model"], "stable", "background continuation must retain its model");
        assert!(contains(&resumed.body, "NOLI_REAL_BACKGROUND_DONE"));
        answer(resumed, "PRIVATE_RUN_FINISHED");
        eprintln!("SMOKE_STAGE: waiting for terminal RPC agent_end");
        runtime.end().await;
        let adopted = runtime.observation("waiting for post-run native planning adoption", |frame|
            frame["type"] == "noli_smoke_run" && frame["event"] == "model_changed" && frame["model"] == "planning").await;
        assert_eq!(adopted["runActive"], false, "adoption preceded actual native run end");
        assert!(adopted["wakeSources"].is_null());
        let state = runtime.rpc(json!({"type":"get_state"})).await;
        assert_eq!(state["model"]["id"], "planning");
        assert_eq!(state["isStreaming"], false);
        assert_eq!(state["queuedMessageCount"], 0);
        runtime.stop().await;
        println!("PREWALK_NATIVE_RUN_END_SMOKE_OK: OMP19 start, switch, owned job pause, native continuation, terminal adoption");
    }).await.expect("official OMP prewalk run-end regression exceeded two minutes");
}
