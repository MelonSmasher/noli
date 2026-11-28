//! The command seam. Every external command this crate runs goes through a
//! [`Runner`], so the same code works on this device and, once backed by
//! `noli-host`, on machines reached over SSH.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

/// One command as argv. Never a shell string: quoting is the runner's job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    /// May start with `~`, expanded on the target.
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
    pub max_output: usize,
}

impl Cmd {
    /// Default budget: 5 seconds, 1 MiB of output per stream.
    pub fn new<I, S>(program: &str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program: program.to_owned(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
            env: Vec::new(),
            timeout: Duration::from_secs(5),
            max_output: 1 << 20,
        }
    }

    pub fn cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.env.push((key.to_owned(), value.to_owned()));
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Git without any interactive credential or host-key prompt.
    pub fn git<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::new("git", args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .env("SSH_ASKPASS_REQUIRE", "never")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CmdOutput {
    /// `None` when killed by a signal or timed out.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    /// Either captured stream exceeded the command's output budget.
    pub truncated: bool,
}

impl CmdOutput {
    /// Reports command completion, independently of bounded diagnostic capture.
    /// Readers that require a complete observation must also check `truncated`.
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }

    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// The command could not be started at all (missing program, unreachable
/// machine). A program that ran and failed is a [`CmdOutput`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RunError(pub String);

/// Called with each progress line a streaming command writes to stderr.
pub type LineSink<'a> = &'a mut (dyn FnMut(&str) + Send);

#[async_trait::async_trait]
pub trait Runner: Send + Sync {
    async fn run(&self, cmd: Cmd) -> Result<CmdOutput, RunError>;

    /// Runs a long command, passing stderr lines (split on `\n` and `\r`)
    /// to `on_line` while it runs, and kills it when `cancel` fires.
    ///
    /// The default has no live progress: it runs [`Runner::run`] and drops
    /// it on cancel. A runner that can stream (a spawned child with piped
    /// stderr) should override it.
    async fn run_streaming(
        &self,
        cmd: Cmd,
        on_line: LineSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<CmdOutput, RunError> {
        let _ = on_line;
        tokio::select! {
            out = self.run(cmd) => out,
            () = cancel.cancelled() => Err(RunError("cancelled".into())),
        }
    }
}

/// Splits `buf` on `\r`/`\n`, passing complete lines to `on_line` and
/// leaving the unterminated tail in `buf`.
pub fn drain_lines(buf: &mut Vec<u8>, on_line: &mut (dyn FnMut(&str) + Send)) {
    let mut start = 0;
    for i in 0..buf.len() {
        if buf[i] == b'\n' || buf[i] == b'\r' {
            if i > start {
                on_line(&String::from_utf8_lossy(&buf[start..i]));
            }
            start = i + 1;
        }
    }
    buf.drain(..start);
}

/// The first line of text, trimmed, if any.
pub(crate) fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_owned)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_success_is_independent_of_capture_completeness() {
        let mut output = CmdOutput { code: Some(0), truncated: true, ..Default::default() };
        assert!(output.success());
        output.code = Some(1);
        assert!(!output.success());
        output.code = Some(0);
        output.timed_out = true;
        assert!(!output.success());
    }

    #[test]
    fn drain_lines_splits_carriage_returns_and_keeps_tail() {
        let mut buf = b"Receiving objects:  1%\rReceiving objects:  2%\r\nRemote: x\npart".to_vec();
        let mut lines = Vec::new();
        drain_lines(&mut buf, &mut |l| lines.push(l.to_owned()));
        assert_eq!(
            lines,
            [
                "Receiving objects:  1%",
                "Receiving objects:  2%",
                "Remote: x"
            ]
        );
        assert_eq!(buf, b"part");
    }
}
