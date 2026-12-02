//! Real certified OMP qualification, exclusively against disposable loopback providers.
//! Run with --features snapshot-profile and the immutable inputs used by forge_mutations_smoke.
//! HOME must name an empty disposable directory; no installed profile is opened or modified.
//! Build: cargo build -p noli-server --features snapshot-profile --example automatic_routing_smoke
//! Execute that example binary with HOME=$(mktemp -d), NOLI_TEST_BUN=$(command -v bun),
//! NOLI_TEST_OMP_ARTIFACT pointing to the immutable 18.13.3 release directory, and
//! NOLI_TEST_FORGE_BRIDGE_ARTIFACT pointing to the immutable 0.1.0 bridge directory.
//! JSON evidence explicitly distinguishes HTTP/native restart coverage from stateful WS coverage.
#[path = "forge_mutations_smoke.rs"]
mod seed;
#[cfg(feature = "snapshot-profile")]
#[path = "support/automatic_provider_fixtures.rs"]
mod actual;
use std::{path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::Duration};
use axum::{extract::State, http::{HeaderMap, StatusCode}, response::IntoResponse, Json};
use noli_core::ThreadId;
use noli_server::{runtime::Runtime, paths::ServerPaths};
use noli_gateway::{AccountStore, provider::ProviderAdapter};
use noli_ui_api::*;
use serde_json::{json, Value};
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const RECEIPT: &str = "AUTOMATIC_ACTION_RECEIPT";
const OPAQUE: &str = "synthetic-account-bound-encrypted-history";
const SOURCE_MODEL: &str = "gpt-5.4";
const CLAUDE_MODEL: &str = "claude-haiku-4-5";
// The loopback OpenAI provider reports limits in discovery, as API-key
// accounts require before managed OMP may use a model.
const SOURCE_CONTEXT: u64 = 400_000;
const SOURCE_OUTPUT: u32 = 128_000;
#[derive(Clone, Default)]
struct Provider {
    requests: Arc<parking_lot::Mutex<Vec<Value>>>,
    sequence: Arc<AtomicUsize>,
    fail_source: Arc<AtomicBool>,
    expected_claude: Arc<parking_lot::Mutex<String>>,
}
fn sse(frames: Vec<Value>) -> axum::response::Response {
    ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], frames.into_iter()
        .map(|frame| format!("data: {frame}\n\n")).collect::<String>()).into_response()
}
/// Chat Completions streams end with the `[DONE]` sentinel; EOF before it is an interruption.
fn chat_sse(frames: Vec<Value>) -> axum::response::Response {
    ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], frames.into_iter()
        .map(|frame| format!("data: {frame}\n\n")).chain(std::iter::once("data: [DONE]\n\n".to_owned())).collect::<String>()).into_response()
}
async fn completion(State(state): State<Provider>, headers: HeaderMap, Json(body): Json<Value>) -> axum::response::Response {
    let bearer = headers.get("authorization").and_then(|value| value.to_str().ok()).unwrap_or("").to_owned();
    let index = state.sequence.fetch_add(1, Ordering::SeqCst);
    assert!(!headers.contains_key("x-noli-model-role"), "Private native role selector leaked upstream");
    state.requests.lock().push(json!({"bearer":bearer,"body":body}));
    if body["model"] == SOURCE_MODEL {
        assert!(!body.to_string().contains("native-claude-"), "Anthropic signature reached OpenAI upstream");
    }
    if body["model"] == SOURCE_MODEL && state.fail_source.load(Ordering::SeqCst) {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error":{"type":"server_error","message":"synthetic pre-delivery source failure"}}))).into_response();
    }
    let text = body.to_string();
    let action_done = text.contains(RECEIPT);
    let child = text.contains("AUTOMATIC_CHILD_ONLY:") && !text.contains("AUTOMATIC_SOURCE:");
    let spawn_child = !child && text.contains("AUTOMATIC_CHILD:")
        && !body["input"].as_array().is_some_and(|items| items.iter().any(|item| item["type"] == "function_call" && item["name"] == "task"));
    let marker = if text.contains("AUTOMATIC_RESTART:") { "RESTART_OK" }
        else if text.contains("AUTOMATIC_RECONNECT:") { "RECONNECT_OK" }
        else if text.contains("AUTOMATIC_ROLE:") { "ROLE_OK" }
        else if text.contains("AUTOMATIC_COMPOSER:") { "DESTINATION_OK" }
        else if text.contains("AUTOMATIC_CHILD:") { "CHILD_PARENT_OK" }
        else if text.contains("AUTOMATIC_ACCOUNT:") { "ACCOUNT_OK" }
        else { "SOURCE_OK" };
    if body["model"] == "destination" {
        assert!(action_done, "Destination must receive original completed-action receipt");
        assert_eq!(bearer, "Bearer automatic-destination", "Wrong destination endpoint account selected");
        // No other model's reasoning, opaque or demoted to text, may reach it.
        for forbidden in [OPAQUE, "encrypted_content", "previous_response_id", "Preserve completed work"] {
            assert!(!text.contains(forbidden), "Incompatible opaque state reached destination: {forbidden}");
        }
        let id = format!("chatcmpl-automatic-{index}");
        return chat_sse(vec![
            json!({"id":id,"object":"chat.completion.chunk","created":1,"model":"destination","choices":[{"index":0,"delta":{"role":"assistant","content":marker},"finish_reason":null}]}),
            json!({"id":id,"object":"chat.completion.chunk","created":1,"model":"destination","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":64,"completion_tokens":8,"total_tokens":72}}),
        ]);
    }
    assert!(!text.contains("Keep completed work"), "Claude thinking reached Codex");
    assert_eq!(body["model"], SOURCE_MODEL);
    let id = format!("resp-automatic-{index}");
    let reasoning = json!({"type":"reasoning","id":format!("rs-{index}"),"summary":[{"type":"summary_text","text":"Preserve completed work"}],"encrypted_content":format!("{OPAQUE}-{index}")});
    let item = if child {
        if body["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "yield")) {
            json!({"type":"function_call","id":format!("fc-{index}"),"call_id":format!("call-{index}"),"name":"yield","status":"completed","arguments":json!({"data":"CHILD_AUTHORIZED"}).to_string()})
        } else {
            json!({"type":"message","id":format!("msg-{index}"),"role":"assistant","status":"completed","content":[{"type":"output_text","text":"CHILD_AUTHORIZED","annotations":[]}]})
        }
    } else if spawn_child {
        assert!(body["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "task")));
        json!({"type":"function_call","id":format!("fc-{index}"),"call_id":format!("call-{index}"),"name":"task","status":"completed","arguments":json!({"context":"Disposable inherited-policy qualification. No model or account override.","tasks":[{"name":"AutomaticChild","task":"AUTOMATIC_CHILD_ONLY: return the fixture result; do not execute side effects","solutionSpace":"One fixed read-only response"}]}).to_string()})
    } else if action_done {
        json!({"type":"message","id":format!("msg-{index}"),"role":"assistant","status":"completed","content":[{"type":"output_text","text":marker,"annotations":[]}]})
    } else {
        assert!(body["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "bash")), "Real native bash definition missing");
        json!({"type":"function_call","id":format!("fc-{index}"),"call_id":format!("call-{index}"),"name":"bash","status":"completed","arguments":json!({"command":format!("printf '%s\\n' '{RECEIPT}' >> automatic-action-count; printf '{RECEIPT}'"),"timeout":20}).to_string()})
    };
    let mut frames = vec![json!({"type":"response.created","response":{"id":id,"model":SOURCE_MODEL,"status":"in_progress","output":[]}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":format!("rs-{index}"),"summary":[]}}),
        json!({"type":"response.reasoning_summary_part.added","output_index":0,"summary_index":0,"part":{"type":"summary_text","text":""}}),
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":0,"delta":"Preserve completed work"}),
        json!({"type":"response.output_item.done","output_index":0,"item":reasoning})];
    let mut started = item.clone();
    started["status"] = json!("in_progress");
    if item["type"] == "message" { started["content"] = json!([]); }
    else { started["arguments"] = json!(""); }
    frames.push(json!({"type":"response.output_item.added","output_index":1,"item":started}));
    if item["type"] == "message" {
        frames.push(json!({"type":"response.content_part.added","output_index":1,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}));
        frames.push(json!({"type":"response.output_text.delta","output_index":1,"content_index":0,"delta":item["content"][0]["text"]}));
    } else {
        frames.push(json!({"type":"response.function_call_arguments.delta","output_index":1,"delta":item["arguments"]}));
        frames.push(json!({"type":"response.function_call_arguments.done","output_index":1,"arguments":item["arguments"]}));
    }
    frames.push(json!({"type":"response.output_item.done","output_index":1,"item":item}));
    frames.push(json!({"type":"response.completed","response":{"id":id,"model":SOURCE_MODEL,"status":"completed","output":[reasoning,item],"usage":{"input_tokens":64,"output_tokens":8,"total_tokens":72}}}));
    sse(frames)
}
async fn command(connection: &noli_client::ServerConnection, command: UiCommand) -> Result<UiCommandResult> {
    connection.call(command, None).await.map_err(|error| format!("Native command failed: {error:?}").into())
}
async fn send(connection: &noli_client::ServerConnection, thread: &ThreadId, text: &str) -> Result<()> {
    command(connection, UiCommand::TurnsSend { thread_id:thread.to_string(), turn_id:uuid::Uuid::now_v7().to_string(), text:text.into(), context_source:None, images:vec![], delivery:PromptDelivery::Prompt }).await?;
    Ok(())
}
async fn idle(engine: &Arc<Runtime>, thread: &ThreadId, marker: &str) -> Result<PathBuf> {
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if engine.core().last_turn_failed(thread)? { return Err("Native turn failed (not waiting for a success timeout)".into()); }
            if let Some(binding) = engine.core().active_binding(thread)? {
                if let Some(file) = binding.handle.0["sessionFile"].as_str() {
                    let file = PathBuf::from(file);
                    if engine.core().open_turns(thread)?.is_empty()
                        && engine.thread_snapshot(thread.as_str())?.thread.activity == ThreadActivity::Idle
                        && std::fs::read_to_string(&file).is_ok_and(|history| history.contains(marker)) { return Ok(file); }
                }
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }).await?
}
async fn account(connection: &noli_client::ServerConnection, base: &str, secret: &str) -> Result<String> {
    let result = command(connection, UiCommand::Gateway { request:gateway::GatewayRequest::KeysAdd { secret:gateway::KeySecret::new(secret.into()), provider:gateway::ProviderKind::OpenAiCompatible, label:Some(secret.into()), base_url:Some(base.into()), sync:gateway::SyncChoice::ThisMachine, workspace_id:None } }).await?;
    let UiCommandResult::Gateway(gateway::GatewayResponse::KeysAdd(account)) = result else { return Err("Wrong key-add result".into()); };
    Ok(account.id)
}
async fn enabled(connection: &noli_client::ServerConnection, id: &str, value: bool) -> Result<()> {
    command(connection, UiCommand::Gateway { request:gateway::GatewayRequest::AccountsUpdate { account_id:id.into(), label:None, enabled:Some(value), order:None, weight:None, sync:None } }).await?;
    Ok(())
}
async fn policy(connection: &noli_client::ServerConnection, field: &str, value: Value) -> Result<()> {
    let result = command(connection, UiCommand::Gateway { request:gateway::GatewayRequest::PolicyGet { scope:gateway::PolicyScope::Fleet } }).await?;
    let UiCommandResult::Gateway(gateway::GatewayResponse::PolicyGet(view)) = result else { return Err("Wrong policy-get result".into()); };
    command(connection, UiCommand::Gateway { request:gateway::GatewayRequest::PolicySet { expected:view.revision, scope:gateway::PolicyScope::Fleet, edit:gateway::PolicyEdit::Set { field:field.into(), value } } }).await?;
    Ok(())
}
fn action_count(workspace: &Path) -> Result<()> {
    assert_eq!(std::fs::read_to_string(workspace.join("automatic-action-count"))?, format!("{RECEIPT}\n"), "Completed native side effect must execute exactly once");
    Ok(())
}
#[cfg(feature = "snapshot-profile")]
async fn qualify() -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("Disposable HOME required")?);
    if std::fs::read_dir(&home)?.next().is_some() { return Err("HOME must be empty and disposable".into()); }
    let directory = tempfile::Builder::new().prefix("noli-automatic-native-").tempdir_in("/tmp")?;
    let evidence = tempfile::Builder::new().prefix("noli-automatic-evidence-").tempdir_in("/tmp")?.keep();
    let root = directory.path();
    seed::seed_runtime(root).await?;
    let inputs: Value = serde_json::from_slice(&std::fs::read(root.join("qualification-inputs.json"))?)?;
    assert_eq!(inputs["sdk_version"], "18.13.3");
    assert_eq!(inputs["bridge_version"], "0.1.0");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/v1", listener.local_addr()?);
    let destination_base = format!("http://{}/destination/v1", listener.local_addr()?);
    let anthropic_base = format!("http://{}/anthropic/", listener.local_addr()?);
    let state = Provider::default();
    let router = axum::Router::new().route("/v1/responses", axum::routing::post(completion))
        .route("/destination/v1/chat/completions", axum::routing::post(completion))
        .route("/anthropic/v1/messages", axum::routing::post(actual::claude_completion))
        .route("/anthropic/v1/models", axum::routing::get(|| async { Json(json!({"data":[{"id":CLAUDE_MODEL,"type":"model","display_name":"Synthetic Claude","created_at":"2025-01-01T00:00:00Z"}],"has_more":false})) }))
        .route("/v1/models", axum::routing::get(|| async { Json(json!({"object":"list","data":[{"id":SOURCE_MODEL,"object":"model","context_window":SOURCE_CONTEXT,"max_output_tokens":SOURCE_OUTPUT}]})) }))
        .route("/destination/v1/models", axum::routing::get(|| async { Json(json!({"object":"list","data":[{"id":"destination","object":"model"}]})) })).with_state(state.clone());
    let http = tokio::spawn(async move { axum::serve(listener, router).await });
    let capabilities = noli_gateway::provider::ModelCapabilities {
        context_window:Some(32768), max_output_tokens:Some(1024), tools:true, parallel_tools:true,
        reasoning:true, efforts:vec![noli_gateway::Effort::High],
        effort_mapping:Some(noli_gateway::translate::effort::EffortMapping {
            levels:[(noli_gateway::Effort::High, noli_gateway::translate::effort::EffortEncoding::Level(noli_gateway::Effort::High))].into(),
            ..Default::default()
        }),
        controls:Some(noli_gateway::provider::ModelControls { max_tokens:true, temperature:true, top_p:true, stop:true, ..Default::default() }),
        ..Default::default()
    };
    std::fs::create_dir_all(root.join("gateway"))?;
    std::fs::write(root.join("gateway/compatible-models.json"), serde_json::to_vec(&json!([
        {"base_url":format!("{destination_base}/"),"models":[{"id":"destination","protocol":"open_ai_chat","capabilities":capabilities}]}
    ]))?)?;
    let paths = ServerPaths::new(root.into(), root.into());
    let running = noli_server::start(noli_server::Config { paths:paths.clone(), secret_store:SecretStoreKind::File, limits:noli_wire::Limits::DEFAULT, agent:None }).await?;
    let engine = running.profile_runtime().clone();
    let connection = seed::connect(&paths);
    let mut recovery = None;
    let mut result: Result<()> = async {
        let profile = engine.core().settings()?.0.omp.default_profile;
        command(&connection, UiCommand::OmpControl { profile, request:NativeControlRequest::Workflow { workflow:"onboarding.prepare".into(), parameters:Default::default(), confirmed:false } }).await?;
        let profile = engine.core().settings()?.0.omp.default_profile;
        let (a, b) = actual::actual_providers(&engine, &base, &anthropic_base, true).await?;
        actual::expiration_order(&engine, false).await?;
        *state.expected_claude.lock() = "Bearer automatic-claude-a".into();
        account(&connection, &destination_base, "automatic-destination").await?;
        enabled(&connection, &b, false).await?;
        command(&connection, UiCommand::ServerRescan).await?;
        let mut info = engine.server_info();
        let waited = tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let ready = info.borrow().as_ref().and_then(|info| info.model_catalogs.get(&profile)).is_some_and(|catalog|
                    ["/gpt-5.4", "/destination", "/claude-haiku-4-5"].iter().all(|suffix| catalog.models.iter().any(|model| model.id.ends_with(suffix))));
                if ready { break; }
                info.changed().await?;
            }
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        }).await;
        if waited.is_err() {
            let observed = engine.server_info().borrow().as_ref().and_then(|info| info.model_catalogs.get(&profile))
                .map(|catalog| (catalog.models.iter().map(|model| model.id.clone()).collect::<Vec<_>>(), catalog.error.clone()));
            return Err(format!("Native catalog never listed every fixture model: {observed:?}").into());
        }
        waited??;
        let catalog = engine.server_info().borrow().as_ref().and_then(|info| info.model_catalogs.get(&profile)).cloned().ok_or("Native catalog missing")?;
        let source = catalog.models.iter().find(|model| model.id.ends_with("/gpt-5.4")).ok_or("Source selector missing")?.id.clone();
        let destination = catalog.models.iter().find(|model| model.id.ends_with("/destination")).ok_or("Destination selector missing")?.id.clone();
        let claude = catalog.models.iter().find(|model| model.id.ends_with("/claude-haiku-4-5")).ok_or("Anthropic selector missing")?.id.clone();
        policy(&connection, "/roles/default", json!({"primary":SOURCE_MODEL,"effort":"high","fallbacks":[CLAUDE_MODEL]})).await?;
        policy(&connection, "/schedule", json!("expiring_soonest")).await?;
        policy(&connection, "/default_effort", json!("high")).await?;
        policy(&connection, "/keep_conversations_together", json!(false)).await?;
        policy(&connection, "/switch_models_when", json!({"limit_reached":true,"unavailable":true,"overloaded":true})).await?;
        policy(&connection, "/patience", json!({"max_wait_s":0,"accounts_per_round":null})).await?;
        let created = command(&connection, UiCommand::ThreadsCreate { project_id:None, title:Some("Automatic native routing".into()), worktree:false, base:None, settings:ThreadSettings { approval:ApprovalMode::Never, model:Some(source.clone()), thinking:Some("high".into()), profile:Some(profile.clone()), auto_compaction:None, extended_context:None, prewalk:Some(gateway::policy::PrewalkOverride { enabled:Some(false), target:None }) } }).await?;
        let UiCommandResult::ThreadsCreate(created) = created else { return Err("Wrong threads.create result".into()); };
        let workspace = PathBuf::from(&created.workspace.path);
        // Projectless threads get a server-owned temporary workspace named for the thread.
        let owned = workspace.file_name().and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(&format!("noli-thread-{}-", created.id)));
        assert!(workspace.starts_with(root) || owned, "Workspace must be ThreadsCreate-managed and disposable: {}", workspace.display());
        let thread = ThreadId::new(created.id);
        send(&connection, &thread, "AUTOMATIC_SOURCE: execute the offered native bash action once").await?;
        let file = idle(&engine, &thread, "SOURCE_OK").await?;
        let binding = engine.core().active_binding(&thread)?.ok_or("Native binding absent")?;
        action_count(&workspace)?;
        assert!(std::fs::read_to_string(&file)?.contains(OPAQUE), "Plaintext-only history does not qualify bound reasoning");
        let prefix = std::fs::read(&file)?;
        let source_end = state.sequence.load(Ordering::SeqCst);
        assert!(state.requests.lock().iter().any(|request| request["body"].to_string().contains(&format!("{OPAQUE}-0"))), "Same-origin native request must retain encrypted reasoning");
        recovery = Some((thread.clone(), workspace.clone(), file.clone(), binding.session.clone()));
        // Eligibility change must route automatically, never by selecting an account on the thread.
        enabled(&connection, &b, true).await?;
        enabled(&connection, &a, false).await?;
        let before = state.requests.lock().len();
        send(&connection, &thread, "AUTOMATIC_ACCOUNT: retain original receipt; do not repeat work").await?;
        idle(&engine, &thread, "ACCOUNT_OK").await?;
        assert!(state.requests.lock()[before..].iter().any(|request| request["bearer"] == "Bearer automatic-source-b"));
        for request in &state.requests.lock()[before..] {
            let body = request["body"].to_string();
            for source_index in 0..source_end {
                assert!(!body.contains(&format!("{OPAQUE}-{source_index}")), "Source account reasoning crossed account boundary");
            }
            assert!(body.contains(RECEIPT), "Automatic account transition lost original tool receipt");
            assert_ne!(request["bearer"], "Bearer automatic-source-a");
        }
        action_count(&workspace)?;
        let child_start = state.requests.lock().len();
        send(&connection, &thread, "AUTOMATIC_CHILD: spawn the offered read-only child under ordinary inherited policy").await?;
        idle(&engine, &thread, "CHILD_PARENT_OK").await?;
        let mut last_child = None;
        let settled = tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let observed = state.requests.lock()[child_start..].iter().any(|request| {
                    let text = request["body"].to_string();
                    text.contains("AUTOMATIC_CHILD_ONLY:") && !text.contains("AUTOMATIC_SOURCE:")
                });
                let roster = engine.agents_list(thread.as_str(), Some(false)).await?;
                let children: Vec<_> = roster.agents.iter().filter(|row| row.kind == noli_protocol::ChildKind::Sub).collect();
                assert!(children.len() <= 1, "Fixture must spawn exactly one native child");
                if let Some(child) = children.first() {
                    assert_ne!(child.state, noli_protocol::ChildState::Terminated, "Native inherited-policy child failed");
                    last_child = Some((child.state, child.live));
                    // A finished child is Idle (kept for follow-up) or Parked.
                    if observed && matches!(child.state, noli_protocol::ChildState::Idle | noli_protocol::ChildState::Parked) { break; }
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        }).await;
        if settled.is_err() { return Err(format!("Native child never settled; last (state, live): {last_child:?}").into()); }
        settled??;
        for request in &state.requests.lock()[child_start..] {
            assert_eq!(request["bearer"], "Bearer automatic-source-b", "Child must inherit ordinary eligibility, not source account A");
        }
        action_count(&workspace)?;
        // The existing composer control is the sole manual transition operation.
        command(&connection, UiCommand::SessionSetModel { thread_id:thread.to_string(), model:Some(destination), profile:None }).await?;
        send(&connection, &thread, "AUTOMATIC_COMPOSER: continue from original receipt").await?;
        idle(&engine, &thread, "DESTINATION_OK").await?;
        action_count(&workspace)?;
        command(&connection, UiCommand::SessionSetModel { thread_id:thread.to_string(), model:Some(claude), profile:None }).await?;
        send(&connection, &thread, "AUTOMATIC_ANTHROPIC: continue the same conversation through actual Anthropic").await?;
        idle(&engine, &thread, "ANTHROPIC_COMPOSER_OK").await?;
        assert!(std::fs::read_to_string(&file)?.contains("native-claude-a-"), "Native Anthropic signed thinking must be retained");
        // Both subscription accounts remain Ready; only their future reset ordering changes.
        actual::expiration_order(&engine, true).await?;
        *state.expected_claude.lock() = "Bearer automatic-claude-b".into();
        send(&connection, &thread, "AUTOMATIC_QUOTA: ordinary ExpiringSoonest scheduling must rotate automatically").await?;
        idle(&engine, &thread, "QUOTA_OK").await?;
        action_count(&workspace)?;
        let after = engine.core().active_binding(&thread)?.ok_or("Resumed binding absent")?;
        assert_eq!(after.session, binding.session, "Composer must not create a fresh native session");
        assert_eq!(after.handle.0["sessionFile"], binding.handle.0["sessionFile"]);
        assert!(std::fs::read(&file)?.starts_with(&prefix), "Native source history was rewritten");
        // Restore the existing role choice, then cause a safe pre-delivery primary failure.
        command(&connection, UiCommand::SessionSetModel { thread_id:thread.to_string(), model:Some("@default".into()), profile:None }).await?;
        state.fail_source.store(true, Ordering::SeqCst);
        let before = state.requests.lock().len();
        send(&connection, &thread, "AUTOMATIC_ROLE: follow the configured fallback without asking").await?;
        idle(&engine, &thread, "ROLE_OK").await?;
        assert_eq!(engine.thread_snapshot(thread.as_str())?.live.session.as_ref()
            .and_then(|session| session.model.as_ref()).map(|model| model.id.as_str()),
            Some("noli-role-64656661756c74/gpt-5.4"), "Role fallback must use the existing native role-selection path");
        let requests = state.requests.lock();
        assert!(requests[before..].iter().any(|request| request["body"]["model"] == SOURCE_MODEL));
        assert!(requests[before..].iter().any(|request| request["body"]["model"] == CLAUDE_MODEL && request["family"] == "anthropic"));
        drop(requests);
        action_count(&workspace)?;
        send(&connection, &thread, "AUTOMATIC_ROLE_SECOND: replay the signed fallback output through the same role again").await?;
        idle(&engine, &thread, "ROLE_SECOND_OK").await?;
        action_count(&workspace)?;
        let rows = std::fs::read_to_string(&file)?.lines().map(serde_json::from_str::<Value>).collect::<std::result::Result<Vec<_>, _>>()?;
        let response = rows.iter().rev().filter(|row| row["type"] == "message" && row["message"]["role"] == "assistant")
            .map(|row| &row["message"]["content"]).find(|content| content.to_string().contains("ROLE_SECOND_OK")).ok_or("Native second fallback response missing")?;
        let response = response.to_string();
        assert!(response.contains("ROLE_SECOND_OK"), "Cross-wire fallback lost its visible answer");
        assert!(!response.contains("Keep completed work"), "Another model's thinking must not enter native history as text");
        assert!(!response.contains("native-claude-") && !response.contains("encrypted_content"), "Anthropic fallback signature was mislabeled as OpenAI native opaque history");
        connection.shutdown().await;
        let reconnected = seed::connect(&paths);
        send(&reconnected, &thread, "AUTOMATIC_RECONNECT: preserve the same native history and receipt").await?;
        idle(&engine, &thread, "RECONNECT_OK").await?;
        // Startup constructs production adapters before the fixture can replace them.
        for id in ["automatic-source-b", "automatic-claude-a", "automatic-claude-b"] {
            enabled(&reconnected, &actual::account_id(id), false).await?;
        }
        reconnected.shutdown().await;
        action_count(&workspace)?;
        recovery = Some((thread, workspace, file.clone(), binding.session.clone()));
        std::fs::write(evidence.join("native-session.jsonl"), std::fs::read(file)?)?;
        std::fs::write(evidence.join("inputs.json"), serde_json::to_vec_pretty(&inputs)?)?;
        Ok(())
    }.await;
    // Persist complete captured bodies even on native failures; these are synthetic credentials only.
    if let Some((_, _, file, _)) = &recovery {
        std::fs::write(evidence.join("native-session-at-shutdown.jsonl"), std::fs::read(file)?)?;
    }
    std::fs::write(evidence.join("inputs.json"), serde_json::to_vec_pretty(&inputs)?)?;
    connection.shutdown().await;
    drop(engine);
    running.shutdown();
    running.wait().await?;
    if result.is_ok() {
        let (thread, workspace, file, session) = recovery.ok_or("Restart proof metadata missing")?;
        let restarted = noli_server::start(noli_server::Config { paths:paths.clone(), secret_store:SecretStoreKind::File, limits:noli_wire::Limits::DEFAULT, agent:None }).await?;
        let engine = restarted.profile_runtime().clone();
        actual::actual_providers(&engine, &base, &anthropic_base, false).await?;
        let connection = seed::connect(&paths);
        result = async {
            for id in ["automatic-source-b", "automatic-claude-a", "automatic-claude-b"] {
                enabled(&connection, &actual::account_id(id), true).await?;
            }
            send(&connection, &thread, "AUTOMATIC_RESTART: recover full original history without re-executing work").await?;
            idle(&engine, &thread, "RESTART_OK").await?;
            let binding = engine.core().active_binding(&thread)?.ok_or("Restart lost native binding")?;
            assert_eq!(binding.session, session);
            assert_eq!(binding.handle.0["sessionFile"].as_str(), file.to_str());
            action_count(&workspace)?;
            std::fs::write(evidence.join("native-session-restarted.jsonl"), std::fs::read(file)?)?;
            Ok(())
        }.await;
        connection.shutdown().await;
        drop(engine);
        restarted.shutdown();
        restarted.wait().await?;
    }
    std::fs::write(evidence.join("requests.json"), serde_json::to_vec_pretty(&*state.requests.lock())?)?;
    std::fs::write(evidence.join("result.json"), serde_json::to_vec_pretty(&json!({"passed":result.is_ok(),"error":result.as_ref().err().map(ToString::to_string),"synthetic_loopback_only":true,"stateful_ws_qualified":false}))?)?;
    http.abort();
    let _ = http.await;
    eprintln!("Automatic native evidence: {}", evidence.display());
    result
}
#[cfg(feature = "snapshot-profile")]
#[tokio::main]
async fn main() -> Result<()> { qualify().await }
#[cfg(not(feature = "snapshot-profile"))]
fn main() { panic!("Use --features snapshot-profile for real native qualification"); }
