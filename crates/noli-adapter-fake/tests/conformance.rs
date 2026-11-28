//! The conformance suite against the fake adapter through both transports,
//! plus deliberately broken variants proving the suite catches each defect.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::Duration;

use noli_adapter_fake::{FakeAgent, FakeScript, OpKind, Reply, ScriptedReply};
use noli_adapter_stdio::{StdioAgent, StdioConfig};
use noli_conformance::{
    AgentFactory, CheckReport, Scenario, SuiteConfig, assert_all_passed, run_suite,
};
use noli_protocol::{
    AdapterInfo, Agent, AgentError, AgentEvent, Capabilities, Capability, NativeSessionId,
    Operation, OperationResult, Outcome, ResumeHandle,
};

fn script_for(scenario: Scenario, capabilities: Option<Capabilities>) -> FakeScript {
    let caps = capabilities
        .clone()
        .unwrap_or_else(FakeAgent::default_capabilities);
    let replies = match scenario {
        Scenario::Plain => Vec::new(),
        Scenario::SendFails(error) => {
            vec![ScriptedReply {
                op: OpKind::Send,
                reply: Reply::result(Err(error)),
            }]
        }
        Scenario::EventsOnStart(events) => vec![ScriptedReply {
            op: OpKind::Start,
            reply: Reply {
                events,
                outcome: Outcome::Ok {
                    result: OperationResult::Started {
                        session: NativeSessionId::new(FakeAgent::SESSION_ID),
                        handle: ResumeHandle(serde_json::Value::Null),
                        capabilities: caps,
                    },
                },
            },
        }],
    };
    FakeScript {
        capabilities,
        replies,
    }
}

fn suite_config() -> SuiteConfig {
    SuiteConfig {
        check_timeout: Duration::from_secs(10),
        event_timeout: Duration::from_secs(2),
    }
}

struct InProcess;

#[async_trait::async_trait]
impl AgentFactory for InProcess {
    async fn create(&self, scenario: Scenario) -> Result<Box<dyn Agent>, String> {
        Ok(Box::new(FakeAgent::from_script(script_for(scenario, None))))
    }
}

/// The fake served by the `noli-fake-adapter` binary, reached through the
/// child-process transport.
struct ChildProcess {
    capabilities: Option<Capabilities>,
}

fn stdio_config() -> StdioConfig {
    StdioConfig {
        handshake_timeout: Duration::from_secs(5),
        close_grace: Duration::from_millis(500),
        term_grace: Duration::from_millis(500),
    }
}

#[async_trait::async_trait]
impl AgentFactory for ChildProcess {
    async fn create(&self, scenario: Scenario) -> Result<Box<dyn Agent>, String> {
        let script = serde_json::to_string(&script_for(scenario, self.capabilities.clone()))
            .map_err(|e| e.to_string())?;
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_noli-fake-adapter"));
        command.env("NOLI_FAKE_SCRIPT", script);
        let agent = StdioAgent::spawn(command, stdio_config())
            .await
            .map_err(|e| e.to_string())?;
        Ok(Box::new(agent))
    }
}

fn failed(reports: &[CheckReport]) -> Vec<&'static str> {
    reports
        .iter()
        .filter(|r| !r.passed())
        .map(|r| r.check)
        .collect()
}

#[tokio::test]
async fn fake_adapter_passes_in_process() {
    let reports = run_suite(&InProcess, suite_config()).await;
    assert_eq!(reports.len(), noli_conformance::CHECKS.len());
    assert_all_passed(&reports);
}

#[tokio::test]
async fn fake_adapter_passes_through_the_stdio_transport() {
    let reports = run_suite(&ChildProcess { capabilities: None }, suite_config()).await;
    assert_eq!(reports.len(), noli_conformance::CHECKS.len());
    assert_all_passed(&reports);
}

#[tokio::test]
async fn an_incomplete_capability_map_fails_through_the_stdio_transport() {
    let mut caps = FakeAgent::default_capabilities();
    caps.0.remove(&Capability::BranchFrom);
    let reports = run_suite(
        &ChildProcess {
            capabilities: Some(caps),
        },
        suite_config(),
    )
    .await;
    assert_eq!(
        failed(&reports),
        vec!["start_reports_complete_capabilities"]
    );
}

/// Defects a real adapter could plausibly have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Defect {
    WrongProtocolVersion,
    DropsACapability,
    PanicsOnUnsupported,
    AcceptsUnsupported,
    ReordersEvents,
    FlattensErrors,
    SendsTwice,
    RetriesFailedSend,
}

/// Wraps the fake and injects one defect.
struct Broken {
    inner: FakeAgent,
    defect: Defect,
}

#[async_trait::async_trait]
impl Agent for Broken {
    fn info(&self) -> AdapterInfo {
        let mut info = self.inner.info();
        if self.defect == Defect::WrongProtocolVersion {
            info.protocol_version += 1;
        }
        info
    }

    async fn execute(&self, operation: Operation) -> Result<OperationResult, AgentError> {
        let unsupported = operation.required_capability().is_some();
        let is_send = matches!(operation, Operation::Send { .. });
        match self.defect {
            Defect::PanicsOnUnsupported if unsupported => panic!("unsupported operation"),
            Defect::AcceptsUnsupported if unsupported => return Ok(OperationResult::Done),
            Defect::SendsTwice if is_send => {
                let _ = self.inner.execute(operation.clone()).await;
            }
            _ => {}
        }
        let result = self.inner.execute(operation.clone()).await;
        match (self.defect, result) {
            (
                Defect::DropsACapability,
                Ok(OperationResult::Started {
                    session,
                    handle,
                    mut capabilities,
                }),
            ) => {
                capabilities.0.remove(&Capability::Steer);
                Ok(OperationResult::Started {
                    session,
                    handle,
                    capabilities,
                })
            }
            (Defect::FlattensErrors, Err(e)) => Err(AgentError::Internal {
                message: e.to_string(),
            }),
            (Defect::RetriesFailedSend, Err(_)) if is_send => self.inner.execute(operation).await,
            (_, result) => result,
        }
    }

    fn events(&self) -> futures::stream::BoxStream<'static, AgentEvent> {
        use futures::StreamExt;
        if self.defect != Defect::ReordersEvents {
            return self.inner.events();
        }
        // Delivers each pair of events swapped.
        self.inner
            .events()
            .chunks(2)
            .flat_map(|mut pair| {
                pair.reverse();
                futures::stream::iter(pair)
            })
            .boxed()
    }
}

struct BrokenFactory(Defect);

#[async_trait::async_trait]
impl AgentFactory for BrokenFactory {
    async fn create(&self, scenario: Scenario) -> Result<Box<dyn Agent>, String> {
        Ok(Box::new(Broken {
            inner: FakeAgent::from_script(script_for(scenario, None)),
            defect: self.0,
        }))
    }
}

#[tokio::test]
async fn each_defect_is_reported_by_the_check_that_targets_it() {
    let cases = [
        (
            Defect::WrongProtocolVersion,
            "info_reports_protocol_version",
        ),
        (
            Defect::DropsACapability,
            "start_reports_complete_capabilities",
        ),
        (
            Defect::PanicsOnUnsupported,
            "unavailable_operations_fail_with_capability_error",
        ),
        (
            Defect::AcceptsUnsupported,
            "unavailable_operations_fail_with_capability_error",
        ),
        (Defect::ReordersEvents, "events_are_delivered_in_order"),
        (Defect::FlattensErrors, "errors_round_trip"),
        (Defect::SendsTwice, "send_is_delivered_exactly_once"),
        (Defect::RetriesFailedSend, "failed_send_is_not_retried"),
    ];
    let config = SuiteConfig {
        check_timeout: Duration::from_secs(5),
        event_timeout: Duration::from_millis(500),
    };
    for (defect, check) in cases {
        let reports = run_suite(&BrokenFactory(defect), config).await;
        let failures = failed(&reports);
        assert!(
            failures.contains(&check),
            "{defect:?} should fail {check}; failures were {failures:?}"
        );
    }
}
