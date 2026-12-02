//! Scheduled final integration only: genuine OMP + tasks.start + approval RPC + TLS issue writes.
//! Uses the shared TLS fixture and pinned official runtime inputs, never FakeAgent.
#[path = "forge_mutations_smoke.rs"]
#[allow(dead_code)]
mod harness;
use std::{path::{Path, PathBuf}, sync::{Arc, atomic::Ordering}, time::Duration};
use futures::FutureExt;
use noli_core::{Core, ThreadId};
use noli_ui_api::*;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

async fn call(connection: &noli_client::ServerConnection, command: UiCommand) -> Result<UiCommandResult> {
    connection.call(command, None).await.map_err(|error| format!("Native progress RPC: {error:?}").into())
}
fn message_text(message: &Value) -> String {
    message["content"].as_str().map(str::to_owned).unwrap_or_else(|| message["content"].as_array()
        .into_iter().flatten().filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n"))
}
async fn completion(headers: axum::http::HeaderMap, axum::Json(request): axum::Json<Value>) -> std::result::Result<impl axum::response::IntoResponse, axum::http::StatusCode> {
    let bad = axum::http::StatusCode::BAD_REQUEST;
    if headers.get(axum::http::header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some("Bearer disposable-progress-model") { return Err(axum::http::StatusCode::UNAUTHORIZED); }
    if request["model"] != "stable" { return Err(bad); }
    let messages = request["messages"].as_array().ok_or(bad)?;
    let user = messages.iter().rev().find(|message| message["role"] == "user").ok_or(bad)?;
    let text = message_text(user);
    let scenario = text.strip_prefix("NATIVE_PROGRESS_SCENARIO:").filter(|tag| matches!(*tag, "LOST" | "GRANT" | "DENIED" | "LATE_SDK" | "LATE_RPC"))
        .or_else(|| serde_json::from_str::<Value>(&text).ok().filter(|seed| seed["event_class"] == "task_started" && seed["author_role"] == "system").map(|_| "SEED"))
        .ok_or(bad)?;
    let call_id = format!("native_progress_{scenario}");
    let background_id = format!("native_background_{scenario}");
    let output = format!("NATIVE_PROGRESS_TOOL_FINISHED:{scenario}");
    let last = messages.last().ok_or(bad)?;
    let after_tool = last["role"] == "tool";
    let background = matches!(scenario, "LATE_SDK" | "LATE_RPC");
    let (delta, finish) = if after_tool && last["tool_call_id"] == call_id {
        if !message_text(last).lines().any(|line| line == output) { return Err(bad); }
        if background {
            let tool = request["tools"].as_array().and_then(|tools| tools.iter().find(|tool| tool["function"]["name"] == "bash")).ok_or(bad)?;
            if tool["function"]["parameters"]["properties"].get("async").is_none() { return Err(bad); }
            (json!({"role":"assistant","tool_calls":[{"index":0,"id":background_id,"type":"function","function":{"name":"bash","arguments":json!({"command":"sleep 90","timeout":120,"async":true}).to_string()}}]}), "tool_calls")
        } else {
            (json!({"role":"assistant","content":format!("NATIVE_PROGRESS_TURN_FINISHED:{scenario}")}), "stop")
        }
    } else if after_tool && background && last["tool_call_id"] == background_id {
        // Native history below, not this assistant text, proves owned job admission.
        if message_text(last).is_empty() { return Err(bad); }
        (json!({"role":"assistant","content":format!("NATIVE_PROGRESS_BACKGROUND_STARTED:{scenario}")}), "stop")
    } else if after_tool {
        return Err(bad);
    } else {
        if !request["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "bash")) { return Err(bad); }
        (json!({"role":"assistant","tool_calls":[{"index":0,"id":call_id,"type":"function","function":{"name":"bash","arguments":json!({"command":format!("sleep 2; printf '{output}\\n'"),"timeout":10}).to_string()}}]}), "tool_calls")
    };
    let chunk = |delta: Value, finish: Value| json!({"id":"progress","object":"chat.completion.chunk","created":1,"model":"stable","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string();
    let body = format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n", chunk(delta, Value::Null), chunk(json!({}), json!(finish)));
    Ok(([(axum::http::header::CONTENT_TYPE, "text/event-stream")], body))
}

async fn models(headers: axum::http::HeaderMap) -> std::result::Result<axum::Json<Value>, axum::http::StatusCode> {
    if headers.get(axum::http::header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some("Bearer disposable-progress-model") { return Err(axum::http::StatusCode::UNAUTHORIZED); }
    Ok(axum::Json(json!({"object":"list","data":[{"id":"stable","object":"model"}]})))
}

async fn prepare_gateway(connection: &noli_client::ServerConnection, engine: &Arc<noli_server::runtime::Runtime>, core: &Core, model_url: &str) -> Result<String> {
    let initial_profile = core.settings()?.0.omp.default_profile;
    let UiCommandResult::OmpControl(NativeControlResponse::Workflow(preparation)) = call(connection, UiCommand::OmpControl { profile: initial_profile, request: NativeControlRequest::Workflow { workflow: "onboarding.prepare".into(), parameters: Default::default(), confirmed: false } }).await? else { return Err("Missing actual onboarding response".into()); };
    let profile = core.settings()?.0.omp.default_profile;
    assert_eq!(preparation["completion"], true);
    assert_eq!(preparation["profile"], profile);
    assert!(core.settings()?.0.omp.profiles.iter().any(|entry| entry.id == profile && entry.source == OmpProfileSource::Managed));
    let UiCommandResult::Gateway(gateway::GatewayResponse::KeysAdd(account)) = call(connection, UiCommand::Gateway { request: gateway::GatewayRequest::KeysAdd { secret: gateway::KeySecret::new("disposable-progress-model".into()), provider: gateway::ProviderKind::OpenAiCompatible, label: Some("Isolated progress qualification".into()), base_url: Some(model_url.into()), sync: gateway::SyncChoice::ThisMachine, workspace_id: None } }).await? else { return Err("Missing genuine disposable Gateway key".into()); };
    assert_eq!(account.models, 1);
    call(connection, UiCommand::ServerRescan).await?;
    let mut info = engine.server_info();
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if info.borrow().as_ref().and_then(|info| info.model_catalogs.get(&profile)).is_some_and(|catalog| catalog.models.iter().any(|model| model.id == "noli-openai-chat/stable")) { break; }
            info.changed().await?;
        }
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    }).await??;
    Ok(profile)
}

fn native_history(core: &Core, attempt: &TaskAttempt, root: &Path) -> Result<Vec<Value>> {
    let binding = core.active_binding(&ThreadId::new(&attempt.association.thread_id))?.ok_or("Genuine native binding")?;
    let file = Path::new(binding.handle.0["sessionFile"].as_str().ok_or("Genuine native session file")?).canonicalize()?;
    assert!(file.starts_with(root.canonicalize()?));
    std::fs::read_to_string(file)?.lines().map(serde_json::from_str::<Value>).collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

async fn native_success(engine: &Arc<noli_server::runtime::Runtime>, core: &Core, attempt: &TaskAttempt, root: &Path, scenario: &str) -> Result<String> {
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let snapshot = engine.thread_snapshot(&attempt.association.thread_id)?;
            let prompt = snapshot.items.iter().find(|item| match &item.body {
                TimelineBody::Prompt { text, .. } if scenario == "SEED" => serde_json::from_str::<Value>(text).is_ok_and(|seed| seed["event_class"] == "task_started" && seed["attempt_id"].as_str() == Some(attempt.association.attempt_id.as_str())),
                TimelineBody::Prompt { text, .. } => text == &format!("NATIVE_PROGRESS_SCENARIO:{scenario}"),
                _ => false,
            });
            if let Some(turn) = prompt.and_then(|item| item.turn_id.as_deref()) {
                let call_id = format!("native_progress_{scenario}");
                let output = format!("NATIVE_PROGRESS_TOOL_FINISHED:{scenario}");
                let marker = format!("NATIVE_PROGRESS_{}:{scenario}", if scenario.starts_with("LATE_") { "BACKGROUND_STARTED" } else { "TURN_FINISHED" });
                let items = snapshot.items.iter().filter(|item| item.turn_id.as_deref() == Some(turn)).collect::<Vec<_>>();
                let tool = items.iter().find_map(|item| match &item.body {
                    TimelineBody::Assistant { blocks, .. } => blocks.iter().find_map(|block| match block {
                        AssistantBlock::ToolCall { call_id: call, name, result, .. } if call == &call_id && name == "bash" => result.as_ref(),
                        _ => None,
                    }),
                    _ => None,
                });
                if let Some(result) = tool {
                    assert!(!result.is_error && result.interruption.is_none(), "The intended native bash call failed or was interrupted");
                    assert!(result.text.lines().any(|line| line == output), "Only actual result output counts, never arguments");
                    let finished = items.iter().any(|item| matches!(&item.body,
                        TimelineBody::Assistant { blocks, error: None, aborted: false, .. }
                        if blocks.iter().any(|block| matches!(block, AssistantBlock::Text { text } if text == &marker))));
                    if finished && core.open_turns(&ThreadId::new(&attempt.association.thread_id))?.is_empty() {
                        let rows = native_history(core, attempt, root)?;
                        let native_call = rows.iter().any(|row| row["type"] == "message" && row["message"]["role"] == "assistant"
                            && row["message"]["content"].as_array().is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "toolCall" && block["id"] == call_id && block["name"] == "bash")));
                        assert!(native_call);
                        let results = rows.iter().filter(|row| row["type"] == "message" && row["message"]["role"] == "toolResult" && row["message"]["toolCallId"] == call_id).collect::<Vec<_>>();
                        assert_eq!(results.len(), 1);
                        let result = &results[0]["message"];
                        assert_eq!(result["toolName"], "bash");
                        assert_eq!(result["isError"], false);
                        assert!(result["interruption"].is_null());
                        assert!(result["details"]["exitCode"].is_null() || result["details"]["exitCode"] == 0);
                        assert_ne!(result["details"]["timedOut"], true);
                        assert!(message_text(result).lines().any(|line| line == output));
                        assert!(rows.iter().any(|row| row["type"] == "message" && row["message"]["role"] == "assistant"
                            && row["message"]["stopReason"] == "stop" && row["message"]["errorMessage"].is_null() && message_text(&row["message"]) == marker));
                        assert!(!core.last_turn_failed(&ThreadId::new(&attempt.association.thread_id))?);
                        return Ok::<_, Box<dyn std::error::Error + Send + Sync>>(turn.to_owned());
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await?
}

// This launcher still delegates binary/SDK/profile selection to the real managed
// launcher. The extension has one bounded native job-cancellation control only.
#[derive(Debug)]
struct ControlledLauncher { inner: Arc<dyn noli_adapter_omp::Launcher>, extension: PathBuf }
#[async_trait::async_trait]
impl noli_adapter_omp::Launcher for ControlledLauncher {
    async fn launch(&self, mut command: noli_adapter_omp::LaunchCommand) -> std::result::Result<tokio::process::Child, noli_protocol::AgentError> {
        command.args.extend(["--extension".into(), self.extension.to_string_lossy().into_owned()]);
        self.inner.launch(command).await
    }
    async fn prepare_gateway(&self, directory: &Path) -> std::result::Result<Option<Arc<dyn noli_adapter_omp::GatewayBinding>>, noli_protocol::AgentError> {
        self.inner.prepare_gateway(directory).await
    }
}

fn cancellation_extension(root: &Path) -> Result<PathBuf> {
    let control = root.join("native-control");
    std::fs::create_dir_all(&control)?;
    std::fs::write(control.join(".noli-disposable-native-fixture"), "noli-native-qualification-v1\n")?;
    let extension = control.join("cancel-owned-job.ts");
    let directory = serde_json::to_string(&control.to_string_lossy())?;
    std::fs::write(&extension, format!("const directory = {directory};\n") + r#"
import type { ExtensionAPI } from '@oh-my-pi/pi-coding-agent';
export default function (pi: ExtensionAPI) {
  let timer: ReturnType<typeof setInterval> | undefined;
  pi.on('session_start', async (_event, ctx) => {
    if (ctx.agent.kind !== 'main') return;
    if (await Bun.file(`${directory}/.noli-disposable-native-fixture`).text() !== 'noli-native-qualification-v1\n') throw new Error('Unmarked cancellation control');
    let busy = false;
    const deadline = Date.now() + 600_000;
    timer = setInterval(async () => {
      if (busy) return;
      if (Date.now() > deadline) { clearInterval(timer); return; }
      const input = Bun.file(`${directory}/cancel.json`);
      if (!await input.exists()) return;
      busy = true;
      try {
        const command = await input.json();
        if (command.call_id !== 'native_background_LATE_SDK' || command.scenario !== 'LATE_SDK') throw new Error('Unsupported cancellation control');
        const session = pi.pi.AgentRegistry.global().get(ctx.agent.id)?.session;
        if (!session || session.sessionId !== command.session_id || session.isStreaming) throw new Error('Wrong native session or running root turn');
        const result = session.agent.state.messages.find(message => message.role === 'toolResult' && message.toolCallId === command.call_id);
        if (!result || result.isError || result.details?.async?.state !== 'running' || result.details.async.jobId !== command.job_id) throw new Error('Uncorrelated native async result');
        const manager = session.asyncJobManager;
        const job = manager?.getJob(command.job_id);
        if (!job || job.ownerId !== ctx.agent.id || job.type !== 'bash' || job.status !== 'running' || job.process?.command !== 'sleep 90') throw new Error('Not the owned scenario bash job');
        if (!session.cancelAsyncJob(command.job_id)) throw new Error('Native cancellation was not admitted');
        await job.promise;
        if (job.status !== 'cancelled') throw new Error('Native cancellation did not reap its job');
        await Bun.write(`${directory}/cancelled.json`, JSON.stringify({session_id:session.sessionId, owner:ctx.agent.id, job_id:job.id, call_id:command.call_id, status:job.status}));
      } catch (error) {
        await Bun.write(`${directory}/error.json`, JSON.stringify({error:String(error)}));
      } finally {
        clearInterval(timer);
      }
    }, 25);
  });
  pi.on('session_shutdown', () => { clearInterval(timer); });
}
"#)?;
    Ok(extension)
}
async fn approval(connection: &noli_client::ServerConnection, thread: &str, request: ForgeApprovalsRequest) -> Result<ForgeApprovalsResponse> {
    let UiCommandResult::ForgeApprovals(result) = call(connection, UiCommand::ForgeApprovals { subject: ForgeApprovalSubject::Thread { thread_id: thread.into() }, request }).await? else { return Err("Missing approval RPC response".into()); };
    Ok(result)
}
async fn status(connection: &noli_client::ServerConnection, attempt: &TaskAttempt) -> Result<Option<TaskPublication>> {
    let UiCommandResult::TaskProgress(TaskProgressResponse::Status { publication, .. }) = call(connection, UiCommand::TaskProgress { thread_id: attempt.association.thread_id.clone(), request: TaskProgressRequest::Status { attempt_id: attempt.association.attempt_id.clone(), kind: PublicationKind::Progress } }).await? else { return Err("Missing progress status".into()); };
    Ok(publication)
}
#[derive(Clone, Copy)]
enum DecisionMode { Approve, Deny, Grant, Observe }
async fn policy(connection: &noli_client::ServerConnection, core: &Core, attempt: &TaskAttempt, policy: ProgressPolicy) -> Result<()> {
    let expected_revision = core.task_progress_policy(&attempt.association.attempt_id)?.revision;
    call(connection, UiCommand::TaskProgress { thread_id: attempt.association.thread_id.clone(), request: TaskProgressRequest::SetPolicy {
        attempt_id: attempt.association.attempt_id.clone(), expected_revision, policy,
    } }).await?;
    Ok(())
}
async fn settle(connection: &noli_client::ServerConnection, engine: &Arc<noli_server::runtime::Runtime>, attempt: &TaskAttempt, mode: DecisionMode, after_event: Option<u64>) -> Result<TaskPublication> {
    settle_activity(connection, engine, attempt, mode, after_event, ThreadActivity::Idle).await
}
async fn settle_activity(connection: &noli_client::ServerConnection, engine: &Arc<noli_server::runtime::Runtime>, attempt: &TaskAttempt, mode: DecisionMode, after_event: Option<u64>, activity: ThreadActivity) -> Result<TaskPublication> {
    tokio::time::timeout(Duration::from_secs(120), async {
        let mut minted_operation = None;
        loop {
            if let Some(slot) = status(connection, attempt).await? {
                if after_event.is_some_and(|revision| slot.event_revision <= revision) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                if slot.status == PublicationStatus::Denied { return Ok(slot); }
                if slot.status == PublicationStatus::Published && engine.thread_snapshot(&attempt.association.thread_id)?.thread.activity == activity {
                    let expected = if activity == ThreadActivity::Settling { "Waiting for background work" } else { "Waiting for the next instruction" };
                    if slot.desired_body.contains(expected) { return Ok(slot); }
                }
                if matches!(mode, DecisionMode::Observe) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                if let Some(operation_id) = &slot.operation_id {
                    let ForgeApprovalsResponse::Approval(view) = approval(connection, &attempt.association.thread_id, ForgeApprovalsRequest::Read { operation_id: operation_id.clone() }).await? else { return Err("Missing exact pending approval".into()); };
                    assert!(matches!(view.operation.identity.owner, ForgeMutationOwner::Native { .. }), "A human RPC must not impersonate the native attempt owner");
                    if view.approval.state == ForgeApprovalState::Pending {
                        match mode {
                            DecisionMode::Grant => {
                                if minted_operation.as_deref() == Some(operation_id.as_str()) {
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                    continue;
                                }
                                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
                                approval(connection, &attempt.association.thread_id, ForgeApprovalsRequest::IssueGrant { request: ForgeWriteGrantRequest {
                                    operation_id: operation_id.clone(), digest: view.approval.binding.digest, max_operations: 16,
                                    expires_ms: i64::try_from(now)?.checked_add(300_000).ok_or("Grant expiry overflow")?,
                                } }).await?;
                                minted_operation = Some(operation_id.clone());
                            },
                            DecisionMode::Approve | DecisionMode::Deny => {
                                approval(connection, &attempt.association.thread_id, ForgeApprovalsRequest::Decide { answer: ForgeApprovalAnswer {
                                    operation_id: operation_id.clone(), digest: view.approval.binding.digest,
                                    decision: match mode { DecisionMode::Approve => ForgeApprovalDecision::Approve { destructive_confirmation: None }, _ => ForgeApprovalDecision::Deny },
                                } }).await?;
                            },
                            DecisionMode::Observe => unreachable!("Observation cannot authorize publication"),
                        }
                    }
                    if matches!(view.operation.state, ForgeMutationState::Dispatched | ForgeMutationState::Unknown) {
                        approval(connection, &attempt.association.thread_id, ForgeApprovalsRequest::Reconcile { operation_id: operation_id.clone() }).await?;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await?
}

#[cfg(feature = "snapshot-profile")]
async fn late_settlement(connection: &noli_client::ServerConnection, engine: &Arc<noli_server::runtime::Runtime>, core: &Core, attempt: &TaskAttempt, root: &Path, fixture: &harness::native::Fixture, scenario: &str, revision: u64) -> Result<TaskPublication> {
    call(connection, UiCommand::TurnsSend { thread_id: attempt.association.thread_id.clone(), turn_id: uuid::Uuid::now_v7().to_string(), text: format!("NATIVE_PROGRESS_SCENARIO:{scenario}"), context_source: None, images: vec![], delivery: PromptDelivery::Prompt }).await?;
    let turn = native_success(engine, core, attempt, root, scenario).await?;
    let earlier = settle_activity(connection, engine, attempt, DecisionMode::Grant, Some(revision), ThreadActivity::Settling).await?;
    let comment = earlier.comment.as_ref().ok_or("Earlier same native comment")?;
    let rows = native_history(core, attempt, root)?;
    let call_id = format!("native_background_{scenario}");
    let result = rows.iter().find(|row| row["type"] == "message" && row["message"]["role"] == "toolResult" && row["message"]["toolCallId"] == call_id).ok_or("Actual async bash result missing")?;
    assert_eq!(result["message"]["toolName"], "bash");
    assert_eq!(result["message"]["isError"], false);
    assert_eq!(result["message"]["details"]["async"]["state"], "running");
    let job_id = result["message"]["details"]["async"]["jobId"].as_str().ok_or("Native async job identity missing")?.to_owned();
    let snapshot = engine.thread_snapshot(&attempt.association.thread_id)?;
    assert!(snapshot.items.iter().filter(|item| item.turn_id.as_deref() == Some(turn.as_str())).any(|item| matches!(&item.body,
        TimelineBody::Assistant { blocks, .. } if blocks.iter().any(|block| matches!(block,
            AssistantBlock::ToolCall { call_id: id, name, arguments, result: Some(result), .. }
            if id == &call_id && name == "bash" && arguments["async"] == true && arguments["command"] == "sleep 90" && !result.is_error && result.interruption.is_none())))));
    let work = snapshot.live.work.as_ref().ok_or("Actual native work snapshot missing")?;
    assert!(!work.settled && !work.streaming && work.jobs.iter().any(|job| job.id == job_id));
    let prompts = snapshot.items.iter().filter(|item| matches!(item.body, TimelineBody::Prompt { .. })).map(|item| item.id.clone()).collect::<Vec<_>>();
    let assistants = rows.iter().filter(|row| row["type"] == "message" && row["message"]["role"] == "assistant").count();
    let policy_revision = core.task_progress_policy(&attempt.association.attempt_id)?.revision;
    // Read-only roster observations take the existing action lock. No pending
    // approval or publication may still be changing the earlier provider body.
    let before = fixture.state.lock().effects;
    for _ in 0..3 {
        call(connection, UiCommand::AgentsList { thread_id: attempt.association.thread_id.clone(), persisted: Some(false) }).await?;
        assert_eq!(status(connection, attempt).await?.ok_or("Earlier publication disappeared")?, earlier);
        assert_eq!(engine.thread_snapshot(&attempt.association.thread_id)?.thread.activity, ThreadActivity::Settling);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(fixture.state.lock().effects, before, "Earlier approval and publication must drain before native settlement");
    assert!(core.forge_mutations_pending(None)?.operations.is_empty());
    { let state = fixture.state.lock(); assert_eq!(state.comments.len(), 1); assert!(state.comments[0]["body"].as_str().is_some_and(|body| body.contains(&earlier.desired_body))); }
    if scenario == "LATE_SDK" {
        let binding = core.active_binding(&ThreadId::new(&attempt.association.thread_id))?.ok_or("Current native cancellation binding")?;
        let control = root.join("native-control");
        std::fs::write(control.join("cancel.json.tmp"), serde_json::to_vec(&json!({"scenario":scenario,"call_id":call_id,"job_id":job_id,"session_id":binding.session.as_str()}))?)?;
        std::fs::rename(control.join("cancel.json.tmp"), control.join("cancel.json"))?;
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if control.join("error.json").exists() { return Err("Genuine SDK cancellation control rejected its input".into()); }
                if let Ok(bytes) = std::fs::read(control.join("cancelled.json")) {
                    let observed: Value = serde_json::from_slice(&bytes)?;
                    assert_eq!(observed["job_id"], job_id); assert_eq!(observed["call_id"], call_id);
                    assert_eq!(observed["session_id"], binding.session.as_str()); assert_eq!(observed["status"], "cancelled");
                    return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await??;
    } else {
        let UiCommandResult::JobsCancel(cancelled) = call(connection, UiCommand::JobsCancel { thread_id: attempt.association.thread_id.clone(), job_id: job_id.clone() }).await? else { return Err("Missing genuine native cancellation response".into()); };
        assert!(cancelled.cancelled, "Guard-release scenario must cancel its actual owned native job");
    }
    // No approval RPC, reconciliation, policy change or new prompt is allowed
    // beyond this boundary. Only the genuine native consumer may publish Idle.
    let idle = settle(connection, engine, attempt, DecisionMode::Observe, Some(earlier.event_revision)).await?;
    assert_eq!(idle.comment.as_ref(), Some(comment));
    assert!(fixture.state.lock().effects > before);
    let operation = core.forge_mutation(idle.operation_id.as_deref().ok_or("Late native publication operation")?)?.ok_or("Late native receipt")?;
    assert_eq!(operation.state, ForgeMutationState::Acknowledged);
    assert!(matches!(core.forge_approval(&operation.identity.operation_id)?.ok_or("Late native grant authorization")?.authorization, Some(ForgeDispatchAuthorization::Grant { .. })));
    let stable = fixture.state.lock().effects;
    for _ in 0..3 {
        call(connection, UiCommand::AgentsList { thread_id: attempt.association.thread_id.clone(), persisted: Some(false) }).await?;
        let snapshot = engine.thread_snapshot(&attempt.association.thread_id)?;
        assert_eq!(snapshot.thread.activity, ThreadActivity::Idle);
        assert!(snapshot.live.work.as_ref().is_some_and(|work| work.settled && !work.streaming && work.jobs.is_empty()));
        assert_eq!(snapshot.items.iter().filter(|item| matches!(item.body, TimelineBody::Prompt { .. })).map(|item| item.id.clone()).collect::<Vec<_>>(), prompts);
        assert_eq!(native_history(core, attempt, root)?.iter().filter(|row| row["type"] == "message" && row["message"]["role"] == "assistant").count(), assistants);
        assert_eq!(status(connection, attempt).await?.ok_or("Late publication disappeared")?, idle);
        assert_eq!(core.task_progress_policy(&attempt.association.attempt_id)?.revision, policy_revision);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(fixture.state.lock().effects, stable, "Repeated unchanged genuine native roster/activity observations must not write");
    { let state = fixture.state.lock(); assert_eq!(state.comments.len(), 1); assert!(state.comments[0]["body"].as_str().is_some_and(|body| body.contains(&idle.desired_body))); }
    println!("TASK_PROGRESS_LATE_NATIVE provider={:?} scenario={scenario} turn={turn} job={job_id} earlier_revision={} idle_revision={} unchanged_observation_writes=0", fixture.origin.provider, earlier.event_revision, idle.event_revision);
    Ok(idle)
}

#[cfg(feature = "snapshot-profile")]
async fn scenario(provider: ForgeKind) -> Result<()> {
    let fixture = harness::native::Fixture::start(provider).await?;
    let directory = tempfile::Builder::new().prefix("noli-progress-native-").tempdir_in("/tmp")?;
    let root = directory.path(); let database = root.join("noli.db");
    let core = Arc::new(Core::open(&database)?);
    core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().ok_or("TLS fixture trust")?, fixture.pem.as_bytes())?;
    core.put_forge_origin(&fixture.origin)?;
    let (setup_thread, repository) = harness::thread(&core, root, &fixture)?;
    let project = core.thread(&setup_thread)?.project_id.ok_or("Owning Git project")?;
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
    let extension = cancellation_extension(root)?;
    let agent: noli_server::runtime::AgentFactory = Arc::new(move |launcher| Arc::new(noli_adapter_omp::OmpAdapter::with_launcher(
        Arc::new(ControlledLauncher { inner: launcher, extension: extension.clone() }), noli_adapter_omp::OmpConfig::default()).with_registered_bridge()));
    let paths = noli_server::paths::ServerPaths::new(root.into(), root.into());
    let model = tokio::spawn(async move { axum::serve(listener, axum::Router::new().route("/v1/chat/completions", axum::routing::post(completion)).route("/v1/models", axum::routing::get(models))).await });
    let running = match noli_server::start(noli_server::Config { paths: paths.clone(), secret_store: SecretStoreKind::File, limits: noli_wire::Limits::DEFAULT, agent: Some(agent.clone()) }).await {
        Ok(running) => running,
        Err(error) => { model.abort(); return Err(error.into()); }
    };
    let engine = running.profile_runtime().clone(); let connection = harness::connect(&paths);
    let outcome = std::panic::AssertUnwindSafe(async {
    let profile = prepare_gateway(&connection, &engine, &core, &model_url).await?;
    let account = engine.forge_accounts().connect_token(&fixture.origin.id, Zeroizing::new(harness::native::TOKEN.into()), ForgeCredentialScope::ThisMachine, &CancellationToken::new()).await?;
    engine.forge_accounts().bind_repository(&repository, &account.id)?;
    let mut issue = fixture.identity(0)?.target; issue.account = account.id; issue.kind = ForgeResourceKind::Issue;
    issue.web_url = format!("{}/group/repo/{}issues/17", fixture.origin.web_base, if provider == ForgeKind::Gitlab { "-/" } else { "" });
    let UiCommandResult::TasksStart(attempt) = call(&connection, UiCommand::TasksStart { request: TaskStartRequest {
        project_id: project, role: TaskAttemptRole::Writer, issue, base: "refs/heads/topic".into(), settings: ThreadSettings { approval: ApprovalMode::Never, model: Some("noli-openai-chat/stable".into()), thinking: None, profile: Some(profile), auto_compaction: None, extended_context: None, prewalk: Some(gateway::policy::PrewalkOverride { enabled: Some(false), target: None }), },
    } }).await? else { return Err("Actual tasks.start did not return an attempt".into()); };
    assert_eq!(attempt.phase, TaskSagaPhase::Active);
    // Initial publication must arrive from Start/native lifecycle, before another
    // user turn or policy change. Native tool approval does not authorize forge writes.
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if let Some(slot) = status(&connection, &attempt).await?
                && let Some(operation_id) = slot.operation_id {
                let ForgeApprovalsResponse::Approval(view) = approval(&connection, &attempt.association.thread_id,
                    ForgeApprovalsRequest::Read { operation_id }).await? else { return Err("Missing initial progress approval".into()); };
                assert_eq!(view.operation.state, ForgeMutationState::Prepared);
                assert_eq!(view.approval.state, ForgeApprovalState::Pending);
                assert!(matches!(view.operation.identity.owner, ForgeMutationOwner::Native { .. }));
                assert_eq!(fixture.state.lock().effects, 0, "Ask must not publish before a decision");
                return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await??;
    let published = settle(&connection, &engine, &attempt, DecisionMode::Approve, None).await?;
    let comment = published.comment.ok_or("Published native comment")?;
    assert_eq!(fixture.state.lock().comments.len(), 1);
    { let state = fixture.state.lock(); assert!(!state.closed && !state.merged); }
    assert!(core.task_publication_status(&attempt.association.attempt_id, PublicationKind::Outcome)?.is_none(), "Native completion is not review/commit/CI evidence");
    let mut review = fixture.identity(0)?.target; review.account = attempt.association.issue.account.clone();
    let rejection = connection.call(UiCommand::TaskAcceptanceObserve { request: TaskAcceptanceRequest {
        attempt_id: attempt.association.attempt_id.clone(), review,
    } }, None).await.expect_err("An unrelated review head must not become attempt acceptance");
    assert_eq!(rejection.code, "task_acceptance_head", "The negative control must reach the native HEAD comparison");
    assert!(core.task_publication_status(&attempt.association.attempt_id, PublicationKind::Outcome)?.is_none());
    native_success(&engine, &core, &attempt, root, "SEED").await?;
    let before = fixture.state.lock().effects;
    for _ in 0..3 { assert_eq!(status(&connection, &attempt).await?.ok_or("Stable publication")?.comment.as_ref(), Some(&comment)); }
    assert_eq!(fixture.state.lock().effects, before, "Status reads never publish");
    // The next actual activity edit is uncertain after the provider commits it.
    fixture.drop_response.store(true, Ordering::SeqCst);
    call(&connection, UiCommand::TurnsSend { thread_id: attempt.association.thread_id.clone(), turn_id: uuid::Uuid::now_v7().to_string(), text: "NATIVE_PROGRESS_SCENARIO:LOST".into(), context_source: None, images: vec![], delivery: PromptDelivery::Prompt }).await?;
    let second = settle(&connection, &engine, &attempt, DecisionMode::Approve, Some(published.event_revision)).await?;
    native_success(&engine, &core, &attempt, root, "LOST").await?;
    assert_eq!(second.comment.as_ref(), Some(&comment)); assert_eq!(fixture.state.lock().comments.len(), 1);
    assert!(!fixture.drop_response.load(Ordering::SeqCst), "The provider must actually lose a write response");
    policy(&connection, &core, &attempt, ProgressPolicy::ScopedGrant).await?;
    call(&connection, UiCommand::TurnsSend { thread_id: attempt.association.thread_id.clone(), turn_id: uuid::Uuid::now_v7().to_string(), text: "NATIVE_PROGRESS_SCENARIO:GRANT".into(), context_source: None, images: vec![], delivery: PromptDelivery::Prompt }).await?;
    let granted = settle(&connection, &engine, &attempt, DecisionMode::Grant, Some(second.event_revision)).await?;
    native_success(&engine, &core, &attempt, root, "GRANT").await?;
    assert_eq!(granted.comment.as_ref(), Some(&comment));
    let granted_operation = core.forge_mutation(granted.operation_id.as_deref().ok_or("Granted operation")?)?.ok_or("Granted receipt")?;
    assert!(matches!(core.forge_approval(&granted_operation.identity.operation_id)?.ok_or("Grant authorization")?.authorization, Some(ForgeDispatchAuthorization::Grant { .. })));
    let late_sdk = late_settlement(&connection, &engine, &core, &attempt, root, &fixture, "LATE_SDK", granted.event_revision).await?;
    let late_rpc = late_settlement(&connection, &engine, &core, &attempt, root, &fixture, "LATE_RPC", late_sdk.event_revision).await?;
    policy(&connection, &core, &attempt, ProgressPolicy::Ask).await?;
    let before_denial = fixture.state.lock().effects;
    call(&connection, UiCommand::TurnsSend { thread_id: attempt.association.thread_id.clone(), turn_id: uuid::Uuid::now_v7().to_string(), text: "NATIVE_PROGRESS_SCENARIO:DENIED".into(), context_source: None, images: vec![], delivery: PromptDelivery::Prompt }).await?;
    assert_eq!(settle(&connection, &engine, &attempt, DecisionMode::Deny, Some(late_rpc.event_revision)).await?.status, PublicationStatus::Denied);
    native_success(&engine, &core, &attempt, root, "DENIED").await?;
    policy(&connection, &core, &attempt, ProgressPolicy::Off).await?;
    tokio::time::timeout(Duration::from_secs(120), async {
        while engine.thread_snapshot(&attempt.association.thread_id)?.thread.activity != ThreadActivity::Idle {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    }).await??;
    assert_eq!(fixture.state.lock().effects, before_denial, "Denied/off policy must send nothing");
    Ok::<_, Box<dyn std::error::Error + Send + Sync>>((attempt, comment))
    }).catch_unwind().await;
    connection.shutdown().await; running.shutdown(); let shutdown = running.wait().await;
    let (attempt, comment) = match outcome {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => { model.abort(); shutdown?; return Err(error); }
        Err(panic) => { model.abort(); let _ = shutdown; std::panic::resume_unwind(panic); }
    };
    if let Err(error) = shutdown { model.abort(); return Err(error.into()); }
    let before_restart = fixture.state.lock().effects;
    let restarted = match noli_server::start(noli_server::Config { paths: paths.clone(), secret_store: SecretStoreKind::File, limits: noli_wire::Limits::DEFAULT, agent: Some(agent) }).await {
        Ok(running) => running,
        Err(error) => { model.abort(); return Err(error.into()); }
    };
    let connection = harness::connect(&paths);
    let retained = std::panic::AssertUnwindSafe(async {
    let expected_profile = core.settings()?.0.omp.default_profile;
    let restored_profile = prepare_gateway(&connection, restarted.profile_runtime(), &core, &model_url).await?;
    assert_eq!(restored_profile, expected_profile);
    for _ in 0..3 { assert_eq!(status(&connection, &attempt).await?.ok_or("Restart publication")?.comment.as_ref(), Some(&comment)); }
    assert_eq!(fixture.state.lock().effects, before_restart); assert_eq!(fixture.state.lock().comments.len(), 1);
    { let state = fixture.state.lock(); assert!(!state.closed && !state.merged); }
    Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    }).catch_unwind().await;
    connection.shutdown().await; restarted.shutdown(); let shutdown = restarted.wait().await; model.abort();
    match retained { Ok(result) => result?, Err(panic) => { let _ = shutdown; std::panic::resume_unwind(panic); } }
    shutdown?;
    println!("TASK_PROGRESS_NATIVE provider={provider:?} genuine_omp=true actual_tasks_start=true edited_in_place=true lost_receipt_no_duplicate=true restart_read_only=true completion_does_not_close=true effects={before_restart}");
    Ok(())
}
#[cfg(feature = "snapshot-profile")]
#[tokio::main]
async fn main() -> Result<()> {
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] { scenario(provider).await?; }
    println!("TASK_PROGRESS_NATIVE_SMOKE_OK"); Ok(())
}

#[cfg(not(feature = "snapshot-profile"))]
fn main() -> Result<()> {
    Err("task_progress_smoke requires --features snapshot-profile".into())
}
