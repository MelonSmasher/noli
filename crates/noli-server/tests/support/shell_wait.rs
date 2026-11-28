//! How long a terminal test waits for a shell before calling it hung.

use std::time::Duration;

/// The bound on waiting for a shell to print, exit or end a job: a hang
/// detector, not a latency budget. How long a shell takes measures the
/// host's load, not Noli (#322 reasoned the same about settlement). On the
/// shared CI runner under heavy load, zsh took over 10 s to answer
/// in CI. A shell that hasn't answered in 60 s is stuck, and the test
/// still fails in a minute rather than at the job timeout. Every wait ends
/// as soon as the shell answers, so on an idle host it costs nothing.
pub const SHELL_HANG: Duration = Duration::from_secs(60);

/// Seconds a workload that the test itself must end (an interrupt, closing
/// or shutting down the terminal) would otherwise run: ten times
/// [`SHELL_HANG`], so it can't finish on its own within a wait and pass for
/// one that was interrupted or killed.
pub const OUTLIVES_HANG: u64 = 600;
