//! Actual Noli Runtime and a pinned official OMP executable with a loopback model.
//! Set NOLI_TEST_OMP to the executable, NOLI_TEST_OMP_SDK to its SDK package
//! directory, NOLI_TEST_OMP_SHA256 to its digest, and PI_CODING_AGENT_DIR to an
//! empty disposable directory. Run each ignored case separately with --test-threads=2.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use noli_core::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_server::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api as ui;
use serde_json::{Value, json};
use parking_lot::Mutex;
use std::{sync::Arc, time::{Duration, Instant}};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
mod support;

const FIRST: &str = "SMOKE_FIRST_PROMPT run the sleep tool";
const STEER: &str = "SMOKE_STEER_MARKER change course";
const QUEUED: &str = "SMOKE_QUEUED_MARKER next turn";
const BLOCKED: &str = "SMOKE_BLOCKED_PROMPT run the long tool";
const BLOCKED_STEER: &str = "SMOKE_BLOCKED_STEER with picture";
const BLOCKED_QUEUED: &str = "SMOKE_BLOCKED_QUEUED with picture";
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aR1sAAAAASUVORK5CYII=";
const UNTRACKED: &str = "SMOKE_UNTRACKED_WAKE run the long tool";
const UNTRACKED_STEER: &str = "SMOKE_UNTRACKED_STEER with picture";
const UNTRACKED_QUEUED: &str = "SMOKE_UNTRACKED_QUEUED with picture";
const UNTRACKED_PROMOTED: &str = "SMOKE_UNTRACKED_PROMOTED send now";

fn official_binary() -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let binary = std::path::PathBuf::from(std::env::var_os("NOLI_TEST_OMP").expect("Set NOLI_TEST_OMP to the exact official executable"));
    let sdk = std::path::PathBuf::from(std::env::var_os("NOLI_TEST_OMP_SDK").expect("Set NOLI_TEST_OMP_SDK to the exact SDK package directory"));
    let package: Value = serde_json::from_slice(&std::fs::read(sdk.join("package.json")).unwrap()).unwrap();
    assert_eq!(package["name"], "@oh-my-pi/pi-coding-agent");
    let version = package["version"].as_str().unwrap();
    let mut file = std::fs::File::open(&binary).unwrap();
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer).unwrap();
        if count == 0 { break; }
        digest.update(&buffer[..count]);
    }
    let digest = format!("{:x}", digest.finalize());
    assert_eq!(digest, std::env::var("NOLI_TEST_OMP_SHA256").expect("Set NOLI_TEST_OMP_SHA256 to the pinned binary digest"));
    let output = std::process::Command::new(&binary).arg("--version").env_remove("BUN_BE_BUN").output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), format!("omp/{version}"));
    println!("OFFICIAL_QUEUE_PROVENANCE binary={} sdk={} version={version} sha256={digest}", binary.display(), sdk.display());
    binary
}

/// Scripted OpenAI chat-completions model. Records every request body.
async fn provider(log: Arc<Mutex<Vec<(Instant, Value)>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let end = loop {
                let mut buffer = [0; 8192];
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") { break end + 4; }
            };
            let headers = String::from_utf8_lossy(&bytes[..end]).to_string();
            let length = headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
            }).unwrap_or(0);
            while bytes.len() - end < length {
                let mut buffer = [0; 8192];
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
            }
            if !headers.starts_with("POST /v1/chat/completions ") {
                socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                continue;
            }
            let body: Value = serde_json::from_slice(&bytes[end..end + length]).unwrap();
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let last_user = messages.iter().rev().find(|m| m["role"] == "user").map(|m| m["content"].to_string()).unwrap_or_default();
            let has_tool_result = messages.iter().any(|m| m["role"] == "tool");
            let title = !body["tools"].as_array().is_some_and(|tools| !tools.is_empty());
            let delta = if title {
                json!({"role":"assistant","content":"Smoke"})
            } else if last_user.contains(QUEUED) {
                json!({"role":"assistant","content":"QUEUED_DONE"})
            } else if last_user.contains(FIRST) && !has_tool_result {
                json!({"role":"assistant","tool_calls":[{"index":0,"id":"call-sleep","type":"function",
                    "function":{"name":"bash","arguments":json!({"command":"touch started && sleep 6"}).to_string()}}]})
            } else if (last_user.contains(BLOCKED) || last_user.contains(UNTRACKED)) && !has_tool_result {
                json!({"role":"assistant","tool_calls":[{"index":0,"id":"call-block","type":"function",
                    "function":{"name":"bash","arguments":json!({"command":"touch started && sleep 15"}).to_string()}}]})
            } else if last_user.contains(BLOCKED_QUEUED) {
                json!({"role":"assistant","content":"QUEUED_DONE"})
            } else {
                json!({"role":"assistant","content":"FIRST_DONE"})
            };
            if !title { log.lock().push((Instant::now(), body)); }
            let finish = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
            let chunk = |delta: Value, finish: Value| json!({"id":"queue-smoke","object":"chat.completion.chunk",
                "created":1,"model":"stable","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string();
            let stream = format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n", chunk(delta, Value::Null), chunk(json!({}), json!(finish)));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await.unwrap();
            socket.write_all(stream.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
        }
    });
    base
}

async fn until(core: &Core, thread: &ThreadId, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(90);
    while !done() {
        if Instant::now() >= deadline {
            for item in core.snapshot(thread).unwrap().1 { eprintln!("{}", serde_json::to_string(&item.body).unwrap()); }
            panic!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn prompt(core: &Core, thread: &ThreadId, text: &str) -> Option<(usize, ui::PromptDelivery)> {
    core.snapshot(thread).unwrap().1.iter().enumerate().find_map(|(index, item)| match &item.body {
        ui::TimelineBody::Prompt { text: body, delivery, .. } if body == text => Some((index, *delivery)),
        _ => None,
    })
}

#[tokio::test]
#[ignore = "starts official OMP"]
async fn official_steer_is_native_and_queued_message_starts_after_the_run() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let binary = official_binary();
    let base = provider(log.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    // The launched OMP inherits PI_CODING_AGENT_DIR from this process.
    let agent = std::path::PathBuf::from(std::env::var_os("PI_CODING_AGENT_DIR").expect("PI_CODING_AGENT_DIR"));
    let work = dir.path().join("work");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(agent.join("models.yml"), json!({"providers":{"loop":{"baseUrl":base,"api":"openai-completions","auth":"none",
        "models":[{"id":"stable","name":"Scripted smoke","reasoning":false,"input":["text"],
        "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":32768,"maxTokens":1024}]}}}).to_string()).unwrap();
    std::fs::write(agent.join("config.yml"), "tools:\n  approvalMode: yolo\n").unwrap();

    let core = Arc::new(Core::open_in_memory().unwrap());
    let thread = ThreadId::generate();
    let project = ProjectId::generate();
    let workspace = ui::Workspace { kind: ui::WorkspaceKind::Checkout, path: work.display().to_string(), branch: None, base: None };
    core.apply(Some(&thread), &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: "Queue smoke".into(), path: workspace.path.clone(), is_git: false, default_branch: None },
        DecidedEvent::ThreadCreated { project_id: Some(project), title: "Queue smoke".into(), workspace,
            settings: ui::ThreadSettings { approval: ui::ApprovalMode::Never, model: Some("loop/stable".into()), thinking: None, profile: None, prewalk: None, auto_compaction: None, extended_context: None } },
    ], vec![]).unwrap();
    // Satisfy the managed-profile gate; the factory runs the official `omp` on PATH.
    support::managed_selection(dir.path());
    let runtime = Runtime::with_factory(core.clone(), RuntimeConfig {
        identity: ServerIdentity { server_id: "queue-smoke".into(), server_version: "0.1.0".into(), started_ms: 0 },
        data_dir: dir.path().into(), host: noli_host::Host::local(),
        launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: Some(binary.clone().into_os_string()),
        secrets: Arc::from(noli_server::secrets::open(ui::SecretStoreKind::File, dir.path().join("secrets")).unwrap()),
        live: Arc::new(|_, _| {}),
    }, Arc::new(move |_| Arc::new(noli_adapter_omp::OmpAdapter::new(Some(binary.clone()), noli_adapter_omp::OmpConfig::default())))).unwrap();
    let id = thread.as_str().to_owned();

    let outcome = tokio::time::timeout(Duration::from_secs(150), async {
        runtime.send(&id, FIRST.into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        until(&core, &thread, "running bash", || work.join("started").exists()).await;
        let steered_at = Instant::now();
        runtime.send(&id, STEER.into(), vec![], ui::PromptDelivery::Steer).await.unwrap();
        let ui::UiCommandResult::QueuedAdd(accepted) = runtime.execute(ui::UiCommand::QueuedAdd {
            thread_id: id.clone(), id: uuid::Uuid::now_v7().to_string(), text: QUEUED.into(), context_source: None, images: vec![],
        }).await.unwrap() else { panic!("queued.add result") };
        assert_eq!(core.message_queue(&thread).unwrap().items[0].id, accepted.id);

        until(&core, &thread, "queued turn request", || log.lock().iter().any(|(_, body)| body.to_string().contains(QUEUED))).await;
        until(&core, &thread, "idle", || core.open_turns(&thread).unwrap().is_empty()
            && runtime.summary(&id).unwrap().activity == ui::ThreadActivity::Idle).await;

        let log = log.lock().clone();
        let steered = log.iter().position(|(_, body)| body.to_string().contains(STEER)).expect("steer reached the model");
        let queued = log.iter().position(|(_, body)| body.to_string().contains(QUEUED)).unwrap();
        assert!(!log[steered].1.to_string().contains(QUEUED), "queued message leaked into the running turn");
        assert!(queued > steered, "queued message must start after the steered run");
        let last_user = log[queued].1["messages"].as_array().unwrap().iter().rev().find(|m| m["role"] == "user").unwrap().to_string();
        assert!(last_user.contains(QUEUED), "queued message is the new turn's user prompt");
        assert!(core.message_queue(&thread).unwrap().items.is_empty());
        let (steer_index, steer_delivery) = prompt(&core, &thread, STEER).unwrap();
        let (queued_index, queued_delivery) = prompt(&core, &thread, QUEUED).unwrap();
        assert_eq!((steer_delivery, queued_delivery), (ui::PromptDelivery::Steer, ui::PromptDelivery::Prompt));
        assert!(queued_index > steer_index);
        println!("T3_QUEUE_E2E_OK requests={} steer_reached_model_after_ms={} queued_request_index={queued}",
            log.len(), log[steered].0.duration_since(steered_at).as_millis());
    }).await;
    runtime.shutdown().await;
    outcome.expect("queue smoke timed out");
}

fn queue_observers(core: &Core, thread: &ThreadId) -> (tokio::sync::broadcast::Receiver<ui::MessageQueue>, tokio::sync::broadcast::Receiver<ui::MessageQueue>) {
    let (sender, first) = tokio::sync::broadcast::channel(128);
    let second = sender.subscribe();
    sender.send(core.message_queue(thread).unwrap()).unwrap();
    core.set_journal_hook(Arc::new(move |entries| {
        for entry in entries {
            if let noli_core::JournalEntry::Queued { queue, .. } = entry {
                let _ = sender.send(queue.clone());
            }
        }
    }));
    (first, second)
}

async fn observed_queue(receiver: &mut tokio::sync::broadcast::Receiver<ui::MessageQueue>, revision: u64) -> ui::MessageQueue {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let queue = receiver.recv().await.unwrap();
            if queue.revision >= revision { return queue; }
        }
    }).await.expect("independent durable observer must receive queue publication")
}

struct LostReceiptAgent {
    native: noli_adapter_omp::OmpAdapter,
    requests: Arc<Mutex<Vec<(Instant, Value)>>>,
    armed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl noli_protocol::Agent for LostReceiptAgent {
    fn info(&self) -> noli_protocol::AdapterInfo { noli_protocol::Agent::info(&self.native) }

    async fn execute(&self, operation: noli_protocol::Operation) -> Result<noli_protocol::OperationResult, noli_protocol::AgentError> {
        let target = matches!(&operation, noli_protocol::Operation::Send { text, .. } if text == QUEUED);
        let result = noli_protocol::Agent::execute(&self.native, operation).await;
        if target && result.is_ok() && self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            tokio::time::timeout(Duration::from_secs(90), async {
                while !self.requests.lock().iter().any(|(_, body)| body.to_string().contains(QUEUED)) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }).await.expect("native must consume the actual image prompt before receipt loss");
            return Err(noli_protocol::AgentError::Transport { message: "Injected native receipt loss after provider consumption".into() });
        }
        result
    }

    fn events(&self) -> futures::stream::BoxStream<'static, noli_protocol::AgentEvent> {
        noli_protocol::Agent::events(&self.native)
    }
}

fn disk_runtime(core: Arc<Core>, root: &std::path::Path, binary: &std::path::Path, lost_receipt: Option<Arc<Mutex<Vec<(Instant, Value)>>>>) -> Arc<Runtime> {
    let binary = binary.to_owned();
    Runtime::with_factory(core, RuntimeConfig {
        identity: ServerIdentity { server_id: "queue-restart-smoke".into(), server_version: "0.1.0".into(), started_ms: 0 },
        data_dir: root.into(), host: noli_host::Host::local(),
        launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: Some(binary.clone().into_os_string()),
        secrets: Arc::from(noli_server::secrets::open(ui::SecretStoreKind::File, root.join("secrets")).unwrap()),
        live: Arc::new(|_, _| {}),
    }, Arc::new(move |_| {
        let native = noli_adapter_omp::OmpAdapter::new(Some(binary.clone()), noli_adapter_omp::OmpConfig::default());
        match &lost_receipt {
            Some(requests) => Arc::new(LostReceiptAgent { native, requests: requests.clone(), armed: std::sync::atomic::AtomicBool::new(true) }) as Arc<dyn noli_protocol::Agent>,
            None => Arc::new(native),
        }
    })).unwrap()
}

#[tokio::test]
#[ignore = "starts official OMP; run individually with a disposable PI_CODING_AGENT_DIR and --test-threads=2"]
async fn official_image_queue_survives_restart_and_rejects_stale_client_edits() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let binary = official_binary();
    let base = provider(log.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let agent = std::path::PathBuf::from(std::env::var_os("PI_CODING_AGENT_DIR").expect("PI_CODING_AGENT_DIR"));
    let work = dir.path().join("restart-work");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(agent.join("models.yml"), json!({"providers":{"loop":{"baseUrl":base,"api":"openai-completions","auth":"none",
        "models":[{"id":"stable","name":"Scripted image queue","reasoning":false,"input":["text","image"],
        "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":32768,"maxTokens":1024}]}}}).to_string()).unwrap();
    std::fs::write(agent.join("config.yml"), "tools:\n  approvalMode: yolo\n").unwrap();
    support::managed_selection(dir.path());
    let path = dir.path().join("queue-restart.db");
    let core = Arc::new(Core::open(&path).unwrap());
    let thread = ThreadId::generate();
    let project = ProjectId::generate();
    let workspace = ui::Workspace { kind: ui::WorkspaceKind::Checkout, path: work.display().to_string(), branch: None, base: None };
    core.apply(Some(&thread), &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: "Queue restart".into(), path: workspace.path.clone(), is_git: false, default_branch: None },
        DecidedEvent::ThreadCreated { project_id: Some(project), title: "Queue restart".into(), workspace,
            settings: ui::ThreadSettings { approval: ui::ApprovalMode::Never, model: Some("loop/stable".into()), thinking: None, profile: None, prewalk: None, auto_compaction: None, extended_context: None } },
    ], vec![]).unwrap();
    let runtime = disk_runtime(core.clone(), dir.path(), &binary, None);
    let (mut client_a, mut client_b) = queue_observers(&core, &thread);
    let id = thread.as_str().to_owned();
    let image = |name: &str| ui::ImageAttachment { name: name.into(), mime_type: "image/png".into(),
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aR1sAAAAASUVORK5CYII=".into() };
    runtime.send(&id, FIRST.into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    until(&core, &thread, "running native tool before restart", || work.join("started").exists()).await;
    let first = uuid::Uuid::new_v4().to_string();
    let second = uuid::Uuid::new_v4().to_string();
    let mut accepted_revision = 0;
    for (queued_id, name) in [(&first, "first.png"), (&second, "second.png")] {
        let ui::UiCommandResult::QueuedAdd(accepted) = runtime.execute(ui::UiCommand::QueuedAdd { thread_id: id.clone(), id: queued_id.clone(), text: QUEUED.into(), context_source: None, images: vec![image(name)] }).await.unwrap() else { panic!("queued.add must return its durable revision"); };
        accepted_revision = accepted.revision;
    }
    let client_a_state = observed_queue(&mut client_a, accepted_revision).await;
    let client_b_state = observed_queue(&mut client_b, accepted_revision).await;
    assert_eq!(client_a_state, client_b_state);
    assert_eq!(client_a_state.items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), [first.as_str(), second.as_str()]);
    assert_eq!(client_a_state.items[0].images, [image("first.png")]);
    assert_eq!(client_b_state.items[1].images, [image("second.png")]);
    runtime.execute(ui::UiCommand::QueuedMove { thread_id: id.clone(), id: second.clone(), expected_revision: client_a_state.revision, before_id: Some(first.clone()) }).await.unwrap();
    let stale = runtime.execute(ui::UiCommand::QueuedEdit { thread_id: id.clone(), id: first.clone(), expected_revision: client_b_state.revision,
        text: "STALE_EDIT_MUST_NOT_REACH_NATIVE".into(), context_source: None, images: vec![] }).await.unwrap_err();
    assert_eq!(stale.to_ui("stale-client").code, "queued.changed");
    let moved_a = observed_queue(&mut client_a, client_a_state.revision + 1).await;
    let moved_b = observed_queue(&mut client_b, client_b_state.revision + 1).await;
    assert_eq!(moved_a, moved_b);
    assert_eq!(moved_a.items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), [second.as_str(), first.as_str()]);
    runtime.execute(ui::UiCommand::QueuedMove { thread_id: id.clone(), id: second.clone(), expected_revision: moved_a.revision, before_id: None }).await.unwrap();
    runtime.interrupt(&id).await.unwrap();
    runtime.shutdown().await;
    drop(runtime);
    drop(core);

    let core = Arc::new(Core::open(&path).unwrap());
    let runtime = disk_runtime(core.clone(), dir.path(), &binary, Some(log.clone()));
    let (mut client_a, mut client_b) = queue_observers(&core, &thread);
    runtime.start();
    let recovered = core.message_queue(&thread).unwrap();
    let recovered_a = observed_queue(&mut client_a, recovered.revision).await;
    let recovered_b = observed_queue(&mut client_b, recovered.revision).await;
    assert_eq!(recovered_a, recovered_b);
    assert_eq!(recovered_a, recovered);
    assert!(recovered.held.is_some());
    assert_eq!(recovered.items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), [first.as_str(), second.as_str()]);
    assert_eq!(recovered.items[0].images, [image("first.png")]);
    assert_eq!(recovered.items[1].images, [image("second.png")]);
    let requests_before_resume = log.lock().len();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(log.lock().len(), requests_before_resume, "restart must not replay held work");
    runtime.execute(ui::UiCommand::QueuedResume { thread_id: id.clone() }).await.unwrap();
    until(&core, &thread, "lost native receipt after real image consumption", || core.thread_events(&thread).unwrap().iter().any(|event|
        matches!(&event.body, noli_core::EventBody::Decided(DecidedEvent::TurnOutcomeUnknown { turn_id }) if turn_id.as_str() == first))).await;
    // Issue #251: the native turn events and history for the consumed prompt
    // resolve the lost receipt to delivered, still without replay.
    until(&core, &thread, "native evidence resolves the lost receipt", || prompt_state(&core, &thread, &first) == Some(ui::PromptState::Sent)).await;
    assert!(matches!(runtime.execute(ui::UiCommand::TurnsCancel { thread_id: id.clone(), turn_id: first.clone() }).await.unwrap(),
        ui::UiCommandResult::TurnsCancel(ui::TurnCancelResult { status: ui::TurnCancelStatus::Delivered })));
    assert!(!runtime.summary(&id).unwrap().needs_attention, "an observed delivery is not a thread error");
    // The resolved turn no longer fences the queue: the next message starts in
    // this same process, exactly once (counted below).
    until(&core, &thread, "queue advances after reconciliation", || core.message_queue(&thread).unwrap().items.is_empty()
        && prompt_state(&core, &thread, &second) == Some(ui::PromptState::Sent)
        && core.snapshot(&thread).unwrap().1.iter().any(|item| item.turn_id.as_deref() == Some(second.as_str()) && item.entry_id.is_some())
        && core.open_turns(&thread).unwrap().is_empty() && runtime.summary(&id).unwrap().activity == ui::ThreadActivity::Idle).await;
    runtime.shutdown().await;
    drop(runtime);
    drop(core);
    let core = Arc::new(Core::open(&path).unwrap());
    let runtime = disk_runtime(core.clone(), dir.path(), &binary, None);
    runtime.start();
    let before_retry = log.lock().len();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(log.lock().len(), before_retry, "lost native receipt must never replay consumed input");
    assert!(core.message_queue(&thread).unwrap().items.is_empty());
    let requests = log.lock().clone();
    let queue_users = requests.iter().filter_map(|(_, body)| body["messages"].as_array()
        .and_then(|messages| messages.iter().rev().find(|message| message["role"] == "user"))
        .filter(|message| message.to_string().contains(QUEUED))).collect::<Vec<_>>();
    let items = core.snapshot(&thread).unwrap().1;
    assert_eq!(queue_users.len(), 2, "each duplicate-text input must reach native once; timeline={items:?}");
    for user in queue_users {
        assert_eq!(user["content"].as_array().unwrap().iter().filter(|part| part["type"] == "image_url").count(), 1);
    }
    assert!(!requests.iter().any(|(_, body)| body.to_string().contains("STALE_EDIT_MUST_NOT_REACH_NATIVE")));
    let first_position = items.iter().position(|item| item.turn_id.as_deref() == Some(first.as_str())).unwrap();
    let second_position = items.iter().position(|item| item.turn_id.as_deref() == Some(second.as_str())).unwrap();
    assert!(first_position < second_position, "caller identities preserve queue order after restart");
    runtime.shutdown().await;
    drop(runtime);
    drop(core);
    let core = Core::open(&path).unwrap();
    core.recover().unwrap();
    assert!(core.pending_operations(&thread).unwrap().is_empty());
    assert!(core.message_queue(&thread).unwrap().items.is_empty());
    println!("T3_QUEUE_RESTART_IMAGE_CAS_OK duplicate_inputs=2 image_deliveries=2 lost_native_receipt_no_replay=true");
}

fn prompt_state(core: &Core, thread: &ThreadId, turn: &str) -> Option<ui::PromptState> {
    core.timeline_item(thread, &format!("turn:{turn}")).unwrap().and_then(|item| match item.body {
        ui::TimelineBody::Prompt { state, .. } => Some(state),
        _ => None,
    })
}

struct Scripted {
    log: Arc<Mutex<Vec<(Instant, Value)>>>,
    core: Arc<Core>,
    thread: ThreadId,
    runtime: Arc<Runtime>,
    work: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

/// Official OMP on an image-capable scripted model, with a disk-backed Core.
async fn scripted(name: &str) -> Scripted {
    let log = Arc::new(Mutex::new(Vec::new()));
    let binary = official_binary();
    let base = provider(log.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let agent = std::path::PathBuf::from(std::env::var_os("PI_CODING_AGENT_DIR").expect("PI_CODING_AGENT_DIR"));
    let work = dir.path().join("work");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(agent.join("models.yml"), json!({"providers":{"loop":{"baseUrl":base,"api":"openai-completions","auth":"none",
        "models":[{"id":"stable","name":name,"reasoning":false,"input":["text","image"],
        "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":32768,"maxTokens":1024}]}}}).to_string()).unwrap();
    std::fs::write(agent.join("config.yml"), "tools:\n  approvalMode: yolo\n").unwrap();
    support::managed_selection(dir.path());
    let core = Arc::new(Core::open(&dir.path().join("scripted.db")).unwrap());
    let thread = ThreadId::generate();
    let project = ProjectId::generate();
    let workspace = ui::Workspace { kind: ui::WorkspaceKind::Checkout, path: work.display().to_string(), branch: None, base: None };
    core.apply(Some(&thread), &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: name.into(), path: workspace.path.clone(), is_git: false, default_branch: None },
        DecidedEvent::ThreadCreated { project_id: Some(project), title: name.into(), workspace,
            settings: ui::ThreadSettings { approval: ui::ApprovalMode::Never, model: Some("loop/stable".into()), thinking: None, profile: None, prewalk: None, auto_compaction: None, extended_context: None } },
    ], vec![]).unwrap();
    let runtime = disk_runtime(core.clone(), dir.path(), &binary, None);
    Scripted { log, core, thread, runtime, work, _dir: dir }
}

fn image() -> ui::ImageAttachment {
    ui::ImageAttachment { name: "shot.png".into(), mime_type: "image/png".into(), data: PNG.into() }
}

/// The marker reached the model, and the final conversation holds it once.
fn delivered_once(log: &[(Instant, Value)], marker: &str) -> bool {
    log.last().is_some_and(|(_, body)| body["messages"].as_array().unwrap().iter()
        .filter(|message| message["role"] == "user" && message.to_string().contains(marker)).count() == 1)
}

fn assert_delivered_without_error(s: &Scripted, turns: &[&str]) {
    for turn in turns {
        assert_eq!(prompt_state(&s.core, &s.thread, turn), Some(ui::PromptState::Sent), "turn {turn} must be delivered");
    }
    let summary = s.runtime.summary(s.thread.as_str()).unwrap();
    assert!(!summary.needs_attention, "a delivered message is not a thread error: {:?}", summary.attention_reason);
    assert!(!s.core.thread_events(&s.thread).unwrap().iter().any(|event|
        matches!(&event.body, noli_core::EventBody::Decided(DecidedEvent::TurnOutcomeUnknown { .. }))));
}

/// Issue #251: image steer and image follow-up sent while the native turn is
/// blocked in a long tool call both resolve to delivered, without a thread error.
#[tokio::test]
#[ignore = "starts official OMP; run individually with a disposable PI_CODING_AGENT_DIR and --test-threads=2"]
async fn official_image_steer_and_follow_up_during_blocked_tool_resolve_delivered() {
    let s = scripted("Scripted blocked tool").await;
    let id = s.thread.as_str().to_owned();
    let outcome = tokio::time::timeout(Duration::from_secs(150), async {
        s.runtime.send(&id, BLOCKED.into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        until(&s.core, &s.thread, "blocked native tool", || s.work.join("started").exists()).await;
        let steer = uuid::Uuid::new_v4().to_string();
        s.runtime.execute(ui::UiCommand::TurnsSend { thread_id: id.clone(), turn_id: steer.clone(), text: BLOCKED_STEER.into(),
            images: vec![image()], delivery: ui::PromptDelivery::Steer, context_source: None }).await.unwrap();
        let queued = uuid::Uuid::new_v4().to_string();
        s.runtime.execute(ui::UiCommand::QueuedAdd { thread_id: id.clone(), id: queued.clone(), text: BLOCKED_QUEUED.into(),
            context_source: None, images: vec![image()] }).await.unwrap();
        until(&s.core, &s.thread, "steer and follow-up delivered", || {
            prompt_state(&s.core, &s.thread, &steer) == Some(ui::PromptState::Sent)
                && prompt_state(&s.core, &s.thread, &queued) == Some(ui::PromptState::Sent)
                && s.core.open_turns(&s.thread).unwrap().is_empty()
                && s.runtime.summary(&id).unwrap().activity == ui::ThreadActivity::Idle
        }).await;
        assert_delivered_without_error(&s, &[&steer, &queued]);
        let log = s.log.lock().clone();
        for marker in [BLOCKED_STEER, BLOCKED_QUEUED] { assert!(delivered_once(&log, marker), "{marker} reached the model once"); }
        println!("BLOCKED_TOOL_IMAGE_STEER_FOLLOW_UP_OK requests={}", log.len());
    }).await;
    s.runtime.shutdown().await;
    outcome.expect("blocked tool smoke timed out");
}

/// Issue #251: a native turn Noli did not start (here a follow-up drained by an
/// idle session, as IRC and background-job wakes are) is still a running turn.
/// Steers reach it, a queued message waits for it instead of being refused as a
/// busy prompt, and "Send now" on a queued message never fails as "no running turn".
#[tokio::test]
#[ignore = "starts official OMP; run individually with a disposable PI_CODING_AGENT_DIR and --test-threads=2"]
async fn official_untracked_native_turn_accepts_steer_queue_and_promotion_without_loss() {
    let s = scripted("Scripted untracked turn").await;
    let id = s.thread.as_str().to_owned();
    let outcome = tokio::time::timeout(Duration::from_secs(150), async {
        s.runtime.send(&id, "SMOKE_PREPARE plain reply".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        until(&s.core, &s.thread, "prepared idle", || s.log.lock().len() == 1 && s.core.open_turns(&s.thread).unwrap().is_empty()
            && s.runtime.summary(&id).unwrap().activity == ui::ThreadActivity::Idle).await;
        let wake = uuid::Uuid::new_v4().to_string();
        s.runtime.execute(ui::UiCommand::TurnsSend { thread_id: id.clone(), turn_id: wake.clone(), text: UNTRACKED.into(),
            images: vec![], delivery: ui::PromptDelivery::FollowUp, context_source: None }).await.unwrap();
        until(&s.core, &s.thread, "untracked native tool", || s.work.join("started").exists()).await;
        until(&s.core, &s.thread, "composer sees the native turn", || s.runtime.summary(&id).unwrap().activity == ui::ThreadActivity::Running).await;
        let queued = uuid::Uuid::new_v4().to_string();
        s.runtime.execute(ui::UiCommand::QueuedAdd { thread_id: id.clone(), id: queued.clone(), text: UNTRACKED_QUEUED.into(),
            context_source: None, images: vec![image()] }).await.unwrap();
        let steer = uuid::Uuid::new_v4().to_string();
        s.runtime.execute(ui::UiCommand::TurnsSend { thread_id: id.clone(), turn_id: steer.clone(), text: UNTRACKED_STEER.into(),
            images: vec![image()], delivery: ui::PromptDelivery::Steer, context_source: None }).await.unwrap();
        let promoted = uuid::Uuid::new_v4().to_string();
        let ui::UiCommandResult::QueuedAdd(added) = s.runtime.execute(ui::UiCommand::QueuedAdd { thread_id: id.clone(), id: promoted.clone(),
            text: UNTRACKED_PROMOTED.into(), context_source: None, images: vec![] }).await.unwrap() else { panic!("queued.add") };
        let promoted_turn = uuid::Uuid::new_v4().to_string();
        s.runtime.execute(ui::UiCommand::QueuedSteer { thread_id: id.clone(), id: promoted.clone(), expected_revision: added.revision,
            turn_id: promoted_turn.clone() }).await.expect("a running native turn accepts Send now");
        until(&s.core, &s.thread, "every message delivered", || {
            [&wake, &queued, &steer, &promoted_turn].iter().all(|turn| prompt_state(&s.core, &s.thread, turn) == Some(ui::PromptState::Sent))
                && s.core.message_queue(&s.thread).unwrap().items.is_empty()
                && s.core.open_turns(&s.thread).unwrap().is_empty()
                && s.runtime.summary(&id).unwrap().activity == ui::ThreadActivity::Idle
        }).await;
        assert_delivered_without_error(&s, &[&wake, &queued, &steer, &promoted_turn]);
        let log = s.log.lock().clone();
        for marker in [UNTRACKED_QUEUED, UNTRACKED_STEER, UNTRACKED_PROMOTED] { assert!(delivered_once(&log, marker), "{marker} reached the model once"); }
        println!("UNTRACKED_NATIVE_TURN_OK requests={}", log.len());
    }).await;
    s.runtime.shutdown().await;
    outcome.expect("untracked native turn smoke timed out");
}
