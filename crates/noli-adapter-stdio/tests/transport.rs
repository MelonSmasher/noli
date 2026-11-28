//! Transport behavior against small shell-script children, so each failure
//! mode can be produced exactly.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::Duration;

use futures::StreamExt;
use noli_adapter_stdio::{StdioAgent, StdioConfig, StopOutcome};
use noli_protocol::{Agent, AgentError, AgentEvent, Operation, OperationResult};

const HELLO: &str = r#"{"type":"hello","info":{"provider":"script","protocol_version":1,"adapter_version":"0.1.0"}}"#;

fn config() -> StdioConfig {
    StdioConfig {
        handshake_timeout: Duration::from_secs(5),
        close_grace: Duration::from_millis(300),
        term_grace: Duration::from_millis(300),
    }
}

/// A child running `script` under `sh`, with `$HELLO` set to a valid hello.
fn sh(script: &str) -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(script).env("HELLO", HELLO);
    command
}

async fn spawn(script: &str) -> StdioAgent {
    StdioAgent::spawn(sh(script), config())
        .await
        .expect("spawn")
}

fn is_transport(result: &Result<OperationResult, AgentError>) -> bool {
    matches!(result, Err(AgentError::Transport { .. }))
}

#[tokio::test]
async fn protocol_version_mismatch_fails_the_handshake() {
    let script = r#"read l; echo '{"type":"hello","info":{"provider":"script","protocol_version":99,"adapter_version":"0.1.0"}}'; sleep 5"#;
    let err = StdioAgent::spawn(sh(script), config())
        .await
        .expect_err("mismatch must fail");
    match err {
        AgentError::Transport { message } => assert!(message.contains("mismatch"), "{message}"),
        other => panic!("expected transport error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_child_that_never_says_hello_times_out() {
    let mut cfg = config();
    cfg.handshake_timeout = Duration::from_millis(200);
    let err = StdioAgent::spawn(sh("read l; sleep 5"), cfg)
        .await
        .expect_err("must time out");
    assert!(matches!(err, AgentError::Transport { .. }), "{err:?}");
}

#[tokio::test]
async fn responses_are_matched_by_seq_not_arrival_order() {
    // Answers the second request first.
    let script = r#"read l; echo "$HELLO"; read a; read b
echo '{"type":"response","seq":2,"outcome":{"status":"ok","result":{"result":"done"}}}'
echo '{"type":"response","seq":1,"outcome":{"status":"err","error":{"class":"conflict","message":"busy"}}}'
sleep 5"#;
    let agent = spawn(script).await;
    let (first, second) = tokio::join!(agent.execute(Operation::Stop), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        agent.execute(Operation::Status).await
    });
    assert_eq!(
        first,
        Err(AgentError::Conflict {
            message: "busy".into()
        })
    );
    assert_eq!(second, Ok(OperationResult::Done));
}

#[tokio::test]
async fn malformed_frame_fails_in_flight_requests_and_ends_events() {
    let script = r#"read l; echo "$HELLO"; read r
echo '{"type":"event","event":{"event":"history.resync_required"}}'
echo 'not json'
sleep 5"#;
    let agent = spawn(script).await;
    let mut events = agent.events();
    let result = agent.execute(Operation::Status).await;
    assert!(is_transport(&result), "{result:?}");
    assert_eq!(events.next().await, Some(AgentEvent::HistoryResyncRequired));
    assert_eq!(events.next().await, None, "event stream must end");
    assert!(
        is_transport(&agent.execute(Operation::Status).await),
        "later requests fail too"
    );
    assert_eq!(agent.events().next().await, None);
}

#[tokio::test]
async fn child_exit_fails_in_flight_requests() {
    let agent = spawn(r#"read l; echo "$HELLO"; read r; exit 3"#).await;
    let mut events = agent.events();
    let result = agent.execute(Operation::Status).await;
    assert!(is_transport(&result), "{result:?}");
    assert_eq!(events.next().await, None);
}

#[tokio::test]
async fn a_response_for_an_unknown_request_kills_the_transport() {
    let script = r#"read l; echo "$HELLO"; read r
echo '{"type":"response","seq":42,"outcome":{"status":"ok","result":{"result":"done"}}}'
sleep 5"#;
    let agent = spawn(script).await;
    assert!(is_transport(&agent.execute(Operation::Status).await));
}

#[tokio::test]
async fn stop_ends_at_close_stdin_when_the_child_cooperates() {
    let agent = spawn(r#"read l; echo "$HELLO"; while read r; do :; done"#).await;
    assert!(matches!(agent.shutdown().await, Ok(StopOutcome::Exited(_))));
    assert!(is_transport(&agent.execute(Operation::Status).await));
}

#[tokio::test]
async fn stop_escalates_to_sigterm_when_stdin_close_is_ignored() {
    let agent = spawn(r#"read l; echo "$HELLO"; exec sleep 30"#).await;
    let started = std::time::Instant::now();
    assert!(matches!(
        agent.shutdown().await,
        Ok(StopOutcome::Terminated(_))
    ));
    assert!(started.elapsed() >= config().close_grace);
}

#[tokio::test]
async fn stop_escalates_to_sigkill_when_sigterm_is_ignored() {
    let agent = spawn(r#"trap '' TERM; read l; echo "$HELLO"; while :; do sleep 0.05; done"#).await;
    let started = std::time::Instant::now();
    assert!(matches!(agent.shutdown().await, Ok(StopOutcome::Killed(_))));
    assert!(started.elapsed() >= config().close_grace + config().term_grace);
}
