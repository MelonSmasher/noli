//! Conformance suite for agent adapters (ARCHITECTURE.md section 1, testing).
//!
//! The suite is transport-agnostic: it drives any `noli_protocol::Agent`
//! built by an [`AgentFactory`], so the same checks run against an adapter
//! in-process and through the child-process transport.
//!
//! Some checks need the adapter to misbehave on cue (fail an operation with a
//! given error, emit given events). They ask the factory for a [`Scenario`];
//! a factory for a scriptable adapter translates it into that adapter's
//! script. Every check runs on a fresh agent and has a time limit, so one
//! broken behavior can't hang or poison the rest.
//!
//! Checks report failures as values ([`CheckReport`]), never by panicking, so
//! a test can assert that a broken adapter is caught.

use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures::FutureExt;
use futures::stream::{BoxStream, StreamExt};
use noli_protocol::{
    Agent, AgentError, AgentEvent, ApprovalPolicy, Capability, CapabilityState, DeltaKind,
    InputAnswer, MessageRole, NativeEntryId, NativeMessageId, NativeRequestId, NativeToolCallId,
    NoticeLevel, Operation, OperationResult, PROTOCOL_VERSION, ResumeHandle,
    SessionConfig, TurnEnd, TurnId,
};

/// What a check needs the adapter to do, beyond its normal behavior.
#[derive(Debug, Clone, PartialEq)]
pub enum Scenario {
    /// The adapter as it normally behaves.
    Plain,
    /// The first `send` fails with exactly this error. Later sends behave
    /// normally.
    SendFails(AgentError),
    /// `start` emits exactly these events, in this order, before it returns
    /// `started`.
    EventsOnStart(Vec<AgentEvent>),
}

/// Builds a fresh agent for one check.
#[async_trait::async_trait]
pub trait AgentFactory: Send + Sync {
    async fn create(&self, scenario: Scenario) -> Result<Box<dyn Agent>, String>;
}

/// The outcome of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    pub check: &'static str,
    /// `Err` carries a human-readable reason.
    pub result: Result<(), String>,
}

impl CheckReport {
    pub fn passed(&self) -> bool {
        self.result.is_ok()
    }
}

/// Per-check time limit and how long to wait for an event that should come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SuiteConfig {
    pub check_timeout: Duration,
    pub event_timeout: Duration,
}

impl Default for SuiteConfig {
    fn default() -> Self {
        Self {
            check_timeout: Duration::from_secs(10),
            event_timeout: Duration::from_secs(2),
        }
    }
}

type CheckFn = for<'a> fn(
    &'a dyn AgentFactory,
    SuiteConfig,
) -> futures::future::BoxFuture<'a, Result<(), String>>;

/// Every check, by name. Names are stable so tests can assert on them.
pub const CHECKS: &[(&str, CheckFn)] = &[
    ("info_reports_protocol_version", |f, c| {
        info_reports_protocol_version(f, c).boxed()
    }),
    ("start_reports_complete_capabilities", |f, c| {
        start_reports_complete_capabilities(f, c).boxed()
    }),
    (
        "unavailable_operations_fail_with_capability_error",
        |f, c| unavailable_operations_fail(f, c).boxed(),
    ),
    ("events_are_delivered_in_order", |f, c| {
        events_are_delivered_in_order(f, c).boxed()
    }),
    ("errors_round_trip", |f, c| errors_round_trip(f, c).boxed()),
    ("send_is_delivered_exactly_once", |f, c| {
        send_is_delivered_exactly_once(f, c).boxed()
    }),
    ("failed_send_is_not_retried", |f, c| {
        failed_send_is_not_retried(f, c).boxed()
    }),
];

/// Runs every check against agents from `factory`.
pub async fn run_suite(factory: &dyn AgentFactory, config: SuiteConfig) -> Vec<CheckReport> {
    let mut reports = Vec::with_capacity(CHECKS.len());
    for (check, run) in CHECKS {
        let guarded = AssertUnwindSafe(run(factory, config)).catch_unwind();
        let result = match tokio::time::timeout(config.check_timeout, guarded).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("the adapter panicked".to_owned()),
            Err(_) => Err(format!("timed out after {:?}", config.check_timeout)),
        };
        reports.push(CheckReport { check, result });
    }
    reports
}

/// Panics with every failure listed when any check failed.
pub fn assert_all_passed(reports: &[CheckReport]) {
    let failures: Vec<String> = reports
        .iter()
        .filter_map(|r| r.result.as_ref().err().map(|e| format!("{}: {e}", r.check)))
        .collect();
    assert!(
        failures.is_empty(),
        "conformance failures:\n{}",
        failures.join("\n")
    );
}

/// The session config every check starts with.
pub fn session_config() -> SessionConfig {
    SessionConfig {
        working_dir: std::env::temp_dir(),
        env: Vec::new(),
        approval: ApprovalPolicy::AgentDefault,
        model: None,
        thinking: None,
    }
}

fn start_op() -> Operation {
    Operation::Start {
        config: session_config(),
    }
}

async fn create(factory: &dyn AgentFactory, scenario: Scenario) -> Result<Box<dyn Agent>, String> {
    factory
        .create(scenario)
        .await
        .map_err(|e| format!("factory failed: {e}"))
}

async fn start(agent: &dyn Agent) -> Result<noli_protocol::Capabilities, String> {
    match agent.execute(start_op()).await {
        Ok(OperationResult::Started { capabilities, .. }) => Ok(capabilities),
        Ok(other) => Err(format!("start returned {other:?}, expected started")),
        Err(e) => Err(format!("start failed: {e}")),
    }
}

/// Waits until `pred` matches an event, collecting everything seen on the way.
async fn collect_until(
    events: &mut BoxStream<'static, AgentEvent>,
    limit: Duration,
    mut pred: impl FnMut(&AgentEvent) -> bool,
) -> Result<Vec<AgentEvent>, Vec<AgentEvent>> {
    let mut seen = Vec::new();
    let found = tokio::time::timeout(limit, async {
        while let Some(event) = events.next().await {
            let done = pred(&event);
            seen.push(event);
            if done {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    if found { Ok(seen) } else { Err(seen) }
}

/// Everything already delivered, without waiting.
fn drain_ready(events: &mut BoxStream<'static, AgentEvent>, into: &mut Vec<AgentEvent>) {
    while let Some(Some(event)) = events.next().now_or_never() {
        into.push(event);
    }
}

/// A round trip after which every event caused by earlier operations has been
/// delivered.
async fn barrier(agent: &dyn Agent) -> Result<(), String> {
    match agent.execute(Operation::Status).await {
        Ok(OperationResult::Status { .. }) => Ok(()),
        other => Err(format!("status returned {other:?}")),
    }
}

async fn info_reports_protocol_version(
    factory: &dyn AgentFactory,
    _: SuiteConfig,
) -> Result<(), String> {
    let agent = create(factory, Scenario::Plain).await?;
    let version = agent.info().protocol_version;
    if version == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(format!(
            "info reports protocol {version}, expected {PROTOCOL_VERSION}"
        ))
    }
}

async fn start_reports_complete_capabilities(
    factory: &dyn AgentFactory,
    _: SuiteConfig,
) -> Result<(), String> {
    let agent = create(factory, Scenario::Plain).await?;
    let caps = start(agent.as_ref()).await?;
    let missing: Vec<Capability> = Capability::ALL
        .into_iter()
        .filter(|c| caps.get(*c).is_none())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("capability map is missing {missing:?}"))
    }
}

/// One operation that needs `capability`, or `None` when no operation does.
fn operation_needing(capability: Capability) -> Option<Operation> {
    let op = match capability {
        Capability::Resume => Operation::Resume {
            config: session_config(),
            handle: ResumeHandle(serde_json::Value::Null),
            history_since: None,
            history_before: Vec::new(),
        },
        Capability::Interrupt => Operation::Interrupt,
        Capability::Steer => Operation::Steer {
            text: "conformance".into(),
            images: vec![],
        },
        Capability::FollowUp => Operation::FollowUp {
            text: "conformance".into(),
            images: vec![],
        },
        Capability::AnswerInput => Operation::Answer {
            request: NativeRequestId::new("conformance-request"),
            answer: InputAnswer::Cancelled,
        },
        Capability::ReadHistory => Operation::ReadHistory { since: None },
        Capability::BranchFrom => Operation::BranchFrom {
            entry: NativeEntryId::new("conformance-entry"),
        },
        Capability::ModelSwitch => Operation::ListModels,
        Capability::ThinkingLevels => Operation::SetThinking {
            level: "conformance".into(),
        },
        Capability::Compact => Operation::Compact { instructions: None },
        Capability::Handoff => Operation::Handoff { instructions: None },
        Capability::SlashCommands => Operation::ListCommands,
        Capability::NativeControl => Operation::NativeControl { action: noli_protocol::NativeSessionAction::GoalGet },
        Capability::Subagents => return None,
    };
    debug_assert_eq!(op.required_capability(), Some(capability));
    Some(op)
}

async fn unavailable_operations_fail(
    factory: &dyn AgentFactory,
    _: SuiteConfig,
) -> Result<(), String> {
    let agent = create(factory, Scenario::Plain).await?;
    let caps = start(agent.as_ref()).await?;
    let mut problems = Vec::new();
    for (capability, state) in &caps.0 {
        if let CapabilityState::Unavailable { .. } = state
            && let Some(op) = operation_needing(*capability)
        {
            match AssertUnwindSafe(agent.execute(op)).catch_unwind().await {
                Ok(Err(AgentError::Capability { .. })) => {}
                Ok(other) => problems.push(format!(
                    "{capability:?} is unavailable but the operation gave {other:?}"
                )),
                Err(_) => problems.push(format!(
                    "{capability:?} is unavailable and the operation panicked"
                )),
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

/// A varied, recognizable sequence: every item is unique, so the scripted
/// events can be picked out among whatever else the adapter emits.
fn ordered_events() -> Vec<AgentEvent> {
    let message = NativeMessageId::new("conformance-message");
    let mut events = vec![
        AgentEvent::TurnStarted {
            turn: Some(TurnId::new("conformance-order")),
        },
        AgentEvent::MessageStarted {
            message: message.clone(),
            role: MessageRole::Assistant,
        },
    ];
    events.extend((0..16).map(|i| AgentEvent::MessageDelta {
        message: message.clone(),
        block: 0,
        kind: DeltaKind::Text,
        text: format!("chunk-{i}"),
    }));
    events.extend([
        AgentEvent::ToolStarted {
            call: NativeToolCallId::new("conformance-call"),
            name: "read".into(),
            arguments: serde_json::json!({ "path": "conformance" }),
            intent: None,
        },
        AgentEvent::ToolUpdated {
            call: NativeToolCallId::new("conformance-call"),
            output: "conformance-output".into(),
        },
        AgentEvent::ToolCompleted {
            call: NativeToolCallId::new("conformance-call"),
            is_error: false,
            interruption: None,
        },
        AgentEvent::MessageCompleted { message },
        AgentEvent::Notice {
            level: NoticeLevel::Warning,
            message: "conformance-notice".into(),
            source: None,
        },
        AgentEvent::TurnEnded {
            turn: Some(TurnId::new("conformance-order")),
            end: TurnEnd::Completed,
            error: None,
        },
    ]);
    events
}

async fn events_are_delivered_in_order(
    factory: &dyn AgentFactory,
    config: SuiteConfig,
) -> Result<(), String> {
    let expected = ordered_events();
    let agent = create(factory, Scenario::EventsOnStart(expected.clone())).await?;
    let mut events = agent.events();
    start(agent.as_ref()).await?;
    let last = expected.last().cloned();
    let seen = collect_until(&mut events, config.event_timeout, |e| {
        Some(e) == last.as_ref()
    })
    .await;
    let seen = match seen {
        Ok(seen) | Err(seen) => seen,
    };
    let scripted: Vec<&AgentEvent> = seen.iter().filter(|e| expected.contains(e)).collect();
    if scripted.iter().copied().eq(expected.iter()) {
        Ok(())
    } else {
        Err(format!(
            "expected {} scripted events in order, got {scripted:?}",
            expected.len()
        ))
    }
}

/// One error of every class, with messages that survive only an exact
/// round trip.
fn every_error() -> Vec<AgentError> {
    vec![
        AgentError::Input {
            message: "conformance input: \"quoted\" \u{e9}".into(),
        },
        AgentError::Capability {
            message: "conformance capability".into(),
        },
        AgentError::Conflict {
            message: "conformance conflict\nsecond line".into(),
        },
        AgentError::Agent {
            message: "conformance agent".into(),
        },
        AgentError::Transport {
            message: "conformance transport".into(),
        },
        AgentError::Internal {
            message: "conformance internal".into(),
        },
    ]
}

fn send_op(turn: &str) -> Operation {
    Operation::Send {
        turn: TurnId::new(turn),
        text: "conformance".into(),
        images: vec![],
    }
}

async fn errors_round_trip(factory: &dyn AgentFactory, _: SuiteConfig) -> Result<(), String> {
    for error in every_error() {
        let agent = create(factory, Scenario::SendFails(error.clone())).await?;
        start(agent.as_ref()).await?;
        match agent.execute(send_op("conformance-error")).await {
            Err(got) if got == error => {}
            other => return Err(format!("expected {error:?}, got {other:?}")),
        }
    }
    Ok(())
}

fn turn_started_count(events: &[AgentEvent], turn: &TurnId) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AgentEvent::TurnStarted { turn: Some(t) } if t == turn))
        .count()
}

async fn send_is_delivered_exactly_once(
    factory: &dyn AgentFactory,
    config: SuiteConfig,
) -> Result<(), String> {
    let agent = create(factory, Scenario::Plain).await?;
    start(agent.as_ref()).await?;
    let mut events = agent.events();
    let turn = TurnId::new("conformance-once");
    agent
        .execute(send_op(turn.as_str()))
        .await
        .map_err(|e| format!("send failed: {e}"))?;
    let ended =
        |e: &AgentEvent| matches!(e, AgentEvent::TurnEnded { turn: Some(t), .. } if *t == turn);
    let mut seen = collect_until(&mut events, config.event_timeout, ended)
        .await
        .map_err(|seen| format!("no turn.ended for the turn; saw {seen:?}"))?;
    barrier(agent.as_ref()).await?;
    drain_ready(&mut events, &mut seen);
    match turn_started_count(&seen, &turn) {
        1 => Ok(()),
        n => Err(format!("turn.started for one send arrived {n} times")),
    }
}

async fn failed_send_is_not_retried(
    factory: &dyn AgentFactory,
    config: SuiteConfig,
) -> Result<(), String> {
    let error = AgentError::Agent {
        message: "conformance: send refused".into(),
    };
    let agent = create(factory, Scenario::SendFails(error.clone())).await?;
    start(agent.as_ref()).await?;
    let mut events = agent.events();
    let turn = TurnId::new("conformance-no-retry");
    match agent.execute(send_op(turn.as_str())).await {
        Err(got) if got == error => {}
        other => return Err(format!("expected the scripted failure, got {other:?}")),
    }
    // A retried send would reach the adapter's normal path and start the turn.
    tokio::time::sleep(config.event_timeout / 10).await;
    barrier(agent.as_ref()).await?;
    let mut seen = Vec::new();
    drain_ready(&mut events, &mut seen);
    match turn_started_count(&seen, &turn) {
        0 => Ok(()),
        n => Err(format!(
            "a failed send was retried: turn.started arrived {n} times"
        )),
    }
}
