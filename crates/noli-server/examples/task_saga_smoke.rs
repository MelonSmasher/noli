//! Scheduled native execution only: real OMP, native TLS APIs, disposable Git and SQLite.
//! Reuses the snapshot qualification fixture, never user state or CLI credentials.
#[path = "task_snapshots_smoke.rs"]
#[allow(dead_code)]
mod native;
use std::{path::Path, sync::{Arc, atomic::Ordering}, time::Duration};
use noli_core::Core;
use noli_ui_api::*;
use serde_json::{json, Value};
use futures::FutureExt;

const MODEL: &str = "noli-openai-chat/stable";

fn message_text(message: &Value) -> String {
    message["content"].as_str().map(str::to_owned).unwrap_or_else(|| {
        message["content"].as_array().into_iter().flatten()
            .filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n")
    })
}

async fn completion(headers: axum::http::HeaderMap, axum::Json(request): axum::Json<Value>) -> std::result::Result<impl axum::response::IntoResponse, axum::http::StatusCode> {
    let bad = axum::http::StatusCode::BAD_REQUEST;
    if headers.get(axum::http::header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some("Bearer disposable-saga-model") { return Err(axum::http::StatusCode::UNAUTHORIZED); }
    if request["model"] != "stable" { return Err(bad); }
    let messages = request["messages"].as_array().ok_or(bad)?;
    let seed = messages.iter().rev().filter(|message| message["role"] == "user")
        .find_map(|message| serde_json::from_str::<Value>(&message_text(message)).ok())
        .filter(|seed| seed["event_class"] == "task_started" && seed["author_role"] == "system")
        .ok_or(bad)?;
    let attempt = seed["attempt_id"].as_str().ok_or(bad)?;
    let call_id = format!("native_saga_{attempt}");
    let last = messages.last().ok_or(bad)?;
    let after_tool = last["role"] == "tool";
    let delta = if after_tool {
        if last["tool_call_id"] != call_id || !message_text(last).lines().any(|line| line == "NATIVE_SAGA_TOOL_FINISHED") { return Err(bad); }
        json!({"role":"assistant","content":format!("NATIVE_SAGA_SEED_FINISHED:{attempt}")})
    } else {
        if !request["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "bash")) { return Err(bad); }
        json!({"role":"assistant","tool_calls":[{"index":0,"id":call_id,"type":"function","function":{"name":"bash","arguments":json!({"command":"printf 'NATIVE_SAGA_TOOL_FINISHED\\n'","timeout":10}).to_string()}}]})
    };
    let chunk = |delta: Value, finish: Value| json!({"id":"saga","object":"chat.completion.chunk","created":1,"model":"stable","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string();
    let body = format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n", chunk(delta, Value::Null), chunk(json!({}), json!(if after_tool { "stop" } else { "tool_calls" })));
    Ok(([(axum::http::header::CONTENT_TYPE, "text/event-stream")], body))
}

async fn models(headers: axum::http::HeaderMap) -> std::result::Result<axum::Json<Value>, axum::http::StatusCode> {
    if headers.get(axum::http::header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some("Bearer disposable-saga-model") { return Err(axum::http::StatusCode::UNAUTHORIZED); }
    Ok(axum::Json(json!({"object":"list","data":[{"id":"stable","object":"model"}]})))
}

async fn prepare(runtime: &Arc<noli_server::runtime::Runtime>, url: &str) -> Result<String> {
    runtime.start();
    let initial = runtime.core().settings()?.0.omp.default_profile;
    let UiCommandResult::OmpControl(NativeControlResponse::Workflow(preparation)) = runtime.execute(UiCommand::OmpControl {
        profile: initial, request: NativeControlRequest::Workflow { workflow: "onboarding.prepare".into(), parameters: Default::default(), confirmed: false },
    }).await? else { return Err("Missing native onboarding response".into()); };
    let settings = runtime.core().settings()?.0.omp;
    let profile = settings.default_profile;
    assert_eq!(preparation["completion"], true);
    assert_eq!(preparation["profile"], profile);
    assert!(settings.profiles.iter().any(|entry| entry.id == profile && entry.source == OmpProfileSource::Managed));
    let UiCommandResult::Gateway(gateway::GatewayResponse::KeysAdd(account)) = runtime.execute(UiCommand::Gateway {
        request: gateway::GatewayRequest::KeysAdd { secret: gateway::KeySecret::new("disposable-saga-model".into()), provider: gateway::ProviderKind::OpenAiCompatible,
            label: Some("Isolated saga qualification".into()), base_url: Some(url.into()), sync: gateway::SyncChoice::ThisMachine, workspace_id: None },
    }).await? else { return Err("Missing disposable Gateway key response".into()); };
    assert_eq!(account.models, 1);
    runtime.execute(UiCommand::ServerRescan).await?;
    let mut info = runtime.server_info();
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if info.borrow().as_ref().and_then(|info| info.model_catalogs.get(&profile))
                .is_some_and(|catalog| catalog.models.iter().any(|model| model.id == MODEL)) { break; }
            info.changed().await?;
        }
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    }).await??;
    Ok(profile)
}

async fn seed_finished(runtime: &Arc<noli_server::runtime::Runtime>, thread: &str, attempt: &TaskAttemptId, root: &Path) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let snapshot = runtime.thread_snapshot(thread)?;
            if snapshot.thread.activity == ThreadActivity::Idle {
                let binding = runtime.core().active_binding(&noli_core::ThreadId::new(thread))?.ok_or("Native seed binding missing")?;
                let history = Path::new(binding.handle.0["sessionFile"].as_str().ok_or("Native seed history missing")?).canonicalize()?;
                assert!(history.starts_with(root.canonicalize()?));
                let rows = std::fs::read_to_string(history)?.lines().map(serde_json::from_str::<Value>).collect::<std::result::Result<Vec<_>, _>>()?;
                let seeds = rows.iter().filter(|row| row["type"] == "message" && row["message"]["role"] == "user")
                    .filter_map(|row| serde_json::from_str::<Value>(&message_text(&row["message"])).ok())
                    .filter(|seed| seed["event_class"] == "task_started" && seed["attempt_id"].as_str() == Some(attempt.as_str())).count();
                assert_eq!(seeds, 1, "Native history must retain one actual seed across restart");
                let call_id = format!("native_saga_{}", attempt.as_str());
                let results = rows.iter().filter(|row| row["type"] == "message" && row["message"]["role"] == "toolResult" && row["message"]["toolCallId"] == call_id).collect::<Vec<_>>();
                assert_eq!(results.len(), 1, "The real seed bash result must be retained exactly once");
                let result = &results[0]["message"];
                assert_eq!(result["toolName"], "bash"); assert_eq!(result["isError"], false);
                assert!(result["interruption"].is_null());
                assert!(result["details"]["exitCode"].is_null() || result["details"]["exitCode"] == 0);
                assert_ne!(result["details"]["timedOut"], true);
                assert!(message_text(result).lines().any(|line| line == "NATIVE_SAGA_TOOL_FINISHED"));
                assert!(rows.iter().any(|row| row["type"] == "message" && row["message"]["role"] == "assistant"
                    && row["message"]["stopReason"] == "stop" && row["message"]["errorMessage"].is_null()
                    && message_text(&row["message"]) == format!("NATIVE_SAGA_SEED_FINISHED:{}", attempt.as_str())));
                assert!(!runtime.core().last_turn_failed(&noli_core::ThreadId::new(thread))?);
                return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await??;
    Ok(())
}
use tokio_rustls::rustls;
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

async fn campaign(provider: ForgeKind, input: &Path, stop_before: &str, compensate: bool) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    for name in ["managed-omp", "bridge-releases"] {
        native::copy_fixture(&input.join(name), &root.join(name), input, &mut Vec::new())?;
    }
    let provenance: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join("managed-omp/active.json"))?)?;
    if provenance["binary"]["sha256"].as_str().is_none() || provenance["bridge_commit"].as_str().is_none() {
        return Err("Exact native SDK/bridge provenance is required".into());
    }
    let fixture = native::Provider::start(provider).await?;
    let db = root.join("saga.sqlite");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let capabilities = noli_gateway::provider::ModelCapabilities {
        context_window: Some(32768), max_output_tokens: Some(1024), tools: true, parallel_tools: true,
        controls: Some(noli_gateway::provider::ModelControls { max_tokens: true, temperature: true, top_p: true, stop: true, ..Default::default() }),
        ..Default::default()
    };
    std::fs::create_dir_all(root.join("gateway"))?;
    std::fs::write(root.join("gateway/compatible-models.json"), serde_json::to_vec(&json!([{"base_url":format!("{url}/"),"models":[{"id":"stable","protocol":"open_ai_chat","capabilities":capabilities}]}]))?)?;
    let core = Arc::new(Core::open(&db)?);
    let runtime = native::native_runtime(root, core.clone())?;
    let model = tokio::spawn(async move { axum::serve(listener, axum::Router::new()
        .route("/v1/chat/completions", axum::routing::post(completion))
        .route("/v1/models", axum::routing::get(models))).await });
    let setup = std::panic::AssertUnwindSafe(async {
        let profile = prepare(&runtime, &url).await?;
        let (mut request, _) = native::setup_project(root, &core, &runtime, &fixture).await?;
        request.settings.approval = ApprovalMode::Never;
        request.settings.model = Some(MODEL.into());
        request.settings.profile = Some(profile);
        request.settings.prewalk = Some(gateway::policy::PrewalkOverride { enabled: Some(false), target: None });
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(request)
    }).catch_unwind().await;
    let request = match setup {
        Ok(Ok(request)) => request,
        Ok(Err(error)) => { runtime.shutdown().await; model.abort(); return Err(error); }
        Err(panic) => { runtime.shutdown().await; model.abort(); std::panic::resume_unwind(panic); }
    };
    let interrupted = std::panic::AssertUnwindSafe(async {
    // A real SQLite failure interrupts the actual production saga after its effect
    // and before its durable phase receipt. No fake native session/events are used.
    let sql = rusqlite::Connection::open(&db)?;
    sql.execute_batch(&format!("CREATE TRIGGER saga_cut BEFORE UPDATE OF phase ON task_attempts WHEN NEW.phase='{stop_before}' AND NEW.phase!=OLD.phase BEGIN SELECT RAISE(ABORT,'saga qualification interruption'); END;"))?;
    let interruption = runtime.execute(UiCommand::TasksStart { request: request.clone() }).await
        .expect_err("The selected durable phase must be interrupted");
    assert!(interruption.to_string().contains("saga qualification interruption"), "Start failed before the injected phase: {interruption}");
    let attempts = core.task_attempts_for_issue(&request.issue)?;
    assert_eq!(attempts.len(), 1);
    let held = &attempts[0];
    let id = held.association.attempt_id.clone();
    let thread = held.association.thread_id.clone();
    sql.execute_batch("DROP TRIGGER saga_cut;")?;
    drop(sql);
    Ok::<_, Box<dyn std::error::Error + Send + Sync>>((held.clone(), id, thread))
    }).catch_unwind().await;
    runtime.shutdown().await;
    drop(runtime);
    drop(core);
    let (held, id, thread) = match interrupted {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => { model.abort(); return Err(error); }
        Err(panic) => { model.abort(); std::panic::resume_unwind(panic); }
    };
    let reopened: Result<_> = (|| {
        let core = Arc::new(Core::open(&db)?);
        let runtime = native::native_runtime(root, core.clone())?;
        Ok((core, runtime))
    })();
    let (core, runtime) = match reopened { Ok(result) => result, Err(error) => { model.abort(); return Err(error); } };
    let result = std::panic::AssertUnwindSafe(async {
    let restored_profile = prepare(&runtime, &url).await?;
    assert_eq!(request.settings.profile.as_ref(), Some(&restored_profile));
    if compensate {
        let sentinel = Path::new(&held.workspace_path).join("untracked-user-work");
        std::fs::write(&sentinel, "must survive refused compensation")?;
        let cancel = || UiCommand::TasksCompensate { project_id: request.project_id.clone(), attempt_id: id.clone() };
        assert!(runtime.execute(cancel()).await.is_err());
        assert_eq!(std::fs::read_to_string(&sentinel)?, "must survive refused compensation");
        std::fs::remove_file(&sentinel)?; // Only this scenario's own sentinel.
        let UiCommandResult::TasksCompensate(result) = runtime.execute(cancel()).await? else { return Err("Wrong compensation response".into()); };
        assert_eq!(result.phase, TaskSagaPhase::Compensated);
        assert!(!Path::new(&held.workspace_path).exists());
        assert!(core.task_attempt(&id)?.is_some(), "Attempt history must survive cleanup");
    } else {
        // Provider deletion holds the same reservation, then restoration permits Resume.
        fixture.state.store(6, Ordering::SeqCst);
        let resume = || UiCommand::TasksResume { project_id: request.project_id.clone(), attempt_id: id.clone() };
        assert!(runtime.execute(resume()).await.is_err());
        assert_eq!(core.task_attempt(&id)?.ok_or("Attempt disappeared")?.phase, held.phase);
        fixture.state.store(1, Ordering::SeqCst); // Restore with untrusted provider text.
        let UiCommandResult::TasksResume(active) = runtime.execute(resume()).await? else { return Err("Wrong Resume response".into()); };
        assert_eq!(active.phase, TaskSagaPhase::Active);
        assert_eq!(active.association.attempt_id, id);
        assert_eq!(active.association.thread_id, thread);
        let UiCommandResult::TasksStart(replayed) = runtime.execute(UiCommand::TasksStart { request: request.clone() }).await? else { return Err("Wrong repeated Start response".into()); };
        assert_eq!(replayed.association.attempt_id, id);
        assert_eq!(core.task_attempts_for_issue(&request.issue)?.len(), 1);
        let snapshot = runtime.thread_snapshot(&thread)?;
        assert!(snapshot.thread.binding_id.is_some(), "Real native session binding required");
        let seeds = snapshot.items.iter().filter_map(|item| match &item.body {
            TimelineBody::Prompt { text, .. } => serde_json::from_str::<serde_json::Value>(text).ok(), _ => None,
        }).filter(|value| value["attempt_id"].as_str() == Some(id.as_str())).collect::<Vec<_>>();
        assert_eq!(seeds.len(), 1, "Restart must not duplicate the native seed submission");
        let encoded = serde_json::to_string(&seeds[0])?;
        assert!(!encoded.contains("private-provider-canary"));
        assert_eq!(seeds[0]["event_class"], "task_started");
        assert_eq!(seeds[0]["author_role"], "system");
        seed_finished(&runtime, &thread, &id, root).await?;
    }
    Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    }).catch_unwind().await;
    runtime.shutdown().await;
    model.abort();
    match result { Ok(result) => result?, Err(panic) => std::panic::resume_unwind(panic) }
    println!("TASK_SAGA_NATIVE_PROVIDER {provider:?} before={stop_before} compensate={compensate} attempt={} thread={thread} sdk={} bridge={}", id.as_str(), provenance["binary"]["sha256"], provenance["bridge_commit"]);
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let input = native::input()?;
    tokio::time::timeout(Duration::from_secs(1800), async {
        for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
            for phase in ["branch", "worktree", "thread", "seed", "watcher", "active"] {
                campaign(provider, &input, phase, false).await?;
            }
            campaign(provider, &input, "thread", true).await?;
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    }).await??;
    println!("task saga native smoke passed");
    Ok(())
}
