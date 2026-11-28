//! A scriptable fake agent adapter (ARCHITECTURE.md section 1, testing).
//!
//! `FakeAgent` implements `noli_protocol::Agent` in-process. Tests queue
//! per-operation replies (results or errors, each optionally preceded by
//! events), push arbitrary events, and read back which operations arrived and
//! in what order. The `noli-fake-adapter` binary serves the same fake over
//! stdio so the child-process transport can be tested against a real child.
//!
//! Unscripted operations get a small, deterministic default behavior:
//! - an operation whose capability is unavailable fails with
//!   `AgentError::Capability`;
//! - other operations before `start`, or after `stop`, fail with
//!   `AgentError::Conflict` (`status` always answers);
//! - `start`/`resume` return `started` and emit `session.status` idle;
//! - `send` emits `turn.started` and `turn.ended` for the client turn ID;
//! - `stop` emits `session.status` stopped and ends every event stream.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use futures::channel::mpsc;
use futures::stream::{BoxStream, StreamExt};
use noli_protocol::{
    AdapterInfo, Agent, AgentError, AgentEvent, Capabilities, Capability, CapabilityState,
    HistoryPage, NativeSessionId, Operation, OperationResult, Outcome, PROTOCOL_VERSION,
    ProviderId, QueueState, ResumeHandle, SessionState, SessionStatus, TurnEnd, UnavailableReason,
};
use parking_lot::{Mutex, MutexGuard};
use serde::{Deserialize, Serialize};

/// The operation kinds, named the same way as the wire tag (`op`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpKind {
    Start,
    Resume,
    Stop,
    Status,
    Synchronize,
    ThreadControlReply,
    Send,
    Interrupt,
    Steer,
    FollowUp,
    Answer,
    InputActivity,
    ReadHistory,
    BranchFrom,
    ListModels,
    SetModel,
    SetThinking,
    Compact,
    Handoff,
    ListCommands,
    AgentsList,
    AgentsOutput,
    AgentsSteer,
    AgentsFollowUp,
    AgentsTurn,
    AgentsKill,
    CancelJob,
    NativeControl,
}

impl OpKind {
    pub fn of(operation: &Operation) -> Self {
        match operation {
            Operation::Start { .. } => OpKind::Start,
            Operation::Resume { .. } => OpKind::Resume,
            Operation::Stop => OpKind::Stop,
            Operation::Status => OpKind::Status,
            Operation::Synchronize { .. } => OpKind::Synchronize,
            Operation::ThreadControlReply { .. } => OpKind::ThreadControlReply,
            Operation::Send { .. } => OpKind::Send,
            Operation::Interrupt => OpKind::Interrupt,
            Operation::Steer { .. } => OpKind::Steer,
            Operation::FollowUp { .. } => OpKind::FollowUp,
            Operation::Answer { .. } => OpKind::Answer,
            Operation::InputActivity { .. } => OpKind::InputActivity,
            Operation::ReadHistory { .. } => OpKind::ReadHistory,
            Operation::BranchFrom { .. } => OpKind::BranchFrom,
            Operation::ListModels => OpKind::ListModels,
            Operation::SetModel { .. } => OpKind::SetModel,
            Operation::SetThinking { .. } => OpKind::SetThinking,
            Operation::Compact { .. } => OpKind::Compact,
            Operation::Handoff { .. } => OpKind::Handoff,
            Operation::ListCommands => OpKind::ListCommands,
            Operation::AgentsList { .. } => OpKind::AgentsList,
            Operation::AgentsOutput { .. } => OpKind::AgentsOutput,
            Operation::AgentsSteer { .. } => OpKind::AgentsSteer,
            Operation::AgentsFollowUp { .. } => OpKind::AgentsFollowUp,
            Operation::AgentsTurn { .. } => OpKind::AgentsTurn,
            Operation::AgentsKill { .. } => OpKind::AgentsKill,
            Operation::CancelJob { .. } => OpKind::CancelJob,
            Operation::NativeControl { .. } => OpKind::NativeControl,
        }
    }
}

/// What the fake does when it receives one operation: emit `events` in order,
/// then reply with `outcome`. A scripted reply bypasses the default behavior
/// entirely, including session state changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    #[serde(default)]
    pub events: Vec<AgentEvent>,
    pub outcome: Outcome,
}

impl Reply {
    pub fn result(result: Result<OperationResult, AgentError>) -> Self {
        Self {
            events: Vec::new(),
            outcome: result.into(),
        }
    }
}

/// One scripted reply, consumed by the next operation of kind `op`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptedReply {
    pub op: OpKind,
    #[serde(flatten)]
    pub reply: Reply,
}

/// A whole script, in a form that also travels as JSON (the binary reads it
/// from `NOLI_FAKE_SCRIPT`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FakeScript {
    /// Capabilities reported by `start`. Defaults to [`FakeAgent::default_capabilities`].
    #[serde(default)]
    pub capabilities: Option<Capabilities>,
    /// Replies in order; each is consumed by the next operation of its kind.
    #[serde(default)]
    pub replies: Vec<ScriptedReply>,
}

#[derive(Debug)]
struct State {
    capabilities: Capabilities,
    replies: HashMap<OpKind, VecDeque<Reply>>,
    received: Vec<Operation>,
    subscribers: Vec<mpsc::UnboundedSender<AgentEvent>>,
    started: bool,
    stopped: bool,
}

impl State {
    fn emit(&mut self, event: AgentEvent) {
        self.subscribers
            .retain(|tx| tx.unbounded_send(event.clone()).is_ok());
    }
}

/// The fake adapter. Cloning gives another handle to the same fake, so a test
/// can keep one handle while the code under test owns another.
#[derive(Debug, Clone)]
pub struct FakeAgent {
    info: AdapterInfo,
    state: Arc<Mutex<State>>,
}

impl Default for FakeAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeAgent {
    pub const SESSION_ID: &'static str = "fake-session-1";

    pub fn new() -> Self {
        Self::from_script(FakeScript::default())
    }

    pub fn from_script(script: FakeScript) -> Self {
        let mut replies: HashMap<OpKind, VecDeque<Reply>> = HashMap::new();
        for scripted in script.replies {
            replies
                .entry(scripted.op)
                .or_default()
                .push_back(scripted.reply);
        }
        Self {
            info: AdapterInfo {
                provider: ProviderId::new("fake"),
                protocol_version: PROTOCOL_VERSION,
                adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            state: Arc::new(Mutex::new(State {
                capabilities: script
                    .capabilities
                    .unwrap_or_else(Self::default_capabilities),
                replies,
                received: Vec::new(),
                subscribers: Vec::new(),
                started: false,
                stopped: false,
            })),
        }
    }

    /// Interrupt, answer-input and read-history available; everything else
    /// unavailable, so capability gating is always exercised.
    pub fn default_capabilities() -> Capabilities {
        let mut caps = Capabilities::none(
            UnavailableReason::NotSupported,
            "not scripted in the fake adapter",
        );
        for cap in [
            Capability::Interrupt,
            Capability::AnswerInput,
            Capability::ReadHistory,
        ] {
            caps.set(
                cap,
                CapabilityState::Available {
                    detail: "fake".into(),
                },
            );
        }
        caps
    }

    /// Overrides the reported adapter info (to test hosts against a
    /// misbehaving adapter).
    pub fn with_info(mut self, info: AdapterInfo) -> Self {
        self.info = info;
        self
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock()
    }

    /// Queues `reply` for the next operation of kind `op`.
    pub fn queue(&self, op: OpKind, reply: Reply) {
        self.lock().replies.entry(op).or_default().push_back(reply);
    }

    pub fn queue_result(&self, op: OpKind, result: Result<OperationResult, AgentError>) {
        self.queue(op, Reply::result(result));
    }

    /// Emits `event` to every current subscriber.
    pub fn push_event(&self, event: AgentEvent) {
        self.lock().emit(event);
    }

    /// Replaces the capability map and emits `capabilities.changed`.
    pub fn set_capabilities(&self, capabilities: Capabilities) {
        let mut state = self.lock();
        state.capabilities = capabilities.clone();
        state.emit(AgentEvent::CapabilitiesChanged { capabilities });
    }

    /// Every operation received, in arrival order.
    pub fn received(&self) -> Vec<Operation> {
        self.lock().received.clone()
    }

    fn default_reply(
        state: &mut State,
        operation: &Operation,
    ) -> Result<OperationResult, AgentError> {
        if let Some(cap) = operation.required_capability()
            && let Some(CapabilityState::Unavailable { reason, detail }) =
                state.capabilities.get(cap)
        {
            return Err(AgentError::Capability {
                message: format!("{cap:?} unavailable ({reason:?}): {detail}"),
            });
        }
        let needs_session = !matches!(
            operation,
            Operation::Start { .. } | Operation::Resume { .. } | Operation::Status
        );
        if needs_session && (!state.started || state.stopped) {
            return Err(AgentError::Conflict {
                message: "no active session".into(),
            });
        }
        match operation {
            Operation::Start { .. } | Operation::Resume { .. } => {
                if state.started {
                    return Err(AgentError::Conflict {
                        message: "session already started".into(),
                    });
                }
                state.started = true;
                state.emit(AgentEvent::SessionStatus {
                    status: SessionStatus::Idle,
                });
                Ok(OperationResult::Started {
                    session: NativeSessionId::new(Self::SESSION_ID),
                    handle: ResumeHandle(serde_json::json!({ "session": Self::SESSION_ID })),
                    capabilities: state.capabilities.clone(),
                })
            }
            Operation::Stop => {
                state.stopped = true;
                state.emit(AgentEvent::SessionStatus {
                    status: SessionStatus::Stopped,
                });
                state.subscribers.clear();
                Ok(OperationResult::Done)
            }
            Operation::Status => {
                let status = match (state.started, state.stopped) {
                    (_, true) => SessionStatus::Stopped,
                    (true, false) => SessionStatus::Idle,
                    (false, false) => SessionStatus::Starting,
                };
                Ok(OperationResult::Status {
                    state: session_state(status),
                })
            }
            Operation::Synchronize { token } => {
                state.emit(AgentEvent::Synchronized { token: *token });
                Ok(OperationResult::Done)
            }
            Operation::Send { turn, .. } => {
                state.emit(AgentEvent::TurnStarted {
                    turn: Some(turn.clone()),
                });
                state.emit(AgentEvent::TurnEnded {
                    turn: Some(turn.clone()),
                    end: TurnEnd::Completed,
                    error: None,
                });
                Ok(OperationResult::Done)
            }
            Operation::ReadHistory { .. } => Ok(OperationResult::History {
                page: HistoryPage {
                    entries: Vec::new(),
                    leaf: None,
                },
            }),
            Operation::BranchFrom { entry } => {
                let session = NativeSessionId::new(format!("fake-branch-{entry}"));
                state.emit(AgentEvent::BindingCreated {
                    session: session.clone(),
                    replaces: Some(NativeSessionId::new(Self::SESSION_ID)),
                });
                Ok(OperationResult::Branched {
                    handle: ResumeHandle(serde_json::json!({ "session": session.as_str() })),
                    session,
                    editor_text: None,
                })
            }
            Operation::ListModels => Ok(OperationResult::Models { models: Vec::new() }),
            Operation::ListCommands => Ok(OperationResult::Commands {
                commands: Vec::new(),
            }),
            Operation::AgentsList { .. }
            | Operation::AgentsOutput { .. }
            | Operation::AgentsSteer { .. }
            | Operation::AgentsFollowUp { .. }
            | Operation::AgentsTurn { .. }
            | Operation::AgentsKill { .. }
            | Operation::CancelJob { .. } => Err(AgentError::Capability {
                message: "Fake adapter has no child bridge".into(),
            }),
            Operation::NativeControl { .. } => Err(AgentError::Capability {
                message: "Fake adapter has no native OMP runtime; script the actual response and binding events".into(),
            }),
            Operation::Interrupt
            | Operation::ThreadControlReply { .. }
            | Operation::Steer { .. }
            | Operation::FollowUp { .. }
            | Operation::Answer { .. }
            | Operation::InputActivity { .. }
            | Operation::SetModel { .. }
            | Operation::SetThinking { .. }
            | Operation::Compact { .. }
            | Operation::Handoff { .. } => Ok(OperationResult::Done),
        }
    }
}

/// The live state the fake reports: just a status, everything else empty.
fn session_state(status: SessionStatus) -> SessionState {
    SessionState {
        status,
        model: None,
        thinking: None,
        queue: QueueState::default(),
        context: None,
        session_name: None,
        tokens_per_second: None,
        native_settlement: None,
        todo_phases: Vec::new(),
        goal: None,
    }
}

#[async_trait::async_trait]
impl Agent for FakeAgent {
    fn info(&self) -> AdapterInfo {
        self.info.clone()
    }

    async fn execute(&self, operation: Operation) -> Result<OperationResult, AgentError> {
        let mut state = self.lock();
        state.received.push(operation.clone());
        let scripted = state
            .replies
            .get_mut(&OpKind::of(&operation))
            .and_then(VecDeque::pop_front);
        match scripted {
            Some(reply) => {
                for event in reply.events {
                    state.emit(event);
                }
                reply.outcome.into()
            }
            None => Self::default_reply(&mut state, &operation),
        }
    }

    fn events(&self) -> BoxStream<'static, AgentEvent> {
        let (tx, rx) = mpsc::unbounded();
        let mut state = self.lock();
        if !state.stopped {
            state.subscribers.push(tx);
        }
        rx.boxed()
    }
}

#[cfg(test)]
mod tests {
    use noli_protocol::{ApprovalPolicy, NoticeLevel, SessionConfig, TurnId};

    use super::*;

    fn start() -> Operation {
        Operation::Start {
            config: SessionConfig {
                working_dir: std::env::temp_dir(),
                env: Vec::new(),
                approval: ApprovalPolicy::AgentDefault,
                model: None,
                thinking: None,
            },
        }
    }

    #[tokio::test]
    async fn native_controls_require_scripted_real_outcomes() {
        let fake = FakeAgent::new();
        fake.execute(start()).await.unwrap();
        let action = Operation::NativeControl { action: noli_protocol::NativeSessionAction::GoalGet };
        assert_eq!(OpKind::of(&action), OpKind::NativeControl);
        assert!(matches!(fake.execute(action.clone()).await, Err(AgentError::Capability { .. })));
        let data = serde_json::json!({"goal":null,"state":null});
        fake.queue_result(OpKind::NativeControl, Ok(OperationResult::NativeControl { data: data.clone() }));
        assert_eq!(fake.execute(action).await.unwrap(), OperationResult::NativeControl { data });
    }

    #[tokio::test]
    async fn scripted_replies_are_consumed_per_operation_kind_in_order() {
        let fake = FakeAgent::new();
        fake.queue_result(
            OpKind::Status,
            Err(AgentError::Agent {
                message: "first".into(),
            }),
        );
        fake.queue_result(
            OpKind::Status,
            Ok(OperationResult::Status {
                state: session_state(SessionStatus::Retrying),
            }),
        );
        // A scripted reply for another kind must not be consumed by `status`.
        fake.queue_result(
            OpKind::Stop,
            Err(AgentError::Internal {
                message: "stop".into(),
            }),
        );

        assert_eq!(
            fake.execute(Operation::Status).await,
            Err(AgentError::Agent {
                message: "first".into()
            })
        );
        assert_eq!(
            fake.execute(Operation::Status).await,
            Ok(OperationResult::Status {
                state: session_state(SessionStatus::Retrying)
            })
        );
        // Queue exhausted: default behavior again.
        assert_eq!(
            fake.execute(Operation::Status).await,
            Ok(OperationResult::Status {
                state: session_state(SessionStatus::Starting)
            })
        );
        assert_eq!(
            fake.execute(Operation::Stop).await,
            Err(AgentError::Internal {
                message: "stop".into()
            })
        );
    }

    #[tokio::test]
    async fn received_records_every_operation_in_order_including_failures() {
        let fake = FakeAgent::new();
        let send = Operation::Send {
            turn: TurnId::new("t"),
            text: "hi".into(),
            images: vec![],
        };
        let steer = Operation::Steer {
            text: "x".into(),
            images: vec![],
        };
        assert!(matches!(
            fake.execute(send.clone()).await,
            Err(AgentError::Conflict { .. })
        ));
        fake.execute(start()).await.expect("start");
        assert!(matches!(
            fake.execute(steer.clone()).await,
            Err(AgentError::Capability { .. })
        ));
        assert_eq!(fake.received(), vec![send, start(), steer]);
    }

    #[tokio::test]
    async fn unavailable_capability_is_refused_until_it_changes() {
        let fake = FakeAgent::new();
        fake.execute(start()).await.expect("start");
        let steer = Operation::Steer {
            text: "x".into(),
            images: vec![],
        };
        assert!(matches!(
            fake.execute(steer.clone()).await,
            Err(AgentError::Capability { .. })
        ));

        let mut events = fake.events();
        let mut caps = FakeAgent::default_capabilities();
        caps.set(
            Capability::Steer,
            CapabilityState::Available {
                detail: "now".into(),
            },
        );
        fake.set_capabilities(caps.clone());
        assert_eq!(
            events.next().await,
            Some(AgentEvent::CapabilitiesChanged { capabilities: caps })
        );
        assert_eq!(fake.execute(steer).await, Ok(OperationResult::Done));
    }

    #[tokio::test]
    async fn scripted_events_precede_the_reply_and_stop_ends_streams() {
        let fake = FakeAgent::new();
        let mut events = fake.events();
        let notice = AgentEvent::Notice {
            level: NoticeLevel::Info,
            message: "n".into(),
            source: None,
        };
        fake.queue(
            OpKind::Start,
            Reply {
                events: vec![notice.clone()],
                outcome: Outcome::Ok {
                    result: OperationResult::Done,
                },
            },
        );
        assert_eq!(fake.execute(start()).await, Ok(OperationResult::Done));
        fake.push_event(AgentEvent::HistoryResyncRequired);
        assert_eq!(events.next().await, Some(notice));
        assert_eq!(events.next().await, Some(AgentEvent::HistoryResyncRequired));

        // The scripted start bypassed session state, so stop is still a conflict.
        assert!(matches!(
            fake.execute(Operation::Stop).await,
            Err(AgentError::Conflict { .. })
        ));
        fake.execute(start()).await.expect("start");
        fake.execute(Operation::Stop).await.expect("stop");
        let rest: Vec<_> = events.collect().await;
        assert_eq!(
            rest,
            vec![
                AgentEvent::SessionStatus {
                    status: SessionStatus::Idle
                },
                AgentEvent::SessionStatus {
                    status: SessionStatus::Stopped
                },
            ]
        );
        assert_eq!(
            fake.events().next().await,
            None,
            "subscribing after stop yields an ended stream"
        );
    }

    #[test]
    fn script_round_trips_as_json() {
        let script = FakeScript {
            capabilities: Some(Capabilities::none(UnavailableReason::Missing, "x")),
            replies: vec![ScriptedReply {
                op: OpKind::Send,
                reply: Reply {
                    events: vec![AgentEvent::HistoryResyncRequired],
                    outcome: Outcome::Err {
                        error: AgentError::Conflict {
                            message: "busy".into(),
                        },
                    },
                },
            }],
        };
        let text = serde_json::to_string(&script).expect("serialize");
        assert_eq!(
            serde_json::from_str::<FakeScript>(&text).expect("parse"),
            script
        );
    }
}
