//! Scheduled final integration only: genuine managed OMP with the separately
//! prepared omp-noli producer, driven by a credential-free scripted loopback
//! model, calls `noli_model_roles` and `noli_forge_watch` through actual model
//! tool calls (OMP's `xd://` device writes) against the shared TLS forge fixture.
//! Never FakeAgent or a paid model. All state lives in a private /tmp directory.
//! Inputs: NOLI_TEST_BUN, NOLI_TEST_OMP_ARTIFACT (immutable official release
//! directory) and NOLI_TEST_FORGE_BRIDGE_ARTIFACT (`<version>-<commit>` producer
//! tree, e.g. `git -C omp-noli archive HEAD | tar -x -C <dir>/0.9.7-<commit>`).
//! Run with a disposable HOME:
//! `env -i HOME=<scratch> PATH=/usr/bin:/bin NOLI_TEST_BUN=… NOLI_TEST_OMP_ARTIFACT=… NOLI_TEST_FORGE_BRIDGE_ARTIFACT=… target/debug/examples/agent_tools_smoke`
//! Optional: NOLI_E2E_PROVIDER=github|gitlab, NOLI_E2E_KEEP=1 (retain a failed run), NOLI_E2E_LOG=<tracing filter>.
#[path = "forge_mutations_smoke.rs"]
#[allow(dead_code, unused_imports)]
mod harness;
#[path = "../../noli-forge/tests/ci_native.rs"]
#[allow(dead_code, unused_imports)]
mod provider;
use std::{path::{Path, PathBuf}, sync::Arc, time::Duration};
use axum::{extract::State, http::{HeaderMap, StatusCode, header}, response::IntoResponse};
use noli_core::{CommandId, Core, DecidedEvent, ForgeRemoteBinding, ForgeRemoteDirection, ProjectId, ThreadId};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

const MODEL_KEY: &str = "disposable-agent-tools-model";
// Newest first: a subagent prompt never contains the main prompt markers.
const MARKERS: [&str; 5] = ["E2E_REVIEWER", "E2E_CHILD", "E2E_MAIN_IDLE", "E2E_MAIN_TWO", "E2E_MAIN_ONE"];
const AGENTS: [&str; 4] = ["noli-reviewer", "noli-council-1", "noli-council-2", "noli-council-3"];

fn text(message: &Value) -> String {
    message["content"].as_str().map(str::to_owned).unwrap_or_else(|| message["content"].as_array()
        .into_iter().flatten().filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n"))
}
fn tool_names(request: &Value) -> Vec<String> {
    request["tools"].as_array().into_iter().flatten().filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned)).collect()
}
/// `xd://noli_*` devices OMP's mount notices announced to this model request. Only
/// the notice's `- xd://<tool> — …` inventory lines count; tool results that merely
/// name a device (such as "No such tool: xd://…") are not offers.
fn devices(request: &Value) -> Vec<String> {
    let mut found = std::collections::BTreeSet::new();
    for message in request["messages"].as_array().into_iter().flatten() {
        let body = text(message);
        if message["role"] != "user" || !body.contains("xd:// device inventory changed") { continue; }
        for line in body.lines() {
            let Some(rest) = line.strip_prefix("- xd://") else { continue; };
            let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            if name.starts_with("noli_") { found.insert(name); }
        }
    }
    found.into_iter().collect()
}
/// The newest genuine prompt carrying a marker. OMP delivers background job
/// results as `<system-notice>` user messages; those never start a scenario.
fn scenario(messages: &[Value]) -> Option<(&'static str, usize)> {
    messages.iter().enumerate().rev().filter(|(_, message)| message["role"] == "user")
        .map(|(index, message)| (index, text(message))).filter(|(_, body)| !body.contains("<system-notice>"))
        .find_map(|(index, body)| MARKERS.iter().find(|marker| body.contains(**marker)).map(|marker| (*marker, index)))
}
/// Whether both background subagents have reported, through `wait` or a completion notice.
fn subagents_reported(messages: &[Value]) -> bool {
    let reports: Vec<String> = messages.iter().filter(|message| (message["role"] == "tool" && message["tool_call_id"].as_str().is_some_and(|id| id.starts_with("e2e_wait")))
        || (message["role"] == "user" && text(message).contains("<system-notice>"))).map(text).collect();
    ["E2eChild", "E2eReviewer"].iter().all(|job| reports.iter().any(|report| report.contains(&format!("<task-result id=\"{job}\""))))
}
fn watch_id(messages: &[Value], call: &str) -> Option<String> {
    let result = messages.iter().find(|message| message["role"] == "tool" && message["tool_call_id"] == call)?;
    json_in(&text(result))["watch_id"].as_str().map(str::to_owned)
}
/// The JSON object a host tool returned, tolerating any device framing around it.
fn json_in(text: &str) -> Value {
    serde_json::from_str(text).ok().or_else(|| {
        let (start, end) = (text.find('{')?, text.rfind('}')?);
        if start < end { serde_json::from_str(&text[start..=end]).ok() } else { None }
    }).unwrap_or(Value::Null)
}
fn task_arguments(request: &Value, agent: &str, name: &str, task: &str) -> Option<Value> {
    let tool = request["tools"].as_array()?.iter().find(|tool| tool["function"]["name"] == "task")?;
    let item = json!({"name":name,"agent":agent,"task":task,"solutionSpace":"one fixed scripted step; no design choices"});
    Some(if tool["function"]["parameters"]["properties"].get("tasks").is_some() {
        json!({"context":"Credential-free scripted Noli agent tools qualification.","tasks":[item]})
    } else { item })
}
enum Step { Call(&'static str, &'static str, Value), Text(&'static str) }
/// One deterministic step per request, keyed by the newest tool result after the scenario prompt.
fn script(request: &Value) -> Option<Step> {
    let messages = request["messages"].as_array()?;
    let tools = tool_names(request);
    if tools.is_empty() { return Some(Step::Text("<title>Agent tools qualification</title>")); }
    let Some((marker, start)) = scenario(messages) else { return Some(Step::Text("E2E_OBSERVED")); };
    let last = messages[start..].iter().rev().find(|message| message["role"] == "tool").and_then(|message| message["tool_call_id"].as_str());
    let finish = |id: &'static str, done: &'static str| if tools.iter().any(|tool| tool == "yield") { Step::Call(id, "yield", json!({"data":done})) } else { Step::Text(done) };
    // Exactly what OMP's mount notice tells a model: write the JSON arguments to `xd://<tool>`.
    let device = |id: &'static str, tool: &str, arguments: Value| Step::Call(id, "write", json!({"path":format!("xd://{tool}"),"content":arguments.to_string()}));
    let watch = "noli_forge_watch";
    Some(match (marker, last) {
        ("E2E_MAIN_ONE", None) => device("e2e_roles", "noli_model_roles", json!({})),
        ("E2E_MAIN_ONE", Some("e2e_roles")) => device("e2e_start_review", watch, json!({"action":"start","number":"17","until":"pipeline-success"})),
        ("E2E_MAIN_ONE", Some("e2e_start_review")) => device("e2e_start_ref", watch, json!({"action":"start","git_ref":"topic","until":"green"})),
        ("E2E_MAIN_ONE", Some("e2e_start_ref")) => device("e2e_list", watch, json!({"action":"list"})),
        ("E2E_MAIN_ONE", Some("e2e_list")) => Step::Call("e2e_child", "task", task_arguments(request, "task", "E2eChild",
            "E2E_CHILD: call noli_forge_watch, then noli_model_roles, then report.")?),
        ("E2E_MAIN_ONE", Some("e2e_child")) => Step::Call("e2e_reviewer", "task", task_arguments(request, "noli-reviewer", "E2eReviewer",
            "E2E_REVIEWER: review nothing and report no findings.")?),
        ("E2E_MAIN_ONE", Some("e2e_reviewer")) => Step::Call("e2e_wait_1", "wait", json!({})),
        ("E2E_MAIN_ONE", Some("e2e_wait_1")) if !subagents_reported(&messages[start..]) => Step::Call("e2e_wait_2", "wait", json!({})),
        ("E2E_MAIN_ONE", Some("e2e_wait_2")) if !subagents_reported(&messages[start..]) => Step::Call("e2e_wait_3", "wait", json!({})),
        ("E2E_MAIN_ONE", Some("e2e_wait_1" | "e2e_wait_2" | "e2e_wait_3")) => Step::Text("E2E_MAIN_ONE_DONE"),
        ("E2E_MAIN_IDLE", _) => Step::Text("E2E_MAIN_IDLE_DONE"),
        ("E2E_MAIN_TWO", None) => device("e2e_stop_review", watch, json!({"action":"stop","watch_id":watch_id(messages, "e2e_start_review")?})),
        ("E2E_MAIN_TWO", Some("e2e_stop_review")) => device("e2e_stop_ref", watch, json!({"action":"stop","watch_id":watch_id(messages, "e2e_start_ref")?})),
        ("E2E_MAIN_TWO", Some("e2e_stop_ref")) => device("e2e_list_after", watch, json!({"action":"list"})),
        ("E2E_MAIN_TWO", Some("e2e_list_after")) => Step::Text("E2E_MAIN_TWO_DONE"),
        ("E2E_CHILD", None) => device("e2e_child_watch", watch, json!({"action":"start","number":"17","until":"any-change"})),
        ("E2E_CHILD", Some("e2e_child_watch")) => device("e2e_child_roles", "noli_model_roles", json!({})),
        ("E2E_CHILD", Some("e2e_child_roles")) => finish("e2e_child_yield", "E2E_CHILD_DONE"),
        // A read-only reviewer tries a forge proposal exactly as a model would.
        ("E2E_REVIEWER", None) => device("e2e_reviewer_write", "noli_forge_write_v1", json!({"payload":{"kind":"issue","number":"17","mutation":{"kind":"comment","body":"reviewer must not post"}}})),
        ("E2E_REVIEWER", Some("e2e_reviewer_write")) => finish("e2e_reviewer_yield", "E2E_REVIEWER_DONE no findings"),
        _ => Step::Text("E2E_OBSERVED"),
    })
}
#[derive(Clone, Default)]
struct Model { requests: Arc<Mutex<Vec<Value>>> }
async fn completion(State(model): State<Model>, headers: HeaderMap, axum::Json(request): axum::Json<Value>) -> std::result::Result<impl IntoResponse, StatusCode> {
    if headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some(&format!("Bearer {MODEL_KEY}")) { return Err(StatusCode::UNAUTHORIZED); }
    // Fail on unexpected routing rather than accidentally reaching a real model.
    if request["model"] != "stable" { return Err(StatusCode::BAD_REQUEST); }
    let step = script(&request).ok_or(StatusCode::BAD_REQUEST)?;
    model.requests.lock().push(request);
    let (delta, finish) = match step {
        Step::Call(id, name, arguments) => (json!({"role":"assistant","tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":arguments.to_string()}}]}), "tool_calls"),
        Step::Text(content) => (json!({"role":"assistant","content":content}), "stop"),
    };
    let chunk = |delta: Value, finish: Value| json!({"id":"agent-tools","object":"chat.completion.chunk","created":1,"model":"stable","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string();
    let usage = json!({"id":"agent-tools","object":"chat.completion.chunk","created":1,"model":"stable","choices":[],"usage":{"prompt_tokens":32,"completion_tokens":12,"total_tokens":44}});
    Ok(([(header::CONTENT_TYPE, "text/event-stream")], format!("data: {}\n\ndata: {}\n\ndata: {usage}\n\ndata: [DONE]\n\n", chunk(delta, Value::Null), chunk(json!({}), json!(finish)))))
}
async fn models(headers: HeaderMap) -> std::result::Result<axum::Json<Value>, StatusCode> {
    if headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some(&format!("Bearer {MODEL_KEY}")) { return Err(StatusCode::UNAUTHORIZED); }
    Ok(axum::Json(json!({"object":"list","data":[{"id":"stable","object":"model"}]})))
}

/// Observation only: copies OMP's own `set_host_tools` receipt line and each
/// agent's tool inventory. Never alters a tool, argument or result.
const OBSERVER: &str = r#"
import { appendFileSync } from 'node:fs';
export default function (pi) {
  const state = globalThis;
  if (!state.__noliAgentToolsObserver) {
    state.__noliAgentToolsObserver = true;
    const write = process.stdout.write.bind(process.stdout);
    let carry = '', skipping = false;
    process.stdout.write = (chunk, ...rest) => {
      try {
        let text = typeof chunk === 'string' ? chunk : Buffer.from(chunk).toString('utf8');
        while (text.length > 0) {
          const index = text.indexOf('\n');
          if (index < 0) { if (!skipping) carry += text; if (carry.length > 65536) { carry = ''; skipping = true; } break; }
          const line = carry + text.slice(0, index); text = text.slice(index + 1); carry = '';
          if (!skipping && line.includes('"command":"set_host_tools"')) appendFileSync(`${DIRECTORY}/receipts.jsonl`, line + '\n');
          skipping = false;
        }
      } catch {}
      return write(chunk, ...rest);
    };
  }
  pi.on('before_agent_start', async (_event, ctx) => {
    const tools = pi.getAllTools().map(tool => ({ name: tool.name, source: tool.sourceInfo?.source ?? null }));
    appendFileSync(`${DIRECTORY}/agents.jsonl`, JSON.stringify({ kind: ctx.agent.kind, id: ctx.agent.id, tools }) + '\n');
  });
}
"#;
#[derive(Debug)]
struct ObservedLauncher { inner: Arc<dyn noli_adapter_omp::Launcher>, extension: PathBuf }
#[async_trait::async_trait]
impl noli_adapter_omp::Launcher for ObservedLauncher {
    async fn launch(&self, mut command: noli_adapter_omp::LaunchCommand) -> std::result::Result<tokio::process::Child, noli_protocol::AgentError> {
        if command.args.iter().any(|argument| argument == "rpc-ui") {
            command.args.extend(["--extension".into(), self.extension.to_string_lossy().into_owned()]);
        }
        self.inner.launch(command).await
    }
    async fn prepare_gateway(&self, directory: &Path) -> std::result::Result<Option<Arc<dyn noli_adapter_omp::GatewayBinding>>, noli_protocol::AgentError> {
        self.inner.prepare_gateway(directory).await
    }
}

/// Read endpoints a live review/ref watch polls that the shared CI fixture leaves
/// unseeded; without them the watch pauses on NotFound instead of staying active.
fn seed_watch_reads(fixture: &provider::Fixture) {
    match fixture.origin.provider {
        ForgeKind::Github => {
            let base = "/api/v3/repos/group/repo";
            fixture.set(&format!("{base}/issues/17/comments"), json!([]));
            fixture.set(&format!("{base}/commits/topic"), json!({"sha":provider::SHA}));
            fixture.set(&format!("{base}/pulls"), json!([]));
            fixture.set(&format!("{base}/pulls/17/reviews"), json!([]));
            fixture.set(&format!("{base}/branches/main"), json!({"name":"main","commit":{"sha":provider::SHA}}));
            // Review threads are GraphQL-only on GitHub; the fixture answers POST /api/graphql queries.
            fixture.set("/api/graphql", json!({"data":{"repository":{"pullRequest":{"reviewThreads":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}}}));
        }
        ForgeKind::Gitlab => {
            let base = "/api/v4/projects/71";
            fixture.set(&format!("{base}/merge_requests/17/notes"), json!([]));
            fixture.set(&format!("{base}/merge_requests/17/discussions"), json!([]));
            fixture.set(&format!("{base}/merge_requests"), json!([]));
            fixture.set(&format!("{base}/repository/commits/topic"), json!({"id":provider::SHA}));
            fixture.set(&format!("{base}/repository/branches/main"), json!({"name":"main","commit":{"id":provider::SHA}}));
            for path in ["/api/v4/version", "/api/v4/metadata"] { fixture.set(path, json!({"version":"18.6.0","enterprise":false})); }
        }
    }
}
fn git(path: &Path, args: &[&str]) -> Result<()> {
    let output = std::process::Command::new("git").args(args).current_dir(path).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null").output()?;
    if !output.status.success() { return Err(format!("Disposable Git setup: {}", String::from_utf8_lossy(&output.stderr)).into()); }
    Ok(())
}
/// A Git checkout whose `origin` is the fixture repository, bound to one thread.
fn thread(core: &Core, root: &Path, fixture: &provider::Fixture) -> Result<(ThreadId, ForgeRepositoryRef)> {
    let checkout = root.join("checkout"); std::fs::create_dir(&checkout)?;
    git(&checkout, &["init", "--initial-branch=topic"])?;
    git(&checkout, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "core.hooksPath=/dev/null", "commit", "--allow-empty", "-m", "Fixture"])?;
    let remote = format!("{}/group/repo.git", fixture.origin.web_base);
    git(&checkout, &["remote", "add", "origin", &remote])?;
    let repository = fixture.context().repository;
    core.put_forge_repository(&ForgeRepository { repository: repository.clone(), path: "group/repo".into(), web_url: format!("{}/group/repo", fixture.origin.web_base), default_branch: Some("main".into()), upstream: None, fetched_ms: 1 }, None, 1)?;
    let mut identity = noli_forge::identity_from_url("origin", &remote, &[fixture.origin.clone()]).ok_or("fixture origin mapping")?;
    identity.stable = Some(repository.id.clone());
    let project = ProjectId::generate(); let thread = ThreadId::generate();
    let path = checkout.to_str().ok_or("checkout path")?.to_owned();
    core.apply(None, &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: "Agent tools qualification".into(), path: path.clone(), is_git: true, default_branch: Some("main".into()) },
        DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(identity.clone()) },
    ], vec![])?;
    for direction in [ForgeRemoteDirection::Fetch, ForgeRemoteDirection::Push] {
        core.bind_forge_remote(&ForgeRemoteBinding { project_id: project.clone(), remote: "origin".into(), direction, locator_key: identity.key.clone(), origin: fixture.origin.id.clone(), stable: Some(repository.id.clone()) })?;
    }
    core.apply(Some(&thread), &CommandId::generate(), vec![DecidedEvent::ThreadCreated { project_id: Some(project), title: "Agent tools qualification".into(),
        workspace: Workspace { kind: WorkspaceKind::Checkout, path, branch: Some("topic".into()), base: Some("main".into()) },
        settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::Never, model: None, thinking: None, profile: None } }], vec![])?;
    core.bind_forge_review_context(&thread, &identity, &identity, "topic")?;
    Ok((thread, repository))
}

async fn call(connection: &noli_client::ServerConnection, command: UiCommand) -> Result<UiCommandResult> {
    connection.call(command, None).await.map_err(|error| format!("Agent tools RPC: {error:?}").into())
}
async fn prepare_gateway(connection: &noli_client::ServerConnection, core: &Core, model_url: &str) -> Result<String> {
    let initial = core.settings()?.0.omp.default_profile;
    let UiCommandResult::OmpControl(NativeControlResponse::Workflow(preparation)) = call(connection, UiCommand::OmpControl { profile: initial, request: NativeControlRequest::Workflow { workflow: "onboarding.prepare".into(), parameters: Default::default(), confirmed: false } }).await? else { return Err("Missing actual onboarding response".into()); };
    let profile = core.settings()?.0.omp.default_profile;
    if preparation["completion"] != true || preparation["profile"] != profile.as_str() { return Err(format!("Onboarding did not complete: {preparation}").into()); }
    let UiCommandResult::Gateway(gateway::GatewayResponse::KeysAdd(account)) = call(connection, UiCommand::Gateway { request: gateway::GatewayRequest::KeysAdd { secret: gateway::KeySecret::new(MODEL_KEY.into()), provider: gateway::ProviderKind::OpenAiCompatible, label: Some("Credential-free scripted model".into()), base_url: Some(model_url.into()), sync: gateway::SyncChoice::ThisMachine, workspace_id: None } }).await? else { return Err("Missing disposable Gateway key".into()); };
    if account.models != 1 { return Err("Scripted endpoint must expose exactly one model".into()); }
    call(connection, UiCommand::ServerRescan).await?;
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if let UiCommandResult::ServerInfo(info) = call(connection, UiCommand::ServerInfo).await?
                && info.model_catalogs.get(&profile).is_some_and(|catalog| catalog.models.iter().any(|model| model.id == "noli-openai-chat/stable")) { return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(()); }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }).await??;
    Ok(profile)
}
/// Routes Council 1 explicitly; Councils 2 and 3 stay unset and must report unconfigured.
async fn route_council_one(connection: &noli_client::ServerConnection) -> Result<()> {
    let UiCommandResult::Gateway(gateway::GatewayResponse::PolicyGet(view)) = call(connection, UiCommand::Gateway { request: gateway::GatewayRequest::PolicyGet { scope: gateway::PolicyScope::ThisMachine } }).await? else { return Err("Missing policy view".into()); };
    call(connection, UiCommand::Gateway { request: gateway::GatewayRequest::PolicySet { expected: view.revision, scope: gateway::PolicyScope::ThisMachine,
        edit: gateway::PolicyEdit::Set { field: "/roles/council-1".into(), value: json!({"primary":"stable","effort":null,"fallbacks":[]}) } } }).await?;
    Ok(())
}
fn history(core: &Core, thread: &ThreadId) -> Result<Vec<Value>> {
    let Some(binding) = core.active_binding(thread)? else { return Ok(Vec::new()); };
    let file = binding.handle.0["sessionFile"].as_str().ok_or("native session file")?;
    Ok(std::fs::read_to_string(file).unwrap_or_default().lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
}
/// OMP persists each named subagent beside the main session: `<session>/<name>.jsonl`.
fn subagent_history(core: &Core, thread: &ThreadId, name: &str) -> Result<Vec<Value>> {
    let Some(binding) = core.active_binding(thread)? else { return Ok(Vec::new()); };
    let file = PathBuf::from(binding.handle.0["sessionFile"].as_str().ok_or("native session file")?);
    Ok(lines(&file.with_extension("").join(format!("{name}.jsonl"))))
}
async fn turn(connection: &noli_client::ServerConnection, core: &Core, thread: &ThreadId, prompt: &str, done: &str) -> Result<()> {
    call(connection, UiCommand::TurnsSend { thread_id: thread.to_string(), turn_id: uuid::Uuid::now_v7().to_string(), text: prompt.into(), context_source: None, images: vec![], delivery: PromptDelivery::Prompt }).await?;
    tokio::time::timeout(Duration::from_secs(300), async {
        loop {
            let finished = history(core, thread)?.iter().any(|row| row["type"] == "message" && row["message"]["role"] == "assistant" && text(&row["message"]) == done);
            if finished && core.open_turns(thread)?.is_empty() { return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(()); }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }).await.map_err(|_| format!("Scripted turn {done} did not finish"))??;
    Ok(())
}
/// The native tool result for one scripted call, exactly as persisted by OMP.
fn result(rows: &[Value], call: &str) -> Value {
    rows.iter().find(|row| row["type"] == "message" && row["message"]["role"] == "toolResult" && row["message"]["toolCallId"] == call)
        .map(|row| json!({"tool":row["message"]["toolName"],"is_error":row["message"]["isError"],"text":text(&row["message"])})).unwrap_or(Value::Null)
}
fn parsed(value: &Value) -> Value { value["text"].as_str().map(json_in).unwrap_or(Value::Null) }
fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
}
/// The client-visible activity once it satisfies `accept` and holds for three
/// seconds with no further transition; otherwise the last value after 30 s.
async fn settled_activity(activity: &Mutex<Vec<ThreadActivity>>, accept: impl Fn(ThreadActivity) -> bool) -> Option<ThreadActivity> {
    let observed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (length, current) = { let seen = activity.lock(); (seen.len(), seen.last().copied()) };
            if let Some(current) = current && accept(current) {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if activity.lock().len() == length { return current; }
                continue;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }).await;
    observed.ok().or_else(|| activity.lock().last().copied())
}
fn watch_record(core: &Core, id: Option<&str>) -> Result<Value> {
    let Some(id) = id else { return Ok(Value::Null); };
    Ok(core.task_watch(id)?.map(|watch| json!({"state":format!("{:?}",watch.state),"until":format!("{:?}",watch.agent_until),"outcome":format!("{:?}",watch.outcome),"thread":watch.thread_id})).unwrap_or(Value::Null))
}

async fn scenario_for(kind: ForgeKind) -> Result<()> {
    let fixture = provider::Fixture::start(kind).await?;
    seed_watch_reads(&fixture);
    // Required checks may already pass; the selected pipeline is still running.
    if kind==ForgeKind::Gitlab {
        fixture.gitlab_synthetic_pipeline(provider::SHA,"topic");
        fixture.replies.lock().get_mut("/api/v4/projects/71").ok_or("project fixture")?.body["only_allow_merge_if_pipeline_succeeds"]=json!(false);
        fixture.set("/api/v4/projects/71/merge_requests/17/status_checks",json!([]));
    }
    let pipeline_path=if kind==ForgeKind::Github {"/api/v3/repos/group/repo/actions/runs/501"}else{"/api/v4/projects/71/pipelines/501"};
    {let mut replies=fixture.replies.lock();let pipeline=&mut replies.get_mut(pipeline_path).ok_or("pipeline fixture")?.body;pipeline["status"]=json!(if kind==ForgeKind::Github {"in_progress"}else{"running"});pipeline["conclusion"]=Value::Null;}
    let directory = tempfile::Builder::new().prefix("noli-agent-tools-").tempdir_in("/tmp")?;
    let root = directory.path();
    let core = Arc::new(Core::open(&root.join("noli.db"))?);
    core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().ok_or("TLS fixture trust")?, fixture.pem.as_bytes())?;
    let mut origin = fixture.origin.clone();
    if kind == ForgeKind::Github { origin.graphql_base = Some(format!("{}/api/graphql", origin.web_base)); }
    core.put_forge_origin(&origin)?;
    let (thread, repository) = thread(&core, root, &fixture)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let model_url = format!("http://{}/v1", listener.local_addr()?);
    let capabilities = noli_gateway::provider::ModelCapabilities {
        context_window: Some(32768), max_output_tokens: Some(1024), tools: true, parallel_tools: true,
        controls: Some(noli_gateway::provider::ModelControls { max_tokens: true, temperature: true, top_p: true, stop: true, ..Default::default() }),
        ..Default::default()
    };
    std::fs::create_dir_all(root.join("gateway"))?;
    std::fs::write(root.join("gateway/compatible-models.json"), serde_json::to_vec(&json!([{"base_url":format!("{model_url}/"),"models":[{"id":"stable","protocol":"open_ai_chat","capabilities":capabilities}]}]))?)?;
    harness::seed_runtime(root).await?;
    let observer = root.join("observer"); std::fs::create_dir(&observer)?;
    let extension = observer.join("observer.ts");
    std::fs::write(&extension, format!("const DIRECTORY = {};\n{OBSERVER}", serde_json::to_string(&observer.to_string_lossy())?))?;
    let model = Model::default();
    let server = tokio::spawn({
        let model = model.clone();
        async move { axum::serve(listener, axum::Router::new().route("/v1/chat/completions", axum::routing::post(completion)).route("/v1/models", axum::routing::get(models)).with_state(model)).await }
    });
    let agent: noli_server::runtime::AgentFactory = Arc::new(move |launcher| Arc::new(noli_adapter_omp::OmpAdapter::with_launcher(
        Arc::new(ObservedLauncher { inner: launcher, extension: extension.clone() }), noli_adapter_omp::OmpConfig::default()).with_registered_bridge()));
    let paths = noli_server::paths::ServerPaths::new(root.into(), root.into());
    let running = match noli_server::start(noli_server::Config { paths: paths.clone(), secret_store: SecretStoreKind::File, limits: noli_wire::Limits::DEFAULT, agent: Some(agent) }).await {
        Ok(running) => running,
        Err(error) => { server.abort(); return Err(error.into()); }
    };
    let connection = harness::connect(&paths);
    let outcome = async {
        let profile = prepare_gateway(&connection, &core, &model_url).await?;
        route_council_one(&connection).await?;
        let UiCommandResult::Forge(ForgeAccountsResponse::ConnectToken(account)) = call(&connection, UiCommand::Forge { request: ForgeAccountsRequest::ConnectToken { origin: fixture.origin.id.clone(), token: ForgeTokenInput(provider::TOKEN.into()), scope: ForgeCredentialScope::ThisMachine } }).await? else { return Err("Missing fixture account receipt".into()); };
        call(&connection, UiCommand::Forge { request: ForgeAccountsRequest::BindRepository { repository: repository.clone(), account: account.id.clone() } }).await?;
        // The shell stream is what a client renders: Waiting must be visible there.
        let activity = Arc::new(Mutex::new(Vec::<ThreadActivity>::new()));
        let shell = connection.open(StreamRequest::Shell { after: None });
        let observed = tokio::spawn({
            let (activity, id) = (activity.clone(), thread.to_string());
            async move {
                while let Some(event) = shell.next().await {
                    let noli_client::StreamEvent::Items { items } = event else { continue; };
                    for item in items {
                        let summaries = match item {
                            StreamItem::Shell(ShellItem::Snapshot { threads, .. }) => threads,
                            StreamItem::Shell(ShellItem::Thread { thread, .. }) => vec![thread],
                            _ => continue,
                        };
                        for summary in summaries.into_iter().filter(|summary| summary.id == id) {
                            let mut seen = activity.lock();
                            if seen.last() != Some(&summary.activity) { seen.push(summary.activity); }
                        }
                    }
                }
            }
        });
        turn(&connection, &core, &thread, "E2E_MAIN_ONE: exercise the Noli agent tools.", "E2E_MAIN_ONE_DONE").await?;
        let waiting = settled_activity(&activity, |current| current == ThreadActivity::Waiting).await;
        // An unrelated turn must not clear Waiting while the agent's watches stay armed.
        turn(&connection, &core, &thread, "E2E_MAIN_IDLE: answer without tools.", "E2E_MAIN_IDLE_DONE").await?;
        let waiting_again = settled_activity(&activity, |current| current == ThreadActivity::Waiting).await;
        let rows = history(&core, &thread)?;
        let started = [result(&rows, "e2e_start_review"), result(&rows, "e2e_start_ref")];
        let ids: Vec<Option<String>> = started.iter().map(|value| parsed(value)["watch_id"].as_str().map(str::to_owned)).collect();
        let armed = [watch_record(&core, ids[0].as_deref())?, watch_record(&core, ids[1].as_deref())?];
        let pipeline_id=ids[0].as_deref().ok_or("native pipeline watch was not armed")?;
        let pipeline_running=tokio::time::timeout(Duration::from_secs(75),async {
            loop {
                let core=core.clone();let id=pipeline_id.to_owned();
                let (watch,events)=tokio::task::spawn_blocking(move || -> Result<_> {
                    Ok((core.task_watch(&id)?.ok_or("native pipeline watch disappeared")?,core.task_watch_events_for(&id)?))
                }).await??;
                if watch.initialized && events.iter().any(|event|event.event_class==EventClass::CiState && event.native.is_some()) {
                    if watch.state!=WatchState::Active || watch.checks_stability!=0 || watch.outcome.is_some() {return Err("running pipeline completed before native success".into());}
                    break Ok::<_,Box<dyn std::error::Error+Send+Sync>>((watch,events));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }).await??;
        // The real worker, on its normal one-minute schedule, must observe native
        // success twice. No direct poll/observation injection in this SDK smoke.
        {let mut replies=fixture.replies.lock();let pipeline=&mut replies.get_mut(pipeline_path).ok_or("pipeline fixture")?.body;pipeline["status"]=json!(if kind==ForgeKind::Github {"completed"}else{"success"});if kind==ForgeKind::Github {pipeline["conclusion"]=json!("success");}}
        let pipeline_completed=tokio::time::timeout(Duration::from_secs(180),async {
            loop {
                let watch=core.task_watch(pipeline_id)?.ok_or("native pipeline watch disappeared")?;
                if watch.state==WatchState::Terminal {break Ok::<_,Box<dyn std::error::Error+Send+Sync>>(watch);}
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }).await??;
        turn(&connection, &core, &thread, "E2E_MAIN_TWO: stop both watches.", "E2E_MAIN_TWO_DONE").await?;
        let released = settled_activity(&activity, |current| current != ThreadActivity::Waiting && current != ThreadActivity::Running).await;
        let rows = history(&core, &thread)?;
        let stopped = [watch_record(&core, ids[0].as_deref())?, watch_record(&core, ids[1].as_deref())?];
        // One-line native event summaries the watches retained (pr-wait style).
        let watch_events = |id: Option<&str>| -> Result<Vec<String>> { Ok(match id { Some(id) => core.task_watch_events_for(id)?.into_iter().filter_map(|event| event.native.map(|native| native.summary)).collect(), None => Vec::new() }) };
        let (review_events, ref_events) = (watch_events(ids[0].as_deref())?, watch_events(ids[1].as_deref())?);
        observed.abort();
        let requests = model.requests.lock().clone();
        // Model calls only: OMP's tool-less task-label requests also quote the task text.
        let first = |marker: &str| requests.iter().find(|request| !tool_names(request).is_empty() && request["messages"].as_array().and_then(|messages| scenario(messages)).is_some_and(|(found, _)| found == marker)).cloned().unwrap_or(Value::Null);
        // Late (lifecycle) registrations announce devices after the first request, so take every request.
        let devices_of = |marker: &str| requests.iter().filter(|request| !tool_names(request).is_empty() && request["messages"].as_array().and_then(|messages| scenario(messages)).is_some_and(|(found, _)| found == marker))
            .flat_map(devices).collect::<std::collections::BTreeSet<_>>();
        let main = first("E2E_MAIN_ONE");
        let task_tool = main["tools"].as_array().and_then(|tools| tools.iter().find(|tool| tool["function"]["name"] == "task")).map(Value::to_string).unwrap_or_default();
        let child_rows = subagent_history(&core, &thread, "E2eChild")?;
        let reviewer_rows = subagent_history(&core, &thread, "E2eReviewer")?;
        let final_text = |rows: &[Value]| rows.iter().rev().find(|row| row["type"] == "message" && row["message"]["role"] == "assistant").map(|row| text(&row["message"])).unwrap_or_default();
        // Fixture GETs with no seeded reply (404): explains any watch that pauses on NotFound.
        let unanswered: std::collections::BTreeSet<String> = { let replies = fixture.replies.lock(); fixture.seen.lock().iter()
            .filter(|target| target.starts_with('/') && !replies.keys().any(|key| key.split('?').next() == target.split('?').next())).cloned().collect() };
        let receipts: Vec<Value> = lines(&observer.join("receipts.jsonl")).into_iter().map(|line| line["data"]["toolNames"].clone()).collect();
        let evidence = json!({
            "provider": format!("{kind:?}"), "profile": profile, "thread": thread.as_str(),
            "inputs": serde_json::from_slice::<Value>(&std::fs::read(root.join("qualification-inputs.json"))?)?,
            "receipts": receipts,
            "agents_seen_by_omp": lines(&observer.join("agents.jsonl")).into_iter().map(|row| json!({"kind":row["kind"],"id":row["id"],"tools":row["tools"].as_array().into_iter().flatten().map(|tool| tool["name"].clone()).collect::<Vec<_>>()})).collect::<Vec<_>>(),
            "main_model_tools": tool_names(&main),
            "task_tool_lists_agents": AGENTS.iter().map(|name| (name.to_string(), json!(task_tool.contains(name)))).collect::<serde_json::Map<_, _>>(),
            "roles": result(&rows, "e2e_roles"),
            "watch_start_review": started[0], "watch_start_ref": started[1], "watch_list": result(&rows, "e2e_list"),
            "watch_records_after_start": armed, "activity_after_turn_one": format!("{waiting:?}"), "activity_after_unrelated_turn": format!("{waiting_again:?}"),
            "pipeline_running":{"initialized":pipeline_running.0.initialized,"stability":pipeline_running.0.checks_stability,"events":pipeline_running.1},
            "pipeline_completion":{"until":pipeline_completed.agent_until,"outcome":pipeline_completed.outcome,"events":core.task_watch_events_for(pipeline_id)?},
            "main_xd_devices": devices(&main), "child_xd_devices": devices_of("E2E_CHILD"), "reviewer_xd_devices": devices_of("E2E_REVIEWER"),
            "child_model_tools": tool_names(&first("E2E_CHILD")),
            "child_watch_result": result(&child_rows, "e2e_child_watch"), "child_roles_result": result(&child_rows, "e2e_child_roles"),
            "child_task_result": result(&rows, "e2e_child"), "child_final": final_text(&child_rows),
            "reviewer_model_tools": tool_names(&first("E2E_REVIEWER")), "reviewer_task_result": result(&rows, "e2e_reviewer"), "reviewer_final": final_text(&reviewer_rows),
            "reviewer_write_result": result(&reviewer_rows, "e2e_reviewer_write"),
            "subagent_waits": (["e2e_wait_1", "e2e_wait_2", "e2e_wait_3"].iter().map(|call| result(&rows, call)).filter(|value| !value.is_null()).collect::<Vec<_>>()),
            "watch_stop_review": result(&rows, "e2e_stop_review"), "watch_stop_ref": result(&rows, "e2e_stop_ref"), "watch_list_after": result(&rows, "e2e_list_after"),
            "watch_records_after_stop": stopped, "activity_after_turn_two": format!("{released:?}"),
            "review_watch_events": review_events, "ref_watch_events": ref_events,
            "fixture_unanswered_reads": unanswered,
            "fixture_non_get_requests": (fixture.seen.lock().iter().filter(|target| !target.starts_with('/')).cloned().collect::<std::collections::BTreeSet<_>>()),
            "activity_trace": format!("{:?}", activity.lock()),
            "model_requests": requests.len(),
        });
        println!("AGENT_TOOLS_E2E {}", serde_json::to_string_pretty(&evidence)?);
        // Acceptance, evaluated only after the complete evidence is printed.
        let mut failures = Vec::new();
        let mut check = |ok: bool, what: &str| if !ok { failures.push(what.to_owned()); };
        check(receipts.iter().any(|names| ["noli_forge_watch", "noli_model_roles"].iter().all(|tool| names.as_array().is_some_and(|names| names.iter().any(|name| name == tool)))), "registration receipt lists noli_forge_watch and noli_model_roles");
        check(["noli_forge_watch", "noli_model_roles"].iter().all(|tool| devices(&main).iter().any(|name| name == tool)), "OMP mounts both tools as xd:// devices for the main agent");
        check(AGENTS.iter().all(|name| task_tool.contains(name)), "task tool offers every bundled Noli agent");
        let roles = parsed(&evidence["roles"]);
        let role = |name: &str| roles["roles"].as_array().and_then(|roles| roles.iter().find(|role| role["name"] == name)).cloned().unwrap_or(Value::Null);
        check(evidence["roles"]["is_error"] == false && role("default")["configured"] == true, "noli_model_roles reports the configured default role");
        check(role("council-1")["configured"] == true, "explicitly routed Council 1 is configured");
        check(role("council-2")["configured"] == false && role("council-3")["configured"] == false, "unset councils report configured:false");
        check(started.iter().all(|value| value["is_error"] == false) && ids.iter().all(Option::is_some), "main agent starts review and ref watches");
        check(ids.iter().flatten().all(|id| evidence["watch_list"]["text"].as_str().is_some_and(|text| text.contains(id.as_str()))), "watch list returns both watches");
        check(waiting == Some(ThreadActivity::Waiting), "thread reports Waiting while agent watches are armed");
        check(waiting_again == Some(ThreadActivity::Waiting), "Waiting survives an unrelated turn while watches stay armed");
        check(pipeline_running.0.initialized && pipeline_running.0.state==WatchState::Active && pipeline_running.0.checks_stability==0, "worker durably observes running CI before the fixture allows success");
        check(armed[0]["until"]=="Some(PipelineSuccess)" && pipeline_completed.agent_until==Some(WatchUntil::PipelineSuccess) && pipeline_completed.outcome==Some(WatchOutcome::Met),"real OMP pipeline-success waits beyond running CI and completes on native success");
        // A CI-only ref watch either keeps observing or reaches its terminal CI outcome on the fixture's pipeline.
        check(armed[1]["state"] == "Active" || (armed[1]["state"] == "Terminal" && matches!(armed[1]["outcome"].as_str(), Some("Some(Met)" | "Some(Failed)"))), "ref watch observes the fixture (active or a terminal CI outcome)");
        check(evidence["child_watch_result"]["is_error"] == true && evidence["child_roles_result"]["is_error"] == false, "subagent noli_forge_watch is refused while its noli_model_roles succeeds");
        check(evidence["child_final"] == "E2E_CHILD_DONE" && evidence["reviewer_final"] == "E2E_REVIEWER_DONE no findings", "both subagents completed");
        let offered = |key: &str, tool: &str| evidence[key].as_array().is_some_and(|names| names.iter().any(|name| name == tool));
        // The reviewer's initial inventory is in its system prompt, so read OMP's own
        // "Mounted devices:" list from the refused call as well as any later mount notice.
        let reviewer_mounted = evidence["reviewer_write_result"]["text"].as_str().and_then(|text| text.split_once("Mounted devices: ")).map(|(_, rest)| rest.split(". ").next().unwrap_or_default().to_owned()).unwrap_or_default();
        check(!reviewer_mounted.is_empty() && !reviewer_mounted.contains("noli_forge_write")
            && ["noli_forge_write_v1", "noli_forge_write_status_v1"].iter().all(|tool| !offered("reviewer_xd_devices", tool)), "noli-reviewer is not offered forge write tools");
        check(evidence["reviewer_write_result"]["is_error"] == true
            && evidence["reviewer_write_result"]["text"].as_str().is_some_and(|text| text.starts_with("No such tool: xd://noli_forge_write_v1")), "noli-reviewer cannot use noli_forge_write_v1");
        check(["noli_forge_write_v1", "noli_forge_write_status_v1"].iter().all(|tool| offered("child_xd_devices", tool)), "a general subagent keeps forge write tools");
        check(evidence["watch_stop_review"]["is_error"] == false && evidence["watch_stop_ref"]["is_error"] == false, "main agent stops both watches");
        check(released.is_some_and(|current| current != ThreadActivity::Waiting), "Waiting ends after stop");
        check(requests.iter().all(|request| request["model"] == "stable"), "every model request stayed on the scripted endpoint");
        if !failures.is_empty() { return Err(format!("Agent tools acceptance failed: {failures:?}").into()); }
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    }.await;
    connection.shutdown().await; running.shutdown(); let shutdown = running.wait().await; server.abort();
    let verdict = outcome.and(shutdown.map_err(Into::into));
    // NOLI_E2E_KEEP retains the private data directory for inspection; it is otherwise removed.
    if verdict.is_err() && std::env::var_os("NOLI_E2E_KEEP").is_some() { eprintln!("AGENT_TOOLS_E2E_KEPT {}", directory.keep().display()); }
    verdict?;
    println!("AGENT_TOOLS_E2E_PASS provider={kind:?}");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    // NOLI_E2E_LOG=<filter> writes server tracing to stderr for diagnosis.
    if let Ok(filter) = std::env::var("NOLI_E2E_LOG") {
        tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new(filter)).with_writer(std::io::stderr).init();
    }
    // NOLI_E2E_PROVIDER=github|gitlab runs one provider; both by default.
    let only = std::env::var("NOLI_E2E_PROVIDER").ok();
    for kind in [ForgeKind::Github, ForgeKind::Gitlab] {
        if only.as_deref().is_some_and(|name| !name.eq_ignore_ascii_case(&format!("{kind:?}"))) { continue; }
        scenario_for(kind).await?;
    }
    println!("AGENT_TOOLS_E2E_OK");
    Ok(())
}
