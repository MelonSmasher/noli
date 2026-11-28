//! Child-process transport for agent adapters (ARCHITECTURE.md section 1).
//!
//! [`StdioAgent`] spawns an adapter process and implements
//! `noli_protocol::Agent` by speaking newline-delimited `HostFrame` /
//! `AdapterFrame` JSON over the child's stdin and stdout:
//!
//! - The host sends `hello` with its protocol version; the child must answer
//!   with `hello` carrying the same version, or spawning fails.
//! - Each operation is a `request` with a fresh `RequestSeq`; the matching
//!   `response` completes it. Responses may arrive in any order.
//! - `event` frames are forwarded to every [`Agent::events`] subscriber.
//! - When the child's stdout closes, or it writes a frame that doesn't parse or
//!   doesn't match the protocol, the transport is dead: in-flight and later
//!   requests fail with `AgentError::Transport` and event streams end.
//!
//! [`StdioAgent::shutdown`] runs the stop escalation from ARCHITECTURE.md
//! section 6, steps 2 to 4. Step 1 (abort a running turn) is a protocol
//! operation the host sends first with `execute(Operation::Interrupt)`.

use std::collections::HashMap;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::channel::{mpsc, oneshot};
use futures::stream::{self, BoxStream, StreamExt};
use noli_protocol::{
    AdapterFrame, AdapterInfo, Agent, AgentError, AgentEvent, HostFrame, Operation,
    OperationResult, PROTOCOL_VERSION, RequestSeq,
};
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Timeouts for the handshake and the stop escalation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdioConfig {
    /// How long the child has to answer `hello`.
    pub handshake_timeout: Duration,
    /// After stdin closes, how long the child has to exit before SIGTERM.
    pub close_grace: Duration,
    /// After SIGTERM, how long the child has to exit before SIGKILL.
    pub term_grace: Duration,
}

impl Default for StdioConfig {
    /// The values from ARCHITECTURE.md section 6.
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(10),
            close_grace: Duration::from_secs(10),
            term_grace: Duration::from_secs(10),
        }
    }
}

/// How the child ended during [`StdioAgent::shutdown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// Exited on its own after stdin closed (or had already exited).
    Exited(ExitStatus),
    /// Exited after SIGTERM.
    Terminated(ExitStatus),
    /// Had to be killed with SIGKILL.
    Killed(ExitStatus),
}

type Reply = oneshot::Sender<Result<OperationResult, AgentError>>;

#[derive(Debug, Default)]
struct Shared {
    /// `Some(reason)` once the transport is dead.
    closed: Option<String>,
    pending: HashMap<RequestSeq, Reply>,
    subscribers: Vec<mpsc::UnboundedSender<AgentEvent>>,
}

impl Shared {
    /// Marks the transport dead: fails every in-flight request and ends every
    /// event stream. The first reason wins.
    fn close(&mut self, reason: String) {
        if self.closed.is_some() {
            return;
        }
        tracing::warn!(%reason, "adapter transport closed");
        for (_, reply) in self.pending.drain() {
            let _ = reply.send(Err(AgentError::Transport {
                message: reason.clone(),
            }));
        }
        self.subscribers.clear();
        self.closed = Some(reason);
    }
}

/// An agent adapter running as a child process.
#[derive(Debug)]
pub struct StdioAgent {
    info: AdapterInfo,
    config: StdioConfig,
    shared: Arc<Mutex<Shared>>,
    next_seq: AtomicU64,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    child: tokio::sync::Mutex<Child>,
}

fn transport(message: impl Into<String>) -> AgentError {
    AgentError::Transport {
        message: message.into(),
    }
}

async fn write_frame(stdin: &mut ChildStdin, frame: &HostFrame) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(frame).map_err(std::io::Error::other)?;
    line.push(b'\n');
    stdin.write_all(&line).await?;
    stdin.flush().await
}

impl StdioAgent {
    /// Spawns `command` and completes the `hello` handshake. The command's
    /// stdin and stdout are replaced with pipes; stderr is inherited. The
    /// child is killed if the returned agent is dropped without `shutdown`.
    pub async fn spawn(
        command: std::process::Command,
        config: StdioConfig,
    ) -> Result<Self, AgentError> {
        let mut command = Command::from(command);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        let program = command
            .as_std()
            .get_program()
            .to_string_lossy()
            .into_owned();
        let mut child = command
            .spawn()
            .map_err(|e| transport(format!("spawn {program}: {e}")))?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(transport("child stdio was not piped"));
        };
        let mut lines = BufReader::new(stdout).lines();

        let handshake = async {
            write_frame(
                &mut stdin,
                &HostFrame::Hello {
                    protocol_version: PROTOCOL_VERSION,
                },
            )
            .await
            .map_err(|e| transport(format!("write hello: {e}")))?;
            let line = lines
                .next_line()
                .await
                .map_err(|e| transport(format!("read hello: {e}")))?
                .ok_or_else(|| transport("adapter exited before hello"))?;
            match serde_json::from_str::<AdapterFrame>(&line) {
                Ok(AdapterFrame::Hello { info }) if info.protocol_version == PROTOCOL_VERSION => {
                    Ok(info)
                }
                Ok(AdapterFrame::Hello { info }) => Err(transport(format!(
                    "protocol version mismatch: host speaks {PROTOCOL_VERSION}, adapter speaks {}",
                    info.protocol_version
                ))),
                Ok(_) => Err(transport("adapter's first frame was not hello")),
                Err(e) => Err(transport(format!("malformed hello: {e}"))),
            }
        };
        let info = match tokio::time::timeout(config.handshake_timeout, handshake).await {
            Ok(Ok(info)) => info,
            Ok(Err(error)) => {
                let _ = child.kill().await;
                return Err(error);
            }
            Err(_) => {
                let _ = child.kill().await;
                return Err(transport(format!(
                    "no hello within {:?}",
                    config.handshake_timeout
                )));
            }
        };

        let shared = Arc::new(Mutex::new(Shared::default()));
        tokio::spawn(read_loop(lines, Arc::clone(&shared)));
        Ok(Self {
            info,
            config,
            shared,
            next_seq: AtomicU64::new(1),
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            child: tokio::sync::Mutex::new(child),
        })
    }

    /// Stops the child with the escalation from ARCHITECTURE.md section 6:
    /// close stdin, wait `close_grace`, SIGTERM, wait `term_grace`, SIGKILL.
    /// In-flight requests fail with `AgentError::Transport`.
    pub async fn shutdown(&self) -> Result<StopOutcome, AgentError> {
        drop(self.stdin.lock().await.take());
        let mut child = self.child.lock().await;
        let outcome = if let Ok(status) = wait_for(&mut child, self.config.close_grace).await? {
            StopOutcome::Exited(status)
        } else if send_sigterm(&child)
            && let Ok(status) = wait_for(&mut child, self.config.term_grace).await?
        {
            StopOutcome::Terminated(status)
        } else {
            child
                .start_kill()
                .map_err(|e| transport(format!("kill adapter: {e}")))?;
            StopOutcome::Killed(
                child
                    .wait()
                    .await
                    .map_err(|e| transport(format!("wait for adapter: {e}")))?,
            )
        };
        self.shared.lock().close("adapter stopped".into());
        Ok(outcome)
    }
}

/// `Ok(Err(()))` means the timeout elapsed with the child still running.
async fn wait_for(
    child: &mut Child,
    limit: Duration,
) -> Result<Result<ExitStatus, ()>, AgentError> {
    match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(status)) => Ok(Ok(status)),
        Ok(Err(e)) => Err(transport(format!("wait for adapter: {e}"))),
        Err(_) => Ok(Err(())),
    }
}

/// Returns false when no signal could be sent, so the caller goes straight to
/// SIGKILL.
#[cfg(unix)]
fn send_sigterm(child: &Child) -> bool {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()) else {
        return false;
    };
    kill(Pid::from_raw(pid), Signal::SIGTERM).is_ok()
}

#[cfg(not(unix))]
fn send_sigterm(_child: &Child) -> bool {
    false
}

async fn read_loop(mut lines: Lines<BufReader<ChildStdout>>, shared: Arc<Mutex<Shared>>) {
    let reason = loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break "adapter closed its output (exited)".to_owned(),
            Err(e) => break format!("read adapter output: {e}"),
        };
        let frame = match serde_json::from_str::<AdapterFrame>(&line) {
            Ok(frame) => frame,
            Err(e) => break format!("malformed frame from adapter: {e}"),
        };
        let mut state = shared.lock();
        match frame {
            AdapterFrame::Event { event } => {
                state
                    .subscribers
                    .retain(|tx| tx.unbounded_send(event.clone()).is_ok());
            }
            AdapterFrame::Response { seq, outcome } => match state.pending.remove(&seq) {
                Some(reply) => {
                    let _ = reply.send(outcome.into());
                }
                None => break format!("response for unknown request {}", seq.0),
            },
            AdapterFrame::Hello { .. } => break "duplicate hello from adapter".to_owned(),
        }
    };
    shared.lock().close(reason);
}

#[async_trait::async_trait]
impl Agent for StdioAgent {
    fn info(&self) -> AdapterInfo {
        self.info.clone()
    }

    async fn execute(&self, operation: Operation) -> Result<OperationResult, AgentError> {
        let seq = RequestSeq(self.next_seq.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.shared.lock();
            if let Some(reason) = &state.closed {
                return Err(transport(reason.clone()));
            }
            state.pending.insert(seq, tx);
        }
        let written = {
            let mut stdin = self.stdin.lock().await;
            match stdin.as_mut() {
                Some(stdin) => write_frame(stdin, &HostFrame::Request { seq, operation })
                    .await
                    .map_err(|e| format!("write request: {e}")),
                None => Err("adapter is stopping".to_owned()),
            }
        };
        if let Err(reason) = written {
            // Never retried: the request may or may not have reached the child.
            self.shared.lock().pending.remove(&seq);
            return Err(transport(reason));
        }
        rx.await
            .unwrap_or_else(|_| Err(transport("adapter transport dropped the request")))
    }

    fn events(&self) -> BoxStream<'static, AgentEvent> {
        let mut state = self.shared.lock();
        if state.closed.is_some() {
            return stream::empty().boxed();
        }
        let (tx, rx) = mpsc::unbounded();
        state.subscribers.push(tx);
        rx.boxed()
    }
}
