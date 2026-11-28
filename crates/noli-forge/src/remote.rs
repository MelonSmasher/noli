//! Background fetch and a branch's state against its upstream.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use noli_ui_api::GitRemoteStatus;
use parking_lot::Mutex;

use crate::lookup::failure_text;
use crate::runner::{Cmd, Runner};

const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// A successful fetch is reused for this long.
const FETCH_TTL: Duration = Duration::from_secs(15);

/// Exponential failure backoff: 30 s, doubling, capped at 15 minutes.
#[derive(Debug, Clone, Default)]
pub struct Backoff {
    failures: u32,
    until: Option<Instant>,
}

impl Backoff {
    pub const FIRST: Duration = Duration::from_secs(30);
    pub const MAX: Duration = Duration::from_secs(15 * 60);

    pub fn delay(failures: u32) -> Duration {
        if failures == 0 {
            return Duration::ZERO;
        }
        let factor = 1u32.checked_shl(failures - 1).unwrap_or(u32::MAX);
        Self::FIRST.saturating_mul(factor).min(Self::MAX)
    }

    pub fn ready(&self, now: Instant) -> bool {
        self.until.is_none_or(|u| now >= u)
    }

    /// Records a failure; `at_least` overrides a shorter computed delay (a
    /// provider's own retry time).
    pub fn fail(&mut self, now: Instant, at_least: Option<Duration>) {
        self.failures = self.failures.saturating_add(1);
        let delay = Self::delay(self.failures).max(at_least.unwrap_or_default());
        self.until = Some(now + delay);
    }

    pub fn succeed(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Default)]
struct FetchState {
    last_ok: Option<(Instant, i64)>,
    last_error: Option<String>,
    backoff: Backoff,
}

/// Per (common git dir, remote): one lock-guarded fetch state.
type FetchSlots = HashMap<(String, String), Arc<tokio::sync::Mutex<FetchState>>>;

/// Coalesces fetches per repository (common git dir + remote): worktrees of
/// one repository share a fetch, a recent success is reused, failures back
/// off.
#[derive(Debug, Default, Clone)]
pub struct Fetcher {
    repos: Arc<Mutex<FetchSlots>>,
}

/// The result of asking for a fresh fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchOutcome {
    /// Last successful fetch (this run), ms since the epoch.
    pub fetched_ms: Option<i64>,
    pub error: Option<String>,
}

impl Fetcher {
    /// Remote/configuration changes invalidate success reuse, never error backoff.
    pub async fn invalidate(&self) {
        let slots = self.repos.lock().values().cloned().collect::<Vec<_>>();
        for slot in slots { slot.lock().await.last_ok = None; }
    }
    /// Fetches `remote` for the repository whose common dir is `common_dir`,
    /// unless it was fetched in the last 15 seconds or is backing off.
    /// `force` skips the success TTL (never the failure backoff).
    pub async fn fetch(
        &self,
        runner: &dyn Runner,
        common_dir: &str,
        remote: &str,
        force: bool,
        now_ms: i64,
    ) -> FetchOutcome {
        let slot = self
            .repos
            .lock()
            .entry((common_dir.to_owned(), remote.to_owned()))
            .or_default()
            .clone();
        let mut state = slot.lock().await;
        let now = Instant::now();
        let fresh = state
            .last_ok
            .is_some_and(|(at, _)| now.duration_since(at) < FETCH_TTL);
        if (fresh && !force) || !state.backoff.ready(now) {
            return FetchOutcome {
                fetched_ms: state.last_ok.map(|(_, ms)| ms),
                error: state.last_error.clone(),
            };
        }
        let cmd = Cmd::git([
            "--git-dir",
            common_dir,
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-auto-gc",
            "--",
            remote,
        ])
        .timeout(FETCH_TIMEOUT);
        let result = runner.run(cmd).await;
        match result {
            Ok(out) if out.success() => {
                state.last_ok = Some((Instant::now(), now_ms));
                state.last_error = None;
                state.backoff.succeed();
            }
            Ok(out) => {
                state.last_error = Some(if out.timed_out {
                    "git fetch timed out.".into()
                } else {
                    failure_text(&out)
                });
                state.backoff.fail(Instant::now(), None);
            }
            Err(e) => {
                state.last_error = Some(e.to_string());
                state.backoff.fail(Instant::now(), None);
            }
        }
        FetchOutcome {
            fetched_ms: state.last_ok.map(|(_, ms)| ms),
            error: state.last_error.clone(),
        }
    }
}

async fn git_text(runner: &dyn Runner, dir: &str, args: &[&str]) -> Option<String> {
    let out = runner
        .run(Cmd::git(args.iter().copied()).cwd(dir))
        .await
        .ok()?;
    out.success()
        .then(|| out.stdout_text().trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Parses `git rev-list --left-right --count A...B`: `ahead\tbehind`.
pub fn parse_left_right(text: &str) -> (u32, u32) {
    let mut it = text
        .split_whitespace()
        .map(|n| n.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// Reads the state of `branch` (or `HEAD`) in the checkout at `dir`,
/// fetching its upstream first through `fetcher`. `previous` keeps the last
/// known fetch time across restarts.
#[allow(clippy::too_many_arguments)]
pub async fn remote_status(
    runner: &dyn Runner,
    fetcher: &Fetcher,
    dir: &str,
    branch: Option<&str>,
    default_branch: Option<&str>,
    previous: Option<&GitRemoteStatus>,
    force: bool,
    now_ms: i64,
) -> Option<GitRemoteStatus> {
    let common = git_text(
        runner,
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    let branch = match branch {
        Some(b) => Some(b.to_owned()),
        None => git_text(runner, dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await,
    };
    let rev = branch.clone().unwrap_or_else(|| "HEAD".into());
    let upstream = git_text(
        runner,
        dir,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            &format!("{rev}@{{upstream}}"),
        ],
    )
    .await;
    let remote = match &branch {
        Some(b) => {
            git_text(
                runner,
                dir,
                &["config", "--get", &format!("branch.{b}.remote")],
            )
            .await
        }
        None => None,
    }
    .filter(|r| r != ".");
    let mut fetched_ms = previous.and_then(|p| p.fetched_ms);
    let mut fetch_error = None;
    let fetch_remote = remote.clone().or_else(|| {
        // No upstream: still fetch origin so ahead-of-default is current.
        Some("origin".to_owned())
    });
    if let Some(remote) = fetch_remote {
        let has_remote = git_text(runner, dir, &["remote"])
            .await
            .is_some_and(|r| r.lines().any(|l| l.trim() == remote));
        if has_remote {
            let outcome = fetcher.fetch(runner, &common, &remote, force, now_ms).await;
            fetched_ms = outcome.fetched_ms.or(fetched_ms);
            fetch_error = outcome.error;
        }
    }
    let (ahead, behind) = match &upstream {
        Some(up) => git_text(
            runner,
            dir,
            &[
                "rev-list",
                "--left-right",
                "--count",
                &format!("{rev}...{up}"),
            ],
        )
        .await
        .map(|t| parse_left_right(&t))
        .unwrap_or((0, 0)),
        None => (0, 0),
    };
    let ahead_of_default = match default_branch {
        Some(default) => {
            let remote_default = format!(
                "refs/remotes/{}/{default}",
                remote.as_deref().unwrap_or("origin")
            );
            let base = if git_text(
                runner,
                dir,
                &["rev-parse", "--verify", "--quiet", &remote_default],
            )
            .await
            .is_some()
            {
                remote_default
            } else {
                default.to_owned()
            };
            git_text(
                runner,
                dir,
                &["rev-list", "--count", &format!("{base}..{rev}")],
            )
            .await
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
        }
        None => 0,
    };
    let dirty = runner
        .run(Cmd::git(["status", "--porcelain", "--untracked-files=normal"]).cwd(dir))
        .await
        .ok()
        .filter(|o| o.success())
        .is_some_and(|o| !o.stdout.iter().all(u8::is_ascii_whitespace));
    Some(GitRemoteStatus {
        branch,
        upstream,
        ahead,
        behind,
        ahead_of_default,
        dirty,
        fetched_ms,
        fetch_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_from_thirty_seconds_to_fifteen_minutes() {
        assert_eq!(Backoff::delay(1), Duration::from_secs(30));
        assert_eq!(Backoff::delay(2), Duration::from_secs(60));
        assert_eq!(Backoff::delay(5), Duration::from_secs(480));
        assert_eq!(Backoff::delay(6), Duration::from_secs(900));
        assert_eq!(Backoff::delay(40), Duration::from_secs(900));
        let mut b = Backoff::default();
        let now = Instant::now();
        assert!(b.ready(now));
        b.fail(now, Some(Duration::from_secs(120)));
        assert!(!b.ready(now + Duration::from_secs(60)));
        assert!(b.ready(now + Duration::from_secs(120)));
        b.succeed();
        assert!(b.ready(now));
    }

    #[tokio::test]
    async fn config_invalidation_forgets_success_but_preserves_failure_backoff() {
        let fetcher = Fetcher::default();
        let slot = Arc::new(tokio::sync::Mutex::new(FetchState::default()));
        {
            let mut state = slot.lock().await;
            state.last_ok = Some((Instant::now(), 123));
            state.last_error = Some("offline".into());
            state.backoff.fail(Instant::now(), None);
        }
        fetcher.repos.lock().insert(("repo".into(), "origin".into()), slot.clone());
        fetcher.invalidate().await;
        let state = slot.lock().await;
        assert!(state.last_ok.is_none());
        assert_eq!(state.last_error.as_deref(), Some("offline"));
        assert!(!state.backoff.ready(Instant::now()));
    }

    #[test]
    fn left_right_counts() {
        assert_eq!(parse_left_right("3\t1\n"), (3, 1));
        assert_eq!(parse_left_right("garbage"), (0, 0));
        assert_eq!(parse_left_right(""), (0, 0));
    }
}
