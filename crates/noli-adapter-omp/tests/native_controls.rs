//! Regression contracts for native RPC controls; the fixture is a child of this
//! test binary and never invokes a provider, user profile, plugin or slash prompt.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::io::{BufRead, Write};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use noli_adapter_omp::{LaunchCommand, Launcher, OmpAdapter, OmpConfig};
use noli_protocol::{Agent, AgentError, AgentEvent, ApprovalPolicy, NativeSessionAction as Action,
    NativeQueueMode, Operation, OperationResult, QueueKind, SessionConfig};
use serde_json::{Value, json};
use tokio::process::{Child, Command};

#[derive(Debug)]
struct FixtureLauncher { scenario: &'static str }
#[async_trait::async_trait]
impl Launcher for FixtureLauncher {
    async fn launch(&self, _: LaunchCommand) -> Result<Child, AgentError> {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "native_rpc_fixture", "--ignored", "--nocapture"])
            .env("NOLI_NATIVE_FIXTURE", self.scenario)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true).spawn()
            .map_err(|e| AgentError::Internal { message: e.to_string() })
    }
}

async fn start(scenario: &'static str) -> (OmpAdapter, futures::stream::BoxStream<'static, AgentEvent>) {
    let adapter = OmpAdapter::with_launcher(Arc::new(FixtureLauncher { scenario }), OmpConfig {
        ready_timeout: Duration::from_secs(5), state_timeout: Duration::from_secs(5),
    });
    let events = adapter.events();
    adapter.execute(Operation::Start { config: SessionConfig {
        working_dir: std::env::temp_dir(), env: Vec::new(), approval: ApprovalPolicy::AgentDefault,
        model: None, thinking: None,
    }}).await.unwrap();
    (adapter, events)
}

async fn control(adapter: &OmpAdapter, action: Action) -> Value {
    match adapter.execute(Operation::NativeControl { action }).await.unwrap() {
        OperationResult::NativeControl { data } => data,
        other => panic!("Unexpected control result: {other:?}"),
    }
}

#[tokio::test]
async fn rule_guidance_does_not_become_a_dock_warning_or_hide_native_failures() {
    let (adapter, mut events) = start("rule_notices").await;
    let mut notices = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = events.next().await {
            if let AgentEvent::Notice { level, message, source } = event {
                let finished = message == "Rule recovery failed";
                notices.push((level, message, source));
                if finished { break; }
            }
        }
    }).await.unwrap();
    assert_eq!(notices, vec![
        (noli_protocol::NoticeLevel::Warning, "Rule check unavailable".into(), Some("ttsr".into())),
        (noli_protocol::NoticeLevel::Error, "Rule recovery failed".into(), Some("ttsr".into())),
    ]);
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn native_control_returns_actual_rpc_data_and_goal_state() {
    let (adapter, _) = start("normal").await;
    let mode = control(&adapter, Action::SetQueueMode { queue: QueueKind::FollowUp, mode: NativeQueueMode::OneAtATime }).await;
    assert_eq!(mode["nativeCommand"], "set_follow_up_mode");
    assert_eq!(mode["mode"], "one-at-a-time");
    let result = control(&adapter, Action::GoalCreate { objective: "Finish safely".into(), token_budget: Some(321) }).await;
    assert_eq!(result["state"]["goal"]["tokenBudget"], 321);
    control(&adapter, Action::GoalPause).await;
    let resumed = control(&adapter, Action::GoalResume).await;
    assert_eq!(resumed["state"]["enabled"], true);
    // Abort must leave the goal paused, not re-arm automatic continuation.
    adapter.execute(Operation::Interrupt).await.unwrap();
    let OperationResult::Status { state } = adapter.execute(Operation::Status).await.unwrap() else { panic!("state") };
    let goal = state.goal.unwrap();
    assert!(!goal.enabled);
    assert_eq!(goal.goal.status, "paused");
    assert_eq!(goal.goal.token_budget, Some(321));
    let result = control(&adapter, Action::GoalGet).await;
    assert_eq!(result["state"]["goal"]["status"], "paused");
    control(&adapter, Action::GoalDrop).await;
    let OperationResult::Status { state } = adapter.execute(Operation::Status).await.unwrap() else { panic!("state") };
    assert!(state.goal.is_none());
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn fork_emits_binding_before_target_history_and_state() {
    let (adapter, mut events) = start("normal").await;
    let data = control(&adapter, Action::Fork { entry: None }).await;
    assert_eq!(data["response"]["cancelled"], false);
    assert_eq!(data["binding"]["session"], "forked");
    assert_eq!(data["binding"]["handle"]["sessionId"], "forked");
    let mut switched = false;
    let mut target_history = false;
    let mut target_goal = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = events.next().await {
            match event {
                AgentEvent::BindingCreated { session, replaces } => {
                    assert_eq!(session.as_str(), "forked");
                    assert_eq!(replaces.unwrap().as_str(), "original");
                    switched = true;
                }
                AgentEvent::HistoryAppended { entry } if entry.id.as_str() == "forked-entry" => {
                    assert!(switched, "target history crossed the binding barrier");
                    target_history = true;
                }
                AgentEvent::SessionState { state } if state.goal.as_ref().is_some_and(|g| g.goal.id == "forked-goal") => {
                    assert!(switched, "target state crossed the binding barrier");
                    target_goal = true;
                }
                _ => {}
            }
            if target_history && target_goal { break; }
        }
    }).await.unwrap();
    assert!(switched && target_history && target_goal);
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn cancelled_change_keeps_binding_and_resume_identity() {
    let (adapter, _) = start("cancel").await;
    let data = control(&adapter, Action::Fork { entry: None }).await;
    assert_eq!(data["response"]["cancelled"], true);
    assert!(data["binding"].is_null());
    let data = control(&adapter, Action::GetSessionStats).await;
    assert_eq!(data["sessionId"], "original");
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn identity_change_rejects_unsettled_background_work() {
    let (adapter, _) = start("busy").await;
    let result = adapter.execute(Operation::NativeControl { action: Action::Fork { entry: None } }).await;
    assert!(result.is_err());
    let data = control(&adapter, Action::GetSessionStats).await;
    assert_eq!(data["sessionId"], "original");
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn idle_stop_aborts_and_reports_unconfirmed_goal_pause() {
    let (adapter, _) = start("abort_error").await;
    let result = adapter.execute(Operation::Stop).await;
    assert!(result.is_err(), "failed native abort must not claim the goal was paused");
    assert!(adapter.execute(Operation::Status).await.is_err(), "process must still be stopped");
}

#[tokio::test]
async fn successful_fork_with_unchanged_identity_closes_the_process() {
    let (adapter, _) = start("identity_lie").await;
    let result = adapter.execute(Operation::NativeControl { action: Action::Fork { entry: None } }).await;
    assert!(matches!(result, Err(AgentError::Transport { .. })));
    assert!(adapter.execute(Operation::Status).await.is_err());
}

#[tokio::test]
async fn invalid_goal_budget_never_reaches_native_runtime() {
    let (adapter, _) = start("normal").await;
    for budget in [0, 9_007_199_254_740_992] {
        let result = adapter.execute(Operation::NativeControl { action: Action::GoalCreate {
            objective: "Goal".into(), token_budget: Some(budget),
        }}).await;
        assert!(matches!(result, Err(AgentError::Input { .. })));
    }
    assert!(control(&adapter, Action::GoalGet).await["state"].is_null());
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn switch_accepts_native_title_slot_then_honors_hook_cancellation() {
    let (adapter, _) = start("cancel").await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("same.jsonl");
    tokio::fs::write(&session, format!("{}\n{}\n", json!({"type":"title","v":1,"title":"Session"}),
        json!({"type":"session","id":"same","cwd":std::env::temp_dir()}))).await.unwrap();
    let data = control(&adapter, Action::SwitchSession { session_path: session.to_string_lossy().into_owned() }).await;
    assert_eq!(data["response"]["cancelled"], true);
    assert!(data["binding"].is_null());
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn switch_refuses_a_different_workspace_before_native_mutation() {
    let (adapter, _) = start("normal").await;
    let directory = tempfile::tempdir().unwrap();
    let other_workspace = tempfile::tempdir().unwrap();
    let session = directory.path().join("other.jsonl");
    tokio::fs::write(&session, format!("{}\n", json!({"type":"session","id":"other","cwd":other_workspace.path()}))).await.unwrap();
    let action = Action::SwitchSession { session_path: session.to_string_lossy().into_owned() };
    assert!(matches!(adapter.execute(Operation::NativeControl { action }).await, Err(AgentError::Conflict { .. })));
    assert_eq!(control(&adapter, Action::GetSessionStats).await["sessionId"], "original");
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn open_cancellation_ignores_unselected_older_transcripts() {
    let (adapter, _) = start("cancel").await;
    let directory = tempfile::tempdir().unwrap();
    let other_workspace = tempfile::tempdir().unwrap();
    tokio::fs::write(directory.path().join("older.jsonl"), format!("{}\n", json!({"type":"session","id":"older","cwd":other_workspace.path()}))).await.unwrap();
    let data = control(&adapter, Action::OpenSession { session_dir: directory.path().to_string_lossy().into_owned() }).await;
    assert_eq!(data["response"]["cancelled"], true);
    assert!(data["binding"].is_null());
    assert_eq!(control(&adapter, Action::GetSessionStats).await["sessionId"], "original");
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn native_compaction_uses_typed_command_not_prompt() {
    let (adapter, _) = start("normal").await;
    let data = control(&adapter, Action::Compact { instructions: Some("Keep the goal".into()) }).await;
    assert_eq!(data["nativeCommand"], "compact");
    assert_eq!(data["customInstructions"], "Keep the goal");
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn a_native_compaction_rejection_does_not_abort_the_session() {
    // Abort would interrupt a run awaiting background work; a native answer
    // already means compaction ended.
    let (adapter, _) = start("compact_rejected").await;
    let result = adapter.execute(Operation::NativeControl { action: Action::Compact { instructions: None } }).await;
    assert!(matches!(&result, Err(AgentError::Agent { message }) if message.contains("Already compacted")), "{result:?}");
    assert_eq!(control(&adapter, Action::GetSessionStats).await["aborted"], false);
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
async fn independent_bridge_controls_fail_closed_without_a_bridge() {
    let (adapter, _) = start("normal").await;
    for action in [Action::MemoryStatus, Action::GoalBudget { token_budget: None }, Action::PlanPropose { title: "Review".into() }] {
        assert!(matches!(adapter.execute(Operation::NativeControl { action }).await, Err(AgentError::Capability { .. })));
    }
    assert!(matches!(adapter.execute(Operation::NativeControl { action: Action::MemoryClear { confirmed: false } }).await,
        Err(AgentError::Input { .. })));
    assert_eq!(control(&adapter, Action::GetSessionStats).await["sessionId"], "original");
    adapter.execute(Operation::Stop).await.unwrap();
}

#[test]
fn native_action_is_closed_and_recovery_never_replays_continuation() {
    for value in [json!({"action":"rpc","type":"set_host_tools"}), json!({"action":"goal_create","objective":"Review","method":"agents.turn"})] {
        assert!(serde_json::from_value::<Action>(value).is_err());
    }
    assert!(!Operation::NativeControl { action: Action::GoalResume }.is_idempotent());
    assert!(!Operation::NativeControl { action: Action::GoalPause }.is_idempotent());
    assert!(!Operation::NativeControl { action: Action::Fork { entry: None } }.is_idempotent());
    assert!(Operation::NativeControl { action: Action::GoalGet }.is_idempotent());
    assert!(!Operation::NativeControl { action: Action::GoalBudget { token_budget: None } }.is_idempotent());
    assert!(!Operation::NativeControl { action: Action::MemorySave { content: "A note".into(), context: None, source: None, importance: None } }.is_idempotent());
    assert!(Operation::NativeControl { action: Action::MemoryStatus }.is_idempotent());
    assert!(serde_json::from_value::<Action>(json!({"action":"memory_clear"})).is_err());
}

#[tokio::test]
async fn handshake_waits_for_native_prewalk_adoption_and_skips_only_owned_planning_setters() {
    for scenario in ["prewalk_adopting", "prewalk_unrelated"] {
        let adapter = OmpAdapter::with_launcher(Arc::new(FixtureLauncher { scenario }), OmpConfig {
            ready_timeout: Duration::from_secs(5), state_timeout: Duration::from_secs(5),
        });
        adapter.execute(Operation::Start { config: SessionConfig {
            working_dir: std::env::temp_dir(), env: Vec::new(), approval: ApprovalPolicy::AgentDefault,
            model: Some("noli-fixture/implementation".into()), thinking: Some("high".into()),
        }}).await.unwrap();
        let OperationResult::Status { state } = adapter.execute(Operation::Status).await.unwrap() else { panic!("state") };
        assert_eq!(state.thinking.as_deref(), Some(if scenario == "prewalk_adopting" { "low" } else { "high" }));
        assert_eq!(state.model.unwrap().id, "noli-fixture/planning");
        adapter.execute(Operation::Stop).await.unwrap();
    }
}

#[tokio::test]
async fn resumed_large_history_ingests_tail_once_before_synchronization() {
    // `lost` was recorded but OMP never persisted it before stopping: history
    // resumes after `recorded`, the newest entry OMP still has, and never
    // falls back to the whole history that exceeds the transport limit.
    let file = tempfile::NamedTempFile::new().unwrap();
    let session_file = file.path().to_str().unwrap();
    for (before, cursor) in [(vec![], None), (vec![], Some("recorded")), (vec!["older", "recorded"], Some("lost"))] {
        let adapter = OmpAdapter::with_launcher(Arc::new(FixtureLauncher { scenario: "large_history" }), OmpConfig {
            ready_timeout: Duration::from_secs(5), state_timeout: Duration::from_secs(5),
        });
        let mut events = adapter.events();
        adapter.execute(Operation::Resume {
            config: SessionConfig { working_dir: std::env::temp_dir(), env: vec![], approval: ApprovalPolicy::AgentDefault, model: None, thinking: None },
            handle: noli_protocol::ResumeHandle(json!({"sessionId":"original", "sessionFile":session_file})),
            history_since: cursor.map(noli_protocol::NativeEntryId::new),
            history_before: before.into_iter().map(noli_protocol::NativeEntryId::new).collect(),
        }).await.unwrap();
        let result = adapter.execute(Operation::Synchronize { token: 41 }).await;
        if cursor.is_none() {
            assert!(matches!(result, Err(AgentError::Agent { message }) if message == "RPC response exceeded the transport limit"));
        } else {
            result.unwrap();
            adapter.execute(Operation::Synchronize { token: 42 }).await.unwrap();
            let mut entries = Vec::new();
            let mut leaf = None;
            let mut first_synchronized = false;
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(event) = events.next().await {
                    match event {
                        AgentEvent::HistoryAppended { entry } => entries.push(entry),
                        AgentEvent::HistoryLeafChanged { leaf: value } => leaf = value,
                        AgentEvent::Synchronized { token: 41 } => {
                            assert_eq!(entries.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["tail"]);
                            assert_eq!(leaf.as_ref().unwrap().as_str(), "tail");
                            first_synchronized = true;
                        }
                        AgentEvent::Synchronized { token: 42 } => { assert!(first_synchronized); break; }
                        _ => {},
                    }
                }
            }).await.unwrap();
            assert_eq!(entries.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["tail"]);
            assert_eq!(entries[0].parent.as_ref().unwrap().as_str(), "recorded");
            assert_eq!(entries[0].content, noli_protocol::EntryContent::UserMessage { text: "After restart".into(), images: 0 });
            assert_eq!(leaf.unwrap().as_str(), "tail");
        }
        adapter.execute(Operation::Stop).await.unwrap();
    }
}

/// Only a session that is really gone is reported as `SESSION_GONE`, the one
/// resume failure after which the host stops treating a binding as resumable.
#[tokio::test]
async fn resume_reports_a_missing_file_or_another_session_as_gone() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let missing = file.path().with_extension("missing");
    // The fixture always resumes `original`: a missing file is caught before
    // launch, and an existing file holding another session after it.
    for (session_id, session_file) in [("original", missing.to_str().unwrap()), ("other", file.path().to_str().unwrap())] {
        let adapter = OmpAdapter::with_launcher(Arc::new(FixtureLauncher { scenario: "resume" }), OmpConfig {
            ready_timeout: Duration::from_secs(5), state_timeout: Duration::from_secs(5),
        });
        let result = adapter.execute(Operation::Resume {
            config: SessionConfig { working_dir: std::env::temp_dir(), env: vec![], approval: ApprovalPolicy::AgentDefault, model: None, thinking: None },
            handle: noli_protocol::ResumeHandle(json!({"sessionId":session_id, "sessionFile":session_file})),
            history_since: None,
            history_before: Vec::new(),
        }).await;
        assert!(matches!(&result, Err(AgentError::Child { code, .. }) if code == noli_protocol::SESSION_GONE), "{session_id}: {result:?}");
    }
}

#[test]
#[ignore = "child RPC fixture, launched only by FixtureLauncher"]
fn native_rpc_fixture() {
    let Ok(scenario) = std::env::var("NOLI_NATIVE_FIXTURE") else { return };
    fn emit(value: Value) { println!("{value}"); std::io::stdout().flush().unwrap(); }
    emit(json!({"type":"ready","supportedProtocolVersions":[1,2]}));
    let mut session = "original";
    let mut goal = Value::Null;
    let mut compacted = false;
    let mut aborted = false;
    let mut started = false;
    let mut thinking = "low";
    for line in std::io::stdin().lock().lines() {
        let command: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let kind = command["type"].as_str().unwrap();
        let mut data = Value::Null;
        if kind == "abort" && scenario == "abort_error" {
            emit(json!({"type":"response","id":command["id"],"command":kind,"success":false,"error":"Native pause failed"}));
            continue;
        }
        if scenario == "compact_rejected" && kind == "compact" {
            emit(json!({"type":"response","id":command["id"],"command":kind,"success":false,"error":"Already compacted"}));
            continue;
        }
        aborted |= kind == "abort";
        match kind {
            "new_session" => {
                started = true; data = json!({"cancelled":false});
                if scenario == "rule_notices" {
                    emit(json!({"type":"ttsr_triggered","rules":[{"name":"ts-no-test-timers","description":"Use fake timers"}]}));
                    emit(json!({"type":"ttsr_triggered","rules":[{"name":"ts-import-type","content":"Use import type"}]}));
                    emit(json!({"type":"ttsr_triggered","rules":[]}));
                    emit(json!({"type":"ttsr_triggered","rules":[null, {}]}));
                    emit(json!({"type":"notice","level":"warning","source":"ttsr","message":"Rule check unavailable"}));
                    emit(json!({"type":"notice","level":"error","source":"ttsr","message":"Rule recovery failed"}));
                }
                if scenario == "prewalk_adopting" {
                    emit(json!({"type":"extension_ui_request","method":"setStatus","statusKey":"noli.prewalk-adopting","statusText":session}));
                    emit(json!({"type":"response","id":command["id"],"command":kind,"success":true,"data":data}));
                    std::thread::sleep(Duration::from_millis(25));
                    emit(json!({"type":"extension_ui_request","method":"setStatus","statusKey":"noli.prewalk-implementation","statusText":"noli-fixture/implementation"}));
                    emit(json!({"type":"extension_ui_request","method":"setStatus","statusKey":"noli.prewalk-adopting","statusText":null}));
                    continue;
                }
                if scenario == "prewalk_unrelated" {
                    emit(json!({"type":"extension_ui_request","method":"setStatus","statusKey":"noli.prewalk-active","statusText":"noli-fixture/planning"}));
                }
            }
            "get_state" => data = json!({"sessionId":session,"sessionFile":format!("{session}.jsonl"),
                "isStreaming":false,"isCompacting":false,"isSettled": !(scenario == "busy" && started),
                "hasPendingAsyncWork":scenario == "busy","goal":goal,"queuedMessages":{"steering":[],"followUp":[]},
                "model":{"provider":"noli-fixture","id":"planning","name":"Planning"},"thinkingLevel":thinking}),
            "get_entries" => {
                if scenario == "large_history" {
                    let entries = match command["since"].as_str() {
                        Some("recorded") => vec![json!({"id":"tail","parentId":"recorded","type":"message","message":{"role":"user","content":"After restart"}})],
                        Some("tail") => vec![],
                        Some("lost") => {
                            emit(json!({"type":"response","id":command["id"],"command":kind,"success":false,"error":"Unknown entries cursor: lost","code":"unknown_since"}));
                            continue;
                        }
                        _ => {
                            emit(json!({"type":"response","id":command["id"],"command":kind,"success":false,"error":"RPC response exceeded the transport limit"}));
                            continue;
                        }
                    };
                    emit(json!({"type":"response","id":command["id"],"command":kind,"success":true,"data":{"entries":entries,"leafId":"tail"}}));
                    continue;
                }
                let mut entries = vec![json!({"id":format!("{session}-entry"),"type":"message","message":{"role":"user","content":"Hello"}})];
                if compacted { entries.push(json!({"id":"compacted","type":"compaction","summary":"Native compact"})); }
                if command["since"] == "compacted" { entries.clear(); }
                data = json!({"entries":entries,"leafId":if compacted {"compacted".into()} else {format!("{session}-entry")}});
            }
            "open_session" | "switch_session" => data = json!({"cancelled":true,"resumed":false}),
            "fork" => {
                if scenario != "cancel" && scenario != "identity_lie" {
                    session = "forked";
                    goal = json!({"enabled":false,"mode":"active","goal":{"id":"forked-goal","objective":"Forked goal","status":"paused","tokensUsed":0,"timeUsedSeconds":0,"createdAt":1,"updatedAt":1}});
                    emit(json!({"type":"goal_updated","goal":goal["goal"],"state":goal}));
                }
                data = json!({"cancelled":scenario == "cancel"});
            }
            "goal" => {
                match command["op"].as_str().unwrap() {
                    "create" => goal = json!({"enabled":true,"mode":"active","goal":{"id":"goal","objective":command["objective"],"status":"active","tokenBudget":command["token_budget"],"tokensUsed":0,"timeUsedSeconds":0,"createdAt":1,"updatedAt":1}}),
                    "pause" => { goal["enabled"] = false.into(); goal["goal"]["status"] = "paused".into(); }
                    "resume" => { goal["enabled"] = true.into(); goal["goal"]["status"] = "active".into(); }
                    "drop" => goal = Value::Null,
                    "get" => {},
                    other => panic!("Unexpected goal operation {other}"),
                }
                data = json!({"goal":goal.get("goal").cloned().unwrap_or(Value::Null),"state":goal});
            }
            "abort" => if !goal.is_null() { goal["enabled"] = false.into(); goal["goal"]["status"] = "paused".into(); },
            "compact" => { compacted = true; data = json!({"nativeCommand":"compact","customInstructions":command["customInstructions"]}); }
            "get_session_stats" => data = json!({"sessionId":session,"aborted":aborted}),
            "set_follow_up_mode" => data = json!({"nativeCommand":kind,"mode":command["mode"]}),
            "prompt" => panic!("Native control must not use a slash-prompt fallback"),
            "set_ask_dialog" => { assert_eq!(command["enabled"], true); data = json!({"enabled":true}); },
            "set_event_filter" => assert_eq!(command["messageUpdates"], "full",
                "partial edit identity requires full message snapshots"),
            "set_thinking_level" => {
                assert_eq!(scenario, "prewalk_unrelated", "owned temporary planning must not receive implementation effort during handshake");
                assert_eq!(command["level"], "high"); thinking = "high";
            }
            "negotiate_protocol" | "set_subagent_subscription" => {},
            other => panic!("Unexpected fixture command {other}"),
        }
        emit(json!({"type":"response","id":command["id"],"command":kind,"success":true,"data":data}));
    }
}
