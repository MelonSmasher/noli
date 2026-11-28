//! `noli-fake-adapter`: the fake adapter served over stdio, speaking the
//! `HostFrame`/`AdapterFrame` NDJSON envelope.
//!
//! The script is a JSON `FakeScript` in the `NOLI_FAKE_SCRIPT` environment
//! variable (absent means the default fake). The host must send `hello` first;
//! the adapter answers with its own `hello` and then serves requests one at a
//! time. Events an operation causes are written before its response. The
//! process exits when stdin closes.

use std::process::ExitCode;

use futures::FutureExt;
use futures::stream::{BoxStream, StreamExt};
use noli_adapter_fake::{FakeAgent, FakeScript};
use noli_protocol::{AdapterFrame, Agent, AgentEvent, HostFrame, Outcome};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter, Stdout};

const SCRIPT_ENV: &str = "NOLI_FAKE_SCRIPT";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("noli-fake-adapter: {message}");
            ExitCode::FAILURE
        }
    }
}

fn load_script() -> Result<FakeScript, String> {
    match std::env::var(SCRIPT_ENV) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("invalid {SCRIPT_ENV}: {e}")),
        Err(std::env::VarError::NotPresent) => Ok(FakeScript::default()),
        Err(e) => Err(format!("invalid {SCRIPT_ENV}: {e}")),
    }
}

struct Output(BufWriter<Stdout>);

impl Output {
    async fn send(&mut self, frame: &AdapterFrame) -> Result<(), String> {
        let mut line = serde_json::to_vec(frame).map_err(|e| format!("serialize frame: {e}"))?;
        line.push(b'\n');
        self.0
            .write_all(&line)
            .await
            .map_err(|e| format!("write stdout: {e}"))?;
        self.0
            .flush()
            .await
            .map_err(|e| format!("flush stdout: {e}"))
    }

    /// Writes every event already emitted, without waiting for more.
    async fn drain(&mut self, events: &mut BoxStream<'static, AgentEvent>) -> Result<(), String> {
        while let Some(Some(event)) = events.next().now_or_never() {
            self.send(&AdapterFrame::Event { event }).await?;
        }
        Ok(())
    }
}

async fn run() -> Result<(), String> {
    let fake = FakeAgent::from_script(load_script()?);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = Output(BufWriter::new(tokio::io::stdout()));

    let first = lines
        .next_line()
        .await
        .map_err(|e| format!("read stdin: {e}"))?;
    match first.as_deref().map(serde_json::from_str::<HostFrame>) {
        None => return Ok(()),
        Some(Ok(HostFrame::Hello { .. })) => {}
        Some(Ok(HostFrame::Request { .. })) => return Err("first frame must be hello".into()),
        Some(Err(e)) => return Err(format!("malformed frame: {e}")),
    }
    out.send(&AdapterFrame::Hello { info: fake.info() }).await?;

    // One subscription for the whole process. The fake ends it on `stop`.
    let mut events = fake.events();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line.map_err(|e| format!("read stdin: {e}"))? else {
                    return Ok(());
                };
                match serde_json::from_str::<HostFrame>(&line) {
                    Ok(HostFrame::Request { seq, operation }) => {
                        let outcome = Outcome::from(fake.execute(operation).await);
                        out.drain(&mut events).await?;
                        out.send(&AdapterFrame::Response { seq, outcome }).await?;
                    }
                    Ok(HostFrame::Hello { .. }) => return Err("duplicate hello".into()),
                    Err(e) => return Err(format!("malformed frame: {e}")),
                }
            }
            Some(event) = events.next() => {
                out.send(&AdapterFrame::Event { event }).await?;
            }
        }
    }
}
