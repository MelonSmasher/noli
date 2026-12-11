#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use super::*;
use noli_adapter_fake::{FakeAgent, OpKind, Reply};
use tokio::sync::{Notify, Semaphore};

struct Gate {
    entered: Notify,
    release: Semaphore,
    returned: Notify,
}

pub(super) struct Controlled {
    pub(super) inner: FakeAgent,
    gates: Mutex<HashMap<OpKind, Arc<Gate>>>,
    /// Scripted child bridge: `agents.output` for these ids pages their lines
    /// newest first like omp-noli, each read costing `read_cost` on the clock.
    transcripts: Mutex<HashMap<String, Vec<String>>>,
    /// Scripted children whose reads never return.
    stalled: Mutex<HashSet<String>>,
    read_cost: Mutex<Duration>,
    /// Whether the scripted adapter identifies whole-transcript revisions.
    revisions: Mutex<bool>,
    /// Whether `revision` reads are served from retained snapshots.
    frozen: Mutex<bool>,
    /// Last two transcripts per child that a read without `revision` saw.
    snapshots: Mutex<HashMap<String, Vec<(String, Vec<String>)>>>,
    /// Children whose transcript gains a line after every read, like a
    /// child that keeps streaming.
    streaming: Mutex<HashSet<String>>,
    /// Every scripted read: child id, cursor and start time.
    scripted_reads: Mutex<Vec<(String, Option<u64>, tokio::time::Instant)>>,
}

impl Controlled {
    fn new() -> Self {
        let inner = FakeAgent::new();
        let mut caps = FakeAgent::default_capabilities();
        for capability in [
            p::Capability::Resume,
            p::Capability::BranchFrom,
            p::Capability::SlashCommands,
        ] {
            caps.set(
                capability,
                p::CapabilityState::Available {
                    detail: "test".into(),
                },
            );
        }
        inner.set_capabilities(caps);
        Self {
            inner,
            gates: Mutex::new(HashMap::new()),
            transcripts: Mutex::new(HashMap::new()),
            stalled: Mutex::new(HashSet::new()),
            read_cost: Mutex::new(Duration::ZERO),
            revisions: Mutex::new(true),
            frozen: Mutex::new(true),
            snapshots: Mutex::new(HashMap::new()),
            streaming: Mutex::new(HashSet::new()),
            scripted_reads: Mutex::new(Vec::new()),
        }
    }

    fn gate(&self, operation: OpKind) -> Arc<Gate> {
        let gate = Arc::new(Gate {
            entered: Notify::new(),
            release: Semaphore::new(0),
            returned: Notify::new(),
        });
        self.gates.lock().insert(operation, gate.clone());
        gate
    }
}

#[async_trait::async_trait]
impl Agent for Controlled {
    fn info(&self) -> p::AdapterInfo {
        self.inner.info()
    }
    fn events(&self) -> futures::stream::BoxStream<'static, AgentEvent> {
        self.inner.events()
    }
    async fn execute(
        &self,
        operation: Operation,
    ) -> std::result::Result<OperationResult, p::AgentError> {
        let scripted = match &operation {
            Operation::AgentsOutput { agent_id, .. } => self.transcripts.lock().get(agent_id).cloned(),
            _ => None,
        };
        if let Operation::AgentsOutput { agent_id, offset, limit, revision: requested } = &operation
            && let Some(current) = scripted
        {
            self.scripted_reads.lock().push((agent_id.clone(), *offset, tokio::time::Instant::now()));
            let cost = *self.read_cost.lock();
            tokio::time::sleep(cost).await;
            if self.stalled.lock().contains(agent_id) { std::future::pending::<()>().await; }
            let revision_of = |lines: &Vec<String>| {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                lines.hash(&mut hasher);
                format!("test:{:016x}", hasher.finish())
            };
            let revisions = *self.revisions.lock();
            let (lines, revision) = match requested {
                Some(requested) if revisions && *self.frozen.lock() => {
                    let retained = self.snapshots.lock().get(agent_id)
                        .and_then(|list| list.iter().find(|(revision, _)| revision == requested).map(|(_, lines)| lines.clone()));
                    let Some(lines) = retained else {
                        return Err(p::AgentError::Child { code: "snapshot_expired".into(), message: "the requested transcript revision is no longer retained".into() });
                    };
                    (lines, Some(requested.clone()))
                }
                _ => {
                    let revision = revisions.then(|| revision_of(&current));
                    if let Some(revision) = &revision {
                        let mut snapshots = self.snapshots.lock();
                        let list = snapshots.entry(agent_id.clone()).or_default();
                        if list.first().is_none_or(|(latest, _)| latest != revision) {
                            list.insert(0, (revision.clone(), current.clone()));
                            list.truncate(2);
                        }
                    }
                    (current, revision)
                }
            };
            if self.streaming.lock().contains(agent_id) {
                let mut transcripts = self.transcripts.lock();
                let transcript = transcripts.get_mut(agent_id).unwrap();
                let line = format!("{agent_id} streamed {}", transcript.len());
                transcript.push(line);
            }
            let upper = offset.map_or(lines.len(), |offset| (offset as usize).min(lines.len()));
            let lower = upper.saturating_sub(limit.unwrap_or(100) as usize);
            return Ok(OperationResult::AgentsOutput { output: p::AgentOutput {
                agent_id: agent_id.clone(), text: lines[lower..upper].join("\n"), spans: vec![],
                next_offset: (lower > 0).then_some(lower as u64),
            }, revision });
        }
        let gate = self.gates.lock().remove(&OpKind::of(&operation));
        if let Some(gate) = &gate {
            gate.entered.notify_one();
            gate.release.acquire().await.unwrap().forget();
        }
        let result = self.inner.execute(operation).await;
        if let Some(gate) = gate {
            gate.returned.notify_one();
        }
        result
    }
}

#[tokio::test]
async fn shutdown_closes_diagnostics_after_stopping_agents() {
    let f = Fixture::new();
    f.start().await;
    assert!(f.runtime.shutdown().await);
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)));
    let event = f.runtime.diagnostics.event(ui::DiagnosticsSubsystem::Runtime, ui::DiagnosticsLayer::Runtime,
        ui::DiagnosticsOperation::ServerStart, ui::DiagnosticsOutcome::Started);
    assert_eq!(f.runtime.diagnostics.record(event).unwrap_err().code, "diagnostics.closed");
    // Late process-exit observations use the warning-only recording path.
    let event = f.runtime.diagnostics.event(ui::DiagnosticsSubsystem::Runtime, ui::DiagnosticsLayer::Runtime,
        ui::DiagnosticsOperation::ServerStart, ui::DiagnosticsOutcome::Started);
    f.runtime.record_diagnostic(event);
}

#[tokio::test]
async fn shutdown_drain_is_unclean_when_agent_stop_fails() {
    let f = Fixture::new();
    f.start().await;
    f.agent.inner.queue_result(OpKind::Stop, Err(p::AgentError::Internal { message: "Stop failed".into() }));
    assert!(!f.runtime.shutdown().await);
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)));
}

#[tokio::test]
async fn shutdown_drain_is_unclean_when_agent_stop_times_out() {
    let f = Fixture::new();
    f.start().await;
    let stop = f.agent.gate(OpKind::Stop);
    let runtime = f.runtime.clone();
    let shutdown = tokio::spawn(async move { runtime.shutdown().await });
    notified(&stop.entered).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(25)).await;
    assert!(!shutdown.await.unwrap());
}

#[tokio::test]
async fn shutdown_drain_stays_clean_when_a_child_transcript_is_permanently_rejected() {
    let f = Fixture::new();
    let sup = f.start().await;
    install_capture_roster(&sup);
    let rejected = || p::AgentError::Child { code: "unknown_agent".into(), message: "output unavailable".into() };
    f.agent.inner.queue_result(OpKind::AgentsOutput, Err(rejected()));
    assert!(f.runtime.capture_children(&f.thread, &sup).await.is_err());
    // An idle child whose output can never be read must not block desktop
    // updates: the final read is best effort, as for any quit.
    f.agent.inner.queue_result(OpKind::AgentsOutput, Err(rejected()));
    assert!(f.runtime.shutdown().await);
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)));
}

pub(super) struct Fixture {
    pub(super) runtime: Arc<Runtime>,
    pub(super) agent: Arc<Controlled>,
    pub(super) thread: String,
    pub(super) other: String,
    live: Arc<Mutex<Vec<ui::LiveEvent>>>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let core = Arc::new(Core::open_in_memory().unwrap());
        Self::with_core(dir, core)
    }
    pub(super) fn new_with_server(server_id: &str) -> Self {
        let dir = tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let core = Arc::new(Core::open_in_memory().unwrap());
        Self::with_core_identity(dir, core, server_id)
    }

    fn persistent() -> Self {
        let dir = tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let core = Arc::new(Core::open(&dir.path().join("attachments.db")).unwrap());
        Self::with_core(dir, core)
    }

    fn with_core(dir: tempfile::TempDir, core: Arc<Core>) -> Self {
        Self::with_core_identity(dir, core, "safety")
    }

    fn with_core_identity(dir: tempfile::TempDir, core: Arc<Core>, server_id: &str) -> Self {
        let project = noli_core::ProjectId::generate();
        let thread = ThreadId::generate();
        let other = ThreadId::generate();
        let create = || DecidedEvent::ThreadCreated {
            project_id: Some(project.clone()),
            title: "Safety".into(),
            workspace: ui::Workspace {
                kind: ui::WorkspaceKind::Checkout,
                path: dir.path().display().to_string(),
                branch: None,
                base: None,
            },
            settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None,
            thinking: None,
            profile: None, },
        };
        core.apply(
            Some(&thread),
            &CommandId::generate(),
            vec![
                DecidedEvent::ProjectAdded {
                    project_id: project.clone(),
                    name: "Safety".into(),
                    path: dir.path().display().to_string(),
                    is_git: false,
                    default_branch: None,
                },
                create(),
            ],
            vec![],
        )
        .unwrap();
        core.apply(Some(&other), &CommandId::generate(), vec![create()], vec![])
            .unwrap();
        let agent = Arc::new(Controlled::new());
        let factory_agent = agent.clone();
        let independent_children = server_id == "thread-open";
        let live = Arc::new(Mutex::new(Vec::new()));
        let sink = live.clone();
        let runtime = Runtime::with_factory(
            core,
            RuntimeConfig {
                identity: ServerIdentity {
                    server_id: server_id.into(),
                    server_version: "0".into(),
                    started_ms: 0,
                },
                data_dir: dir.path().into(),
                host: Host::local(),
                launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
                omp_path: None,
                secrets: Arc::new(crate::secrets::FileStore::new(
                    dir.path().join("secrets.json"),
                )),
                live: Arc::new(move |_, event| sink.lock().push(event)),
            },
            Arc::new(move |_| if independent_children && factory_agent.inner.received().iter().any(|operation| matches!(operation, Operation::Start { .. })) { Arc::new(Controlled::new()) } else { factory_agent.clone() }),
        )
        .unwrap();
        Self {
            runtime,
            agent,
            thread: thread.to_string(),
            other: other.to_string(),
            live,
            _dir: dir,
        }
    }

    pub(super) async fn start(&self) -> Arc<Supervisor> {
        self.runtime.commands(&self.thread).await.unwrap();
        let sup = self.runtime.supervisor(&self.thread);
        self.runtime.synchronize(&self.thread, &sup).await.unwrap();
        sup
    }

    fn event(&self, sup: &Supervisor, event: AgentEvent) {
        self.runtime.consume(&self.thread, sup, event).unwrap();
    }

    fn blocked(&self) {
        assert!(matches!(
            self.runtime.reserve(&self.other),
            Err(Failure::Other {
                code: "checkout_busy",
                ..
            })
        ));
    }

    fn released(&self) {
        self.runtime.reserve(&self.other).unwrap();
        self.runtime.release(&self.other);
    }

    fn entry(&self, sup: &Supervisor) {
        self.event(
            sup,
            AgentEvent::HistoryAppended {
                entry: p::HistoryEntry {
                    id: p::NativeEntryId::new("user-entry"),
                    parent: None,
                    timestamp_ms: None,
                    content: p::EntryContent::UserMessage {
                        text: "branch here".into(),
                        images: 0,
                    },
                },
            },
        );
        self.event(
            sup,
            AgentEvent::HistoryLeafChanged {
                leaf: Some(p::NativeEntryId::new("user-entry")),
            },
        );
    }
}

#[tokio::test]
async fn failed_history_write_cannot_advance_resume_cursor_or_synchronization() {
    for recover in [false, true] {
        let f = Fixture::persistent();
        let sup = f.start().await;
        let thread = ThreadId::new(&f.thread);
        let binding = f.runtime.core.latest_binding(&thread).unwrap().unwrap();
        let history = |id: &str, parent: Option<&str>| AgentEvent::HistoryAppended { entry: p::HistoryEntry {
            id: p::NativeEntryId::new(id), parent: parent.map(p::NativeEntryId::new), timestamp_ms: None,
            content: p::EntryContent::UserMessage { text: id.into(), images: 0 },
        }};
        f.event(&sup, history("a", None));
        let path = f._dir.path().join("attachments.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TRIGGER reject_history_b BEFORE INSERT ON entries WHEN NEW.entry_id = 'b' BEGIN SELECT RAISE(ABORT, 'transient history failure'); END;").unwrap();
        f.agent.inner.push_event(history("b", Some("a")));
        f.agent.inner.push_event(history("c", Some("b")));
        f.agent.inner.push_event(AgentEvent::Synchronized { token: 991 });
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { level: ui::NoticeLevel::Error, message, .. } if message.contains("could not be saved"))) { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert_eq!(f.runtime.core.recent_entries(&thread, &binding.id, 1).unwrap(), [p::NativeEntryId::new("a")]);
        assert_ne!(*sup.synchronized.borrow(), 991);
        let reopened_before_retry = Core::open(&path).unwrap();
        assert_eq!(reopened_before_retry.entries(&thread, &binding.id).unwrap().iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["a"]);
        drop(reopened_before_retry);
        if !recover {
            tokio::time::timeout(Duration::from_secs(5), f.runtime.shutdown()).await.unwrap();
            let _exclusive = tokio::time::timeout(Duration::from_secs(5), sup.activation.write()).await.unwrap();
            assert_ne!(*sup.synchronized.borrow(), 991);
            assert_eq!(f.runtime.core.recent_entries(&thread, &binding.id, 1).unwrap(), [p::NativeEntryId::new("a")]);
            continue;
        }
        let mut synchronized = sup.synchronized.subscribe();
        conn.execute_batch("DROP TRIGGER reject_history_b;").unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while *synchronized.borrow_and_update() != 991 { synchronized.changed().await.unwrap(); }
        }).await.unwrap();
        let reopened = Core::open(&path).unwrap();
        assert_eq!(reopened.entries(&thread, &binding.id).unwrap().iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(reopened.recent_entries(&thread, &binding.id, 1).unwrap(), [p::NativeEntryId::new("c")]);
        f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Stopped });
        f.agent.inner.queue_result(OpKind::Resume, Ok(OperationResult::Started {
            session: p::NativeSessionId::new(FakeAgent::SESSION_ID), handle: binding.handle,
            capabilities: FakeAgent::default_capabilities(),
        }));
        f.runtime.commands(&f.thread).await.unwrap();
        // Earlier recorded entries travel too: history resumes after the
        // newest one the agent still has if it lost the last ones.
        assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Resume { history_since: Some(cursor), history_before, .. }
            if cursor.as_str() == "c" && history_before.iter().map(|entry| entry.as_str()).eq(["a", "b"]))));
        f.runtime.shutdown().await;
    }
}

/// After an upgrade, the first resume ran against a bridge the new build
/// refused; that failure lost the binding and every later send was refused.
/// Only a session the adapter reports gone loses its binding, and a lost
/// binding still resumes when its session is back.
#[tokio::test]
async fn only_a_gone_session_loses_its_binding_and_a_lost_binding_still_resumes() {
    let f = Fixture::new();
    let sup = f.start().await;
    let thread = ThreadId::new(&f.thread);
    let binding = f.runtime.core.active_binding(&thread).unwrap().unwrap();
    let state = || f.runtime.core.latest_binding(&thread).unwrap().map(|latest| (latest.id, latest.state));
    let failures = [
        (
            p::AgentError::Agent {
                message: "Incompatible omp-noli release: this Noli build requires protocol 1"
                    .into(),
            },
            BindingState::Active,
        ),
        (
            p::AgentError::Transport {
                message: "omp exited before its ready frame".into(),
            },
            BindingState::Active,
        ),
        (
            p::AgentError::Child {
                code: p::SESSION_GONE.into(),
                message: "OMP session file no longer exists".into(),
            },
            BindingState::Lost,
        ),
    ];
    for (error, expected) in failures {
        f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Stopped });
        f.agent.inner.queue_result(OpKind::Resume, Err(error.clone()));
        assert!(f.runtime.commands(&f.thread).await.is_err(), "{error}");
        assert_eq!(state(), Some((binding.id.clone(), expected)), "{error}");
        assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Failed, "{error}");
    }
    f.agent.inner.queue_result(OpKind::Resume, Ok(OperationResult::Started {
        session: binding.session.clone(), handle: binding.handle.clone(), capabilities: FakeAgent::default_capabilities(),
    }));
    f.runtime.commands(&f.thread).await.unwrap();
    assert_eq!(state(), Some((binding.id.clone(), BindingState::Active)));
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Live);
    f.runtime.shutdown().await;
}

#[tokio::test]
async fn process_failure_uses_only_the_last_uncleared_notice_error() {
    use p::NoticeLevel::{Error, Info, Warning};
    let source = Some("fixture.extension:operation-1");
    let other = Some("fixture.extension:operation-2");
    let cases = [
        (vec![(Error, "Handoff failed", source), (Info, "", source)], None),
        (vec![(Error, "Handoff failed", source), (Error, "", source)], None),
        (vec![(Error, "Handoff failed", source), (Info, "Retrying", source)], None),
        (vec![(Error, "Handoff failed", source), (Warning, "Retrying", source)], None),
        (vec![(Error, "Handoff failed", source), (Error, "Retry failed", source)], Some("Retry failed")),
        (vec![(Error, "Handoff failed", source), (Info, "", other)], Some("Handoff failed")),
        (vec![(Error, "Handoff failed", source), (Error, "Provider unavailable", None), (Info, "", source)], Some("Provider unavailable")),
        (vec![(Error, "Provider unavailable", None), (Info, "", source)], Some("Provider unavailable")),
        (vec![(Error, "Handoff failed", source), (Info, "", None)], Some("Handoff failed")),
        (vec![(Error, "", None)], Some("")),
    ];
    for (notices, expected) in cases {
        let f = Fixture::new();
        let sup = f.start().await;
        for (level, message, source) in notices {
            f.event(&sup, AgentEvent::Notice {
                level,
                message: message.into(),
                source: source.map(str::to_owned),
            });
        }
        f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Failed });
        let live = f.runtime.live(&f.thread);
        assert_eq!(live.process, ui::ProcessState::Failed);
        assert_eq!(live.process_detail.as_deref(), expected);
        assert_eq!(f.runtime.thread_snapshot(&f.thread).unwrap().live.process_detail.as_deref(), expected);
    }
}

async fn notified(notify: &Notify) {
    tokio::time::timeout(Duration::from_secs(5), notify.notified())
        .await
        .unwrap();
}

fn running_tool(name: &str, arguments: serde_json::Value) -> ui::RunningTool {
    ui::RunningTool {
        call_id: "wait-call".into(), name: name.into(), arguments,
        intent: Some("Waiting for CI".into()), output: "Waiting...".into(),
    }
}

fn start_tool(call: &str, name: &str, arguments: serde_json::Value) -> AgentEvent {
    AgentEvent::ToolStarted {
        call: p::NativeToolCallId::new(call), name: name.into(), arguments, intent: None,
    }
}

#[test]
fn waiting_tool_classifier_accepts_only_explicit_wait_operations() {
    for name in ["wait", "wait_for_completion", "functions.wait", "agent:wait", "tools/wait_for_completion", "namespace.tool:wait"] {
        assert!(is_wait_tool(&running_tool(name, serde_json::Value::Null)), "{name}");
    }
    for command in [
        "gh run watch", "gh run watch 123 --exit-status", "glab ci status --live",
        "glab ci status --live --branch main", "sleep 1", "sleep 0.25s", "sleep 10m", "sleep 2h",
        " \tgh\nrun\rwatch\x0b123\x0c--repo=owner/repo ",
    ] {
        for name in ["bash", "shell", "exec", "functions.bash", "tools:shell", "runner/exec"] {
            assert!(is_wait_tool(&running_tool(name, serde_json::json!({"command": command}))), "{name}: {command}");
        }
    }
    for command in [
        "", "gh run", "gh run view 123", "gh run watcher", "gh run watch123",
        "glab ci status", "glab ci status --live=true", "glab ci status --liveish", "GH run watch",
        "sleep", "sleep .5", "sleep 1.", "sleep -1", "sleep 1e3", "sleep 1ms", "sleep 1 2",
        "sleep infinity", "sleep 1S", "sleep 1;", "sleep 1 && echo done", "echo waiting; sleep 1",
        "gh run watch 1 | tee log", "gh run watch 1 > log", "gh run watch 1 &",
        "gh run watch '123'", "gh run watch \"123\"", "gh run watch $RUN", "gh run watch `id`",
        "gh run watch $(id)", "gh run watch *", "gh run watch # comment", "gh run watch café",
        "gh\u{a0}run watch", "gh run watch\u{a0}123",
    ] {
        assert!(!is_wait_tool(&running_tool("bash", serde_json::json!({"command": command}))), "{command}");
    }
    for name in ["await", "waiter", "wait_for_input", "wait_for_completion_extra", "WAIT", "tools.wait.run", "wait/"] {
        assert!(!is_wait_tool(&running_tool(name, serde_json::json!({"command": "sleep 1"}))), "{name}");
    }
    for arguments in [serde_json::Value::Null, serde_json::json!("sleep 1"), serde_json::json!({"command": 1}), serde_json::json!({"cmd": "sleep 1"})] {
        assert!(!is_wait_tool(&running_tool("bash", arguments)));
    }
    assert!(!is_wait_tool(&running_tool("read", serde_json::json!({"command": "gh run watch"}))));
}

#[tokio::test]
async fn waiting_activity_preserves_checkout_safety_and_returns_to_running_then_idle() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.runtime.reserve(&f.thread).unwrap();
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Running });
    f.event(&sup, start_tool("wait-call", "bash", serde_json::json!({"command": "gh run watch 123 --exit-status"})));
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Waiting);
    assert_eq!(f.runtime.thread_snapshot(&f.thread).unwrap().thread.activity, ui::ThreadActivity::Waiting);
    assert!(sup.state.lock().active_work());
    assert!(sup.state.lock().busy());
    f.blocked();
    assert!(matches!(f.runtime.git_mutation(&f.thread).await, Err(Failure::Other { code: "repository_busy", .. })));
    f.event(&sup, AgentEvent::ToolCompleted { call: p::NativeToolCallId::new("wait-call"), is_error: false, interruption: None });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running);
    f.blocked();
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Idle);
    f.released();
}

#[tokio::test]
async fn waiting_activity_requires_all_tools_to_wait_and_no_other_active_work() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(&sup, start_tool("wait-call", "functions.wait", serde_json::Value::Null));
    f.event(&sup, start_tool("sleep-call", "shell", serde_json::json!({"command": "sleep 0.5s"})));
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Waiting);
    // Even without a running turn/session flag, explicit wait tools are busy.
    assert!(sup.state.lock().active_work());
    assert!(sup.state.lock().busy());
    f.event(&sup, start_tool("read-call", "read", serde_json::json!({"path": "log"})));
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running);
    f.event(&sup, AgentEvent::ToolCompleted { call: p::NativeToolCallId::new("read-call"), is_error: false, interruption: None });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Waiting);
    for other_work in ["maintenance", "committing", "child_turn", "streaming", "compacting", "retrying"] {
        {
            let mut state = sup.state.lock();
            match other_work {
                "maintenance" => state.maintenance = true,
                "committing" => state.committing = true,
                "child_turn" => state.child_turns = 1,
                "streaming" => state.live.work = Some(p::WorkState {
                    settled: false, streaming: true, admitted_submission: false,
                    queued: 0, hidden_queued: 0, pending_async_work: false, jobs: vec![], undelivered_results: 0,
                }),
                "compacting" => state.live.session.as_mut().unwrap().activity = ui::SessionActivity::Compacting,
                "retrying" => state.live.session.as_mut().unwrap().activity = ui::SessionActivity::Retrying,
                _ => unreachable!(),
            }
        }
        f.runtime.refresh_activity(&f.thread, &sup).unwrap();
        assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running, "{other_work}");
        {
            let mut state = sup.state.lock();
            state.maintenance = false;
            state.committing = false;
            state.child_turns = 0;
            state.live.work = None;
            state.live.session.as_mut().unwrap().activity = ui::SessionActivity::Idle;
        }
        f.runtime.refresh_activity(&f.thread, &sup).unwrap();
        assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Waiting, "{other_work} ended");
    }
}

#[tokio::test]
async fn waiting_activity_keeps_parent_waiting_while_subagents_work() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(&sup, start_tool("wait-call", "wait_for_completion", serde_json::Value::Null));
    let mut child: p::SubagentInfo = serde_json::from_value(serde_json::json!({
        "id": "child", "agent": "task", "description": null, "status": "running",
        "task": null, "current_tool": null, "last_intent": null,
        "tool_count": 0, "tokens": 0, "cost": 0.0, "duration_ms": 0,
        "kind": "sub", "state": "running", "live": true,
    })).unwrap();
    for (live, state, streaming, activity) in [
        (true, p::ChildState::Running, false, ui::ThreadActivity::Waiting),
        (true, p::ChildState::Idle, true, ui::ThreadActivity::Waiting),
        (true, p::ChildState::Idle, false, ui::ThreadActivity::Waiting),
        (false, p::ChildState::Running, true, ui::ThreadActivity::Waiting),
    ] {
        child.live = live;
        child.state = state;
        child.streaming = streaming;
        f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpSubagents { agents: vec![child.clone()] } });
        assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, activity);
    }
}

#[tokio::test]
async fn background_jobs_wait_then_resume_without_releasing_checkout() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.runtime.reserve(&f.thread).unwrap();
    let work = p::WorkState {
        settled: false, streaming: false, admitted_submission: false,
        queued: 0, hidden_queued: 0, pending_async_work: true,
        jobs: vec![p::BackgroundJob { id: "ci".into(), kind: p::JobKind::Bash,
            label: "glab ci status --live".into(), started_ms: 1, agent_id: None }],
        undelivered_results: 0,
    };
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpWork { work: Some(work) } });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Waiting);
    assert!(sup.state.lock().busy());
    f.blocked();
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Running });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running);
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpWork { work: None } });
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Idle);
    f.released();
}

#[tokio::test]
async fn waiting_activity_yields_to_an_accepted_prompt_with_background_jobs() {
    let f = Fixture::new();
    let sup = f.start().await;
    let mut work = p::WorkState {
        settled: false, streaming: false, admitted_submission: false,
        queued: 0, hidden_queued: 0, pending_async_work: false,
        jobs: vec![p::BackgroundJob { id: "ci".into(), kind: p::JobKind::Bash,
            label: "glab ci status --live".into(), started_ms: 1, agent_id: None }],
        undelivered_results: 0,
    };
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpWork { work: Some(work.clone()) } });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Settling,
        "a delivery-suppressed job alone does not prove the parent is waiting");
    work.pending_async_work = true;
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpWork { work: Some(work) } });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Waiting);
    let dispatch = f.agent.gate(OpKind::Send);
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    tokio::time::timeout(Duration::from_millis(500), f.runtime.send(&f.thread,
        "Continue while CI runs".into(), vec![], ui::PromptDelivery::Prompt)).await.unwrap().unwrap();
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Starting,
        "durable acceptance must outrank a parked background wait");
    notified(&dispatch.entered).await;
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Starting);
    dispatch.release.add_permits(1);
    accepted_effects_finished(&f).await;
}

#[tokio::test]
async fn waiting_activity_preserves_running_when_a_live_turn_accepts_a_steer() {
    let f = Fixture::new();
    let mut caps = FakeAgent::default_capabilities();
    for capability in [p::Capability::Resume, p::Capability::BranchFrom, p::Capability::SlashCommands, p::Capability::Steer] {
        caps.set(capability, p::CapabilityState::Available { detail: "test".into() });
    }
    f.agent.inner.set_capabilities(caps);
    let sup = f.start().await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Running });
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpWork { work: Some(p::WorkState {
        settled: false, streaming: true, admitted_submission: false,
        queued: 0, hidden_queued: 0, pending_async_work: false, jobs: vec![], undelivered_results: 0,
    }) } });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running);
    let dispatch = f.agent.gate(OpKind::Steer);
    f.agent.inner.queue_result(OpKind::Steer, Ok(OperationResult::Done));
    tokio::time::timeout(Duration::from_millis(500), f.runtime.send(&f.thread,
        "Adjust the running turn".into(), vec![], ui::PromptDelivery::Steer)).await.unwrap().unwrap();
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running,
        "an accepted steer must not turn foreground work into Starting");
    notified(&dispatch.entered).await;
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running);
    dispatch.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running);
}

#[tokio::test]
async fn thread_agent_counts_match_child_activity_semantics() {
    let f = Fixture::new();
    let sup = f.runtime.supervisor(&f.thread);
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls } } = controls(true) else { unreachable!() };
    let template = controls.agents[0].clone();
    for (status, state, streaming, tool, expected) in [
        ("running", p::ChildState::Running, false, None, (1, 0)),
        (" running ", p::ChildState::Unknown, false, Some(" functions.ASK "), (1, 1)),
        ("pending", p::ChildState::Unknown, false, Some("ask"), (1, 0)),
        ("unknown", p::ChildState::Running, false, Some("ask_user"), (1, 1)),
        ("unknown", p::ChildState::Idle, true, Some("ask_user_question"), (1, 1)),
        ("running", p::ChildState::Running, false, Some("request_user_input"), (1, 1)),
        ("running", p::ChildState::Running, false, Some("wait_for_completion"), (1, 0)),
        ("running", p::ChildState::Running, false, Some("ask_extra"), (1, 0)),
        ("running", p::ChildState::Idle, false, Some("ask"), (0, 0)),
        ("pending", p::ChildState::Parked, false, None, (0, 0)),
        ("COMPLETED", p::ChildState::Running, true, Some("ask"), (0, 0)),
        ("failed", p::ChildState::Running, true, None, (0, 0)),
        ("aborted", p::ChildState::Running, true, None, (0, 0)),
        ("terminated", p::ChildState::Running, true, None, (0, 0)),
        ("running", p::ChildState::Terminated, true, None, (0, 0)),
        ("unknown", p::ChildState::Unknown, false, Some("ask"), (0, 0)),
    ] {
        let mut child = template.clone();
        child.status = status.into();
        child.state = state;
        child.streaming = streaming;
        child.current_tool = tool.map(str::to_owned);
        let mut main = child.clone();
        main.kind = p::ChildKind::Main;
        main.id = "main".into();
        {
            let mut session = sup.state.lock();
            session.live.process = ui::ProcessState::Live;
            session.live.subagents = vec![main, child];
        }
        let summary = f.runtime.summary(&f.thread).unwrap();
        assert_eq!((summary.active_agent_count, summary.waiting_agent_count), expected, "{status} {state:?} {tool:?}");
    }
    for process in [ui::ProcessState::NotRunning, ui::ProcessState::Starting, ui::ProcessState::Exited, ui::ProcessState::Failed] {
        let mut session = sup.state.lock();
        session.live.process = process;
        session.live.subagents = vec![template.clone()];
        drop(session);
        let summary = f.runtime.summary(&f.thread).unwrap();
        assert_eq!((summary.active_agent_count, summary.waiting_agent_count), (0, 0));
    }
}

#[tokio::test]
async fn child_count_changes_publish_shell_summaries_without_a_selected_thread() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(true) else { unreachable!() };
    let mut main = controls.agents[0].clone();
    main.kind = p::ChildKind::Main;
    main.id = "main".into();
    controls.agents.push(main);
    let mut child = controls.agents[0].clone();
    for (tool, status, expected) in [
        (None, "running", (1, 0)),
        (Some("functions.ask"), "running", (1, 1)),
        (Some("wait"), "running", (1, 0)),
        (None, "completed", (0, 0)),
    ] {
        let before = f.runtime.core.head().unwrap();
        let revision = f.runtime.summary(&f.thread).unwrap().revision;
        child.current_tool = tool.map(str::to_owned);
        child.status = status.into();
        if tool.is_none() && status == "running" {
            f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls: controls.clone() } });
        } else {
            f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpSubagents { agents: vec![child.clone()] } });
        }
        let entries = f.runtime.core.journal_after(before, noli_core::JournalFilter::Shell, 100).unwrap();
        assert!(entries.iter().any(|entry| matches!(entry, noli_core::JournalEntry::Thread { thread_id, .. } if thread_id.as_str() == f.thread)));
        let (_, inbox) = f.runtime.inbox().unwrap();
        let summary = inbox.iter().find(|summary| summary.id == f.thread).unwrap();
        assert_eq!(summary.activity, ui::ThreadActivity::Running);
        assert_eq!(summary.revision, revision, "runtime observations preserve mutation revisions");
        assert_eq!((summary.active_agent_count, summary.waiting_agent_count), expected);
        let before = f.runtime.core.head().unwrap();
        f.runtime.refresh_activity(&f.thread, &sup).unwrap();
        assert_eq!(f.runtime.core.head().unwrap(), before, "unchanged counts do not republish");
    }
}

#[tokio::test]
async fn child_counts_clear_on_roster_replacement_binding_switch_and_stop() {
    let f = Fixture::new();
    let sup = f.start().await;
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(true) else { unreachable!() };
    controls.agents[0].current_tool = Some("ask".into());
    f.agent.inner.queue_result(OpKind::AgentsList, Ok(OperationResult::AgentsList { controls: controls.clone() }));
    f.runtime.agents_list(&f.thread, None).await.unwrap();
    let summary = f.runtime.summary(&f.thread).unwrap();
    assert_eq!((summary.active_agent_count, summary.waiting_agent_count), (1, 1));
    let mut empty = controls.clone();
    empty.agents.clear();
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls: empty } });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().active_agent_count, 0);
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls: controls.clone() } });
    let session = p::NativeSessionId::new("replacement");
    let binding = sup.state.lock().binding.clone().unwrap();
    sup.state.lock().pending_switch = Some((session.clone(), binding));
    f.runtime.switch_binding(&f.thread, &sup, &session).unwrap();
    let summary = f.runtime.summary(&f.thread).unwrap();
    assert_eq!((summary.active_agent_count, summary.waiting_agent_count), (0, 0));
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls } });
    f.runtime.process_ended(&f.thread, &sup, false).unwrap();
    let summary = f.runtime.summary(&f.thread).unwrap();
    assert_eq!((summary.active_agent_count, summary.waiting_agent_count), (0, 0));
    assert!(!f.runtime.live(&f.thread).subagents.is_empty(), "retained stopped observations are not live counts");
}

#[tokio::test]
async fn waiting_activity_yields_to_input_and_starting() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(&sup, start_tool("wait-call", "exec", serde_json::json!({"command": "glab ci status --live"})));
    let request = p::NativeRequestId::new("approve-wait");
    f.event(&sup, AgentEvent::InputRequested {
        request: request.clone(), title: "Approve".into(),
        input: p::InputKind::Confirm { message: "Proceed?".into() }, timeout_ms: None,
    });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::NeedsInput);
    f.event(&sup, start_tool("read-call", "read", serde_json::json!({"path": "log"})));
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::NeedsInput);
    f.event(&sup, AgentEvent::ToolCompleted { call: p::NativeToolCallId::new("read-call"), is_error: false, interruption: None });
    sup.state.lock().starting = true;
    f.runtime.refresh_activity(&f.thread, &sup).unwrap();
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Starting);
    sup.state.lock().starting = false;
    f.event(&sup, AgentEvent::InputResolved { request });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Waiting);
    f.event(&sup, AgentEvent::ToolCompleted { call: p::NativeToolCallId::new("wait-call"), is_error: false, interruption: None });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Idle);
}

#[tokio::test]
async fn git_mutation_allows_idle_live_sessions_but_blocks_pending_sibling_work() {
    let f = Fixture::new();
    let sup = f.start().await;
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Live);
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Idle);
    let guard = f.runtime.git_mutation(&f.thread).await.unwrap();
    f.blocked();
    drop(guard);
    f.released();
    let sibling = f.runtime.thread_supervisor(&f.other).unwrap();
    sibling.state.lock().pending_settlement = true;
    assert!(matches!(f.runtime.git_mutation(&f.thread).await,
        Err(Failure::Other { code: "repository_busy", .. })));
    sibling.state.lock().pending_settlement = false;
    let guard = f.runtime.git_mutation(&f.thread).await.unwrap();
    drop(guard);
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    assert_eq!(sup.state.lock().live.process, ui::ProcessState::Exited);
}

fn controls(running: bool) -> AgentEvent {
    let controls = serde_json::from_value(serde_json::json!({
        "agents": [{"id":"child", "agent":"task", "description":null, "status": if running {"running"} else {"completed"},
            "task":null,"current_tool":null,"last_intent":null,"tool_count":0,"tokens":0,"cost":0,"duration_ms":0,
            "state":if running {"running"} else {"idle"},"kind":"sub","live":true,"streaming":running}],
        "capabilities":{},"discovery":{"status":"not_requested","reason":null,"detail":"","restored":[],"pending":[]},"definitions":[]
    })).unwrap();
    AgentEvent::Ext {
        ext: p::ExtEvent::OmpAgentControls { controls },
    }
}

/// Progress repeats every child OMP has seen; the server publishes only the
/// rows that changed, for progress, bridge pushes and `agents.list` reads
/// alike. A client that follows those events, starting from the published
/// whole roster, holds exactly the server's roster.
#[tokio::test]
async fn roster_events_carry_only_changed_rows_and_keep_clients_exact() {
    let f = Fixture::new();
    let sup = f.start().await;
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(true) else { unreachable!() };
    let template = controls.agents[0].clone();
    controls.agents = (0..300).map(|i| p::SubagentInfo { id: format!("child-{i}"), ..template.clone() }).collect();
    let roster_events = |f: &Fixture| -> Vec<ui::LiveEvent> {
        f.live.lock().drain(..).filter(|event| matches!(event, ui::LiveEvent::Subagents { .. } | ui::LiveEvent::SubagentsChanged { .. } | ui::LiveEvent::AgentControls { .. })).collect()
    };
    f.live.lock().clear();
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls: controls.clone() } });
    let events = roster_events(&f);
    let [ui::LiveEvent::AgentControls { controls: published }] = events.as_slice() else { panic!("a new roster is published whole: {events:?}") };
    let mut client = f.runtime.live(&f.thread);
    client.subagents = published.agents.clone();
    client.agent_controls = Some(published.clone());
    let follow = |client: &mut ui::LiveState, events: &[ui::LiveEvent]| for event in events {
        match event {
            ui::LiveEvent::SubagentsChanged { agents, removed } => client.apply_subagents_changed(agents, removed),
            other => panic!("only changed rows are published: {other:?}"),
        }
    };

    // Progress repeats all 300 children; two changed.
    let mut progress = controls.agents.clone();
    progress[7].tokens = 40;
    progress[250].current_tool = Some("bash".into());
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpSubagents { agents: progress.clone() } });
    let events = roster_events(&f);
    let [ui::LiveEvent::SubagentsChanged { agents, removed }] = events.as_slice() else { panic!("{events:?}") };
    assert_eq!(agents.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["child-7", "child-250"]);
    assert!(removed.is_empty());
    follow(&mut client, &events);
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpSubagents { agents: progress } });
    assert!(roster_events(&f).is_empty(), "an unchanged repeat publishes nothing");

    // The bridge changes one child's lifecycle; then the poll observes another.
    controls.agents = f.runtime.live(&f.thread).subagents;
    controls.agents[3].state = p::ChildState::Parked;
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls: controls.clone() } });
    let events = roster_events(&f);
    assert!(matches!(events.as_slice(), [ui::LiveEvent::SubagentsChanged { agents, .. }] if agents.len() == 1 && agents[0].id == "child-3"));
    follow(&mut client, &events);
    controls.agents[4].live = false;
    f.agent.inner.queue_result(OpKind::AgentsList, Ok(OperationResult::AgentsList { controls: controls.clone() }));
    f.runtime.agents_list(&f.thread, None).await.unwrap();
    let events = roster_events(&f);
    assert!(matches!(events.as_slice(), [ui::LiveEvent::SubagentsChanged { agents, .. }] if agents.len() == 1 && agents[0].id == "child-4"));
    follow(&mut client, &events);

    let server = f.runtime.live(&f.thread);
    assert_eq!(client.subagents, server.subagents);
    assert_eq!(client.agent_controls, server.agent_controls);

    // Membership or controls changes publish the roster whole again.
    controls.agents.push(p::SubagentInfo { id: "child-new".into(), ..template });
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls } });
    assert!(matches!(roster_events(&f).as_slice(), [ui::LiveEvent::AgentControls { controls }] if controls.agents.len() == 301));
}

#[tokio::test]
async fn mark_done_replies_at_once_and_stops_after_startup_and_consumed_exit() {
    let f = Fixture::new();
    let starting = f.agent.gate(OpKind::Start);
    let stop = f.agent.gate(OpKind::Stop);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let startup = tokio::spawn(async move { runtime.commands(&thread).await });
    notified(&starting.entered).await;
    // The decision is durable before OMP has even started.
    let settled = tokio::time::timeout(Duration::from_secs(5), f.runtime.execute(ui::UiCommand::ThreadsSettle { thread_id: f.thread.clone() }))
        .await
        .expect("Mark done does not wait for startup")
        .unwrap();
    assert!(matches!(settled, ui::UiCommandResult::ThreadsSettle(summary) if summary.settlement.settled));
    assert!(f.runtime.core.thread(&ThreadId::new(&f.thread)).unwrap().settlement.settled);
    // The background Stop waits for the startup, then drains the exit.
    starting.release.add_permits(1);
    startup.await.unwrap().unwrap();
    notified(&stop.entered).await;
    let sup = f.runtime.supervisor(&f.thread);
    f.runtime.reserve(&f.thread).unwrap();
    f.event(&sup, AgentEvent::SessionSettlement { settled: false });
    let activation = sup.activation.write().await;
    stop.release.add_permits(1);
    notified(&stop.returned).await;
    assert_ne!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited, "exit frames wait for activation");
    f.blocked();
    drop(activation);
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.runtime.live(&f.thread).process != ui::ProcessState::Exited { tokio::time::sleep(Duration::from_millis(5)).await; }
    }).await.expect("the consumed exit ends the process");
    accepted_effects_finished(&f).await;
    assert!(f.runtime.core.thread(&ThreadId::new(&f.thread)).unwrap().settlement.settled);
    f.released();
}

#[tokio::test]
async fn permissions_continue_settling_work_after_consumed_stop() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(&sup, AgentEvent::SessionSettlement { settled: false });
    f.runtime.reserve(&f.thread).unwrap();
    f.agent.inner.queue(
        OpKind::Stop,
        Reply {
            events: vec![AgentEvent::SessionStatus {
                status: p::SessionStatus::Stopped,
            }],
            outcome: Ok(OperationResult::Done).into(),
        },
    );
    f.agent.inner.queue_result(
        OpKind::Resume,
        Ok(OperationResult::Started {
            session: p::NativeSessionId::new(FakeAgent::SESSION_ID),
            handle: p::ResumeHandle(serde_json::json!({"session": FakeAgent::SESSION_ID})),
            capabilities: FakeAgent::default_capabilities(),
        }),
    );
    let stop = f.agent.gate(OpKind::Stop);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let changed = tokio::spawn(async move {
        runtime
            .set_session(&thread, None, None, Some(ui::ApprovalMode::AlwaysAsk), None)
            .await
    });
    notified(&stop.entered).await;
    let activation = sup.activation.write().await;
    stop.release.add_permits(1);
    notified(&stop.returned).await;
    assert!(changed.is_finished(), "settings receipt must not wait for native application");
    assert!(
        !f.agent
            .inner
            .received()
            .iter()
            .any(|operation| matches!(operation, Operation::Resume { .. }))
    );
    f.blocked();
    drop(activation);
    changed.await.unwrap().unwrap();
    accepted_effects_finished(&f).await;
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    assert!(
        f.agent
            .inner
            .received()
            .iter()
            .any(|operation| matches!(operation,
        Operation::Resume { config, .. } if config.approval == p::ApprovalPolicy::AlwaysAsk))
    );
    let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
    assert_eq!(
        snapshot.thread.settings.approval,
        ui::ApprovalMode::AlwaysAsk
    );
    assert_eq!(snapshot.live.process, ui::ProcessState::Live);
    assert_eq!(snapshot.thread.activity, ui::ThreadActivity::Idle);
    assert_eq!(
        f.agent
            .inner
            .received()
            .iter()
            .filter(|operation| matches!(operation, Operation::Send { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn queued_child_receipt_holds_checkout_until_controls_are_consumed() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.agent.inner.queue(
        OpKind::AgentsFollowUp,
        Reply {
            events: vec![controls(true)],
            outcome: Ok(OperationResult::AgentsQueued {
                queued: p::AgentQueued { queued: true },
            })
            .into(),
        },
    );
    let sync = f.agent.gate(OpKind::Synchronize);
    let activation = sup.activation.write().await;
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let queued = tokio::spawn(async move {
        runtime
            .child_action(
                &thread,
                Operation::AgentsFollowUp {
                    agent_id: "child".into(),
                    text: "continue".into(),
                },
            )
            .await
    });
    notified(&sync.entered).await;
    f.blocked();
    sync.release.add_permits(1);
    notified(&sync.returned).await;
    assert!(!queued.is_finished(), "emission is not consumption");
    f.blocked();
    drop(activation);
    queued.await.unwrap().unwrap();
    f.blocked();
    f.event(&sup, controls(false));
    f.released();
}

#[tokio::test]
async fn cancellation_holds_checkout_during_native_cleanup_and_barrier() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.runtime.reserve(&f.thread).unwrap();
    f.event(&sup, AgentEvent::SessionSettlement { settled: false });
    f.agent.inner.queue_result(
        OpKind::CancelJob,
        Ok(OperationResult::JobCancelled { cancelled: true }),
    );
    let cancel = f.agent.gate(OpKind::CancelJob);
    let sync = f.agent.gate(OpKind::Synchronize);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let pending = tokio::spawn(async move {
        runtime
            .child_action(
                &thread,
                Operation::CancelJob {
                    job_id: "job".into(),
                },
            )
            .await
    });
    notified(&cancel.entered).await;
    f.event(&sup, AgentEvent::SessionSettlement { settled: true });
    f.blocked();
    cancel.release.add_permits(1);
    notified(&sync.entered).await;
    f.blocked();
    sync.release.add_permits(1);
    pending.await.unwrap().unwrap();
    f.released();
}

#[tokio::test]
async fn native_settled_does_not_override_bridge_cleanup_work() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.runtime.reserve(&f.thread).unwrap();
    let work = |settled| AgentEvent::Ext {
        ext: p::ExtEvent::OmpWork {
            work: Some(p::WorkState {
                settled,
                streaming: false,
                admitted_submission: false,
                queued: 0,
                hidden_queued: 0,
                pending_async_work: !settled,
                jobs: vec![],
                undelivered_results: 0,
            }),
        },
    };
    f.agent.inner.push_event(work(false));
    f.agent
        .inner
        .push_event(AgentEvent::SessionSettlement { settled: true });
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    f.blocked();
    assert_eq!(
        f.runtime.summary(&f.thread).unwrap().activity,
        ui::ThreadActivity::Waiting
    );
    f.agent.inner.push_event(work(true));
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    f.released();
}

#[tokio::test]
async fn ambiguous_child_admission_retains_checkout_until_process_exit() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.agent.inner.queue_result(
        OpKind::AgentsSteer,
        Err(p::AgentError::Transport {
            message: "receipt lost".into(),
        }),
    );
    assert!(
        f.runtime
            .child_action(
                &f.thread,
                Operation::AgentsSteer {
                    agent_id: "child".into(),
                    text: "continue".into()
                }
            )
            .await
            .is_err()
    );
    f.event(&sup, AgentEvent::SessionSettlement { settled: true });
    f.event(&sup, controls(false));
    f.blocked();
    assert_eq!(
        f.runtime.summary(&f.thread).unwrap().activity,
        ui::ThreadActivity::Settling
    );
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    f.released();
}

#[tokio::test]
async fn ambiguous_prompt_admission_is_not_released_by_late_idle_snapshot() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.agent.inner.queue_result(
        OpKind::Send,
        Err(p::AgentError::Transport {
            message: "receipt lost".into(),
        }),
    );
    let accepted = f.runtime.send(&f.thread, "work".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_effects_finished(&f).await;
    // Issue #251: the prompt shows "Delivery unknown"; the thread has no error.
    assert!(!f.runtime.summary(&f.thread).unwrap().needs_attention);
    let prompt = f.runtime.core.timeline_item(&ThreadId::new(&f.thread), &format!("turn:{}", accepted.turn_id)).unwrap().unwrap();
    assert!(matches!(prompt.body, ui::TimelineBody::Prompt { state: ui::PromptState::Unknown, .. }));
    assert_eq!(f.runtime.cancel_turn(&f.thread, &accepted.turn_id).await.unwrap().status, ui::TurnCancelStatus::Unknown);
    f.event(
        &sup,
        AgentEvent::SessionStatus {
            status: p::SessionStatus::Idle,
        },
    );
    f.event(&sup, AgentEvent::SessionSettlement { settled: true });
    f.blocked();
    assert_eq!(
        f.runtime.summary(&f.thread).unwrap().activity,
        ui::ThreadActivity::Settling
    );
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    f.released();
}

#[tokio::test]
async fn failed_reconciliation_after_accepted_child_retains_checkout() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.agent.inner.queue_result(
        OpKind::AgentsFollowUp,
        Ok(OperationResult::AgentsQueued {
            queued: p::AgentQueued { queued: true },
        }),
    );
    f.agent.inner.queue_result(
        OpKind::Synchronize,
        Err(p::AgentError::Capability {
            message: "bridge disappeared".into(),
        }),
    );
    assert!(
        f.runtime
            .child_action(
                &f.thread,
                Operation::AgentsFollowUp {
                    agent_id: "child".into(),
                    text: "continue".into()
                }
            )
            .await
            .is_err()
    );
    f.event(&sup, AgentEvent::SessionSettlement { settled: true });
    f.blocked();
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    f.released();
}

#[tokio::test]
async fn branch_rejects_settling_maintenance_and_observed_child_work() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.entry(&sup);
    for reason in 0..3 {
        match reason {
            0 => f.event(&sup, AgentEvent::SessionSettlement { settled: false }),
            1 => sup.state.lock().maintenance = true,
            _ => f.event(&sup, controls(true)),
        }
        assert!(matches!(
            f.runtime.branch(&f.thread, "user-entry".into()).await,
            Err(Failure::Other {
                code: "turn_running",
                ..
            })
        ));
        sup.state.lock().maintenance = false;
        f.event(&sup, AgentEvent::SessionSettlement { settled: true });
        f.event(&sup, controls(false));
    }
    assert!(
        !f.agent
            .inner
            .received()
            .iter()
            .any(|operation| matches!(operation, Operation::BranchFrom { .. }))
    );
}

#[tokio::test]
async fn branch_rechecks_recovered_work_after_resume_barrier() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.entry(&sup);
    f.event(
        &sup,
        AgentEvent::SessionStatus {
            status: p::SessionStatus::Stopped,
        },
    );
    f.agent.inner.queue(
        OpKind::Resume,
        Reply {
            events: vec![
                AgentEvent::SessionStatus {
                    status: p::SessionStatus::Idle,
                },
                AgentEvent::SessionSettlement { settled: false },
            ],
            outcome: Ok(OperationResult::Started {
                session: p::NativeSessionId::new(FakeAgent::SESSION_ID),
                handle: p::ResumeHandle(serde_json::json!({"session":FakeAgent::SESSION_ID})),
                capabilities: FakeAgent::default_capabilities(),
            })
            .into(),
        },
    );
    let resumed = f.agent.gate(OpKind::Resume);
    let sync = f.agent.gate(OpKind::Synchronize);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let branch = tokio::spawn(async move { runtime.branch(&thread, "user-entry".into()).await });
    notified(&resumed.entered).await;
    resumed.release.add_permits(1);
    notified(&sync.entered).await;
    f.blocked();
    sync.release.add_permits(1);
    assert!(matches!(
        branch.await.unwrap(),
        Err(Failure::Other {
            code: "turn_running",
            ..
        })
    ));
    f.blocked();
    assert!(
        !f.agent
            .inner
            .received()
            .iter()
            .any(|operation| matches!(operation, Operation::BranchFrom { .. }))
    );
}

#[tokio::test]
async fn native_running_status_after_finished_prompt_outranks_settling() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(
        &sup,
        AgentEvent::TurnEnded {
            turn: None,
            end: p::TurnEnd::Completed,
            error: None,
        },
    );
    f.event(&sup, AgentEvent::SessionSettlement { settled: false });
    assert_eq!(
        f.runtime.summary(&f.thread).unwrap().activity,
        ui::ThreadActivity::Settling
    );
    f.agent.inner.push_event(AgentEvent::SessionStatus {
        status: p::SessionStatus::Running,
    });
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    assert_eq!(
        f.runtime.summary(&f.thread).unwrap().activity,
        ui::ThreadActivity::Running
    );
    f.event(
        &sup,
        AgentEvent::SessionStatus {
            status: p::SessionStatus::Idle,
        },
    );
    assert_eq!(
        f.runtime.summary(&f.thread).unwrap().activity,
        ui::ThreadActivity::Settling
    );
}

#[tokio::test(start_paused = true)]
async fn progress_coalesces_tokens_flushes_turn_end_and_stamps_every_snapshot() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.live.lock().clear();
    let delta = || AgentEvent::MessageDelta {
        message: p::NativeMessageId::new("m"),
        block: 0,
        kind: p::DeltaKind::Text,
        text: "token".into(),
    };
    for _ in 0..100 {
        f.event(&sup, delta());
    }
    assert_eq!(
        f.live
            .lock()
            .iter()
            .filter(|event| matches!(event, ui::LiveEvent::Work { .. }))
            .count(),
        1
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    // The flush lands after the runtime services the expired interval; on a
    // loaded machine one yield is not always enough (#274). Wait for it by
    // condition, without advancing paused time further; real time bounds the spin.
    let flushed = std::time::Instant::now();
    while f.live.lock().iter().filter(|event| matches!(event, ui::LiveEvent::Work { .. })).count() < 2
        && flushed.elapsed() < Duration::from_secs(60)
    {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        f.live
            .lock()
            .iter()
            .filter(|event| matches!(event, ui::LiveEvent::Work { .. }))
            .count(),
        2
    );
    f.event(&sup, delta());
    f.event(
        &sup,
        AgentEvent::TurnEnded {
            turn: None,
            end: p::TurnEnd::Completed,
            error: None,
        },
    );
    let published = f
        .live
        .lock()
        .iter()
        .filter_map(|event| {
            if let ui::LiveEvent::Work {
                progress_ms,
                progress_observed_ms,
                ..
            } = event
            {
                Some((*progress_ms, *progress_observed_ms))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(published.len(), 3);
    assert!(
        published
            .iter()
            .all(|(progress, observed)| progress.is_some() && observed >= progress)
    );
    {
        let mut state = sup.state.lock();
        state.live.progress_ms = Some(crate::reactor::now_ms() - 300_000);
        state.live.progress_observed_ms = Some(1);
    }
    let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
    assert!(
        snapshot.live.progress_observed_ms.unwrap() - snapshot.live.progress_ms.unwrap() >= 300_000
    );
    assert_eq!(
        sup.state.lock().live.progress_observed_ms,
        Some(1),
        "reading stamps a fresh snapshot, not stored progress"
    );
}

#[tokio::test]
async fn roster_reads_never_start_or_resume_even_when_queued_behind_stop() {
    let f = Fixture::new();
    assert!(f.runtime.agents_list(&f.thread, None).await.unwrap().agents.is_empty());
    assert!(f.agent.inner.received().is_empty());
    f.start().await;
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls }, .. } = controls(false) else { unreachable!() };
    f.agent.inner.queue_result(OpKind::AgentsList, Ok(OperationResult::AgentsList { controls }));
    let roster = f.runtime.agents_list(&f.thread, Some(false)).await.unwrap();
    assert_eq!(roster.agents[0].id, "child");

    let stop = f.agent.gate(OpKind::Stop);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let stopping = tokio::spawn(async move { runtime.stop(&thread).await });
    notified(&stop.entered).await;
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let reading = tokio::spawn(async move { runtime.agents_list(&thread, None).await });
    stop.release.add_permits(1);
    stopping.await.unwrap().unwrap();
    accepted_effects_finished(&f).await;
    let before = f.agent.inner.received().len();
    assert_eq!(reading.await.unwrap().unwrap().agents[0].id, "child");
    assert_eq!(f.runtime.agents_list(&f.thread, Some(true)).await.unwrap().agents[0].id, "child");
    assert_eq!(f.agent.inner.received().len(), before);
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited);
}

#[tokio::test]
async fn childless_stopped_roster_is_empty_without_starting_native_discovery() {
    let f = Fixture::new();
    let fresh = f.runtime.agents_list(&f.thread, None).await.unwrap();
    assert!(fresh.agents.is_empty());
    assert_eq!(fresh.discovery.status, p::DiscoveryStatus::NotRequested);
    assert!(f.agent.inner.received().is_empty());
    f.start().await;
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    let before = f.agent.inner.received().len();
    assert!(f.runtime.agents_list(&f.thread, Some(true)).await.unwrap().agents.is_empty());
    assert!(matches!(f.runtime.agents_output(&f.thread, "missing".into(), None, None).await,
        Err(Failure::Other { code: "child_history_unavailable", .. })));
    assert_eq!(f.agent.inner.received().len(), before);
}

#[tokio::test]
async fn unopened_child_history_survives_stop_and_archive_without_native_reads() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    let output = p::AgentOutput {
        agent_id: "child".into(), text: "Assignment\nFinished 🐝".into(),
        spans: vec![
            p::AgentOutputSpan { id: "brief".into(), role: "user".into(), tool: None, created_ms: 1, start: 0, end: 10 },
            p::AgentOutputSpan { id: "reply".into(), role: "assistant".into(), tool: None, created_ms: 2, start: 11, end: 22 },
        ], next_offset: None,
    };
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(OperationResult::AgentsOutput { output: output.clone(), revision: None }));
    f.event(&sup, controls(false));
    // No agents.list/output UI read: the runtime's roster event owns capture.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::ChildHistoryChanged { agent_id, .. } if agent_id == "child")) { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    let before = f.agent.inner.received().len();
    let saved = f.runtime.agents_output(&f.thread, "child".into(), None, None).await.unwrap();
    assert_eq!(saved, output);
    assert_eq!(f.runtime.agents_list(&f.thread, None).await.unwrap().agents[0].id, "child");
    f.runtime.decide_thread(&f.thread, DecidedEvent::ThreadArchived).await.unwrap();
    assert_eq!(f.runtime.agents_output(&f.thread, "child".into(), None, None).await.unwrap(), output);
    assert_eq!(f.agent.inner.received().len(), before);
    f.runtime.delete_thread(&f.thread).await.unwrap();
    assert!(f.runtime.agents_output(&f.thread, "child".into(), None, None).await.is_err());
}

fn install_capture_roster(sup: &Supervisor) {
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls } } = controls(false) else { unreachable!() };
    let mut state = sup.state.lock();
    state.live.subagents = controls.agents.clone();
    state.live.agent_controls = Some(controls);
}

fn stale_child_read() -> p::AgentError {
    p::AgentError::Child { code: "stale_session".into(), message: "child session, ownership or transcript changed during read".into() }
}

fn child_page(text: &str, next_offset: Option<u64>) -> OperationResult {
    OperationResult::AgentsOutput { output: p::AgentOutput {
        agent_id: "child".into(), text: text.into(), spans: vec![], next_offset,
    }, revision: None }
}

#[tokio::test]
async fn child_capture_restarts_pagination_after_stale_read() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    install_capture_roster(&sup);
    for reply in [
        Ok(child_page("Obsolete newest", Some(5))),
        Err(stale_child_read()),
        Ok(child_page("Fresh newest", Some(3))),
        Ok(child_page("Fresh oldest\nOlder middle\nLatest middle", None)),
    ] {
        f.agent.inner.queue_result(OpKind::AgentsOutput, reply);
    }
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    let binding = sup.state.lock().binding.clone().unwrap();
    let saved = f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap().unwrap();
    assert_eq!(saved.text, "Fresh oldest\nOlder middle\nLatest middle\nFresh newest");
    let offsets: Vec<_> = f.agent.inner.received().iter().filter_map(|operation| match operation {
        Operation::AgentsOutput { offset, .. } => Some(*offset), _ => None,
    }).collect();
    assert_eq!(offsets, [None, Some(5), None, Some(3)]);
    assert!(!f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { .. })));
}

#[tokio::test]
async fn child_capture_bounds_stale_retries_and_preserves_saved_history() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    install_capture_roster(&sup);
    let binding = sup.state.lock().binding.clone().unwrap();
    let OperationResult::AgentsOutput { output: old, .. } = child_page("Previously saved", None) else { unreachable!() };
    f.runtime.core.save_child_history(&ThreadId::new(&f.thread), &binding, "child", std::slice::from_ref(&old), None).unwrap();
    for _ in 0..3 { f.agent.inner.queue_result(OpKind::AgentsOutput, Err(stale_child_read())); }
    assert!(matches!(f.runtime.capture_children(&f.thread, &sup).await,
        Err(Failure::Agent(p::AgentError::Child { code, .. })) if code == "stale_session"));
    assert_eq!(f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::AgentsOutput { .. })).count(), 3);
    assert_eq!(f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap(), Some(old));
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Recovered", None)));
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap().unwrap().text, "Recovered");
}

fn output_reads(f: &Fixture, id: &str) -> usize {
    f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::AgentsOutput { agent_id, .. } if agent_id == id)).count()
}

/// omp-noli 0.9.2+ reply for a listed id that OMP's registry no longer has.
fn released_child(id: &str) -> p::AgentError {
    p::AgentError::Child { code: "agent_absent".into(), message: format!("agent \"{id}\" is no longer registered in this OMP process") }
}

async fn wait_child_changes(f: &Fixture, id: &str, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.live.lock().iter().filter(|event| matches!(event, ui::LiveEvent::ChildHistoryChanged { agent_id, .. } if agent_id == id)).count() < count {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
}

#[tokio::test]
async fn child_capture_keeps_released_child_history_without_failing() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    install_capture_roster(&sup);
    let binding = sup.state.lock().binding.clone().unwrap();
    let OperationResult::AgentsOutput { output: old, .. } = child_page("Finished report", None) else { unreachable!() };
    f.runtime.core.save_child_history(&ThreadId::new(&f.thread), &binding, "child", std::slice::from_ref(&old), None).unwrap();
    // OMP released the finished one-shot child; its roster row remains.
    f.agent.inner.queue_result(OpKind::AgentsOutput, Err(released_child("child")));
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap(), Some(old));
    // The same resting row is not read again.
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(output_reads(&f, "child"), 1);
}

#[tokio::test]
async fn child_capture_worker_reports_no_notice_for_released_child() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(false) else { unreachable!() };
    let mut sibling = controls.agents[0].clone();
    sibling.id = "sibling".into();
    controls.agents.push(sibling);
    let page = |text: &str| Ok(OperationResult::AgentsOutput { output: p::AgentOutput { agent_id: "sibling".into(), text: text.into(), spans: vec![], next_offset: None }, revision: None });
    f.agent.inner.queue_result(OpKind::AgentsOutput, Err(released_child("child")));
    f.agent.inner.queue_result(OpKind::AgentsOutput, page("First"));
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls: controls.clone() } });
    // A second roster change runs only after the first pass reported its result.
    wait_child_changes(&f, "sibling", 1).await;
    controls.agents[1].tokens += 1;
    f.agent.inner.queue_result(OpKind::AgentsOutput, page("First\nSecond"));
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls } });
    wait_child_changes(&f, "sibling", 2).await;
    assert!(!f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { .. })));
    assert_eq!(output_reads(&f, "child"), 1);
}

/// `unknown_agent` replies that are not a departure (omp-noli `omp-host.ts`).
/// The same-id message is also what bridges before 0.9.2 send for a released
/// child, and what any bridge sends for that id under another root session.
const REJECTED_CHILD_READS: [&str; 5] = [
    "no agent \"child\" in this session",
    "child has no owned transcript",
    "child does not belong to this root session",
    "child transcript escapes the root artifact directory",
    "no agent \"another-child\" in this session",
];

#[tokio::test]
async fn child_capture_keeps_ownership_and_transcript_rejections_retryable() {
    for message in REJECTED_CHILD_READS {
        let f = Fixture::persistent();
        let sup = f.start().await;
        // Direct passes only; the background worker would wake at retry deadlines.
        sup.child_cancel.cancel();
        install_capture_roster(&sup);
        let binding = sup.state.lock().binding.clone().unwrap();
        let OperationResult::AgentsOutput { output: old, .. } = child_page("Previously saved", None) else { unreachable!() };
        f.runtime.core.save_child_history(&ThreadId::new(&f.thread), &binding, "child", std::slice::from_ref(&old), None).unwrap();
        f.agent.inner.queue_result(OpKind::AgentsOutput, Err(p::AgentError::Child { code: "unknown_agent".into(), message: message.into() }));
        assert!(matches!(f.runtime.capture_children(&f.thread, &sup).await,
            Err(Failure::Agent(p::AgentError::Child { code, message: reason })) if code == "unknown_agent" && reason == message), "{message}");
        assert!(!sup.child_latest.lock().contains_key("child"), "{message}");
        assert_eq!(f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap(), Some(old));
        // Not observed: the unchanged resting row is read again once its backoff elapses.
        tokio::time::pause();
        f.runtime.capture_children(&f.thread, &sup).await.unwrap();
        assert_eq!(output_reads(&f, "child"), 1, "{message}");
        tokio::time::advance(Duration::from_secs(2)).await;
        f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Recovered", None)));
        f.runtime.capture_children(&f.thread, &sup).await.unwrap();
        tokio::time::resume();
        assert_eq!(output_reads(&f, "child"), 2, "{message}");
        assert!(!sup.child_rejections.lock().contains("child"), "{message}");
        assert_eq!(f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap().unwrap().text, "Recovered");
    }
}

#[tokio::test]
async fn child_capture_worker_warns_with_reason_for_ownership_and_transcript_rejections() {
    for message in REJECTED_CHILD_READS {
        let f = Fixture::persistent();
        let sup = f.start().await;
        f.agent.inner.queue_result(OpKind::AgentsOutput, Err(p::AgentError::Child { code: "unknown_agent".into(), message: message.into() }));
        f.event(&sup, controls(false));
        assert_eq!(wait_for_child_notice(&f).await, ui::NoticeLevel::Warning, "{message}");
        assert!(f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { message: text, .. }
            if text.starts_with("Child conversation history is temporarily unavailable") && text.contains(message))), "{message}");
    }
}

#[tokio::test]
async fn child_capture_worker_reports_ambiguous_rejection_once_and_sibling_events_do_not_redispatch_it() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(false) else { unreachable!() };
    let mut sibling = controls.agents[0].clone();
    sibling.id = "sibling".into();
    controls.agents.push(sibling);
    let page = |text: &str| Ok(OperationResult::AgentsOutput { output: p::AgentOutput { agent_id: "sibling".into(), text: text.into(), spans: vec![], next_offset: None }, revision: None });
    // A pre-0.9.2 bridge (or a same-id agent under another root) sends this
    // for the child on every read; it is never a departure.
    let ambiguous = || Err(p::AgentError::Child { code: "unknown_agent".into(), message: "no agent \"child\" in this session".into() });
    f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous());
    f.agent.inner.queue_result(OpKind::AgentsOutput, page("First"));
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls: controls.clone() } });
    wait_child_changes(&f, "sibling", 1).await;
    // A sibling's roster change within the child's backoff reads only the sibling.
    controls.agents[1].tokens += 1;
    f.agent.inner.queue_result(OpKind::AgentsOutput, page("First\nSecond"));
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls } });
    wait_child_changes(&f, "sibling", 2).await;
    let notices: Vec<_> = f.live.lock().iter().filter_map(|event| match event {
        ui::LiveEvent::Notice { level, message, .. } => Some((*level, message.clone())), _ => None,
    }).collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, ui::NoticeLevel::Warning);
    assert!(notices[0].1.contains("no agent \"child\" in this session"));
    assert_eq!(output_reads(&f, "child"), 1);
    assert!(!sup.child_latest.lock().contains_key("child"));
    assert!(sup.child_rejections.lock().contains("child"));
}

fn ambiguous_rejection() -> Result<OperationResult, p::AgentError> {
    Err(p::AgentError::Child { code: "unknown_agent".into(), message: "no agent \"child\" in this session".into() })
}

fn set_child_tokens(sup: &Supervisor, tokens: u64) {
    sup.state.lock().live.agent_controls.as_mut().unwrap().agents[0].tokens = tokens;
}

#[tokio::test]
async fn child_capture_backs_off_rejected_reads_and_resets_on_row_change() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // Direct passes only; the background worker would wake at retry deadlines.
    sup.child_cancel.cancel();
    install_capture_roster(&sup);
    tokio::time::pause();
    f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection());
    assert!(f.runtime.capture_children(&f.thread, &sup).await.is_err());
    // 2 s, then 4 s, then 8 s between reads of the unchanged row; repeats are quiet.
    let mut reads = 1;
    for delay in [2, 4, 8] {
        tokio::time::advance(Duration::from_secs(delay - 1)).await;
        f.runtime.capture_children(&f.thread, &sup).await.unwrap();
        assert_eq!(output_reads(&f, "child"), reads, "before {delay} s");
        tokio::time::advance(Duration::from_secs(1)).await;
        f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection());
        f.runtime.capture_children(&f.thread, &sup).await.unwrap();
        reads += 1;
        assert_eq!(output_reads(&f, "child"), reads, "after {delay} s");
    }
    // The child's own row change retries at once, still without a new report.
    set_child_tokens(&sup, 1);
    f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection());
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(output_reads(&f, "child"), reads + 1);
    // A new process forgets the backoff.
    sup.child_rejections.lock().clear();
    f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection());
    assert!(f.runtime.capture_children(&f.thread, &sup).await.is_err());
    assert_eq!(output_reads(&f, "child"), reads + 2);
    tokio::time::resume();
}

#[tokio::test]
async fn child_capture_reports_rejection_again_after_an_unchanged_page_success() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // Direct passes only; the background worker would wake at retry deadlines.
    sup.child_cancel.cancel();
    install_capture_roster(&sup);
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Report", None)));
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    set_child_tokens(&sup, 1);
    f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection());
    assert!(f.runtime.capture_children(&f.thread, &sup).await.is_err());
    // The same newest page succeeds without a save, and still clears the rejection.
    set_child_tokens(&sup, 2);
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Report", None)));
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert!(!sup.child_rejections.lock().contains("child"));
    set_child_tokens(&sup, 3);
    f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection());
    assert!(f.runtime.capture_children(&f.thread, &sup).await.is_err());
    assert_eq!(output_reads(&f, "child"), 4);
}

#[tokio::test]
async fn child_capture_overflow_rejections_share_one_bounded_cooldown() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // Direct passes only; the background worker would wake at retry deadlines.
    sup.child_cancel.cancel();
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(false) else { unreachable!() };
    let template = controls.agents.remove(0);
    let count = child_history::REJECTIONS_LIMIT + 6;
    controls.agents = (0..count).map(|index| p::SubagentInfo { id: format!("c{index}"), ..template.clone() }).collect();
    sup.state.lock().live.subagents = controls.agents.clone();
    sup.state.lock().live.agent_controls = Some(controls);
    let reads = || f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::AgentsOutput { .. })).count();
    async fn rejected_pass(f: &Fixture, sup: &Supervisor, replies: usize) -> Result<()> {
        for _ in 0..replies { f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection()); }
        f.runtime.capture_children(&f.thread, sup).await
    }
    tokio::time::pause();
    assert!(rejected_pass(&f, &sup, count).await.is_err());
    assert_eq!(reads(), count);
    {
        let rejections = sup.child_rejections.lock();
        assert_eq!(rejections.len(), child_history::REJECTIONS_LIMIT);
        assert!(rejections.contains("c0") && !rejections.contains(&format!("c{}", count - 1)));
    }
    // Repeated immediate passes issue no reads: tracked children wait for
    // their own backoff, overflowed children for the shared cooldown.
    for _ in 0..3 { rejected_pass(&f, &sup, 0).await.unwrap(); }
    assert_eq!(reads(), count);
    // Every window allows exactly one attempt per child, quietly, and both
    // backoffs double (2 s, then 4 s, then 8 s).
    let mut expected = count;
    for delay in [2, 4, 8] {
        tokio::time::advance(Duration::from_secs(delay - 1)).await;
        rejected_pass(&f, &sup, 0).await.unwrap();
        assert_eq!(reads(), expected, "before {delay} s");
        tokio::time::advance(Duration::from_secs(1)).await;
        rejected_pass(&f, &sup, count).await.unwrap();
        expected += count;
        assert_eq!(reads(), expected, "after {delay} s");
        rejected_pass(&f, &sup, 0).await.unwrap();
        assert_eq!(reads(), expected, "repeat after {delay} s");
    }
    // No tracked child was evicted to admit an overflowed one.
    assert_eq!(sup.child_rejections.lock().len(), child_history::REJECTIONS_LIMIT);
    assert!(sup.child_rejections.lock().contains("c0"));
    tokio::time::resume();
}

fn rejected_roster(sup: &Supervisor, extra: &[&str]) -> Vec<p::SubagentInfo> {
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(false) else { unreachable!() };
    let template = controls.agents.remove(0);
    controls.agents = (0..child_history::REJECTIONS_LIMIT).map(|index| format!("c{index}")).chain(extra.iter().map(|id| id.to_string()))
        .map(|id| p::SubagentInfo { id, ..template.clone() }).collect();
    sup.state.lock().live.subagents = controls.agents.clone();
    sup.state.lock().live.agent_controls = Some(controls.clone());
    controls.agents
}

fn output_count(f: &Fixture) -> usize {
    f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::AgentsOutput { .. })).count()
}

#[tokio::test]
async fn child_capture_worker_reads_a_resting_child_deferred_by_overflow_after_the_deadline() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    tokio::time::pause();
    // Fill the tracked map, then overflow it once.
    rejected_roster(&sup, &["x"]);
    for _ in 0..=child_history::REJECTIONS_LIMIT { f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection()); }
    assert!(f.runtime.capture_children(&f.thread, &sup).await.is_err());
    // A healthy resting child arrives during the overflow cooldown; no
    // further roster event, active child or timer ever follows.
    rejected_roster(&sup, &["x", "healthy"]);
    for _ in 0..=child_history::REJECTIONS_LIMIT { f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection()); }
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(OperationResult::AgentsOutput { output: p::AgentOutput {
        agent_id: "healthy".into(), text: "Healthy report".into(), spans: vec![], next_offset: None,
    }, revision: None }));
    for _ in 0..100 { tokio::task::yield_now().await; }
    assert_eq!(output_reads(&f, "healthy"), 0);
    // Tokio rounds timer deadlines up to its 1 ms tick.
    tokio::time::advance(Duration::from_millis(2001)).await;
    let mut captured = false;
    for _ in 0..100_000 {
        if f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::ChildHistoryChanged { agent_id, .. } if agent_id == "healthy")) { captured = true; break; }
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
    assert!(captured, "the worker never woke for the deferred child");
    assert_eq!(output_reads(&f, "healthy"), 1);
}

#[tokio::test]
async fn child_capture_worker_keeps_a_retry_deadline_across_a_failed_stop() {
    use std::sync::atomic::Ordering::Relaxed;
    let f = Fixture::persistent();
    let sup = f.start().await;
    install_capture_roster(&sup);
    // A resting child whose read was rejected: retry due in 2 s, no events.
    f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection());
    assert!(f.runtime.capture_children(&f.thread, &sup).await.is_err());
    let stop = f.agent.gate(OpKind::Stop);
    f.agent.inner.queue_result(OpKind::Stop, Err(p::AgentError::Transport { message: "stop refused".into() }));
    f.runtime.stop(&f.thread).await.unwrap();
    notified(&stop.entered).await;
    // Stop holds capture paused past the retry deadline.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    for _ in 0..100 { tokio::task::yield_now().await; }
    let paused_at = sup.child_worker_iterations.load(Relaxed);
    for _ in 0..10_000 { tokio::task::yield_now().await; }
    assert_eq!(sup.child_worker_iterations.load(Relaxed), paused_at, "worker spins while Stop owns capture");
    assert_eq!(output_reads(&f, "child"), 1);
    assert!(sup.child_rejections.lock().wake().is_some(), "the pending retry wake was consumed");
    // Stop fails: capture resumes and retries with no roster event.
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Recovered", None)));
    stop.release.add_permits(1);
    let mut retried = false;
    for _ in 0..100_000 {
        if output_reads(&f, "child") == 2 { retried = true; break; }
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
    assert!(retried, "capture never resumed after the failed Stop");
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Live);
}

/// A cancelled capture worker starts no further pass, even when its retry wake
/// fires in the same poll as the cancellation. `select!` starts at a random
/// branch, so the worker used to let the wake win most of the time and then
/// often kept polling the pass instead of the cancellation; 16 rounds catch it.
#[tokio::test]
async fn cancelled_child_capture_worker_starts_no_pass_when_its_wake_fires_too() {
    for _ in 0..16 {
        let f = Fixture::persistent();
        let sup = f.start().await;
        tokio::time::pause();
        // A resting child whose read was rejected: the worker plans a retry in 2 s.
        install_capture_roster(&sup);
        f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection());
        assert!(f.runtime.capture_children(&f.thread, &sup).await.is_err());
        for _ in 0..100 { tokio::task::yield_now().await; }
        // `advance` fires the retry wake and resumes this test before the woken
        // worker runs; cancelling now leaves both ready for its next poll.
        tokio::time::advance(Duration::from_secs(3)).await;
        let reads = output_count(&f);
        sup.child_cancel.cancel();
        for _ in 0..100 { tokio::task::yield_now().await; }
        // A pass the worker started anyway holds the pass lock until it ends or is dropped.
        drop(sup.child_capture.lock().await);
        tokio::time::resume();
        assert_eq!(output_count(&f), reads, "a cancelled worker started another pass");
    }
}

#[tokio::test]
async fn child_capture_overflow_cooldown_survives_an_interrupted_pass() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // Hold the clock: on a loaded host the 1024-read first pass can outlast
    // the 2 s rejection backoff, and the next passes would read the expired
    // children again, taking the replies scripted for "x" and its sibling.
    tokio::time::pause();
    sup.child_cancel.cancel();
    rejected_roster(&sup, &[]);
    for _ in 0..child_history::REJECTIONS_LIMIT { f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection()); }
    assert!(f.runtime.capture_children(&f.thread, &sup).await.is_err());
    // "x" overflows the tracked map; the sibling read after it never returns.
    rejected_roster(&sup, &["x", "sibling"]);
    f.agent.inner.queue_result(OpKind::AgentsOutput, ambiguous_rejection());
    let overflowed = f.agent.gate(OpKind::AgentsOutput);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let capture_sup = sup.clone();
    let capture = tokio::spawn(async move { runtime.capture_children(&thread, &capture_sup).await });
    notified(&overflowed.entered).await;
    let blocked = f.agent.gate(OpKind::AgentsOutput);
    overflowed.release.add_permits(1);
    notified(&blocked.entered).await;
    capture.abort();
    assert!(capture.await.unwrap_err().is_cancelled());
    let reads = output_count(&f);
    assert_eq!(output_reads(&f, "x"), 1);
    // The cooldown was committed by the overflow rejection itself.
    for _ in 0..3 { f.runtime.capture_children(&f.thread, &sup).await.unwrap(); }
    assert_eq!(output_count(&f), reads);
    assert_eq!(output_reads(&f, "sibling"), 0);
}

#[tokio::test]
async fn child_capture_skips_resting_children_until_their_row_changes() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    install_capture_roster(&sup);
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Report", None)));
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(output_reads(&f, "child"), 1);
    // A changed row is read again; an unchanged newest page is not resaved.
    sup.state.lock().live.agent_controls.as_mut().unwrap().agents[0].tokens = 1;
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Report", None)));
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(output_reads(&f, "child"), 2);
    assert_eq!(f.live.lock().iter().filter(|event| matches!(event, ui::LiveEvent::ChildHistoryChanged { .. })).count(), 1);
    // An active child is polled on every pass.
    sup.state.lock().live.agent_controls.as_mut().unwrap().agents[0].status = "running".into();
    for _ in 0..2 {
        f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Report", None)));
        f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    }
    assert_eq!(output_reads(&f, "child"), 4);
}

/// Registers scripted children (id, active, transcript lines) and returns their roster.
fn scripted_children(f: &Fixture, children: &[(&str, bool, usize)]) -> p::AgentsListResult {
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(false) else { unreachable!() };
    let template = controls.agents.remove(0);
    for &(id, active, lines) in children {
        f.agent.transcripts.lock().insert(id.into(), (0..lines).map(|line| format!("{id} line {line}")).collect());
        let mut row = p::SubagentInfo { id: id.into(), ..template.clone() };
        if active {
            row.status = "running".into();
            row.state = p::ChildState::Running;
            row.streaming = true;
        }
        controls.agents.push(row);
    }
    controls
}

fn roster_event(controls: p::AgentsListResult) -> AgentEvent {
    AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls } }
}

fn scripted_reads(f: &Fixture, id: &str) -> Vec<(Option<u64>, tokio::time::Instant)> {
    f.agent.scripted_reads.lock().iter().filter(|(child, ..)| child == id).map(|(_, offset, at)| (*offset, *at)).collect()
}

fn child_changes(f: &Fixture, id: &str) -> usize {
    f.live.lock().iter().filter(|event| matches!(event, ui::LiveEvent::ChildHistoryChanged { agent_id, .. } if agent_id == id)).count()
}

fn child_notices(f: &Fixture) -> Vec<(ui::NoticeLevel, String)> {
    f.live.lock().iter().filter_map(|event| match event {
        ui::LiveEvent::Notice { level, message, .. } => Some((*level, message.clone())), _ => None,
    }).collect()
}

/// Waits on the paused clock, which auto-advances to the next timer whenever
/// the worker and the scripted bridge are idle.
async fn until_paused(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while !done() {
        if tokio::time::Instant::now() >= deadline { return false; }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

#[tokio::test]
async fn child_capture_worker_keeps_progress_when_children_outlast_one_pass() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // 40 finished children of two native pages each at 150 ms per read: 12 s
    // of reads, past the 10 s deadline that used to drop and report the pass.
    let ids: Vec<String> = (0..40).map(|index| format!("c{index}")).collect();
    let mut children: Vec<(&str, bool, usize)> = ids.iter().map(|id| (id.as_str(), false, 600)).collect();
    children.push(("live", true, 10));
    let roster = scripted_children(&f, &children);
    *f.agent.read_cost.lock() = Duration::from_millis(150);
    tokio::time::pause();
    f.event(&sup, roster_event(roster));
    let captured = until_paused(Duration::from_secs(120), || children.iter().all(|(id, ..)| child_changes(&f, id) == 1)).await;
    tokio::time::resume();
    assert!(captured, "children were not all captured");
    assert!(child_notices(&f).is_empty(), "{:?}", child_notices(&f));
    // Each child was committed once and never redone by a later pass.
    for id in &ids {
        assert_eq!(scripted_reads(&f, id).iter().map(|(offset, _)| *offset).collect::<Vec<_>>(), [None, Some(100)], "{id}");
    }
    // Passes are bounded: the active child is read first in every pass, so
    // its reads stay one budget (plus the child in progress) apart.
    let drained = ids.iter().filter_map(|id| scripted_reads(&f, id).last().map(|(_, at)| *at)).max().unwrap();
    let live: Vec<_> = scripted_reads(&f, "live").into_iter().map(|(_, at)| at).filter(|at| *at <= drained).collect();
    assert!(live.len() >= 4, "{} passes", live.len());
    for pair in live.windows(2) {
        assert!(pair[1] - pair[0] <= child_history::PASS_BUDGET + Duration::from_millis(600), "{:?}", pair[1] - pair[0]);
    }
}

#[tokio::test]
async fn child_capture_worker_backs_off_a_stuck_child_alone_and_names_it() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    let roster = scripted_children(&f, &[("stuck", false, 3), ("a", false, 3), ("b", false, 3)]);
    f.agent.stalled.lock().insert("stuck".into());
    tokio::time::pause();
    f.event(&sup, roster_event(roster.clone()));
    // Siblings are captured once the stuck read times out, without a warning.
    assert!(until_paused(Duration::from_secs(60), || ["a", "b"].iter().all(|id| child_changes(&f, id) == 1)).await);
    assert_eq!(sup.child_rejections.lock().timeouts("stuck"), 1);
    assert!(child_notices(&f).is_empty(), "{:?}", child_notices(&f));
    // Neither its own row change nor a sibling's event bypasses its backoff.
    let mut changed = roster;
    changed.agents[0].tokens += 1;
    changed.agents[1].tokens += 1;
    f.event(&sup, roster_event(changed));
    assert!(until_paused(Duration::from_secs(1), || scripted_reads(&f, "a").len() == 2).await);
    assert_eq!(scripted_reads(&f, "stuck").len(), 1);
    // Its third consecutive timeout warns once, naming the child.
    assert!(until_paused(Duration::from_secs(120), || !child_notices(&f).is_empty()).await);
    let reads = scripted_reads(&f, "stuck");
    assert_eq!(reads.len(), child_history::TIMEOUTS_REPORTED_AFTER as usize);
    // Each retry waits out the timed-out read, then its doubling backoff.
    for (pair, backoff) in reads.windows(2).zip([2, 4]) {
        let (gap, expected) = (pair[1].1 - pair[0].1, child_history::CHILD_READ_TIMEOUT + Duration::from_secs(backoff));
        assert!(gap >= expected && gap < expected + Duration::from_millis(100), "{gap:?}");
    }
    let notices = child_notices(&f);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, ui::NoticeLevel::Warning);
    assert!(notices[0].1.contains("Reading child \"stuck\" keeps timing out"), "{}", notices[0].1);
    assert!(!notices[0].1.contains("capture timed out"));
    // Later timeouts stay quiet, and the siblings are not read again for it.
    let quiet = until_paused(Duration::from_secs(120), || sup.child_rejections.lock().timeouts("stuck") == child_history::TIMEOUTS_REPORTED_AFTER + 1).await;
    tokio::time::resume();
    assert!(quiet);
    assert_eq!(child_notices(&f).len(), 1);
    assert_eq!(scripted_reads(&f, "a").len(), 2);
    assert_eq!(scripted_reads(&f, "b").len(), 1);
}

/// #167: a bridge read that fails in transport (OMP too busy to answer) is
/// retried after the child's own backoff like a timeout, never reported on
/// the first miss; a failure that persists warns once under the worker's
/// notice source, and the next clean pass retracts that warning.
#[tokio::test]
async fn child_capture_worker_retries_transport_failures_quietly_and_retracts_their_warning() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    let busy = || Err(p::AgentError::Transport { message: "Bridge request timed out; delivery may have occurred".into() });
    let sourced = |f: &Fixture| f.live.lock().iter().filter_map(|event| match event {
        ui::LiveEvent::Notice { level, message, source } => Some((*level, message.clone(), source.clone())), _ => None,
    }).collect::<Vec<_>>();
    tokio::time::pause();
    // One miss, then success: no notice at all.
    f.agent.inner.queue_result(OpKind::AgentsOutput, busy());
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("First", None)));
    f.event(&sup, controls(false));
    assert!(until_paused(Duration::from_secs(30), || child_changes(&f, "child") == 1).await);
    assert_eq!(output_reads(&f, "child"), 2);
    assert!(sourced(&f).is_empty(), "{:?}", sourced(&f));
    // A failure that persists is reported once, then retracted on recovery.
    for _ in 0..child_history::TIMEOUTS_REPORTED_AFTER { f.agent.inner.queue_result(OpKind::AgentsOutput, busy()); }
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Second", None)));
    set_child_tokens(&sup, 1);
    sup.children_changed.notify_one();
    // The save announces the history before the worker retracts its warning.
    let recovered = until_paused(Duration::from_secs(60), || child_changes(&f, "child") == 2 && sourced(&f).len() == 2).await;
    tokio::time::resume();
    assert!(recovered);
    assert_eq!(output_reads(&f, "child"), 2 + child_history::TIMEOUTS_REPORTED_AFTER as usize + 1);
    let source = Some(child_history::NOTICE_SOURCE.to_owned());
    let notices = sourced(&f);
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!((notices[0].0, &notices[0].2), (ui::NoticeLevel::Warning, &source));
    assert!(notices[0].1.contains("Reading child \"child\" keeps failing: Bridge request timed out"), "{}", notices[0].1);
    assert_eq!((notices[1].1.as_str(), &notices[1].2), ("", &source));
}

/// Captures 32 finished two-page children, restarts OMP (forgetting in-memory
/// observations as `synchronize` does), and captures again after one child
/// grew and one had an older line rewritten with its newest page and line
/// count unchanged.
async fn first_pass_after_restart(revisions: bool) {
    let f = Fixture::persistent();
    let sup = f.start().await;
    *f.agent.revisions.lock() = revisions;
    let ids: Vec<String> = (0..30).map(|index| format!("c{index}")).collect();
    let mut children: Vec<(&str, bool, usize)> = ids.iter().map(|id| (id.as_str(), false, 600)).collect();
    children.extend([("grown", false, 600), ("rewritten", false, 600)]);
    let roster = scripted_children(&f, &children);
    *f.agent.read_cost.lock() = Duration::from_millis(100);
    tokio::time::pause();
    f.event(&sup, roster_event(roster));
    assert!(until_paused(Duration::from_secs(120), || children.iter().all(|(id, ..)| child_changes(&f, id) == 1)).await);
    let binding = sup.state.lock().binding.clone().unwrap();
    let stored = |id: &str, offset| f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, id, offset, 500).unwrap().unwrap();
    let newest_before = stored("rewritten", None);
    sup.child_latest.lock().clear();
    sup.child_partial.lock().clear();
    sup.child_rejections.lock().clear();
    f.agent.transcripts.lock().insert("grown".into(), (0..650).map(|line| format!("grown line {line}")).collect());
    f.agent.transcripts.lock().get_mut("rewritten").unwrap()[5] = "rewritten line 5, retried".into();
    f.agent.scripted_reads.lock().clear();
    f.live.lock().clear();
    sup.children_changed.notify_one();
    // With revisions an unchanged child costs its newest page; without, a full read.
    let unchanged: &[Option<u64>] = if revisions { &[None] } else { &[None, Some(100)] };
    let verified = until_paused(Duration::from_secs(120), || ids.iter().all(|id| scripted_reads(&f, id).len() == unchanged.len())
        && child_changes(&f, "grown") == 1 && child_changes(&f, "rewritten") == 1).await;
    // Nothing more is read once every child was verified.
    tokio::time::sleep(Duration::from_secs(30)).await;
    tokio::time::resume();
    assert!(verified);
    for id in &ids {
        assert_eq!(scripted_reads(&f, id).iter().map(|(offset, _)| *offset).collect::<Vec<_>>(), unchanged, "{id}");
    }
    assert_eq!(scripted_reads(&f, "grown").iter().map(|(offset, _)| *offset).collect::<Vec<_>>(), [None, Some(150)]);
    assert_eq!(scripted_reads(&f, "rewritten").iter().map(|(offset, _)| *offset).collect::<Vec<_>>(), [None, Some(100)]);
    // Identical histories write and signal nothing; only the two changes do.
    assert_eq!(f.live.lock().iter().filter(|event| matches!(event, ui::LiveEvent::ChildHistoryChanged { .. })).count(), 2);
    assert!(child_notices(&f).is_empty(), "{:?}", child_notices(&f));
    assert_eq!(stored("grown", None).next_offset, Some(150));
    assert_eq!(stored("rewritten", None), newest_before);
    assert!(stored("rewritten", Some(100)).text.contains("rewritten line 5, retried"));
}

#[tokio::test]
async fn child_capture_first_pass_after_restart_skips_children_with_an_equal_revision() {
    first_pass_after_restart(true).await;
}

#[tokio::test]
async fn child_capture_first_pass_after_restart_reads_children_whole_without_revisions() {
    first_pass_after_restart(false).await;
}

/// Every stored line of a child, oldest first.
fn stored_lines(f: &Fixture, sup: &Supervisor, id: &str) -> Vec<String> {
    let binding = sup.state.lock().binding.clone().unwrap();
    let mut pages = Vec::new();
    let mut offset = None;
    loop {
        let page = f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, id, offset, 500).unwrap().unwrap();
        offset = page.next_offset;
        pages.push(page.text);
        if offset.is_none() { break; }
    }
    pages.iter().rev().flat_map(|text| text.split('\n').map(str::to_owned)).collect()
}

#[tokio::test]
async fn child_capture_restarts_a_paused_child_whose_transcript_changed() {
    for truncate in [false, true] {
        let f = Fixture::persistent();
        let sup = f.start().await;
        // The scripted adapter has no retained snapshots, so the
        // resumed page comes from the changed transcript.
        *f.agent.frozen.lock() = false;
        let roster = scripted_children(&f, &[("big", false, 10_000), ("live", true, 10)]);
        *f.agent.read_cost.lock() = Duration::from_millis(300);
        tokio::time::pause();
        f.event(&sup, roster_event(roster));
        assert!(until_paused(Duration::from_secs(60), || !sup.child_partial.lock().is_empty()).await, "{truncate}");
        // Change content already read while every older cursor stays valid:
        // without a revision check the paused pages would be mixed in.
        {
            let mut transcripts = f.agent.transcripts.lock();
            let lines = transcripts.get_mut("big").unwrap();
            if truncate { lines.truncate(9_990); } else { *lines.last_mut().unwrap() = "big line 9999, retried".into(); }
        }
        let expected = f.agent.transcripts.lock()["big"].clone();
        let captured = until_paused(Duration::from_secs(60), || child_changes(&f, "big") == 1).await;
        tokio::time::resume();
        assert!(captured, "{truncate}");
        assert_eq!(stored_lines(&f, &sup, "big"), expected, "{truncate}");
        // The resumed paging started over from the newest page.
        let starts = scripted_reads(&f, "big").iter().filter(|(offset, _)| offset.is_none()).count();
        assert_eq!(starts, 2, "{truncate}");
        assert!(child_notices(&f).is_empty(), "{:?}", child_notices(&f));
    }
}

#[tokio::test]
async fn child_capture_restarts_a_paused_active_child_that_came_to_rest() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // Direct budgeted passes only, so the row change lands between passes.
    sup.child_cancel.cancel();
    let roster = scripted_children(&f, &[("long", true, 10_000), ("other", true, 10)]);
    sup.state.lock().live.agent_controls = Some(roster);
    *f.agent.read_cost.lock() = Duration::from_millis(300);
    tokio::time::pause();
    let mut more = false;
    f.runtime.capture_pass(&f.thread, &sup, Some(child_history::PASS_BUDGET), &mut more).await.unwrap();
    assert!(sup.child_partial.lock().contains_key("long"));
    // The child writes its final output and comes to rest. The bridge still
    // retains the paused revision, so resuming would commit the transcript
    // without that output under the resting row, and it would never be read again.
    f.agent.transcripts.lock().get_mut("long").unwrap().extend((10_000..10_020).map(|line| format!("long line {line}")));
    {
        let mut state = sup.state.lock();
        let row = state.live.agent_controls.as_mut().unwrap().agents.iter_mut().find(|row| row.id == "long").unwrap();
        row.status = "completed".into();
        row.state = p::ChildState::Idle;
        row.streaming = false;
    }
    let expected = f.agent.transcripts.lock()["long"].clone();
    for _ in 0..40 {
        if child_changes(&f, "long") == 1 && sup.child_partial.lock().is_empty() { break; }
        f.runtime.capture_pass(&f.thread, &sup, Some(child_history::PASS_BUDGET), &mut more).await.unwrap();
    }
    tokio::time::resume();
    assert_eq!(child_changes(&f, "long"), 1);
    assert!(sup.child_partial.lock().is_empty());
    assert_eq!(stored_lines(&f, &sup, "long"), expected);
    // It started over once from the newest page, then its resting paging
    // resumed at the unchanged row across the remaining passes.
    assert_eq!(attempt_starts(&f, "long").len(), 2);
    assert!(child_notices(&f).is_empty(), "{:?}", child_notices(&f));
}

#[tokio::test]
async fn child_capture_reads_an_older_only_rewrite_after_a_row_change() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    sup.child_cancel.cancel();
    let roster = scripted_children(&f, &[("child", false, 600)]);
    sup.state.lock().live.subagents = roster.agents.clone();
    sup.state.lock().live.agent_controls = Some(roster);
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(scripted_reads(&f, "child").len(), 2);
    // Rewrite an older line only (newest page and line count unchanged) and change the row.
    f.agent.transcripts.lock().get_mut("child").unwrap()[5] = "child line 5, retried".into();
    set_child_tokens(&sup, 1);
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(scripted_reads(&f, "child").len(), 4);
    assert_eq!(child_changes(&f, "child"), 2);
    assert_eq!(stored_lines(&f, &sup, "child")[5], "child line 5, retried");
    // A row change with an unchanged transcript costs only the newest page.
    set_child_tokens(&sup, 2);
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(scripted_reads(&f, "child").len(), 5);
    assert_eq!(child_changes(&f, "child"), 2);
}

#[tokio::test]
async fn child_capture_without_revisions_never_pauses_or_skips_a_child() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    *f.agent.revisions.lock() = false;
    // An unchanged transcript is still read whole after a row change.
    sup.child_cancel.cancel();
    let roster = scripted_children(&f, &[("child", false, 600)]);
    sup.state.lock().live.subagents = roster.agents.clone();
    sup.state.lock().live.agent_controls = Some(roster);
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    set_child_tokens(&sup, 1);
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(scripted_reads(&f, "child").iter().map(|(offset, _)| *offset).collect::<Vec<_>>(), [None, Some(100), None, Some(100)]);
    assert_eq!(child_changes(&f, "child"), 1);
    // A long child is read in one go: no page can vouch for a later resume.
    let f = Fixture::persistent();
    let sup = f.start().await;
    *f.agent.revisions.lock() = false;
    let roster = scripted_children(&f, &[("big", false, 10_000), ("live", true, 10)]);
    *f.agent.read_cost.lock() = Duration::from_millis(300);
    tokio::time::pause();
    f.event(&sup, roster_event(roster));
    let captured = until_paused(Duration::from_secs(60), || child_changes(&f, "big") == 1).await;
    tokio::time::resume();
    assert!(captured);
    let big = scripted_reads(&f, "big");
    let expected: Vec<Option<u64>> = std::iter::once(None).chain((1..20).rev().map(|page| Some(page * 500))).collect();
    assert_eq!(big.iter().map(|(offset, _)| *offset).collect::<Vec<_>>(), expected);
    let (first, last) = (big[0].1, big[big.len() - 1].1);
    assert!(scripted_reads(&f, "live").iter().all(|(_, at)| *at < first || *at > last), "the child's paging was interleaved with another pass");
    assert!(sup.child_partial.lock().is_empty());
    assert_eq!(stored_lines(&f, &sup, "big").len(), 10_000);
}

#[tokio::test]
async fn child_capture_publishes_no_observation_after_ownership_changes_during_a_save() {
    for switch_binding in [false, true] {
        let f = Fixture::persistent();
        let sup = f.start().await;
        sup.child_cancel.cancel();
        install_capture_roster(&sup);
        f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Report", None)));
        let read = f.agent.gate(OpKind::AgentsOutput);
        let runtime = f.runtime.clone();
        let thread = f.thread.clone();
        let capture_sup = sup.clone();
        let capture = tokio::spawn(async move { runtime.capture_children(&thread, &capture_sup).await });
        notified(&read.entered).await;
        // Another writer holds the database, so the save waits in the blocking pool.
        let writer = rusqlite::Connection::open(f._dir.path().join("attachments.db")).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        read.release.add_permits(1);
        notified(&read.returned).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        // A launch (new generation) or a binding switch takes over and clears
        // the in-memory caches, as `synchronize` and session switches do.
        {
            let mut state = sup.state.lock();
            if switch_binding { state.binding = Some(BindingId::new("another-binding")); } else { state.generation += 1; }
        }
        sup.child_latest.lock().clear();
        sup.child_rejections.lock().clear();
        writer.execute_batch("COMMIT").unwrap();
        capture.await.unwrap().unwrap();
        assert!(sup.child_latest.lock().is_empty(), "{switch_binding}");
        // The snapshot itself was committed and announced for its own binding.
        assert_eq!(child_changes(&f, "child"), 1, "{switch_binding}");
    }
}

#[tokio::test]
async fn child_capture_worker_pauses_a_long_active_child_so_other_active_children_refresh() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // A 20-page active child at 300 ms per read, listed before another active child.
    let roster = scripted_children(&f, &[("long", true, 10_000), ("other", true, 10)]);
    *f.agent.read_cost.lock() = Duration::from_millis(300);
    tokio::time::pause();
    f.event(&sup, roster_event(roster));
    let captured = until_paused(Duration::from_secs(60), || child_changes(&f, "long") == 1).await;
    tokio::time::resume();
    assert!(captured, "the long active child was never completed");
    // Paused and resumed at its cursor: every page read once, in order.
    let expected: Vec<Option<u64>> = std::iter::once(None).chain((1..20).rev().map(|page| Some(page * 500))).collect();
    let long = scripted_reads(&f, "long");
    assert_eq!(long.iter().map(|(offset, _)| *offset).collect::<Vec<_>>(), expected);
    // The other active child was read in every pass meanwhile.
    let (first, last) = (long[0].1, long[long.len() - 1].1);
    let other: Vec<_> = scripted_reads(&f, "other").into_iter().map(|(_, at)| at).filter(|at| *at >= first && *at <= last).collect();
    assert!(other.len() >= 2, "{} refreshes", other.len());
    for pair in other.windows(2) {
        assert!(pair[1] - pair[0] <= child_history::PASS_BUDGET + Duration::from_millis(900), "{:?}", pair[1] - pair[0]);
    }
    assert!(other[0] - first <= child_history::PASS_BUDGET + Duration::from_millis(900));
    assert!(child_notices(&f).is_empty(), "{:?}", child_notices(&f));
}

/// Newest-page reads of a child: one per capture attempt.
fn attempt_starts(f: &Fixture, id: &str) -> Vec<tokio::time::Instant> {
    scripted_reads(f, id).into_iter().filter(|(offset, _)| offset.is_none()).map(|(_, at)| at).collect()
}

#[tokio::test]
async fn child_capture_completes_a_streaming_child_with_frozen_reads() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // Four pages of an active child that gains a line after every read, next to another active child.
    let roster = scripted_children(&f, &[("stream", true, 2_000), ("other", true, 10)]);
    f.agent.streaming.lock().insert("stream".into());
    *f.agent.read_cost.lock() = Duration::from_millis(100);
    tokio::time::pause();
    f.event(&sup, roster_event(roster));
    let captured = until_paused(Duration::from_secs(30), || child_changes(&f, "stream") >= 1).await;
    tokio::time::resume();
    assert!(captured, "a streaming child never completed a snapshot");
    // The first attempt completed from the newest page's retained transcript:
    // the stored history is a consistent prefix of what the child has now,
    // read in a single attempt (one newest page, every older page frozen).
    assert_eq!(attempt_starts(&f, "stream").len(), 1);
    let stored = stored_lines(&f, &sup, "stream");
    let current = f.agent.transcripts.lock()["stream"].clone();
    assert!(stored.len() >= 2_000 && current.starts_with(&stored), "{} of {}", stored.len(), current.len());
    assert!(child_notices(&f).is_empty(), "{:?}", child_notices(&f));
}

#[tokio::test]
async fn child_capture_paces_invalidated_reads_of_a_streaming_child() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // An adapter without snapshots: every older page of a
    // streaming child comes from a newer transcript, so each attempt is invalidated.
    *f.agent.frozen.lock() = false;
    let roster = scripted_children(&f, &[("stream", true, 2_000), ("other", true, 10)]);
    f.agent.streaming.lock().insert("stream".into());
    *f.agent.read_cost.lock() = Duration::from_millis(100);
    tokio::time::pause();
    f.event(&sup, roster_event(roster));
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(child_changes(&f, "stream"), 0);
    // Attempts (an initial read plus at most two immediate restarts) are
    // separated by at least the active-poll interval, never a tight loop.
    let starts = attempt_starts(&f, "stream");
    let mut attempts = vec![starts[0]];
    for pair in starts.windows(2) {
        if pair[1] - pair[0] > Duration::from_secs(1) { attempts.push(pair[1]); }
    }
    assert!(starts.len() <= attempts.len() * 3, "{} reads in {} attempts", starts.len(), attempts.len());
    assert!(attempts.len() >= 4 && attempts.len() <= 11, "{} attempts in 20 s", attempts.len());
    for pair in attempts.windows(2) {
        assert!(pair[1] - pair[0] >= child_history::PASS_BUDGET, "{:?}", pair[1] - pair[0]);
    }
    // The sibling stays responsive, and the invalidated child is not reported.
    let other: Vec<_> = scripted_reads(&f, "other").into_iter().map(|(_, at)| at).collect();
    assert!(other.len() >= 8, "{} sibling reads", other.len());
    for pair in other.windows(2) {
        assert!(pair[1] - pair[0] <= child_history::PASS_BUDGET + Duration::from_millis(1500), "{:?}", pair[1] - pair[0]);
    }
    assert!(child_notices(&f).is_empty(), "{:?}", child_notices(&f));
    // Once the child goes quiet, the next paced attempt captures it.
    f.agent.streaming.lock().clear();
    let recovered = until_paused(Duration::from_secs(10), || child_changes(&f, "stream") == 1).await;
    tokio::time::resume();
    assert!(recovered, "the quiet child was never captured");
    assert_eq!(stored_lines(&f, &sup, "stream"), f.agent.transcripts.lock()["stream"].clone());
}

#[tokio::test]
async fn child_capture_prunes_paused_children_removed_from_the_roster() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    *f.agent.read_cost.lock() = Duration::from_millis(300);
    tokio::time::pause();
    // The active child is read first in every pass, so each paused paging
    // stays visible for that read.
    for round in 0..3 {
        let id = format!("big{round}");
        f.event(&sup, roster_event(scripted_children(&f, &[(id.as_str(), false, 10_000), ("live", true, 10)])));
        assert!(until_paused(Duration::from_secs(60), || sup.child_partial.lock().contains_key(&id)).await, "{id} never paused");
        // The roster drops it: its paused pages go too, not only when it is next read.
        let small = format!("small{round}");
        f.event(&sup, roster_event(scripted_children(&f, &[(small.as_str(), false, 3), ("live", true, 10)])));
        assert!(until_paused(Duration::from_secs(60), || sup.child_partial.lock().is_empty()).await, "{id} retained");
    }
    // An empty roster prunes as well.
    f.event(&sup, roster_event(scripted_children(&f, &[("big", false, 10_000), ("live", true, 10)])));
    assert!(until_paused(Duration::from_secs(60), || sup.child_partial.lock().contains_key("big")).await);
    f.event(&sup, roster_event(scripted_children(&f, &[])));
    assert!(until_paused(Duration::from_secs(60), || sup.child_partial.lock().is_empty()).await);
    // Deleting the thread discards paused pages with the rest of its capture state.
    f.event(&sup, roster_event(scripted_children(&f, &[("big", false, 10_000), ("live", true, 10)])));
    assert!(until_paused(Duration::from_secs(60), || sup.child_partial.lock().contains_key("big")).await);
    tokio::time::resume();
    f.runtime.delete_thread(&f.thread).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !sup.child_partial.lock().is_empty() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
}

#[tokio::test]
async fn child_capture_worker_pauses_a_long_resting_transcript_at_page_boundaries() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    // One finished child of 20 pages at 300 ms per read: 6 s of history,
    // three times the pass budget, next to an active child.
    let roster = scripted_children(&f, &[("big", false, 10_000), ("live", true, 10)]);
    *f.agent.read_cost.lock() = Duration::from_millis(300);
    tokio::time::pause();
    f.event(&sup, roster_event(roster));
    let captured = until_paused(Duration::from_secs(60), || child_changes(&f, "big") == 1).await;
    tokio::time::resume();
    assert!(captured, "the long child was never completed");
    // Every page was read once, in order: later passes resumed at the cursor.
    let expected: Vec<Option<u64>> = std::iter::once(None).chain((1..20).rev().map(|page| Some(page * 500))).collect();
    assert_eq!(scripted_reads(&f, "big").iter().map(|(offset, _)| *offset).collect::<Vec<_>>(), expected);
    let binding = sup.state.lock().binding.clone().unwrap();
    let saved = f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "big", Some(1), 1).unwrap().unwrap();
    assert_eq!(saved.text, "big line 0");
    assert!(sup.child_partial.lock().is_empty());
    // The active child was refreshed throughout, one budget plus the page
    // in progress apart, over several passes.
    let done = scripted_reads(&f, "big").last().unwrap().1;
    let live: Vec<_> = scripted_reads(&f, "live").into_iter().map(|(_, at)| at).filter(|at| *at <= done).collect();
    assert!(live.len() >= 3, "{} passes", live.len());
    for pair in live.windows(2) {
        assert!(pair[1] - pair[0] <= child_history::PASS_BUDGET + Duration::from_millis(600), "{:?}", pair[1] - pair[0]);
    }
    assert!(child_notices(&f).is_empty(), "{:?}", child_notices(&f));
}

#[tokio::test]
async fn child_capture_cancelled_during_persistence_still_commits_and_signals() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    sup.child_cancel.cancel();
    install_capture_roster(&sup);
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Final report", None)));
    let read = f.agent.gate(OpKind::AgentsOutput);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let capture_sup = sup.clone();
    let capture = tokio::spawn(async move { runtime.capture_children(&thread, &capture_sup).await });
    notified(&read.entered).await;
    // Another writer holds the database, so the save job waits in the blocking pool.
    let writer = rusqlite::Connection::open(f._dir.path().join("attachments.db")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    read.release.add_permits(1);
    notified(&read.returned).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    capture.abort();
    assert!(capture.await.unwrap_err().is_cancelled());
    assert_eq!(child_changes(&f, "child"), 0);
    writer.execute_batch("COMMIT").unwrap();
    // The detached job still commits the snapshot and announces it.
    tokio::time::timeout(Duration::from_secs(5), async {
        while child_changes(&f, "child") == 0 { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    let binding = sup.state.lock().binding.clone().unwrap();
    assert_eq!(f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap().unwrap().text, "Final report");
    // Not observed by the cancelled pass: the next one verifies it again, quietly.
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Final report", None)));
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    assert_eq!(child_changes(&f, "child"), 1);
}

#[tokio::test]
async fn child_capture_restarts_snapshot_when_transcript_is_rewritten_between_pages() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    install_capture_roster(&sup);
    for reply in [
        Ok(child_page("Line 4\nLine 5", Some(3))),
        // A retried stream shrank the transcript to two lines before the
        // older page was read: it ends at line 2, not the requested line 3.
        Ok(child_page("Line 1\nLine 2", None)),
        Ok(child_page("Line 3 retried", Some(2))),
        Ok(child_page("Line 1\nLine 2", None)),
    ] {
        f.agent.inner.queue_result(OpKind::AgentsOutput, reply);
    }
    f.runtime.capture_children(&f.thread, &sup).await.unwrap();
    let binding = sup.state.lock().binding.clone().unwrap();
    let saved = f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap().unwrap();
    assert_eq!(saved.text, "Line 1\nLine 2\nLine 3 retried");
    let offsets: Vec<_> = f.agent.inner.received().iter().filter_map(|operation| match operation {
        Operation::AgentsOutput { offset, .. } => Some(*offset), _ => None,
    }).collect();
    assert_eq!(offsets, [None, Some(3), None, Some(2)]);
}

#[tokio::test]
async fn child_capture_reports_persistent_rewrites_as_read_failures() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    install_capture_roster(&sup);
    let binding = sup.state.lock().binding.clone().unwrap();
    let OperationResult::AgentsOutput { output: old, .. } = child_page("Previously saved", None) else { unreachable!() };
    f.runtime.core.save_child_history(&ThreadId::new(&f.thread), &binding, "child", std::slice::from_ref(&old), None).unwrap();
    for _ in 0..3 {
        f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Newest", Some(3))));
        f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Only line", None)));
    }
    assert!(matches!(f.runtime.capture_children(&f.thread, &sup).await,
        Err(Failure::Other { code: "child_history.rewritten", .. })));
    assert_eq!(output_reads(&f, "child"), 6);
    assert_eq!(f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap(), Some(old));
}

#[tokio::test]
async fn stop_keeps_background_child_capture_preempted_until_the_process_exits() {
    let f = Fixture::new();
    let sup = f.start().await;
    install_capture_roster(&sup);
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Final", None)));
    let stop = f.agent.gate(OpKind::Stop);
    f.runtime.stop(&f.thread).await.unwrap();
    notified(&stop.entered).await;
    // The final read is done and OMP is closing its input: a background
    // capture now would fail against the closed process.
    assert!(sup.capture_preempt.lock().is_cancelled());
    stop.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited);
    assert!(!sup.capture_preempt.lock().is_cancelled());
    assert_eq!(f.runtime.agents_output(&f.thread, "child".into(), None, None).await.unwrap().text, "Final");
    assert!(!f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { .. })));
}

#[tokio::test]
async fn child_capture_abandons_retry_when_parent_generation_changes() {
    let f = Fixture::new();
    let sup = f.start().await;
    install_capture_roster(&sup);
    let read = f.agent.gate(OpKind::AgentsOutput);
    f.agent.inner.queue_result(OpKind::AgentsOutput, Err(stale_child_read()));
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let capture_sup = sup.clone();
    let capture = tokio::spawn(async move { runtime.capture_children(&thread, &capture_sup).await });
    notified(&read.entered).await;
    sup.state.lock().generation += 1;
    read.release.add_permits(1);
    capture.await.unwrap().unwrap();
    assert_eq!(f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::AgentsOutput { .. })).count(), 1);
    assert!(sup.child_latest.lock().is_empty());
}

async fn wait_for_child_notice(f: &Fixture) -> ui::NoticeLevel {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(level) = f.live.lock().iter().find_map(|event| match event {
                ui::LiveEvent::Notice { level, .. } => Some(*level), _ => None,
            }) { return level; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap()
}

#[tokio::test]
async fn child_capture_worker_recovers_stale_read_without_error_notice() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    f.agent.inner.queue_result(OpKind::AgentsOutput, Err(stale_child_read()));
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Saved after race", None)));
    f.event(&sup, controls(false));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::ChildHistoryChanged { .. })) { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Saved after race", None)));
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    assert_eq!(f.runtime.agents_output(&f.thread, "child".into(), None, None).await.unwrap().text, "Saved after race");
    assert!(!f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { .. })));
}

#[tokio::test]
async fn child_capture_worker_warns_on_read_failure_but_errors_on_storage_failure() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    for _ in 0..3 { f.agent.inner.queue_result(OpKind::AgentsOutput, Err(stale_child_read())); }
    f.event(&sup, controls(false));
    assert_eq!(wait_for_child_notice(&f).await, ui::NoticeLevel::Warning);
    f.live.lock().clear();
    let conn = rusqlite::Connection::open(f._dir.path().join("attachments.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER fail_child_save BEFORE INSERT ON child_histories BEGIN SELECT RAISE(FAIL, 'test storage unavailable'); END;").unwrap();
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Cannot persist", None)));
    sup.children_changed.notify_one();
    assert_eq!(wait_for_child_notice(&f).await, ui::NoticeLevel::Error);
    assert!(sup.child_latest.lock().is_empty());
}

#[tokio::test]
async fn child_capture_worker_keeps_storage_failures_visible_across_children_and_refreshes() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    let conn = rusqlite::Connection::open(f._dir.path().join("attachments.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER fail_child_save BEFORE INSERT ON child_histories BEGIN SELECT RAISE(FAIL, 'test storage unavailable'); END;").unwrap();
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(false) else { unreachable!() };
    let mut sibling = controls.agents[0].clone();
    sibling.id = "sibling".into();
    controls.agents.push(sibling);
    for _ in 0..2 {
        f.agent.inner.queue_result(OpKind::AgentsOutput, Err(p::AgentError::Capability { message: "first child unavailable".into() }));
        f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(OperationResult::AgentsOutput { output: p::AgentOutput {
            agent_id: "sibling".into(), text: "Sibling output".into(), spans: vec![], next_offset: None,
        }, revision: None }));
        f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls: controls.clone() } });
        sup.children_changed.notify_one();
        assert_eq!(wait_for_child_notice(&f).await, ui::NoticeLevel::Error);
        // Simulate notices dropped before a subscriber opened the thread.
        f.live.lock().clear();
    }
    assert!(sup.child_latest.lock().is_empty());
}

#[tokio::test]
async fn child_capture_failure_does_not_block_stop() {
    let f = Fixture::new();
    let sup = f.start().await;
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { controls } } = controls(false) else { unreachable!() };
    sup.state.lock().live.subagents = controls.agents;
    f.agent.inner.queue_result(OpKind::AgentsOutput, Err(p::AgentError::Capability { message: "output unsupported".into() }));
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)));
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited);
    assert!(f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { level: ui::NoticeLevel::Warning, message, .. } if message.contains("final child history"))));
}

#[tokio::test]
async fn final_capture_retains_updated_sibling_when_another_child_is_unavailable() {
    let f = Fixture::new();
    let sup = f.start().await;
    let AgentEvent::Ext { ext: p::ExtEvent::OmpAgentControls { mut controls } } = controls(false) else { unreachable!() };
    let mut sibling = controls.agents[0].clone();
    sibling.id = "sibling".into();
    controls.agents.push(sibling);
    // Install without notifying the background worker: Stop owns the final read.
    sup.state.lock().live.agent_controls = Some(controls.clone());
    sup.state.lock().live.subagents = controls.agents;
    let old = p::AgentOutput { agent_id: "sibling".into(), text: "Earlier".into(), spans: vec![], next_offset: None };
    let binding = sup.state.lock().binding.clone().unwrap();
    f.runtime.core.save_child_history(&ThreadId::new(&f.thread), &binding, "sibling", &[old], None).unwrap();
    let final_output = p::AgentOutput { agent_id: "sibling".into(), text: "Earlier\nFinal report".into(), spans: vec![], next_offset: None };
    f.agent.inner.queue_result(OpKind::AgentsOutput, Err(p::AgentError::Capability { message: "missing first child".into() }));
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(OperationResult::AgentsOutput { output: final_output.clone(), revision: None }));
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    assert_eq!(f.runtime.agents_output(&f.thread, "sibling".into(), None, None).await.unwrap(), final_output);
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited);
}

#[tokio::test]
async fn output_rejects_invalid_page_bounds_before_touching_the_agent() {
    let f = Fixture::new();
    for (id, offset, limit) in [
        ("", None, None),
        ("child", None, Some(0)),
        ("child", None, Some(501)),
        ("child", Some(u64::MAX), None),
    ] {
        assert!(
            f.runtime
                .agents_output(&f.thread, id.into(), offset, limit)
                .await
                .is_err()
        );
    }
    assert!(f.agent.inner.received().is_empty());
}

/// Starts an `agents_output` fallback capture of "child" whose native page
/// read is held at its gate.
async fn held_output_capture(f: &Fixture, sup: &Supervisor) -> (Arc<Gate>, tokio::task::JoinHandle<Result<ui::AgentOutput>>) {
    install_capture_roster(sup);
    let read = f.agent.gate(OpKind::AgentsOutput);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let reading = tokio::spawn(async move { runtime.agents_output(&thread, "child".into(), None, None).await });
    notified(&read.entered).await;
    (read, reading)
}

#[tokio::test]
async fn child_output_capture_leaves_the_action_lock_free() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Captured", None)));
    let (read, reading) = held_output_capture(&f, &sup).await;
    assert!(sup.child_capture.try_lock().is_err(), "the capture is still reading");
    assert!(sup.action.try_lock().is_ok(), "thread actions must not wait behind a child history read");
    read.release.add_permits(1);
    assert_eq!(reading.await.unwrap().unwrap().text, "Captured");
}

#[tokio::test]
async fn child_output_capture_yields_to_stop_final_read() {
    let f = Fixture::new();
    let sup = f.start().await;
    let (_read, reading) = held_output_capture(&f, &sup).await;
    // The held read never reaches the agent; Stop's own final read gets this page.
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Final", None)));
    f.runtime.stop(&f.thread).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), accepted_effects_finished(&f)).await
        .expect("Stop must not wait behind a child history read");
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited);
    tokio::time::timeout(Duration::from_secs(5), reading).await.unwrap().unwrap().ok();
    assert_eq!(f.runtime.agents_output(&f.thread, "child".into(), None, None).await.unwrap().text, "Final");
    assert!(!f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { .. })));
}

#[tokio::test]
async fn preempted_child_output_save_never_overwrites_stop_final_capture() {
    let f = Fixture::new();
    let sup = f.start().await;
    install_capture_roster(&sup);
    let (release, held) = std::sync::mpsc::channel();
    let hold = Arc::new(child_history::SaveHold { entered: Notify::new(), release: std::sync::Mutex::new(held) });
    *sup.child_save_hold.lock() = Some(hold.clone());
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Older", None)));
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let reading = tokio::spawn(async move { runtime.agents_output(&thread, "child".into(), None, None).await });
    // The fallback read its page; its save is held before it commits.
    notified(&hold.entered).await;
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Newer", None)));
    let stop = f.agent.gate(OpKind::Stop);
    f.runtime.stop(&f.thread).await.unwrap();
    // Stop preempts the fallback, whose detached save keeps running.
    tokio::time::timeout(Duration::from_secs(5), reading).await.unwrap().unwrap().ok();
    assert!(tokio::time::timeout(Duration::from_millis(300), stop.entered.notified()).await.is_err(),
        "Stop's final capture must wait for the preempted save to commit");
    release.send(()).unwrap();
    notified(&stop.entered).await;
    stop.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(f.runtime.agents_output(&f.thread, "child".into(), None, None).await.unwrap().text, "Newer");
}

#[tokio::test]
async fn child_output_capture_rejects_a_reply_after_the_parent_generation_changes() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Old process", None)));
    let (read, reading) = held_output_capture(&f, &sup).await;
    sup.state.lock().generation += 1;
    read.release.add_permits(1);
    assert!(matches!(reading.await.unwrap(), Err(Failure::Other { code: "child_history.changed", .. })));
    let binding = sup.state.lock().binding.clone().unwrap();
    assert_eq!(f.runtime.core.child_output(&ThreadId::new(&f.thread), &binding, "child", None, 500).unwrap(), None);
}

fn finish_request(id: &str, action: p::ThreadFinishAction, session: &str) -> AgentEvent {
    AgentEvent::ThreadControlRequested { request: p::ThreadControlRequest {
        id: id.into(), session: p::NativeSessionId::new(session), tool: "noli_thread_finish".into(),
        arguments: serde_json::json!({"action": action}), requester: None,
    } }
}

fn native_finish_state(settled: bool) -> AgentEvent {
    AgentEvent::SessionState { state: p::SessionState {
        status: p::SessionStatus::Idle, model: None, thinking: None, queue: Default::default(),
        context: None, session_name: None, tokens_per_second: None, todo_phases: vec![],
        goal: None,
        native_settlement: Some(p::NativeSettlement { settled, queued: 0, pending_async_work: !settled }),
    } }
}

fn finish_history(stop: p::StopReason) -> AgentEvent {
    AgentEvent::HistoryAppended { entry: p::HistoryEntry {
        id: p::NativeEntryId::new("finish-final"), parent: None, timestamp_ms: None,
        content: p::EntryContent::AssistantMessage {
            blocks: vec![p::ContentBlock::Text { text: "Final response before closure".into() }],
            model: None, response_id: None, stop: Some(stop), error: None, usage: None,
        },
    } }
}

async fn finish_wait(mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ready() { tokio::task::yield_now().await; }
    }).await.unwrap();
}

fn finish_unchanged(f: &Fixture) {
    let summary = f.runtime.summary(&f.thread).unwrap();
    assert_ne!(summary.state, ui::ThreadState::Archived);
    assert!(!summary.settlement.settled);
    assert!(!f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)));
}

async fn finish_success(action: p::ThreadFinishAction, last: usize) {
    let f = Fixture::new(); let sup = f.start().await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, native_finish_state(false));
    let ack = f.agent.gate(OpKind::ThreadControlReply);
    let sync = f.agent.gate(OpKind::Synchronize);
    let stop = f.agent.gate(OpKind::Stop);
    f.event(&sup, finish_request("finish", action, FakeAgent::SESSION_ID));
    notified(&ack.entered).await;
    let summary = f.runtime.summary(&f.thread).unwrap();
    assert_eq!(summary.pending_finish.unwrap().request_id, "finish");
    finish_unchanged(&f);
    if last != 0 {
        ack.release.add_permits(1);
        notified(&ack.returned).await;
    }
    if last != 1 { f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None }); }
    if last != 2 { f.event(&sup, native_finish_state(true)); }
    finish_unchanged(&f);
    match last {
        0 => { ack.release.add_permits(1); notified(&ack.returned).await; }
        1 => f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None }),
        _ => {
            // A settlement notification alone is not authoritative native settlement.
            f.event(&sup, AgentEvent::SessionSettlement { settled: true });
            finish_unchanged(&f);
            f.event(&sup, native_finish_state(true));
        }
    }
    notified(&sync.entered).await;
    finish_unchanged(&f);
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation,
        Operation::ThreadControlReply { request_id, result, is_error: false, .. }
            if request_id == "finish" && result["status"] == "scheduled"
                && result["action"] == serde_json::to_value(action).unwrap() && result["requestId"] == "finish")));
    f.agent.inner.push_event(finish_history(p::StopReason::Stop));
    sync.release.add_permits(1);
    notified(&stop.entered).await;
    let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
    assert!(snapshot.items.iter().any(|item| matches!(&item.body,
        ui::TimelineBody::Assistant { blocks, .. } if blocks.iter().any(|block|
            matches!(block, ui::AssistantBlock::Text { text } if text == "Final response before closure")))));
    assert_ne!(snapshot.thread.state, ui::ThreadState::Archived);
    assert!(!snapshot.thread.settlement.settled);
    let activation = sup.activation.write().await;
    stop.release.add_permits(1);
    notified(&stop.returned).await;
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Live);
    assert_ne!(f.runtime.summary(&f.thread).unwrap().state, ui::ThreadState::Archived);
    assert!(!f.runtime.summary(&f.thread).unwrap().settlement.settled);
    drop(activation);
    finish_wait(|| {
        let summary = f.runtime.summary(&f.thread).unwrap();
        match action {
            p::ThreadFinishAction::Settle => summary.settlement.settled,
            p::ThreadFinishAction::Archive => summary.state == ui::ThreadState::Archived,
        }
    }).await;
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited);
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
    let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
    assert!(snapshot.items.iter().any(|item| matches!(&item.body, ui::TimelineBody::Assistant { blocks, .. }
        if blocks.iter().any(|block| matches!(block, ui::AssistantBlock::Text { text } if text == "Final response before closure")))));
}

#[tokio::test]
async fn thread_finish_settle_waits_for_ack_completion_native_settlement_and_consumed_stop() {
    for last in 0..3 { finish_success(p::ThreadFinishAction::Settle, last).await; }
}

#[tokio::test]
async fn thread_finish_archive_waits_for_ack_completion_native_settlement_and_consumed_stop() {
    for last in 0..3 { finish_success(p::ThreadFinishAction::Archive, last).await; }
}

#[tokio::test]
async fn thread_finish_new_user_input_cancels_even_before_acknowledgement() {
    let f = Fixture::new(); let sup = f.start().await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, native_finish_state(false));
    let ack = f.agent.gate(OpKind::ThreadControlReply);
    f.event(&sup, finish_request("finish", p::ThreadFinishAction::Archive, FakeAgent::SESSION_ID));
    notified(&ack.entered).await;
    let mut capabilities = FakeAgent::default_capabilities();
    capabilities.set(p::Capability::Steer, p::CapabilityState::Available { detail: "test".into() });
    f.agent.inner.set_capabilities(capabilities);
    f.agent.inner.queue_result(OpKind::Steer, Ok(OperationResult::Done));
    f.runtime.send(&f.thread, "Keep this thread open".into(), vec![], ui::PromptDelivery::Steer).await.unwrap();
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
    ack.release.add_permits(1);
    notified(&ack.returned).await;
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    f.event(&sup, native_finish_state(true));
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    finish_unchanged(&f);
}

#[tokio::test]
async fn thread_finish_ui_cancel_ignores_stale_id_and_cancels_current_request() {
    let f = Fixture::new(); let sup = f.start().await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, native_finish_state(false));
    let ack = f.agent.gate(OpKind::ThreadControlReply);
    f.event(&sup, finish_request("current", p::ThreadFinishAction::Settle, FakeAgent::SESSION_ID));
    notified(&ack.entered).await;
    f.runtime.execute(ui::UiCommand::ThreadsCancelFinish { thread_id: f.thread.clone(), request_id: "stale".into() }).await.unwrap();
    assert_eq!(f.runtime.summary(&f.thread).unwrap().pending_finish.unwrap().request_id, "current");
    f.runtime.execute(ui::UiCommand::ThreadsCancelFinish { thread_id: f.thread.clone(), request_id: "current".into() }).await.unwrap();
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
    ack.release.add_permits(1);
    notified(&ack.returned).await;
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    f.event(&sup, native_finish_state(true));
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    finish_unchanged(&f);
}

#[tokio::test]
async fn thread_finish_failed_or_interrupted_turn_cancels_request() {
    for end in [p::TurnEnd::Failed, p::TurnEnd::Interrupted] {
        let f = Fixture::new(); let sup = f.start().await;
        f.event(&sup, AgentEvent::TurnStarted { turn: None });
        f.event(&sup, native_finish_state(false));
        let ack = f.agent.gate(OpKind::ThreadControlReply);
        f.event(&sup, finish_request("finish", p::ThreadFinishAction::Archive, FakeAgent::SESSION_ID));
        notified(&ack.entered).await;
        ack.release.add_permits(1);
        notified(&ack.returned).await;
        f.event(&sup, AgentEvent::TurnEnded { turn: None, end, error: None });
        assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
        f.event(&sup, native_finish_state(true));
        f.runtime.synchronize(&f.thread, &sup).await.unwrap();
        finish_unchanged(&f);
    }
}

#[tokio::test]
async fn thread_finish_stale_session_is_denied_without_scheduling() {
    let f = Fixture::new(); let sup = f.start().await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    let ack = f.agent.gate(OpKind::ThreadControlReply);
    f.event(&sup, finish_request("stale", p::ThreadFinishAction::Archive, "old-session"));
    notified(&ack.entered).await;
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
    ack.release.add_permits(1);
    notified(&ack.returned).await;
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation,
        Operation::ThreadControlReply { request_id, session, result, is_error: true }
            if request_id == "stale" && session.as_str() == "old-session" && result["status"] == "error")));
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    f.event(&sup, native_finish_state(true));
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    finish_unchanged(&f);
}

#[tokio::test]
async fn thread_finish_failed_acknowledgement_cancels_without_closing() {
    let f = Fixture::new(); let sup = f.start().await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, native_finish_state(false));
    f.agent.inner.queue_result(OpKind::ThreadControlReply, Err(p::AgentError::Transport { message: "reply lost".into() }));
    let ack = f.agent.gate(OpKind::ThreadControlReply);
    f.event(&sup, finish_request("finish", p::ThreadFinishAction::Settle, FakeAgent::SESSION_ID));
    notified(&ack.entered).await;
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    f.event(&sup, native_finish_state(true));
    finish_unchanged(&f);
    ack.release.add_permits(1);
    notified(&ack.returned).await;
    finish_wait(|| f.runtime.summary(&f.thread).unwrap().pending_finish.is_none()).await;
    finish_unchanged(&f);
}

#[tokio::test]
async fn thread_finish_error_or_aborted_final_history_cancels_request() {
    for stop in [p::StopReason::Error, p::StopReason::Aborted] {
        let f = Fixture::new(); let sup = f.start().await;
        f.event(&sup, AgentEvent::TurnStarted { turn: None });
        f.event(&sup, native_finish_state(false));
        let ack = f.agent.gate(OpKind::ThreadControlReply);
        f.event(&sup, finish_request("finish", p::ThreadFinishAction::Archive, FakeAgent::SESSION_ID));
        notified(&ack.entered).await;
        ack.release.add_permits(1);
        notified(&ack.returned).await;
        f.event(&sup, finish_history(stop));
        assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
        f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
        f.event(&sup, native_finish_state(true));
        f.runtime.synchronize(&f.thread, &sup).await.unwrap();
        finish_unchanged(&f);
    }
}

#[tokio::test]
async fn thread_finish_session_change_cancels_and_denies_old_session() {
    let f = Fixture::new(); let sup = f.start().await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, native_finish_state(false));
    let ack = f.agent.gate(OpKind::ThreadControlReply);
    f.event(&sup, finish_request("finish", p::ThreadFinishAction::Archive, FakeAgent::SESSION_ID));
    notified(&ack.entered).await;
    f.event(&sup, AgentEvent::BindingCreated {
        session: p::NativeSessionId::new("replacement"), replaces: Some(p::NativeSessionId::new(FakeAgent::SESSION_ID)),
    });
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
    ack.release.add_permits(1);
    notified(&ack.returned).await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    let denied = f.agent.gate(OpKind::ThreadControlReply);
    f.event(&sup, finish_request("old-request", p::ThreadFinishAction::Settle, FakeAgent::SESSION_ID));
    notified(&denied.entered).await;
    denied.release.add_permits(1);
    notified(&denied.returned).await;
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation,
        Operation::ThreadControlReply { request_id, is_error: true, .. } if request_id == "old-request")));
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    f.event(&sup, native_finish_state(true));
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    finish_unchanged(&f);
}

#[tokio::test]
async fn thread_finish_adapter_cancel_requires_current_request_and_session() {
    let f = Fixture::new(); let sup = f.start().await;
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, native_finish_state(false));
    let ack = f.agent.gate(OpKind::ThreadControlReply);
    f.event(&sup, finish_request("current", p::ThreadFinishAction::Archive, FakeAgent::SESSION_ID));
    notified(&ack.entered).await;
    for (request_id, session) in [("stale", FakeAgent::SESSION_ID), ("current", "old-session")] {
        f.event(&sup, AgentEvent::ThreadControlCancelled { request_id: request_id.into(), session: p::NativeSessionId::new(session) });
        assert_eq!(f.runtime.summary(&f.thread).unwrap().pending_finish.unwrap().request_id, "current");
    }
    f.event(&sup, AgentEvent::ThreadControlCancelled { request_id: "current".into(), session: p::NativeSessionId::new(FakeAgent::SESSION_ID) });
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
    ack.release.add_permits(1);
    notified(&ack.returned).await;
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    f.event(&sup, native_finish_state(true));
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    finish_unchanged(&f);
}

fn run_ended(succeeded: bool) -> AgentEvent {
    AgentEvent::Ext { ext: p::ExtEvent::OmpRunEnded { terminal: true, succeeded } }
}

/// OMP starts runs itself (background-job, IRC and queued-message wakes): no
/// TurnStarted or TurnEnded, so Noli's `running` stays false throughout, and
/// the run's own end decides. An earlier failed Noli turn does not block it.
#[tokio::test]
async fn thread_finish_in_agent_woken_run_applies_after_its_successful_end() {
    for after_failed_turn in [false, true] {
        let f = Fixture::new(); let sup = f.start().await;
        if after_failed_turn {
            f.event(&sup, AgentEvent::TurnStarted { turn: None });
            f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Failed, error: None });
        }
        f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpRunStarted { continues: false } });
        f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Running });
        assert!(!sup.state.lock().running);
        let ack = f.agent.gate(OpKind::ThreadControlReply);
        let sync = f.agent.gate(OpKind::Synchronize);
        let stop = f.agent.gate(OpKind::Stop);
        f.event(&sup, finish_request("finish", p::ThreadFinishAction::Archive, FakeAgent::SESSION_ID));
        notified(&ack.entered).await;
        assert_eq!(f.runtime.summary(&f.thread).unwrap().pending_finish.unwrap().request_id, "finish");
        ack.release.add_permits(1);
        notified(&ack.returned).await;
        // OMP persists a failed attempt, then retries it within the run.
        f.event(&sup, finish_history(p::StopReason::Error));
        assert_eq!(f.runtime.summary(&f.thread).unwrap().pending_finish.unwrap().request_id, "finish");
        // Neither native settlement nor an idle status snapshot ends the run.
        f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Idle });
        f.event(&sup, native_finish_state(true));
        assert!(!sup.state.lock().finish.as_ref().unwrap().completed);
        finish_unchanged(&f);
        f.event(&sup, run_ended(true));
        f.event(&sup, native_finish_state(true));
        notified(&sync.entered).await;
        sync.release.add_permits(1);
        notified(&stop.entered).await;
        stop.release.add_permits(1);
        finish_wait(|| f.runtime.summary(&f.thread).unwrap().state == ui::ThreadState::Archived).await;
    }
}

/// A woken run that ends without a normal final response (an error, abort,
/// refusal or cost cap) cancels closure. Inside a Noli-started turn the run end
/// decides nothing: that turn's TurnEnded does.
#[tokio::test]
async fn thread_finish_run_end_failure_cancels_woken_runs_only() {
    let f = Fixture::new(); let sup = f.start().await;
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpRunStarted { continues: false } });
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Running });
    let ack = f.agent.gate(OpKind::ThreadControlReply);
    f.event(&sup, finish_request("woken", p::ThreadFinishAction::Archive, FakeAgent::SESSION_ID));
    notified(&ack.entered).await;
    ack.release.add_permits(1);
    notified(&ack.returned).await;
    // A failed loop that OMP retries or recovers pauses the run: no decision.
    for succeeded in [false, true] {
        f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpRunEnded { terminal: false, succeeded } });
        f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpRunStarted { continues: true } });
    }
    assert!(!sup.state.lock().finish.as_ref().unwrap().completed);
    assert_eq!(f.runtime.summary(&f.thread).unwrap().pending_finish.unwrap().request_id, "woken");
    f.event(&sup, run_ended(false));
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Idle });
    f.event(&sup, native_finish_state(true));
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    finish_unchanged(&f);

    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    let ack = f.agent.gate(OpKind::ThreadControlReply);
    f.event(&sup, finish_request("noli", p::ThreadFinishAction::Archive, FakeAgent::SESSION_ID));
    notified(&ack.entered).await;
    ack.release.add_permits(1);
    notified(&ack.returned).await;
    for succeeded in [true, false] {
        f.event(&sup, run_ended(succeeded));
        assert!(!sup.state.lock().finish.as_ref().unwrap().completed, "{succeeded}");
    }
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Failed, error: None });
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
}

fn advisor_response_event(id: &str) -> AgentEvent {
    AgentEvent::AdvisorMessage {
        message: p::NativeMessageId::new(id),
        text: "<advisory severity=\"concern\">Check the boundary condition.</advisory>".into(),
    }
}

async fn advisor_response_enabled(f: &Fixture, enabled: bool) {
    f.runtime.patch_settings(ui::SettingsPatch {
        auto_respond_to_advisor: Some(enabled), ..Default::default()
    }).await.unwrap();
}

fn advisor_response_prompts(f: &Fixture) -> Vec<Operation> {
    f.agent.inner.received().into_iter().filter(|op| matches!(op,
        Operation::Send { .. } | Operation::FollowUp { .. } | Operation::Steer { .. })).collect()
}

async fn advisor_response_drain(sup: &Supervisor) {
    // Let spawned handlers enter the FIFO action lock, then cross it.
    tokio::task::yield_now().await;
    let _action = sup.action.lock().await;
}

#[tokio::test]
async fn advisor_response_opt_in_idle_and_duplicate_card() {
    let f = Fixture::new(); let sup = f.start().await;
    f.entry(&sup);
    f.event(&sup, advisor_response_event("disabled"));
    advisor_response_drain(&sup).await;
    assert!(advisor_response_prompts(&f).is_empty());
    advisor_response_enabled(&f, true).await;
    f.event(&sup, advisor_response_event("disabled"));
    f.event(&sup, AgentEvent::HistoryAppended { entry: p::HistoryEntry {
        id: p::NativeEntryId::new("old-advice"), parent: None, timestamp_ms: None,
        content: p::EntryContent::CustomMessage { custom_type: "advisor".into(), text: "old note".into() },
    }});
    advisor_response_drain(&sup).await;
    assert!(advisor_response_prompts(&f).is_empty());
    let admitted = f.agent.gate(OpKind::Send);
    f.event(&sup, advisor_response_event("new"));
    f.event(&sup, advisor_response_event("new"));
    notified(&admitted.entered).await;
    f.blocked();
    admitted.release.add_permits(1);
    notified(&admitted.returned).await;
    advisor_response_drain(&sup).await;
    let prompts = advisor_response_prompts(&f);
    assert_eq!(prompts.len(), 1);
    assert!(matches!(&prompts[0], Operation::Send { text, .. }
        if text.contains("Check the boundary condition.") && text.contains("why you disagree")));
}

#[tokio::test]
async fn advisor_response_running_uses_non_interrupting_follow_up() {
    let f = Fixture::new(); let sup = f.start().await;
    f.entry(&sup);
    advisor_response_enabled(&f, true).await;
    let mut capabilities = FakeAgent::default_capabilities();
    capabilities.set(p::Capability::FollowUp, p::CapabilityState::Available { detail: "test".into() });
    f.agent.inner.set_capabilities(capabilities);
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    let admitted = f.agent.gate(OpKind::FollowUp);
    f.event(&sup, advisor_response_event("running"));
    notified(&admitted.entered).await;
    admitted.release.add_permits(1);
    notified(&admitted.returned).await;
    advisor_response_drain(&sup).await;
    assert!(matches!(advisor_response_prompts(&f).as_slice(), [Operation::FollowUp { .. }]));
}

#[tokio::test]
async fn advisor_response_rechecks_disabled_stop_input_and_binding_before_admission() {
    for change in ["disabled", "stop", "input", "binding", "failed", "approval", "archived", "settled", "snoozed"] {
        let f = Fixture::new(); let sup = f.start().await;
        f.entry(&sup);
        advisor_response_enabled(&f, true).await;
        let action = sup.action.lock().await;
        f.event(&sup, advisor_response_event(change));
        match change {
            "disabled" => advisor_response_enabled(&f, false).await,
            "stop" => { f.runtime.process_ended(&f.thread, &sup, false).unwrap(); },
            "input" => { sup.state.lock().input_epoch += 1; },
            "binding" => { sup.state.lock().generation += 1; },
            "failed" => f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Failed, error: None }),
            "approval" => f.event(&sup, AgentEvent::InputRequested {
                request: p::NativeRequestId::new("approve"), title: "Approve".into(),
                input: p::InputKind::Confirm { message: "Proceed?".into() }, timeout_ms: None,
            }),
            "archived" => { f.runtime.core.apply(Some(&ThreadId::new(&f.thread)), &CommandId::generate(), vec![DecidedEvent::ThreadArchived], vec![]).unwrap(); },
            "settled" => { f.runtime.core.apply(Some(&ThreadId::new(&f.thread)), &CommandId::generate(), vec![DecidedEvent::ThreadSettled { reason: ui::SettleReason::Manual }], vec![]).unwrap(); },
            "snoozed" => { f.runtime.core.apply(Some(&ThreadId::new(&f.thread)), &CommandId::generate(), vec![DecidedEvent::ThreadSnoozed { until_ms: crate::reactor::now_ms() + 60_000 }], vec![]).unwrap(); },
            _ => unreachable!(),
        }
        drop(action);
        advisor_response_drain(&sup).await;
        assert!(advisor_response_prompts(&f).is_empty(), "{change}");
    }
}

#[tokio::test]
async fn advisor_response_disable_during_reconciliation_prevents_prompt() {
    let f = Fixture::new(); let sup = f.start().await;
    f.entry(&sup);
    advisor_response_enabled(&f, true).await;
    let reconciliation = f.agent.gate(OpKind::Synchronize);
    f.event(&sup, advisor_response_event("reconciling"));
    notified(&reconciliation.entered).await;
    advisor_response_enabled(&f, false).await;
    reconciliation.release.add_permits(1);
    notified(&reconciliation.returned).await;
    advisor_response_drain(&sup).await;
    assert!(advisor_response_prompts(&f).is_empty());
}

#[tokio::test]
async fn advisor_response_failed_admission_is_visible_without_retrying() {
    let f = Fixture::new(); let sup = f.start().await;
    f.entry(&sup);
    advisor_response_enabled(&f, true).await;
    let admission = f.agent.gate(OpKind::Send);
    f.agent.inner.queue_result(OpKind::Send, Err(p::AgentError::Agent { message: "Provider refused review".into() }));
    f.event(&sup, advisor_response_event("refused"));
    notified(&admission.entered).await;
    admission.release.add_permits(1);
    notified(&admission.returned).await;
    advisor_response_drain(&sup).await;
    assert_eq!(advisor_response_prompts(&f).len(), 1);
    assert!(f.live.lock().iter().any(|event| matches!(event,
        ui::LiveEvent::Notice { level: ui::NoticeLevel::Warning, message, .. }
        if message.contains("Automatic advisor response was not accepted") && message.contains("Provider refused review"))));
}

#[tokio::test]
async fn installed_runtime_with_legacy_profile_reports_import_not_missing_install() {
    let f = Fixture::new();
    let (mut settings, _) = f.runtime.core().settings().unwrap();
    settings.omp.profiles[0].source = ui::OmpProfileSource::Default;
    f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![]).unwrap();
    let info = f.runtime.probe_server(false).await.unwrap();
    let omp = info.agents.iter().find(|agent| agent.id == "omp").unwrap();
    assert_eq!(omp.state, ui::ProviderState::Error);
    assert!(f.runtime.omp_setup.managed.selection().is_ok());
}

#[tokio::test]
async fn routine_update_of_prepared_runtime_does_not_report_first_install() {
    let f = Fixture::new();
    assert!(f.runtime.omp_setup.managed.selection().is_ok());
    // The current-thread test runtime has not run the spawned worker yet.
    f.runtime.update_omp().await.unwrap();
    let setup = f.runtime.setup_state();
    assert!(setup.update.updating);
    assert_eq!(setup.install, None);
}

fn attachment_request(id: &str, path: &str, session: &str) -> AgentEvent {
    AgentEvent::ThreadControlRequested { request: p::ThreadControlRequest {
        id: id.into(), session: p::NativeSessionId::new(session), tool: "noli_attach_file".into(),
        arguments: serde_json::json!({"path":path,"caption":"Exact bytes"}), requester: None,
    } }
}

async fn attachment_reply(f: &Fixture, sup: &Supervisor, request: AgentEvent, id: &str) -> (serde_json::Value, bool) {
    let gate = f.agent.gate(OpKind::ThreadControlReply);
    f.event(sup, request);
    notified(&gate.entered).await;
    gate.release.add_permits(1);
    notified(&gate.returned).await;
    f.agent.inner.received().iter().find_map(|operation| match operation {
        Operation::ThreadControlReply { request_id, result, is_error, .. } if request_id == id =>
            Some((result.clone(), *is_error)),
        _ => None,
    }).unwrap()
}

#[tokio::test]
async fn attachment_exact_download_survives_source_deletion_restart_replay_and_archive() {
    use base64::Engine;
    let f = Fixture::persistent();
    let sup = f.start().await;
    let html = b"<!DOCTYPE html>\r\n<script>alert('never execute')</script>\0\xff".to_vec();
    let pdf = [b"%PDF-1.7\n%\xff\x00".as_slice(), &vec![0x93; 256 * 1024 + 17], b"\n%%EOF"].concat();
    let mut retained = Vec::new();
    for (index, (name, bytes)) in [("report.html", html), ("report.pdf", pdf), ("empty.bin", vec![])].into_iter().enumerate() {
        let source = f._dir.path().join(name);
        std::fs::write(&source, &bytes).unwrap();
        let request_id = format!("attachment-{index}");
        let path = if index == 1 { source.to_str().unwrap() } else { name };
        let (result, error) = attachment_reply(&f, &sup, attachment_request(&request_id, path, FakeAgent::SESSION_ID), &request_id).await;
        assert!(!error, "{result}");
        assert_eq!(result["status"], "attached");
        let id = result["attachmentId"].as_str().unwrap().to_owned();
        let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
        assert!(snapshot.items.iter().any(|item| matches!(&item.body,
            ui::TimelineBody::Attachment { attachment_id, name: stored_name, size, caption }
                if attachment_id == &id && stored_name == name && *size == bytes.len() as u64 && caption.as_deref() == Some("Exact bytes"))));
        assert!(!serde_json::to_string(&snapshot.items).unwrap().contains(source.to_str().unwrap()));
        std::fs::remove_file(source).unwrap();
        let mut downloaded = Vec::new();
        loop {
            let offset = downloaded.len() as u64;
            let result = f.runtime.execute(ui::UiCommand::AttachmentsRead { thread_id: f.thread.clone(), attachment_id: id.clone(), offset }).await.unwrap();
            let ui::UiCommandResult::AttachmentsRead(chunk) = result else { panic!("wrong command result") };
            assert_eq!(chunk.offset, offset);
            assert_eq!(chunk.total, bytes.len() as u64);
            let decoded = base64::engine::general_purpose::STANDARD.decode(&chunk.data).unwrap();
            assert!(decoded.len() <= 256 * 1024);
            downloaded.extend(decoded);
            if downloaded.len() as u64 == chunk.total { break; }
        }
        assert_eq!(downloaded, bytes);
        assert!(f.runtime.execute(ui::UiCommand::AttachmentsRead { thread_id: f.other.clone(), attachment_id: id.clone(), offset: 0 }).await.is_err());
        assert!(f.runtime.execute(ui::UiCommand::AttachmentsRead { thread_id: f.thread.clone(), attachment_id: id.clone(), offset: bytes.len() as u64 + 1 }).await.is_err());
        retained.push((id, bytes));
    }
    f.entry(&sup);
    f.runtime.synchronize(&f.thread, &sup).await.unwrap();
    let history = f.runtime.thread_snapshot(&f.thread).unwrap().items;
    assert_eq!(history.iter().filter(|item| matches!(item.body, ui::TimelineBody::Attachment { .. })).count(), 3);
    f.runtime.core.decide(&ThreadId::new(&f.thread), &[DecidedEvent::ThreadArchived]).unwrap();
    let reopened = Arc::new(Core::open(&f._dir.path().join("attachments.db")).unwrap());
    reopened.rebuild_projections().unwrap();
    assert_eq!(reopened.snapshot(&ThreadId::new(&f.thread)).unwrap().1, history);
    let restarted = Runtime::with_factory(reopened, RuntimeConfig {
        identity: ServerIdentity { server_id: "safety".into(), server_version: "0".into(), started_ms: 0 },
        data_dir: f._dir.path().into(), host: Host::local(), launcher: f.runtime.launcher.clone(), omp_path: None,
        secrets: Arc::new(crate::secrets::FileStore::new(f._dir.path().join("secrets.json"))), live: Arc::new(|_, _| {}),
    }, Arc::new(|_| Arc::new(FakeAgent::new()))).unwrap();
    for (id, expected) in retained {
        let mut bytes = Vec::new();
        loop {
            let ui::UiCommandResult::AttachmentsRead(chunk) = restarted.execute(ui::UiCommand::AttachmentsRead {
                thread_id: f.thread.clone(), attachment_id: id.clone(), offset: bytes.len() as u64,
            }).await.unwrap() else { panic!("wrong command result") };
            bytes.extend(base64::engine::general_purpose::STANDARD.decode(chunk.data).unwrap());
            if bytes.len() as u64 == chunk.total { break; }
        }
        assert_eq!(bytes, expected);
    }
}

// Unix only: symbolic link and FIFO fixtures.
#[cfg(unix)]
#[tokio::test]
async fn attachment_rejects_stale_sessions_unsafe_ids_nonfiles_symlinks_and_limits() {
    let f = Fixture::new();
    let sup = f.start().await;
    let (result, error) = attachment_reply(&f, &sup, attachment_request("stale-attachment", "/nonexistent/secret", "old-session"), "stale-attachment").await;
    assert!(error);
    assert!(result["message"].as_str().unwrap().contains("no longer owns"));
    assert!(!f._dir.path().join("attachments").exists());
    let oversized = f._dir.path().join("oversized.bin");
    std::fs::File::create(&oversized).unwrap().set_len(100 * 1024 * 1024 + 1).unwrap();
    let source = f._dir.path().join("source.bin");
    std::fs::write(&source, b"file").unwrap();
    std::os::unix::fs::symlink(&source, f._dir.path().join("link.bin")).unwrap();
    std::os::unix::fs::symlink(f._dir.path(), f._dir.path().join("linked-dir")).unwrap();
    nix::unistd::mkfifo(&f._dir.path().join("pipe"), nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR).unwrap();
    for (index, path) in [".", "oversized.bin", "link.bin", "linked-dir/source.bin", "pipe", "/dev/null", "missing"].into_iter().enumerate() {
        let id = format!("invalid-attachment-{index}");
        assert!(attachment_reply(&f, &sup, attachment_request(&id, path, FakeAgent::SESSION_ID), &id).await.1, "{path}");
    }
    for id in ["../secrets.json", "/etc/passwd", ".", "", "é", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"] {
        assert!(f.runtime.execute(ui::UiCommand::AttachmentsRead { thread_id: f.thread.clone(), attachment_id: id.into(), offset: 0 }).await.is_err());
    }
    assert!(f.runtime.thread_snapshot(&f.thread).unwrap().items.iter().all(|item| !matches!(item.body, ui::TimelineBody::Attachment { .. })));
}

#[tokio::test]
async fn attachment_cancelled_before_copy_and_changed_generation_never_publish() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    std::fs::write(f._dir.path().join("report.txt"), b"retained only if accepted").unwrap();
    for (index, cancelled) in [true, false].into_iter().enumerate() {
        let action = sup.action.lock().await;
        let request_id = format!("interrupted-attachment-{index}");
        let reply = f.agent.gate(OpKind::ThreadControlReply);
        f.event(&sup, attachment_request(&request_id, "report.txt", FakeAgent::SESSION_ID));
        if cancelled {
            f.event(&sup, AgentEvent::ThreadControlCancelled { request_id: request_id.clone(), session: p::NativeSessionId::new("other-session") });
            assert!(!sup.state.lock().attachment_calls[&request_id].2.is_cancelled());
            f.event(&sup, AgentEvent::ThreadControlCancelled { request_id: request_id.clone(), session: p::NativeSessionId::new(FakeAgent::SESSION_ID) });
        } else {
            sup.state.lock().generation += 1;
        }
        drop(action);
        notified(&reply.entered).await;
        reply.release.add_permits(1);
        notified(&reply.returned).await;
        assert!(f.agent.inner.received().iter().any(|operation| matches!(operation,
            Operation::ThreadControlReply { request_id: id, is_error: true, .. } if id == &request_id)));
        assert!(!f._dir.path().join("attachments").exists());
        assert!(sup.state.lock().attachment_calls.is_empty());
    }
    assert!(f.runtime.thread_snapshot(&f.thread).unwrap().items.iter().all(|item| !matches!(item.body, ui::TimelineBody::Attachment { .. })));
}

#[tokio::test]
async fn referenced_thread_reads_require_durable_scoped_grant_and_owning_session() {
    let f = Fixture::new();
    let sup = f.start().await;
    let binding = f.runtime.core.active_binding(&ThreadId::new(&f.thread)).unwrap().unwrap();
    let destination = f.runtime.reference_prepare(&f.thread).await.unwrap();
    let grant = f.runtime.reference_delegate(&f.thread, destination, "local").await.unwrap();
    f.runtime.reference_activate(&f.thread, &grant.source.machine_id, &grant.reference_id).await.unwrap();
    let request = |session: &str, arguments: serde_json::Value| p::ThreadControlRequest {
        id: "read-reference".into(), session: p::NativeSessionId::new(session), tool: "noli_thread_read".into(), arguments, requester: None,
    };
    let args = serde_json::json!({"reference_id":grant.reference_id,"limit":1});
    let read = |request: p::ThreadControlRequest| {
        let runtime = f.runtime.clone();
        let sup = sup.clone();
        let thread = f.thread.clone();
        async move { runtime.read_reference(&thread, &sup, &request, tokio_util::sync::CancellationToken::new()).await }
    };
    assert!(read(request(FakeAgent::SESSION_ID, args.clone())).await.is_err());
    assert_eq!(f.runtime.reference_status(&f.thread, &grant.reference_id).await.unwrap().state, ui::ReferenceState::Pending);
    let record = serde_json::json!({"version":1,"kind":"thread","label":"Referenced","mode":"live","text":"","source":{"serverId":f.runtime.identity.server_id,"threadId":f.thread,"machineId":"ui-local-key","referenceId":grant.reference_id}});
    let token: String = record.to_string().bytes().map(|byte| format!("%{byte:02X}")).collect();
    let turn = p::TurnId::new("reference-grant");
    f.runtime.core.decide(&ThreadId::new(&f.thread), &[DecidedEvent::TurnSubmitted { turn_id: turn.clone(), binding_id: binding.id.clone(), text: format!("[Referenced](noli-context:{token})"), context_source: None, images: vec![], delivery: ui::PromptDelivery::Prompt, origin: None }]).unwrap();
    assert!(read(request(FakeAgent::SESSION_ID, args.clone())).await.is_err());
    f.runtime.core.decide(&ThreadId::new(&f.thread), &[DecidedEvent::TurnDispatched { turn_id: turn.clone() }]).unwrap();
    let value = read(request(FakeAgent::SESSION_ID, args.clone())).await.unwrap();
    assert_eq!(value["readOnly"], true);
    assert!(value.get("permittedActions").is_none());
    assert_eq!(f.runtime.reference_status(&f.thread, &grant.reference_id).await.unwrap().state, ui::ReferenceState::Active);
    assert!(read(request("other-session", args)).await.is_err());
    for arguments in [serde_json::json!({"reference_id":grant.reference_id,"limit":51}), serde_json::json!({"reference_id":grant.reference_id,"action":"archive"}), serde_json::json!({"reference_id":"forged"}), serde_json::json!({"thread_id":f.thread})] {
        assert!(read(request(FakeAgent::SESSION_ID, arguments)).await.is_err());
    }
    f.runtime.reference_revoke(&f.thread, &grant.reference_id).await.unwrap();
    assert_eq!(f.runtime.reference_status(&f.thread, &grant.reference_id).await.unwrap().state, ui::ReferenceState::Revoked);
    assert!(read(request(FakeAgent::SESSION_ID, serde_json::json!({"reference_id":grant.reference_id}))).await.is_err());
    assert!(f.runtime.reference_activate(&f.thread, &grant.source.machine_id, &grant.reference_id).await.is_err());
    assert!(f.runtime.summary(&f.thread).unwrap().pending_finish.is_none());
}

#[tokio::test]
async fn context_original_user_source_must_match_readable_delivery() {
    let f = Fixture::new();
    let result = f.runtime.send_context(&f.thread, uuid::Uuid::now_v7().to_string(), "unrelated delivery".into(), Some("original".into()), vec![], ui::PromptDelivery::Prompt).await;
    assert!(matches!(result, Err(Failure::Other { code: "context.source", .. })));
    assert!(f.agent.inner.received().is_empty());
}

#[tokio::test]
async fn reference_pending_import_cannot_be_copied_to_another_owner() {
    let f = Fixture::new();
    let destination = f.runtime.reference_prepare(&f.thread).await.unwrap();
    let grant = f.runtime.reference_delegate(&f.thread, destination, "local").await.unwrap();
    assert!(f.runtime.reference_activate(&f.other, &grant.source.machine_id, &grant.reference_id).await.is_err());
    assert!(f.runtime.reference_status(&f.other, &grant.reference_id).await.is_err());
}

#[tokio::test]
async fn workspace_context_reads_real_files_without_starting_agent() {
    let f = Fixture::new();
    std::fs::write(f._dir.path().join("source.rs"), "fn actual_symbol() {}\nsecond line\n").unwrap();
    let result = f.runtime.execute(ui::UiCommand::WorkspaceContext { thread_id: f.thread.clone(), request: ui::WorkspaceContextRequest::File { path: "source.rs".into(), line_start: Some(2), line_end: Some(2) } }).await.unwrap();
    assert!(matches!(result, ui::UiCommandResult::WorkspaceContext(context) if context.text == "second line\n" && context.line_end == Some(2)));
    assert!(f.agent.inner.received().is_empty());
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::NotRunning);
}

#[tokio::test]
async fn cancelled_transcript_read_remains_bounded_while_core_writes_continue() {
    let f = Fixture::new();
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let (captured_tx, captured_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let reading = tokio::spawn(async move {
        runtime.transcript_read(move |runtime| {
            let snapshot = runtime.thread_snapshot(&thread).unwrap();
            captured_tx.send(snapshot).unwrap();
            release_rx.recv().unwrap();
        }).await.unwrap();
    });
    let captured = captured_rx.await.unwrap();
    reading.abort();
    assert!(reading.await.unwrap_err().is_cancelled());
    let thread = f.thread.clone();
    let queued = f.runtime.transcript_read(move |runtime| runtime.thread_snapshot(&thread));
    tokio::pin!(queued);
    assert!(futures::poll!(&mut queued).is_pending(), "cancelled caller must not release the running job's permit");
    // Read admission is not a database lock. Mutations can commit while the
    // captured result is retained and the cancelled job finishes its CPU work.
    f.runtime.core().decide(&ThreadId::new(&f.thread), &[
        DecidedEvent::ThreadRenamed { title: "After captured snapshot".into() },
        DecidedEvent::ThreadDeleted,
    ]).unwrap();
    assert_ne!(captured.thread.title, "After captured snapshot");
    assert!(captured.position < f.runtime.core().head().unwrap());
    release_tx.send(()).unwrap();
    assert!(matches!(queued.await.unwrap(), Err(Failure::Core(CoreError::UnknownThread(_)))));
}

fn accepted_queued_capabilities(f: &Fixture) {
    let mut capabilities = FakeAgent::default_capabilities();
    for capability in [p::Capability::Resume, p::Capability::SlashCommands, p::Capability::Steer, p::Capability::FollowUp] {
        capabilities.set(capability, p::CapabilityState::Available { detail: "accepted-command fixture".into() });
    }
    f.agent.inner.set_capabilities(capabilities);
}

async fn accepted_effects_finished(f: &Fixture) {
    f.runtime.wait_accepted_effects(&f.thread).await.unwrap();
}

#[tokio::test]
async fn accept_then_execute_returns_with_visible_prompt_before_launch_and_preserves_fifo() {
    let f = Fixture::new();
    accepted_queued_capabilities(&f);
    let launch = f.agent.gate(OpKind::Start);
    let dispatch = f.agent.gate(OpKind::Send);
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    let start = std::time::Instant::now();
    let accepted = tokio::time::timeout(Duration::from_millis(500), f.runtime.send(&f.thread, "first".into(), vec![], ui::PromptDelivery::Prompt)).await.unwrap().unwrap();
    let ack_ms = start.elapsed().as_millis();
    notified(&launch.entered).await;
    let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
    assert!(snapshot.items.iter().any(|item| item.turn_id.as_deref() == Some(accepted.turn_id.as_str()) && matches!(&item.body, ui::TimelineBody::Prompt { text, state: ui::PromptState::Pending, .. } if text == "first")));
    f.runtime.send(&f.thread, "second".into(), vec![], ui::PromptDelivery::Steer).await.unwrap();
    f.runtime.send(&f.thread, "third".into(), vec![], ui::PromptDelivery::FollowUp).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(f.agent.inner.received().is_empty());
    launch.release.add_permits(1);
    notified(&dispatch.entered).await;
    dispatch.release.add_permits(1);
    accepted_effects_finished(&f).await;
    let delivered: Vec<_> = f.agent.inner.received().into_iter().filter_map(|op| match op { Operation::Send { text, .. } | Operation::Steer { text, .. } | Operation::FollowUp { text, .. } => Some(text), _ => None }).collect();
    assert_eq!(delivered, ["first", "second", "third"]);
    println!("accept_then_execute: ack_after_ms={ack_ms}, execution_elapsed_ms={} (launch gated 2000 ms)", start.elapsed().as_millis());
}

#[tokio::test]
async fn accept_then_execute_baseline_waits_for_launch() {
    let f = Fixture::new();
    let launch = f.agent.gate(OpKind::Start);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let start = std::time::Instant::now();
    let legacy = tokio::spawn(async move {
        let sup = runtime.supervisor(&thread);
        let _action = sup.action.lock().await;
        runtime.send_locked(&thread, &sup, "baseline".into(), None, vec![], ui::PromptDelivery::Prompt, false, None, None, None, None).await.unwrap()
    });
    notified(&launch.entered).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!legacy.is_finished());
    launch.release.add_permits(1);
    legacy.await.unwrap();
    println!("accept_then_execute: ack_before_ms={} (legacy send_locked, launch gated 2000 ms)", start.elapsed().as_millis());
}

#[tokio::test]
async fn accept_then_execute_launch_failure_preserves_failed_prompt() {
    let f = Fixture::new();
    f.agent.inner.queue_result(OpKind::Start, Err(p::AgentError::Transport { message: "launch barrier failed".into() }));
    let accepted = f.runtime.send(&f.thread, "recover this prompt".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_effects_finished(&f).await;
    let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
    assert!(snapshot.thread.needs_attention);
    assert!(snapshot.items.iter().any(|item| item.turn_id.as_deref() == Some(accepted.turn_id.as_str()) && matches!(&item.body, ui::TimelineBody::Prompt { text, state: ui::PromptState::Failed, error: Some(_), .. } if text == "recover this prompt")));
}

#[tokio::test]
async fn delivered_prompt_is_not_failed_by_a_failed_history_reconciliation() {
    let f = Fixture::new();
    let _sup = f.start().await;
    f.agent.inner.queue_result(OpKind::Synchronize, Err(p::AgentError::Agent { message: "RPC response exceeded the transport limit".into() }));
    let accepted = f.runtime.send(&f.thread, "already delivered".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_effects_finished(&f).await;
    let sends = f.agent.inner.received().into_iter().filter(|op| matches!(op, Operation::Send { text, .. } if text == "already delivered")).count();
    assert_eq!(sends, 1, "the prompt is delivered once and never replayed");
    let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
    let prompt = snapshot.items.iter().find(|item| item.turn_id.as_deref() == Some(accepted.turn_id.as_str())).unwrap();
    assert!(!matches!(&prompt.body, ui::TimelineBody::Prompt { state: ui::PromptState::Failed, .. }), "{:?}", prompt.body);
    assert!(!snapshot.thread.needs_attention);
    let notices = f.live.lock().iter().filter_map(|event| match event { ui::LiveEvent::Notice { level, message, .. } => Some((*level, message.clone())), _ => None }).collect::<Vec<_>>();
    assert!(!notices.iter().any(|(_, message)| message.starts_with("Accepted command failed")), "{notices:?}");
    assert!(notices.iter().any(|(level, message)| *level == ui::NoticeLevel::Warning && message.contains("transport limit")), "{notices:?}");
}

#[tokio::test]
async fn accept_then_execute_model_settings_return_before_live_apply() {
    let f = Fixture::new();
    let sup = f.start().await;
    let stop = f.agent.gate(OpKind::Stop);
    f.agent.inner.queue_result(OpKind::Resume, Ok(OperationResult::Started {
        session: p::NativeSessionId::new(FakeAgent::SESSION_ID),
        handle: p::ResumeHandle(serde_json::json!({"session": FakeAgent::SESSION_ID})),
        capabilities: FakeAgent::default_capabilities(),
    }));
    tokio::time::timeout(Duration::from_millis(500), f.runtime.set_session(&f.thread, Some(Some("test/model".into())), None, None, None)).await.unwrap().unwrap();
    assert_eq!(f.runtime.core.thread(&ThreadId::new(&f.thread)).unwrap().settings.model.as_deref(), Some("test/model"));
    notified(&stop.entered).await;
    stop.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(sup.state.lock().applied_settings.as_ref().unwrap().model.as_deref(), Some("test/model"));
}

#[tokio::test]
async fn accept_then_execute_context_controls_do_not_wait_for_native_work() {
    let f = Fixture::new();
    f.start().await;
    let stop = f.agent.gate(OpKind::Stop);
    f.runtime.stop(&f.thread).await.unwrap();
    notified(&stop.entered).await;
    tokio::time::timeout(Duration::from_millis(250), f.runtime.set_auto_compaction(&f.thread, Some(false))).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_millis(250), f.runtime.set_extended_context(&f.thread, Some(true))).await.unwrap().unwrap();
    let settings = f.runtime.core.thread(&ThreadId::new(&f.thread)).unwrap().settings;
    assert_eq!(settings.auto_compaction, Some(false));
    assert_eq!(settings.extended_context, Some(true));
    assert!(!f.runtime.core.accepted_effects(&ThreadId::new(&f.thread)).unwrap().is_empty());
    stop.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert!(f.runtime.core.accepted_effects(&ThreadId::new(&f.thread)).unwrap().is_empty());
}

#[tokio::test]
async fn accept_then_execute_answer_returns_before_adapter_delivery() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(&sup, AgentEvent::InputRequested { request: p::NativeRequestId::new("accepted-input"), title: "Confirm".into(), input: p::InputKind::Confirm { message: "Proceed?".into() }, timeout_ms: None });
    let delivery = f.agent.gate(OpKind::Answer);
    tokio::time::timeout(Duration::from_millis(500), f.runtime.answer(&f.thread, "accepted-input".into(), ui::InputAnswer::Confirmed { confirmed: true })).await.unwrap().unwrap();
    assert!(f.runtime.core.live_input(&ThreadId::new(&f.thread), &p::NativeRequestId::new("accepted-input")).unwrap().is_none());
    notified(&delivery.entered).await;
    delivery.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(f.agent.inner.received().iter().filter(|op| matches!(op, Operation::Answer { .. })).count(), 1);
}

fn timed_activity_form() -> p::InputKind {
    serde_json::from_value(serde_json::json!({"kind":"ask","questions":[{
        "id":"body", "question":"Describe", "options":[], "form":{
            "required":true, "custom":false, "initial":[], "inactivity_timeout_ms":5000,
            "text":{"value":"initial", "placeholder":"", "multiline":true}
        }
    }, {
        "id":"choice", "question":"Pick", "options":[{"label":"A"}], "form":{
            "required":true, "custom":false, "initial":[]
        }
    }]})).unwrap()
}

fn partial_activity_draft() -> Vec<ui::AskAnswer> {
    vec![
        ui::AskAnswer { id:"body".into(), selected_options:vec![], custom_input:Some(" \n\t ".into()) },
        ui::AskAnswer { id:"choice".into(), selected_options:vec![], custom_input:None },
    ]
}

#[tokio::test]
async fn input_activity_preserves_pending_input_and_bypasses_prompt_acceptance() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(&sup, AgentEvent::InputRequested { request:p::NativeRequestId::new("timed-form"), title:"Form".into(), input:timed_activity_form(), timeout_ms:None });
    let thread = ThreadId::new(&f.thread);
    let request = p::NativeRequestId::new("timed-form");
    let before = f.runtime.core.live_input(&thread, &request).unwrap().unwrap();
    let prompt: ui::InputPrompt = serde_json::from_str(&before.prompt_json).unwrap();
    let ui::InputPrompt::Ask { questions } = prompt else { panic!("projected form") };
    assert_eq!(questions[0].form.as_ref().unwrap().inactivity_timeout_ms, Some(5000));
    assert_eq!(questions[1].form.as_ref().unwrap().inactivity_timeout_ms, None);
    let events = f.runtime.core.thread_events(&thread).unwrap().len();
    let operations = f.agent.inner.received().len();
    let _action = sup.action.lock().await;
    let _acceptance = sup.acceptance.lock().await;
    for _ in 0..3 {
        tokio::time::timeout(Duration::from_millis(500), f.runtime.input_activity(&f.thread, request.to_string(), partial_activity_draft())).await.unwrap().unwrap();
    }
    assert_eq!(f.runtime.core.live_input(&thread, &request).unwrap().unwrap(), before);
    assert_eq!(f.runtime.core.thread_events(&thread).unwrap().len(), events);
    assert!(f.runtime.core.accepted_effects(&thread).unwrap().is_empty());
    assert!(f.runtime.core.pending_operations(&thread).unwrap().is_empty());
    let received = f.agent.inner.received();
    assert_eq!(received.len(), operations + 3);
    assert!(received[operations..].iter().all(|operation| matches!(operation,
        Operation::InputActivity { request:actual, answers } if actual == &request
            && answers[0].custom_input.as_deref() == Some(" \n\t ")
            && answers[1].selected_options.is_empty())));
}

#[tokio::test]
async fn input_activity_never_reads_retained_thread_presentation() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    f.event(&sup, AgentEvent::InputRequested { request:p::NativeRequestId::new("timed-form"), title:"Form".into(), input:timed_activity_form(), timeout_ms:None });
    let thread = ThreadId::new(&f.thread);
    let conn = rusqlite::Connection::open(f._dir.path().join("attachments.db")).unwrap();
    // Make every retained-presentation read fail, independent of its growing payload size.
    conn.execute_batch("ALTER TABLE thread_presentation RENAME TO unavailable_presentation").unwrap();
    assert!(f.runtime.core.thread(&thread).is_err(), "positive control: full summaries require presentation");
    let operations = f.agent.inner.received().len();
    for _ in 0..3 {
        f.runtime.input_activity(&f.thread, "timed-form".into(), partial_activity_draft()).await.unwrap();
    }
    assert_eq!(f.agent.inner.received().len(), operations + 3);
    conn.execute("UPDATE threads SET state='archived' WHERE id=?1", [&f.thread]).unwrap();
    assert!(matches!(f.runtime.input_activity(&f.thread, "timed-form".into(), partial_activity_draft()).await, Err(Failure::Other { code:"thread_archived", .. })));
    conn.execute("UPDATE threads SET state='active', deleted_ms=1 WHERE id=?1", [&f.thread]).unwrap();
    assert!(matches!(f.runtime.input_activity(&f.thread, "timed-form".into(), partial_activity_draft()).await, Err(Failure::Core(noli_core::CoreError::UnknownThread(_)))));
    assert_eq!(f.agent.inner.received().len(), operations + 3, "archived/deleted inputs never dispatch");
}

#[tokio::test]
async fn input_activity_rejects_unstarted_foreign_stale_and_unrelated_inputs() {
    let f = Fixture::new();
    let before = f.runtime.supervisor_count();
    assert!(f.runtime.input_activity(&f.thread, "missing".into(), vec![]).await.is_err());
    assert_eq!(f.runtime.supervisor_count(), before, "activity never creates a supervisor");
    assert!(f.agent.inner.received().is_empty(), "activity never starts/resumes an agent");
    let sup = f.start().await;
    for (id, input) in [
        ("confirm", p::InputKind::Confirm { message:"Proceed?".into() }),
        ("legacy", serde_json::from_value(serde_json::json!({"kind":"ask","questions":[{"id":"q","question":"?","options":[]}]})).unwrap()),
        ("untimed", { let p::InputKind::Ask { mut questions } = timed_activity_form() else { unreachable!() }; questions[0].form.as_mut().unwrap().inactivity_timeout_ms = None; p::InputKind::Ask { questions } }),
        ("disabled", { let p::InputKind::Ask { mut questions } = timed_activity_form() else { unreachable!() }; questions[0].form.as_mut().unwrap().inactivity_timeout_ms = Some(0); p::InputKind::Ask { questions } }),
    ] {
        f.event(&sup, AgentEvent::InputRequested { request:p::NativeRequestId::new(id), title:"Input".into(), input, timeout_ms:None });
        let failure = f.runtime.input_activity(&f.thread, id.into(), partial_activity_draft()).await.unwrap_err();
        assert_eq!(failure.to_ui("test").code, "input.activity_kind");
    }
    f.event(&sup, AgentEvent::InputRequested { request:p::NativeRequestId::new("timed-form"), title:"Form".into(), input:timed_activity_form(), timeout_ms:None });
    assert!(f.runtime.input_activity(&f.other, "timed-form".into(), partial_activity_draft()).await.is_err());
    let (binding, generation) = { let state = sup.state.lock(); (state.binding.clone(), state.generation) };
    sup.state.lock().generation += 1;
    assert!(f.runtime.input_activity(&f.thread, "timed-form".into(), partial_activity_draft()).await.is_err());
    { let mut state = sup.state.lock(); state.generation = generation; state.binding = Some(BindingId::generate()); }
    assert!(f.runtime.input_activity(&f.thread, "timed-form".into(), partial_activity_draft()).await.is_err());
    { let mut state = sup.state.lock(); state.binding = binding; state.stopping = true; }
    assert!(f.runtime.input_activity(&f.thread, "timed-form".into(), partial_activity_draft()).await.is_err());
    sup.state.lock().stopping = false;
    sup.state.lock().live.process = ui::ProcessState::Exited;
    assert!(f.runtime.input_activity(&f.thread, "timed-form".into(), partial_activity_draft()).await.is_err());
    sup.state.lock().live.process = ui::ProcessState::Live;
    sup.switch_settling.send_replace(true);
    assert!(f.runtime.input_activity(&f.thread, "timed-form".into(), partial_activity_draft()).await.is_err());
    sup.switch_settling.send_replace(false);
    f.event(&sup, AgentEvent::InputCancelled { request:p::NativeRequestId::new("timed-form") });
    assert!(f.runtime.input_activity(&f.thread, "timed-form".into(), partial_activity_draft()).await.is_err());
    f.event(&sup, AgentEvent::InputRequested { request:p::NativeRequestId::new("archived-form"), title:"Form".into(), input:timed_activity_form(), timeout_ms:None });
    f.runtime.core.decide(&ThreadId::new(&f.thread), &[DecidedEvent::ThreadArchived]).unwrap();
    let failure = f.runtime.input_activity(&f.thread, "archived-form".into(), partial_activity_draft()).await.unwrap_err();
    assert_eq!(failure.to_ui("test").code, "thread_archived");
    assert!(!f.agent.inner.received().iter().any(|op| matches!(op, Operation::InputActivity { .. })));
}

#[tokio::test]
async fn input_activity_cancels_blocked_delivery_on_owner_replacement() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(&sup, AgentEvent::InputRequested { request:p::NativeRequestId::new("timed-form"), title:"Form".into(), input:timed_activity_form(), timeout_ms:None });
    let delivery = f.agent.gate(OpKind::InputActivity);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let pending = tokio::spawn(async move { runtime.input_activity(&thread, "timed-form".into(), partial_activity_draft()).await });
    notified(&delivery.entered).await;
    { let mut state = sup.state.lock(); state.generation += 1; state.binding = Some(BindingId::generate()); }
    sup.ownership_changed();
    let failure = tokio::time::timeout(Duration::from_millis(500), pending).await.unwrap().unwrap().unwrap_err();
    assert_eq!(failure.to_ui("test").code, "input.not_live");
    delivery.release.add_permits(1);
    assert!(!f.agent.inner.received().iter().any(|op| matches!(op, Operation::InputActivity { .. })), "cancelled delivery cannot target a replacement owner");
}

#[tokio::test]
async fn accept_then_execute_cancel_after_outbox_transfer_reports_unknown() {
    let f = Fixture::new();
    accepted_queued_capabilities(&f);
    f.start().await;
    let follow_up = f.agent.gate(OpKind::FollowUp);
    let accepted = f.runtime.send(&f.thread, "queued work".into(), vec![], ui::PromptDelivery::FollowUp).await.unwrap();
    notified(&follow_up.entered).await;
    let cancelled = f.runtime.cancel_turn(&f.thread, &accepted.turn_id).await.unwrap();
    assert_eq!(cancelled.status, ui::TurnCancelStatus::Unknown);
    let item = f.runtime.core.timeline_item(&ThreadId::new(&f.thread), &format!("turn:{}", accepted.turn_id)).unwrap().unwrap();
    assert!(matches!(item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Delivering, error: None, .. }));
    follow_up.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(f.agent.inner.received().iter().filter(|op| matches!(op, Operation::FollowUp { text, .. } if text == "queued work")).count(), 1);
}

#[tokio::test]
async fn accept_then_execute_later_model_selection_preserves_earlier_send_settings() {
    let f = Fixture::new();
    let launch = f.agent.gate(OpKind::Start);
    f.agent.inner.queue_result(OpKind::Resume, Ok(OperationResult::Started {
        session: p::NativeSessionId::new(FakeAgent::SESSION_ID),
        handle: p::ResumeHandle(serde_json::json!({"session": FakeAgent::SESSION_ID})), capabilities: FakeAgent::default_capabilities(),
    }));
    f.runtime.send(&f.thread, "first under original settings".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    notified(&launch.entered).await;
    tokio::time::timeout(Duration::from_millis(500), f.runtime.set_session(&f.thread, Some(Some("test/later".into())), None, None, None)).await.unwrap().unwrap();
    launch.release.add_permits(1);
    accepted_effects_finished(&f).await;
    let operations = f.agent.inner.received();
    let order = operations.iter().filter_map(|op| match op { Operation::Start { config } => { assert!(config.model.is_none()); Some("start") }, Operation::Send { text, .. } if text == "first under original settings" => Some("send"), Operation::Stop => Some("stop"), Operation::Resume { config, .. } => { assert_eq!(config.model.as_deref(), Some("test/later")); Some("resume") }, _ => None }).collect::<Vec<_>>();
    assert_eq!(order, ["start", "send", "stop", "resume"]);
    assert_eq!(f.runtime.core.thread(&ThreadId::new(&f.thread)).unwrap().settings.model.as_deref(), Some("test/later"));
    assert_eq!(f.runtime.supervisor(&f.thread).state.lock().applied_settings.as_ref().unwrap().model.as_deref(), Some("test/later"));
}

#[tokio::test]
async fn lock_freedom_stop_dispatches_while_background_child_capture_is_blocked() {
    let f = Fixture::new();
    let sup = f.start().await;
    let capture = f.agent.gate(OpKind::AgentsOutput);
    // A running child wakes the background capture, which blocks in OMP paging.
    f.event(&sup, controls(true));
    notified(&capture.entered).await;
    f.agent.inner.queue_result(OpKind::AgentsOutput, Ok(child_page("Final report", None)));
    f.runtime.stop(&f.thread).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)) {
            tokio::task::yield_now().await;
        }
    }).await.expect("Stop is dispatched without waiting behind the blocked capture");
    accepted_effects_finished(&f).await;
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited);
    // Stop's own final read still preserved the child transcript.
    assert_eq!(f.runtime.agents_output(&f.thread, "child".into(), None, None).await.unwrap().text, "Final report");
}

#[tokio::test]
async fn lock_freedom_cold_launch_does_not_wait_for_another_threads_launch() {
    let f = Fixture::new();
    let slow = f.agent.gate(OpKind::Start);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let first = tokio::spawn(async move { runtime.commands(&thread).await });
    notified(&slow.entered).await;
    tokio::time::timeout(Duration::from_secs(2), f.runtime.commands(&f.other))
        .await
        .expect("a second cold launch is not serialized behind the first spawn")
        .unwrap();
    assert_eq!(f.runtime.live(&f.other).process, ui::ProcessState::Live);
    slow.release.add_permits(1);
    // The shared fake adapter has one slot, so the first launch may now fail;
    // only its independence from the second launch is under test.
    let _ = first.await.unwrap();
}

fn commit_repo(f: &Fixture) -> (std::path::PathBuf, String) {
    let repo = f._dir.path().join("commit-repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [&["init", "-q"][..], &["config", "user.name", "Test"], &["config", "user.email", "test@example.invalid"],
        &["commit", "--allow-empty", "-qm", "initial"]] {
        commit_git(&repo, args);
    }
    let project = noli_core::ProjectId::generate();
    let committing = ThreadId::generate();
    f.runtime.core.apply(Some(&committing), &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: "Commit".into(), path: repo.display().to_string(), is_git: true, default_branch: None },
        DecidedEvent::ThreadCreated {
            project_id: Some(project), title: "Commit".into(),
            workspace: ui::Workspace { kind: ui::WorkspaceKind::Checkout, path: repo.display().to_string(), branch: None, base: None },
            settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None },
        },
    ], vec![]).unwrap();
    (repo, committing.to_string())
}

fn commit_git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git").args(args).current_dir(repo).output().unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn gated_commit(f: &Fixture, thread: &str) -> (Arc<(Notify, Semaphore)>, tokio::task::JoinHandle<Result<()>>) {
    let gate = Arc::new((Notify::new(), Semaphore::new(0)));
    *f.runtime.commit_message_gate.lock() = Some(gate.clone());
    let runtime = f.runtime.clone();
    let thread = thread.to_owned();
    (gate, tokio::spawn(async move { runtime.commit_workspace(&thread).await }))
}

#[tokio::test]
async fn lock_freedom_commit_message_generation_does_not_block_another_projects_launch() {
    let f = Fixture::new();
    let (repo, committing) = commit_repo(&f);
    let _model = crate::background_tests::install(&f.runtime, crate::background_tests::text("feat: add change")).await;
    std::fs::write(repo.join("change.txt"), "staged\n").unwrap();
    commit_git(&repo, &["add", "change.txt"]);
    let (gate, commit) = gated_commit(&f, &committing);
    notified(&gate.0).await;
    // Launch takes projects_gate; it must not wait for the model call.
    tokio::time::timeout(Duration::from_secs(2), f.runtime.commands(&f.thread))
        .await
        .expect("another project's launch proceeds during commit generation")
        .unwrap();
    gate.1.add_permits(1);
    // Generation succeeds, the gate is re-entered and the identity re-checked.
    commit.await.unwrap().unwrap();
    assert_eq!(commit_git(&repo, &["rev-list", "--count", "HEAD"]), "2");
    assert_eq!(commit_git(&repo, &["log", "-1", "--format=%s"]), "feat: added change");
}

#[tokio::test]
async fn commit_rejects_generated_message_when_branch_or_index_changed() {
    let f = Fixture::new();
    let (repo, committing) = commit_repo(&f);
    let _model = crate::background_tests::install(&f.runtime, crate::background_tests::text("feat: add change")).await;
    std::fs::write(repo.join("change.txt"), "staged\n").unwrap();
    commit_git(&repo, &["add", "change.txt"]);
    // A branch switch to the same commit leaves the staged diff byte-identical.
    let (gate, commit) = gated_commit(&f, &committing);
    notified(&gate.0).await;
    commit_git(&repo, &["checkout", "-q", "-b", "elsewhere"]);
    gate.1.add_permits(1);
    let error = commit.await.unwrap().unwrap_err().to_ui("test");
    assert_eq!(error.code, "commit.changed");
    assert_eq!(commit_git(&repo, &["rev-list", "--count", "HEAD"]), "1");
    // An index change after the diff snapshot is rejected too.
    let (gate, commit) = gated_commit(&f, &committing);
    notified(&gate.0).await;
    std::fs::write(repo.join("other.txt"), "late\n").unwrap();
    commit_git(&repo, &["add", "other.txt"]);
    gate.1.add_permits(1);
    assert_eq!(commit.await.unwrap().unwrap_err().to_ui("test").code, "commit.changed");
    assert_eq!(commit_git(&repo, &["rev-list", "--count", "HEAD"]), "1");
    // Unchanged identity commits on the current branch.
    let (gate, commit) = gated_commit(&f, &committing);
    notified(&gate.0).await;
    gate.1.add_permits(1);
    commit.await.unwrap().unwrap();
    assert_eq!(commit_git(&repo, &["rev-list", "--count", "elsewhere"]), "2");
}

#[tokio::test]
async fn accept_then_execute_compact_returns_before_native_compaction() {
    let f = Fixture::new();
    f.start().await;
    let compaction = f.agent.gate(OpKind::Compact);
    tokio::time::timeout(Duration::from_secs(2), f.runtime.compact(&f.thread))
        .await
        .expect("Compact is acknowledged on acceptance")
        .unwrap();
    notified(&compaction.entered).await;
    // Reads are not held behind the running compaction.
    tokio::time::timeout(Duration::from_secs(2), f.runtime.commands(&f.thread))
        .await
        .expect("commands read proceeds during compaction")
        .unwrap();
    compaction.release.add_permits(1);
    notified(&compaction.returned).await;
    accepted_effects_finished(&f).await;
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Compact { .. })));
    assert!(!f.runtime.supervisor(&f.thread).state.lock().maintenance);
}

#[tokio::test]
async fn compact_runs_while_the_idle_parent_awaits_background_work() {
    let f = Fixture::new();
    let sup = f.start().await;
    let work = p::WorkState {
        settled: false, streaming: false, admitted_submission: false,
        queued: 0, hidden_queued: 0, pending_async_work: true,
        jobs: vec![p::BackgroundJob { id: "lane".into(), kind: p::JobKind::Task,
            label: "long lane".into(), started_ms: 1, agent_id: Some("child".into()) }],
        undelivered_results: 0,
    };
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpWork { work: Some(work) } });
    f.event(&sup, AgentEvent::SessionSettlement { settled: false });
    let child: p::SubagentInfo = serde_json::from_value(serde_json::json!({
        "id": "child", "agent": "task", "description": null, "status": "running",
        "task": null, "current_tool": null, "last_intent": null,
        "tool_count": 0, "tokens": 0, "cost": 0.0, "duration_ms": 0,
        "kind": "sub", "state": "running", "live": true,
    })).unwrap();
    f.event(&sup, AgentEvent::Ext { ext: p::ExtEvent::OmpSubagents { agents: vec![child] } });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Waiting);
    assert!(f.runtime.handoff(&f.thread).await.is_err(), "handoff still needs a settled agent");
    tokio::time::timeout(Duration::from_secs(2), f.runtime.compact(&f.thread)).await.unwrap().unwrap();
    accepted_effects_finished(&f).await;
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Compact { .. })));
    assert!(sup.state.lock().busy(), "compaction leaves the background work running");

    // A parent turn still blocks compaction.
    f.event(&sup, AgentEvent::TurnStarted { turn: None });
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Running });
    let blocked = f.runtime.compact(&f.thread).await.unwrap_err();
    assert!(blocked.to_string().contains("before compacting"), "{blocked}");
}

#[tokio::test]
async fn accepted_compact_runs_once_across_stop_and_resume() {
    let f = Fixture::new();
    f.start().await;
    let compaction = f.agent.gate(OpKind::Compact);
    f.runtime.compact(&f.thread).await.unwrap();
    notified(&compaction.entered).await;
    // The accepted effect was transferred into its outbox operation before
    // native execution, so nothing remains to replay.
    assert!(f.runtime.core.next_accepted_effect(&ThreadId::new(&f.thread)).unwrap().is_none());
    f.runtime.stop(&f.thread).await.unwrap();
    compaction.release.add_permits(1);
    accepted_effects_finished(&f).await;
    f.runtime.queued_resume(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    let compactions = f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::Compact { .. })).count();
    assert_eq!(compactions, 1);
}

#[tokio::test]
async fn accepted_compact_is_not_replayed_by_restart_recovery() {
    let f = Fixture::persistent();
    f.start().await;
    let compaction = f.agent.gate(OpKind::Compact);
    f.runtime.compact(&f.thread).await.unwrap();
    notified(&compaction.entered).await;
    // A restart now reopens the database: no accepted effect survives, and the
    // claimed operation is generation-bound, so recovery cannot replay it.
    let reopened = Core::open(&f._dir.path().join("attachments.db")).unwrap();
    assert!(reopened.next_accepted_effect(&ThreadId::new(&f.thread)).unwrap().is_none());
    drop(reopened);
    compaction.release.add_permits(1);
    notified(&compaction.returned).await;
    accepted_effects_finished(&f).await;
    f.runtime.dispatch_recovered().await;
    accepted_effects_finished(&f).await;
    let compactions = f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::Compact { .. })).count();
    assert_eq!(compactions, 1);
}

#[derive(Debug)]
struct GatedBinding {
    entered: Notify,
    release: Semaphore,
    dropped: Arc<std::sync::atomic::AtomicBool>,
}

struct TestLease(Arc<std::sync::atomic::AtomicBool>);

impl noli_adapter_omp::GatewayLease for TestLease {
    fn token(&self) -> &str { "fixture-token" }
    fn expires_ms(&self) -> i64 { i64::MAX }
    fn register_request(&self, _: &str, _: &serde_json::Value) -> std::result::Result<String, p::AgentError> {
        Err(p::AgentError::Internal { message: "Registration is not available in the bind fence fixture".into() })
    }
    fn producer_event(&self, _: &str, _: &serde_json::Value) -> std::result::Result<(), p::AgentError> {
        Err(p::AgentError::Internal { message: "Producer facts are not available in the bind fence fixture".into() })
    }
}

impl Drop for TestLease {
    /// Dropping a real `SessionCapability` revokes its token.
    fn drop(&mut self) { self.0.store(true, Ordering::SeqCst); }
}

#[async_trait::async_trait]
impl noli_adapter_omp::GatewayBinding for GatedBinding {
    async fn bind(&self, _: &str) -> std::result::Result<Box<dyn noli_adapter_omp::GatewayLease>, p::AgentError> {
        // Scope validation has passed; minting waits here.
        self.entered.notify_one();
        self.release.acquire().await.unwrap().forget();
        Ok(Box::new(TestLease(self.dropped.clone())))
    }
}

#[tokio::test]
async fn dispatcher_stop_between_scope_validation_and_mint_revokes_the_new_token() {
    let gate = tokio::sync::Mutex::new(());
    let latch = std::sync::atomic::AtomicBool::new(false);
    let inner = GatedBinding { entered: Notify::new(), release: Semaphore::new(0), dropped: Arc::default() };
    let bind = fenced_bind(&inner, "session", &gate, || latch.load(Ordering::SeqCst));
    tokio::pin!(bind);
    assert!(futures::poll!(bind.as_mut()).is_pending());
    notified(&inner.entered).await;
    // Automatic Start's Stop: durable latch, then revoke under the gate. No
    // token exists yet, so its revoke cannot see this one.
    latch.store(true, Ordering::SeqCst);
    drop(gate.lock().await);
    inner.release.add_permits(1);
    assert!(matches!(bind.await, Err(p::AgentError::Conflict { .. })));
    assert!(inner.dropped.load(Ordering::SeqCst), "the token minted after Stop is revoked at bind");

    // A Stop holding the gate when the mint completes is waited for, then seen.
    let latch = std::sync::atomic::AtomicBool::new(false);
    let inner = GatedBinding { entered: Notify::new(), release: Semaphore::new(1), dropped: Arc::default() };
    let stopping = gate.lock().await;
    let bind = fenced_bind(&inner, "session", &gate, || latch.load(Ordering::SeqCst));
    tokio::pin!(bind);
    assert!(futures::poll!(bind.as_mut()).is_pending());
    latch.store(true, Ordering::SeqCst);
    drop(stopping);
    assert!(bind.await.is_err());
    assert!(inner.dropped.load(Ordering::SeqCst));
}


/// What `ThreadLauncher::prepare_gateway` builds for one OMP process launch.
fn launched_binding(f: &Fixture) -> DispatcherFencedBinding {
    DispatcherFencedBinding {
        inner: Arc::new(crate::gateway::omp_projection::ManagedBinding {
            runtime: Arc::downgrade(&f.runtime),
            thread: f.thread.clone(),
            project: None,
            binding: Arc::new(Mutex::new(BindingId::generate())),
            closed: std::sync::atomic::AtomicBool::new(false),
        }),
        runtime: Arc::downgrade(&f.runtime),
        thread: f.thread.clone(),
    }
}


#[tokio::test]
async fn exited_process_cannot_bind_but_a_relaunch_can() {
    use noli_adapter_omp::GatewayBinding as _;
    let f = Fixture::new();
    let tokens = f.runtime.gateway.tokens().clone();
    let process = launched_binding(&f);
    let first = process.bind("native-a").await.unwrap();
    let old_secret = first.token().to_owned();
    drop(first);
    assert!(tokens.authenticate(&old_secret).is_none());
    let switched = process.bind("native-b").await.unwrap();
    assert!(tokens.authenticate(switched.token()).is_some());
    drop(switched);
    process.process_exited();
    assert!(process.bind("native-c").await.is_err());
    let relaunch = launched_binding(&f);
    let resumed = relaunch.bind("native-b").await.unwrap();
    assert!(tokens.authenticate(resumed.token()).is_some());
}

/// The bridge renews a minute before the reported expiry and switches new requests to the
/// new token; a request still streaming on the old token must keep a valid token for the
/// renewal overlap, not lose it a minute later (`unauthorized` on long Codex turns).
#[tokio::test]
async fn renewed_session_token_outlives_its_renewal_time() {
    use noli_adapter_omp::GatewayBinding as _;
    let f = Fixture::new();
    let tokens = f.runtime.gateway.tokens().clone();
    let process = launched_binding(&f);
    let lease = process.bind("native-a").await.unwrap();
    let caller = tokens.authenticate(lease.token()).unwrap();
    assert!(caller.identity.scope.expires_ms - lease.expires_ms() >= 30 * 60 * 1000,
        "renewal is requested {} ms before the token expires", caller.identity.scope.expires_ms - lease.expires_ms());
    let renewed = process.bind("native-a").await.unwrap();
    assert!(tokens.authenticate(lease.token()).is_some(), "renewal keeps the in-flight token valid");
    assert!(tokens.authenticate(renewed.token()).is_some());
}

#[tokio::test]
async fn lock_freedom_quiesce_parks_without_global_exclusion_and_cancels_promptly() {
    let f = Fixture::new();
    f.start().await;
    let stop = f.agent.gate(OpKind::Stop);
    let runtime = f.runtime.clone();
    let quiesce = tokio::spawn(async move { runtime.quiesce_managed_sessions().await.map(|_| ()) });
    notified(&stop.entered).await;
    // While a parking Stop is blocked, profile operations and other threads'
    // admission are not excluded.
    drop(tokio::time::timeout(Duration::from_secs(2), f.runtime.profile_gate.lock()).await.expect("profile gate stays available while parking"));
    let other = f.runtime.supervisor(&f.other);
    drop(tokio::time::timeout(Duration::from_secs(2), other.action.lock()).await.expect("other threads' admission continues while parking"));
    f.runtime.omp_setup.shutdown.cancel();
    let cancelled = tokio::time::timeout(Duration::from_secs(2), quiesce).await.expect("shutdown cancels quiesce promptly").unwrap();
    assert!(cancelled.is_err());
    stop.release.add_permits(1);
}

/// #247: activation keeps its quiescence guards (every thread action lock and
/// `profile_gate`) and the activation writer from generation copy through
/// publication, excluding launches during the activation transaction. The
/// guards are held here exactly as `prepare_managed_pair` holds them while it
/// copies. Foreground requests that do not launch still answer promptly,
/// including an accepted prompt, while its launch waits for publication.
#[tokio::test]
async fn lock_freedom_activation_exclusion_answers_foreground_requests_and_holds_launches() {
    let f = Fixture::new();
    let exclusion = tokio::time::timeout(Duration::from_secs(5), f.runtime.quiesce_managed_sessions()).await
        .expect("idle sessions quiesce").unwrap();
    let activation = f.runtime.omp_setup.managed.activation.clone().write_owned().await;
    let accepted = tokio::time::timeout(Duration::from_secs(2), async {
        let accepted = f.runtime.send(&f.thread, "sent during activation".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        f.runtime.settings().await.unwrap();
        f.runtime.thread_snapshot(&f.other).unwrap();
        accepted
    }).await.expect("foreground requests must not wait for activation");
    let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
    assert!(snapshot.items.iter().any(|item| item.turn_id.as_deref() == Some(accepted.turn_id.as_str())), "the prompt was accepted durably");
    // Invariant: no launch while activation holds exclusion.
    assert!(tokio::time::timeout(Duration::from_millis(300), accepted_effects_finished(&f)).await.is_err(),
        "the accepted launch must wait for activation to publish");
    assert!(!f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Start { .. } | Operation::Resume { .. })),
        "a session launched during activation");
    drop(activation);
    drop(exclusion);
    tokio::time::timeout(Duration::from_secs(5), accepted_effects_finished(&f)).await.expect("the launch proceeds after publication");
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Start { .. })));
}

#[tokio::test]
async fn failed_history_write_is_abandoned_after_bounded_retries_without_advancing_cursor() {
    let f = Fixture::persistent();
    let sup = f.start().await;
    let thread = ThreadId::new(&f.thread);
    let binding = f.runtime.core.latest_binding(&thread).unwrap().unwrap();
    let history = |id: &str, parent: Option<&str>| AgentEvent::HistoryAppended { entry: p::HistoryEntry {
        id: p::NativeEntryId::new(id), parent: parent.map(p::NativeEntryId::new), timestamp_ms: None,
        content: p::EntryContent::UserMessage { text: id.into(), images: 0 },
    }};
    f.event(&sup, history("a", None));
    let conn = rusqlite::Connection::open(f._dir.path().join("attachments.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_history_b BEFORE INSERT ON entries WHEN NEW.entry_id = 'b' BEGIN SELECT RAISE(ABORT, 'persistent history failure'); END;").unwrap();
    tokio::time::pause();
    f.agent.inner.push_event(history("b", Some("a")));
    f.agent.inner.push_event(history("c", Some("b")));
    f.agent.inner.push_event(AgentEvent::Synchronized { token: 992 });
    tokio::time::timeout(Duration::from_secs(120), async {
        while f.runtime.live(&f.thread).process != ui::ProcessState::Exited { tokio::time::sleep(Duration::from_millis(50)).await; }
    }).await.expect("a persistent history failure stops the agent after bounded retries");
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)));
    assert!(f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { message, .. } if message.contains("so the agent was stopped"))));
    assert_eq!(f.runtime.core.recent_entries(&thread, &binding.id, 1).unwrap(), [p::NativeEntryId::new("a")]);
    assert_ne!(*sup.synchronized.borrow(), 992);
    drop(tokio::time::timeout(Duration::from_secs(1), sup.activation.write()).await.expect("launches are no longer held"));
    tokio::time::resume();
    conn.execute_batch("DROP TRIGGER reject_history_b;").unwrap();
    accepted_effects_finished(&f).await;
    f.agent.inner.queue_result(OpKind::Resume, Ok(OperationResult::Started {
        session: p::NativeSessionId::new(FakeAgent::SESSION_ID), handle: binding.handle,
        capabilities: FakeAgent::default_capabilities(),
    }));
    // The fixture's single native slot is stopped, so the read after Resume
    // fails; the launch itself is what is under test.
    let _ = f.runtime.commands(&f.thread).await;
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Resume { history_since: Some(cursor), .. } if cursor.as_str() == "a")));
}

#[tokio::test]
async fn history_abandonment_fails_closed_when_every_write_is_rejected() {
    for confirmed in [true, false] {
        let f = Fixture::persistent();
        let sup = f.start().await;
        let thinking = || f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::SetThinking { .. })).count();
        let stops = || f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::Stop)).count();
        // An accepted Action waits behind the thread's action lock.
        let action = sup.action.lock().await;
        let effect = uuid::Uuid::now_v7().to_string();
        {
            let mut running = sup.acceptance.lock().await;
            let (binding, generation) = { let state = sup.state.lock(); (state.binding.clone().unwrap(), state.generation) };
            f.runtime.accept_effect(&f.thread, &effect, &AcceptedEffect::Action {
                operation: Operation::SetThinking { level: "high".into() }, generation, binding,
            }, None, Vec::new()).unwrap();
            f.runtime.wake_effects(&f.thread, &sup, &mut running);
        }
        // Every durable write fails from here on, including the queue hold.
        let conn = rusqlite::Connection::open(f._dir.path().join("attachments.db")).unwrap();
        for table in ["events", "entries", "journal"] {
            conn.execute_batch(&format!("CREATE TRIGGER reject_{table} BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'storage unavailable'); END;")).unwrap();
        }
        let stop = f.agent.gate(OpKind::Stop);
        if !confirmed {
            f.agent.inner.queue_result(OpKind::Stop, Err(p::AgentError::Transport { message: "stop lost".into() }));
        }
        tokio::time::pause();
        f.agent.inner.push_event(AgentEvent::HistoryAppended { entry: p::HistoryEntry {
            id: p::NativeEntryId::new("unsaved"), parent: None, timestamp_ms: None,
            content: p::EntryContent::UserMessage { text: "unsaved".into(), images: 0 },
        }});
        // The direct adapter Stop is reached even though no write succeeds.
        tokio::time::timeout(Duration::from_secs(120), stop.entered.notified()).await.expect("abandonment stops the agent without storage");
        // While the Stop is blocked, accepted work reaches the dispatch boundary
        // and is refused without being consumed.
        drop(action);
        tokio::time::timeout(Duration::from_secs(5), async {
            while *sup.acceptance.lock().await { tokio::task::yield_now().await; }
        }).await.expect("the executor parks the refused effect");
        assert_eq!(thinking(), 0, "no native execution of accepted work after abandonment");
        assert_eq!(f.runtime.core.next_accepted_effect(&ThreadId::new(&f.thread)).unwrap().map(|(id, _)| id), Some(effect.clone()), "the accepted effect stays pending");
        let before = f.agent.inner.received().len();
        assert!(matches!(f.runtime.commands(&f.thread).await, Err(Failure::Other { code: "history_unsaved", .. })));
        assert_eq!(f.agent.inner.received().len(), before, "no native execution after abandonment");
        stop.release.add_permits(1);
        notified(&stop.returned).await;
        let expected = if confirmed { "so the agent was stopped" } else { "could not be stopped" };
        tokio::time::timeout(Duration::from_secs(5), async {
            while !f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { message, .. } if message.contains(expected))) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        tokio::time::resume();
        // Writes are restored.
        for table in ["events", "entries", "journal"] {
            conn.execute_batch(&format!("DROP TRIGGER reject_{table};")).unwrap();
        }
        if confirmed {
            assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited);
        } else {
            assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Live);
            assert!(!f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { message, .. } if message.contains("so the agent was stopped"))));
            assert!(matches!(f.runtime.commands(&f.thread).await, Err(Failure::Other { code: "history_unsaved", .. })));
            // A user Stop still passes the dispatch boundary.
            f.runtime.stop(&f.thread).await.unwrap();
            accepted_effects_finished(&f).await;
            assert_eq!(stops(), 2);
            assert_ne!(f.runtime.live(&f.thread).process, ui::ProcessState::Live);
        }
        assert_eq!(thinking(), 0);
        // Resume hands the parked effect back to the ordinary executor, once.
        f.runtime.queued_resume(&f.thread).await.unwrap();
        accepted_effects_finished(&f).await;
        assert!(f.runtime.core.next_accepted_effect(&ThreadId::new(&f.thread)).unwrap().is_none(), "the recovered effect was processed");
        assert!(thinking() <= 1);
    }
}

#[tokio::test]
async fn commit_diff_given_to_model_comes_from_captured_identity() {
    let f = Fixture::new();
    let (repo, committing) = commit_repo(&f);
    let model = crate::background_tests::install(&f.runtime, crate::background_tests::text("feat: add change")).await;
    std::fs::write(repo.join("change.txt"), "staged\n").unwrap();
    commit_git(&repo, &["add", "change.txt"]);
    let gate = Arc::new((Notify::new(), Semaphore::new(0)));
    *f.runtime.commit_snapshot_gate.lock() = Some(gate.clone());
    let runtime = f.runtime.clone();
    let commit = tokio::spawn(async move { runtime.commit_workspace(&committing).await });
    // Between identity capture and diff generation, the index changes.
    notified(&gate.0).await;
    std::fs::write(repo.join("late.txt"), "late-index-change\n").unwrap();
    commit_git(&repo, &["add", "late.txt"]);
    gate.1.add_permits(1);
    assert_eq!(commit.await.unwrap().unwrap_err().to_ui("test").code, "commit.changed");
    let prompt = crate::background_tests::prompt(&model.requests.lock()[0]);
    assert!(prompt.contains("+staged"), "the model saw the captured tree");
    assert!(!prompt.contains("late-index-change"), "the later index change never reached the model");
    assert_eq!(commit_git(&repo, &["rev-list", "--count", "HEAD"]), "1");
}

#[tokio::test]
async fn lock_freedom_branch_switch_settlement_releases_action_and_orders_execution() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.entry(&sup);
    // Reply without the binding.created event, so the switch waits for it.
    f.agent.inner.queue_result(OpKind::BranchFrom, Ok(OperationResult::Branched {
        session: p::NativeSessionId::new("settling-branch"),
        handle: p::ResumeHandle(serde_json::json!({"session": "settling-branch"})),
        editor_text: None,
    }));
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let branch = tokio::spawn(async move { runtime.branch(&thread, "user-entry".into()).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !*sup.switch_settling.borrow() { tokio::task::yield_now().await; }
    }).await.expect("the switch reaches its event wait");
    // The thread's action lock is free during the event wait.
    drop(tokio::time::timeout(Duration::from_secs(1), sup.action.lock()).await.expect("action lock is released during the switch event wait"));
    // Native execution waits on the settlement barrier.
    let listed = || f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::ListCommands)).count();
    let before = listed();
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let read = tokio::spawn(async move { runtime.commands(&thread).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!read.is_finished(), "execution waits for the switch to settle");
    assert_eq!(listed(), before, "no native execution while the switch settles");
    // A reference prepare (ensure_live under the action lock) waits too.
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let prepare = tokio::spawn(async move { runtime.reference_prepare(&thread).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!prepare.is_finished(), "reference prepare waits for the switch to settle");
    // The waiting contenders do not hold the action lock.
    let held = tokio::time::timeout(Duration::from_secs(1), sup.action.lock()).await.expect("action lock stays free while contenders wait for settlement");
    drop(held);
    f.event(&sup, AgentEvent::BindingCreated {
        session: p::NativeSessionId::new("settling-branch"),
        replaces: Some(p::NativeSessionId::new(FakeAgent::SESSION_ID)),
    });
    let result = branch.await.unwrap().unwrap();
    read.await.unwrap().unwrap();
    let prepared = prepare.await.unwrap().unwrap();
    // Both ran against the new binding, after the switch.
    assert_eq!(sup.state.lock().binding.as_ref().map(ToString::to_string), Some(result.binding_id.clone()));
    assert_eq!(prepared.binding_id, result.binding_id);
    assert!(!*sup.switch_settling.borrow());
}

#[tokio::test]
async fn stop_terminates_a_live_process_whose_binding_was_cleared_by_an_unasked_switch() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.event(&sup, AgentEvent::BindingCreated {
        session: p::NativeSessionId::new("unasked-session"),
        replaces: Some(p::NativeSessionId::new(FakeAgent::SESSION_ID)),
    });
    assert!(sup.state.lock().binding.is_none());
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Live);
    f.runtime.stop(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)));
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Exited);
    assert!(!f.live.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { message, .. } if message.starts_with("Stop failed"))));
}

#[test]
fn repeated_identical_warnings_are_logged_once_then_hourly() {
    let limiter = WarnLimiter::default();
    let now = std::time::Instant::now();
    assert!(limiter.allow_at("a", "storage", now));
    assert!(!limiter.allow_at("a", "storage", now + Duration::from_secs(60)));
    assert!(limiter.allow_at("b", "storage", now + Duration::from_secs(60)));
    assert!(limiter.allow_at("a", "network", now + Duration::from_secs(61)));
    assert!(!limiter.allow_at("a", "network", now + Duration::from_secs(120)));
    assert!(limiter.allow_at("a", "network", now + Duration::from_secs(3_700)));
    limiter.clear("a");
    assert!(limiter.allow_at("a", "network", now + Duration::from_secs(3_701)));
}
#[tokio::test]
async fn entering_a_branch_wakes_the_owner_watch_before_the_binding_changes() {
    let f = Fixture::new();
    let sup = f.start().await;
    f.entry(&sup);
    let binding = sup.state.lock().binding.clone();
    let mut owner = sup.ownership();
    let _ = owner.borrow_and_update();
    let held = f.agent.gate(OpKind::BranchFrom);
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let branch = tokio::spawn(async move { runtime.branch(&thread, "user-entry".into()).await });
    notified(&held.entered).await;
    // The native branch is held before any binding replacement.
    assert!(owner.has_changed().unwrap(), "entering branching wakes captured native owners");
    assert!(sup.state.lock().branching);
    assert_eq!(sup.state.lock().binding, binding, "the binding has not been replaced yet");
    held.release.add_permits(1);
    let _ = branch.await.unwrap();
    assert!(!sup.state.lock().branching);
}

#[path = "message_queue_tests.rs"]
mod message_queue_tests;

/// Stop and Send acceptance never wait for WAL reclamation (#275 review).
/// With Core's read pool held closed, as the checkpointer holds it while it
/// resets the WAL, an ordinary read waits, but Send, Answer and a settings
/// change are accepted and Stop preempts, also while racing an Answer or a
/// Delete for the acceptance lock, each within a fixed budget, and a task on
/// the only async worker keeps running throughout: their Core work runs on
/// the blocking pool and their reads preempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn stop_and_send_acceptance_never_wait_behind_wal_reclamation() {
    const BUDGET: Duration = Duration::from_millis(750);
    let f = Fixture::persistent();
    let sup = f.start().await;
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    for request in ["first-input", "racing-input"] {
        f.event(&sup, AgentEvent::InputRequested { request: p::NativeRequestId::new(request), title: "Confirm".into(), input: p::InputKind::Confirm { message: "Proceed?".into() }, timeout_ms: None });
    }
    let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ticker = tokio::spawn({
        let ticks = ticks.clone();
        async move {
            loop {
                tokio::time::sleep(Duration::from_millis(5)).await;
                ticks.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    // Holds the pool closed until told, or for 5 s, off the async worker.
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    let (reopen, reopen_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn({
        let core = f.runtime.core.clone();
        move || {
            let closed = core.reads_for_test().expect("a file-backed Core pools its reads")
                .close_for_test(Duration::from_secs(5)).expect("the pool closed");
            closed_tx.send(()).unwrap();
            let _ = reopen_rx.recv_timeout(Duration::from_secs(5));
            drop(closed);
        }
    });
    tokio::task::spawn_blocking(move || closed_rx.recv().unwrap()).await.unwrap();
    let ordinary = tokio::task::spawn_blocking({
        let (runtime, thread) = (f.runtime.clone(), f.other.clone());
        move || runtime.summary(&thread).map(|_| ())
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!ordinary.is_finished(), "an ordinary read waits while the pool is closed");
    let before = ticks.load(Ordering::SeqCst);
    let started = std::time::Instant::now();
    let mut waits = Vec::new();
    let at = std::time::Instant::now();
    f.runtime.send(&f.thread, "accepted while reclaiming".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    waits.push(("Send acceptance", at.elapsed()));
    let at = std::time::Instant::now();
    f.runtime.answer(&f.thread, "first-input".into(), ui::InputAnswer::Confirmed { confirmed: true }).await.unwrap();
    waits.push(("Answer", at.elapsed()));
    let at = std::time::Instant::now();
    f.runtime.set_auto_compaction(&f.thread, Some(true)).await.unwrap();
    waits.push(("the settings change", at.elapsed()));
    // Stop races an Answer for the acceptance lock; neither waits behind
    // reclamation while holding it. The Answer's outcome is not the point.
    let at = std::time::Instant::now();
    let (_answered, stopped) = tokio::join!(
        f.runtime.answer(&f.thread, "racing-input".into(), ui::InputAnswer::Confirmed { confirmed: true }),
        f.runtime.stop(&f.thread),
    );
    stopped.unwrap();
    waits.push(("Stop racing Answer", at.elapsed()));
    // Delete races Stop for the same lock: the tombstone commits under it,
    // and neither waits behind reclamation. Stop finds no thread if it loses.
    let at = std::time::Instant::now();
    let (deleted, _stopped) = tokio::join!(f.runtime.delete_thread(&f.thread), f.runtime.stop(&f.thread));
    let cleanup = deleted.unwrap();
    waits.push(("Delete racing Stop", at.elapsed()));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let progressed = ticks.load(Ordering::SeqCst) - before;
    let still_closed = !ordinary.is_finished();
    // The holder reopens by itself after 5 s if this test failed to.
    let _ = reopen.send(());
    holder.join().unwrap();
    ordinary.await.unwrap().unwrap();
    ticker.abort();
    assert!(still_closed, "the pool stayed closed while Stop and acceptance ran");
    for (command, waited) in waits {
        assert!(waited < BUDGET, "{command} waited {waited:?} behind reclamation");
    }
    assert!(progressed >= 10, "the async worker ticked {progressed} times in {:?}", started.elapsed());
    tokio::time::timeout(Duration::from_secs(10), cleanup).await.expect("the deleted thread's agent stopped after the pool reopened").unwrap();
    assert_ne!(sup.state.lock().live.process, ui::ProcessState::Live);
}
