//! Runs `noli-forge` commands on this machine through `noli-host`, so
//! provider tools, Git and clones use the login shell's PATH, credentials
//! and accounts.

use std::time::Duration;

use noli_forge::{Cmd, CmdOutput, LineSink, RunError, Runner, drain_lines};
use noli_host::{Exec, Host, HostError, Spawn};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

/// How long a cancelled or timed-out command's process group has to exit
/// after TERM before KILL.
const STOP_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct HostRunner {
    host: Host,
}

impl HostRunner {
    pub fn new(host: Host) -> Self {
        Self { host }
    }

    pub(crate) async fn run_approved(&self,cmd:Cmd,cancel:&CancellationToken,before_spawn:impl FnOnce()->Result<(),HostError>)->Result<CmdOutput,RunError> {
        let group=self.host.spawn_group_with_before_spawn(Spawn {program:cmd.program,args:cmd.args,cwd:cmd.cwd,env:cmd.env},before_spawn).await.map_err(run_error)?;
        finish_group(group,cmd.max_output,cmd.timeout,&mut |_|{},cancel).await
    }
}

fn run_error(e: HostError) -> RunError {
    RunError(e.to_string())
}

#[async_trait::async_trait]
impl Runner for HostRunner {
    async fn run(&self, cmd: Cmd) -> Result<CmdOutput, RunError> {
        let mut exec = Exec::new(cmd.program, cmd.args);
        exec.cwd = cmd.cwd;
        exec.env = cmd.env;
        exec.timeout = cmd.timeout;
        exec.max_output = cmd.max_output;
        let out = self.host.exec(exec).await.map_err(run_error)?;
        Ok(CmdOutput {
            code: out.code,
            stdout: out.stdout,
            stderr: out.stderr,
            timed_out: out.timed_out,
            truncated: out.truncated,
        })
    }

    /// Starts the command as the leader of its own process group, so a
    /// cancel or timeout also stops what it started (`git clone` runs
    /// `git-remote-https`, `ssh`, `git index-pack`).
    async fn run_streaming(
        &self,
        cmd: Cmd,
        on_line: LineSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<CmdOutput, RunError> {
        let group = self
            .host
            .spawn_group(Spawn {
                program: cmd.program,
                args: cmd.args,
                cwd: cmd.cwd,
                env: cmd.env,
            })
            .await
            .map_err(run_error)?;
        finish_group(group, cmd.max_output, cmd.timeout, on_line, cancel).await
    }
}

async fn finish_group(mut group:noli_host::GroupChild,max:usize,timeout:Duration,on_line:LineSink<'_>,cancel:&CancellationToken)->Result<CmdOutput,RunError> {
        let stdout = group.child.stdout.take();
        let out_task = tokio::spawn(async move {
            let mut out = Vec::new();
            let mut truncated = false;
            if let Some(mut stdout) = stdout {
                let mut buf = [0u8; 8192];
                while let Ok(n) = stdout.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let room = max.saturating_sub(out.len());
                    out.extend_from_slice(&buf[..n.min(room)]);
                    truncated |= n > room;
                }
            }
            (out, truncated)
        });
        let mut stderr = group.child.stderr.take();
        let child = &mut group.child;
        let waited = async {
            let mut all = Vec::new();
            let mut truncated = false;
            let mut pending = Vec::new();
            let mut buf = [0u8; 4096];
            if let Some(stderr) = stderr.as_mut() {
                while let Ok(n) = stderr.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let room = max.saturating_sub(all.len());
                    all.extend_from_slice(&buf[..n.min(room)]);
                    truncated |= n > room;
                    pending.extend_from_slice(&buf[..n]);
                    drain_lines(&mut pending, on_line);
                }
            }
            if !pending.is_empty() {
                pending.push(b'\n');
                drain_lines(&mut pending, on_line);
            }
            (all, truncated, child.wait().await)
        };
        let finished = tokio::select! {
            r = waited => Some(r),
            () = tokio::time::sleep(timeout) => None,
            () = cancel.cancelled() => None,
        };
        match finished {
            Some((stderr, stderr_truncated, status)) => {
                let status = status.map_err(|e| RunError(e.to_string()))?;
                let (stdout, stdout_truncated) = out_task.await.map_err(|e| RunError(e.to_string()))?;
                Ok(CmdOutput {
                    code: status.code(),
                    stdout,
                    stderr,
                    timed_out: false,
                    truncated: stdout_truncated || stderr_truncated,
                })
            }
            None => {
                if let Err(e) = group.terminate(STOP_GRACE).await {
                    tracing::warn!(error = %e, "a stopped command could not be reaped");
                }
                out_task.abort();
                if cancel.is_cancelled() {
                    return Err(RunError("cancelled".into()));
                }
                Ok(CmdOutput {
                    code: None,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    timed_out: true,
                    truncated: false,
                })
            }
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct IsolatedGit {
        runner: HostRunner,
        clone_capture: Option<usize>,
        truncated: std::sync::atomic::AtomicBool,
    }
    #[async_trait::async_trait]
    impl Runner for IsolatedGit {
        async fn run(&self, mut cmd: Cmd) -> Result<CmdOutput, RunError> {
            if cmd.program == "git" && cmd.args.first().is_some_and(|arg| arg == "clone")
                && let Some(max) = self.clone_capture { cmd.max_output = max; }
            let output = self.runner.run(cmd.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_COUNT", "0").env("GIT_CONFIG_PARAMETERS", "")).await?;
            self.truncated.fetch_or(output.truncated, std::sync::atomic::Ordering::Relaxed);
            Ok(output)
        }
    }

    async fn repository() -> (tempfile::TempDir, IsolatedGit) {
        let root = tempfile::tempdir().unwrap();
        let runner = IsolatedGit { runner: HostRunner::new(Host::local()), clone_capture: None,
            truncated: std::sync::atomic::AtomicBool::new(false) };
        for args in [vec!["init", "--quiet", "--initial-branch=main"],
            vec!["remote", "add", "origin", "https://github.com/user/fork.git"],
            vec!["remote", "add", "upstream", "https://github.com/team/upstream.git"]] {
            assert!(runner.run(Cmd::git(args).cwd(root.path().to_str().unwrap())).await.unwrap().success());
        }
        (root, runner)
    }

    async fn commit_fixture(runner: &IsolatedGit, root: &std::path::Path) {
        tokio::fs::write(root.join("fixture.txt"), b"fixture").await.unwrap();
        for args in [vec!["add", "fixture.txt"], vec!["-c", "user.name=Fixture", "-c",
            "user.email=fixture@example.invalid", "commit", "-qm", "fixture"]] {
            assert!(runner.run(Cmd::git(args).cwd(root.to_str().unwrap())).await.unwrap().success());
        }
    }

    #[tokio::test]
    async fn successful_clone_with_truncated_diagnostics_keeps_the_checkout() {
        let (source, mut runner) = repository().await;
        commit_fixture(&runner, source.path()).await;
        // A small capture deterministically exercises the clone's diagnostic cap.
        runner.clone_capture = Some(8);
        // A drive-letter destination on Windows (noli#323).
        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("nested").join("destination");
        // `file:///C:/…` on Windows, `file:///tmp/…` on Unix.
        let source_path = source.path().to_str().unwrap().replace('\\', "/");
        let url = format!("file://{}{source_path}", if source_path.starts_with('/') { "" } else { "/" });
        noli_forge::clone(&runner, &url,
            destination.to_str().unwrap(), &mut |_| {}, &CancellationToken::new()).await.unwrap();
        assert!(runner.truncated.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(tokio::fs::read(destination.join("fixture.txt")).await.unwrap(), b"fixture");
    }

    #[tokio::test]
    async fn truncated_nonempty_status_keeps_a_large_checkout_dirty() {
        let (root, runner) = repository().await;
        commit_fixture(&runner, root.path()).await;
        for remote in ["origin", "upstream"] {
            assert!(runner.run(Cmd::git(["remote", "remove", remote]).cwd(root.path().to_str().unwrap())).await.unwrap().success());
        }
        let directory = root.path().to_owned();
        tokio::task::spawn_blocking(move || {
            let prefix = "a".repeat(230);
            for index in 0..5000 {
                std::fs::write(directory.join(format!("{prefix}{index:05}")), b"").unwrap();
            }
        }).await.unwrap();
        let status = noli_forge::remote_status(&runner, &noli_forge::Fetcher::default(),
            root.path().to_str().unwrap(), Some("main"), None, None, false, 1).await.unwrap();
        assert!(runner.truncated.load(std::sync::atomic::Ordering::Relaxed), "the real 1 MiB status cap must be exceeded");
        assert!(status.dirty, "a nonempty captured prefix proves the checkout is dirty");
    }

    #[tokio::test]
    async fn oversized_unrelated_configuration_preserves_exact_review_selection() {
        let (root, runner) = repository().await;
        let path = root.path().to_str().unwrap();
        let file = root.path().join(".git/config");
        let original = tokio::fs::read_to_string(&file).await.unwrap();
        let padding = "a".repeat((1 << 20) + 1);
        tokio::fs::write(&file, format!("{original}\n[noli]\n padding = {padding}\n reviewRemote = origin\n\
            [noli \"remote.unused\"]\n webUrl = {padding}\n\
            [branch \"unrelated\"]\n remote = {padding}\n\
            [branch \"topicXtest\"]\n pushRemote = upstream\n\
            [branch \"topic.+(test)\"]\n remote = upstream\n merge = refs/heads/main\n pushRemote = origin\n")).await.unwrap();
        let context = noli_forge::review_context(&runner, path, "topic.+(test)", &[]).await.unwrap();
        assert_eq!(context.target.remote, "origin", "unrelated configuration must not hide noli.reviewRemote");
        assert_eq!(context.head.remote, "origin");
        assert!(runner.run(Cmd::git(["config", "--local", "noli.reviewRemote", ""]).cwd(path)).await.unwrap().success());
        let context = noli_forge::review_context(&runner, path, "topic.+(test)", &[]).await.unwrap();
        assert_eq!(context.target.remote, "upstream");
        assert_eq!(context.head.remote, "origin", "the branch name must be matched literally");
    }

    #[tokio::test]
    async fn required_configuration_overflow_is_an_error() {
        let (root, runner) = repository().await;
        let path = root.path().to_str().unwrap();
        let file = root.path().join(".git/config");
        let original = tokio::fs::read_to_string(&file).await.unwrap();
        let padding = "a".repeat((1 << 20) + 1);
        // The last value would select origin if the complete setting were read.
        tokio::fs::write(&file, format!("{original}\n[noli]\n reviewRemote = {padding}\n reviewRemote = origin\n")).await.unwrap();
        let error = noli_forge::review_context(&runner, path, "topic", &[]).await.unwrap_err();
        assert!(matches!(error, noli_forge::ForgeError::Failed(message) if message.contains("capture limit")));
    }

    // Unix only: the command under test is `/bin/sh -c printf`.
    #[cfg(unix)]
    #[tokio::test]
    async fn ordinary_and_streaming_commands_preserve_capture_truncation() {
        let runner = HostRunner::new(Host::local());
        for count in [8, 9] {
            for stderr in [false, true] {
                let script = format!("printf {}{}", "x".repeat(count), if stderr { " >&2" } else { "" });
                let mut command = Cmd::new("/bin/sh", ["-c", &script]);
                command.max_output = 8;
                for output in [runner.run(command.clone()).await.unwrap(),
                    runner.run_streaming(command.clone(), &mut |_| {}, &CancellationToken::new()).await.unwrap()] {
                    assert_eq!(output.code, Some(0));
                    assert_eq!(output.truncated, count > 8);
                    assert!(output.success(), "bounded diagnostics do not change the command's exit status");
                    assert_eq!(if stderr { output.stderr.len() } else { output.stdout.len() }, 8);
                }
            }
        }
    }
}
