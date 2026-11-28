//! Process groups and termination.
//!
//! - Unix: the child leads a new process group (`setpgid(0, 0)`), and the
//!   group is signalled with `killpg`.
//! - Windows: the child starts suspended in a new console process group
//!   (`CREATE_NEW_PROCESS_GROUP`), joins a new Job Object, then resumes, so
//!   nothing it starts can escape the job. [`Stop::Terminate`] sends the group
//!   `CTRL_BREAK_EVENT` (Node and Bun see `SIGBREAK`) so it can shut down
//!   cleanly; [`Stop::Kill`] calls `TerminateJobObject`. The job is also
//!   marked kill-on-close, so dropping the [`ProcessGroup`] ends everything
//!   still in it.
//!
//! A console break only reaches processes attached to this process's
//! console. Without one (a GUI parent), [`Stop::Terminate`] fails with
//! [`io::ErrorKind::Unsupported`]; callers then go straight to
//! [`Stop::Kill`] after their other graceful step (closing stdin).

use std::io;

/// How to stop a process or group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// Ask it to exit: SIGTERM on Unix, `CTRL_BREAK_EVENT` to its console
    /// process group on Windows.
    Terminate,
    /// SIGKILL on Unix; `TerminateJobObject`/`TerminateProcess` on Windows.
    Kill,
}

/// The exit code Windows processes get when Noli terminates them.
#[cfg(windows)]
pub const TERMINATED_EXIT_CODE: u32 = 1;

#[cfg(unix)]
impl Stop {
    fn signal(self) -> nix::sys::signal::Signal {
        match self {
            Stop::Terminate => nix::sys::signal::Signal::SIGTERM,
            Stop::Kill => nix::sys::signal::Signal::SIGKILL,
        }
    }
}

/// A child process and everything it starts.
#[derive(Debug)]
pub struct ProcessGroup {
    #[cfg(unix)]
    pgid: i32,
    #[cfg(windows)]
    job: crate::windows::Job,
    /// The first process, whose PID names its console process group, held
    /// open so its PID can't be reused and its exit can be seen.
    #[cfg(windows)]
    leader: u32,
    #[cfg(windows)]
    leader_process: std::os::windows::io::OwnedHandle,
}

#[cfg(windows)]
const CREATE_SUSPENDED: u32 = windows_sys::Win32::System::Threading::CREATE_SUSPENDED;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

impl ProcessGroup {
    /// Spawns `command` as the first process of a new group. On Windows this
    /// sets the command's creation flags.
    pub fn spawn(command: &mut tokio::process::Command) -> io::Result<(tokio::process::Child, ProcessGroup)> {
        #[cfg(unix)]
        {
            command.process_group(0);
            let child = command.spawn()?;
            let group = Self::led_by(child.id())?;
            Ok((child, group))
        }
        #[cfg(windows)]
        {
            command.creation_flags(CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP);
            let mut child = command.spawn()?;
            match Self::adopt_suspended(child.raw_handle(), child.id()) {
                Ok(group) => Ok((child, group)),
                Err(error) => {
                    let _ = child.start_kill();
                    Err(error)
                }
            }
        }
    }

    /// [`ProcessGroup::spawn`] for a blocking `std::process::Command`.
    pub fn spawn_std(command: &mut std::process::Command) -> io::Result<(std::process::Child, ProcessGroup)> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            let child = command.spawn()?;
            let group = Self::led_by(Some(child.id()))?;
            Ok((child, group))
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP);
            let mut child = command.spawn()?;
            match Self::adopt_suspended(Some(child.as_raw_handle()), Some(child.id())) {
                Ok(group) => Ok((child, group)),
                Err(error) => {
                    let _ = child.kill();
                    Err(error)
                }
            }
        }
    }

    #[cfg(unix)]
    fn led_by(pid: Option<u32>) -> io::Result<Self> {
        let pgid = pid
            .and_then(|pid| i32::try_from(pid).ok())
            .ok_or_else(|| io::Error::other("the new process has no ID"))?;
        Ok(Self { pgid })
    }

    #[cfg(windows)]
    fn adopt_suspended(handle: Option<std::os::windows::io::RawHandle>, pid: Option<u32>) -> io::Result<Self> {
        let (Some(handle), Some(pid)) = (handle, pid) else {
            return Err(io::Error::other("the new process has no handle"));
        };
        let job = crate::windows::Job::new()?;
        job.assign(handle)?;
        // The child is suspended and its handle held, so `pid` is still it.
        let leader_process = match crate::windows::open_process(pid) {
            Ok(process) => process,
            Err(error) => {
                let _ = job.terminate(TERMINATED_EXIT_CODE);
                return Err(error);
            }
        };
        let group = Self { job, leader: pid, leader_process };
        if let Err(error) = crate::windows::resume_threads(pid) {
            let _ = group.job.terminate(TERMINATED_EXIT_CODE);
            return Err(error);
        }
        Ok(group)
    }

    /// The process group ID (the first process's PID) on Unix.
    #[cfg(unix)]
    pub fn id(&self) -> i32 {
        self.pgid
    }

    /// Stops every process in the group. A group that has already ended is
    /// not an error. On Windows [`Stop::Terminate`] fails with `Unsupported`
    /// when the group shares no console with this process, and with
    /// `NotFound` once the leader has exited: a break to a group ID without
    /// its leader could reach every process on the console, so none is sent
    /// (use [`Stop::Kill`] for what is left).
    pub fn stop(&self, how: Stop) -> io::Result<()> {
        #[cfg(unix)]
        {
            match nix::sys::signal::killpg(nix::unistd::Pid::from_raw(self.pgid), how.signal()) {
                Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
                Err(errno) => Err(errno.into()),
            }
        }
        #[cfg(windows)]
        {
            match how {
                Stop::Terminate => crate::windows::break_group(&self.leader_process, self.leader),
                Stop::Kill => self.job.terminate(TERMINATED_EXIT_CODE),
            }
        }
    }

    /// IDs of the processes currently in the group's Job Object.
    #[cfg(windows)]
    pub fn process_ids(&self) -> io::Result<Vec<u32>> {
        self.job.process_ids()
    }
}

/// Windows: keeps this process's own standard handles out of every child it
/// starts afterwards; a child still gets the ones its `Command` names
/// (std duplicates those). Without this a detached child inherits, say, the
/// pipe a caller reads this process's output from, and that caller waits
/// until the child exits. Unix children only inherit what `Command` sets up.
#[cfg(windows)]
pub fn disinherit_std_handles() -> io::Result<()> {
    crate::windows::disinherit_std_handles()
}

/// Makes this process ignore Ctrl+C, as one started by a service, an SSH
/// session or into a new process group does: test support. A ConPTY shell
/// started afterwards must still take Ctrl+C.
#[cfg(windows)]
#[doc(hidden)]
pub fn ignore_ctrl_c_for_test() -> io::Result<()> {
    crate::windows::ignore_ctrl_c(true)
}

/// Whether a process with this ID exists. On Unix this includes a zombie
/// that hasn't been reaped and a process this user may not signal; on
/// Windows, a process that hasn't exited (including one this user may not
/// open).
pub fn exists(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else { return false };
        !matches!(nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None), Err(nix::errno::Errno::ESRCH))
    }
    #[cfg(windows)]
    {
        crate::windows::process_running(pid)
    }
}

/// Whether any member of an owned Unix process group may still be alive.
/// Permission failures and unknown group IDs cannot prove safe reclamation.
#[cfg(unix)]
pub fn group_exists(pgid: i32) -> bool {
    pgid <= 0 || !matches!(nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pgid), None), Err(nix::errno::Errno::ESRCH))
}

/// Lets [`stop`] ask this one child to exit. On Windows the child leads its
/// own console process group (`CREATE_NEW_PROCESS_GROUP`), the only target a
/// console break can name; call [`register_stoppable`] after spawning. Unix
/// signals reach any process, so nothing changes there.
pub fn prepare_stoppable(command: &mut tokio::process::Command) {
    #[cfg(windows)]
    command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    #[cfg(unix)]
    let _ = command;
}

/// Records a child started after [`prepare_stoppable`], so [`stop`] may send
/// it a console break. The record holds a process handle, so the PID can't be
/// reused while it is listed; exited children are dropped from it.
pub fn register_stoppable(child: &tokio::process::Child) -> io::Result<()> {
    #[cfg(windows)]
    {
        let pid = child.id().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the child has exited"))?;
        crate::windows::register_stoppable(pid)
    }
    #[cfg(unix)]
    {
        let _ = child;
        Ok(())
    }
}

/// Stops one process. `NotFound` when there is no such process. On Windows
/// [`Stop::Terminate`] needs a child registered with
/// [`register_stoppable`] (`Unsupported` otherwise, never a break to some
/// other group) and a shared console (`Unsupported` without one).
pub fn stop(pid: u32, how: Stop) -> io::Result<()> {
    #[cfg(unix)]
    {
        let pid = i32::try_from(pid).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "process ID out of range"))?;
        match nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), how.signal()) {
            Ok(()) => Ok(()),
            Err(nix::errno::Errno::ESRCH) => Err(io::Error::new(io::ErrorKind::NotFound, "no such process")),
            Err(errno) => Err(errno.into()),
        }
    }
    #[cfg(windows)]
    {
        match how {
            Stop::Terminate => crate::windows::break_stoppable(pid),
            Stop::Kill => crate::windows::terminate_process(pid, TERMINATED_EXIT_CODE),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    async fn gone_within(pid: u32, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while exists(pid) {
            if Instant::now() > deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        true
    }

    /// A command that starts one long-lived descendant and waits.
    fn parent_of_a_sleeper() -> tokio::process::Command {
        #[cfg(unix)]
        {
            let mut command = tokio::process::Command::new("sh");
            command.args(["-c", "sleep 60 & echo $!; wait"]);
            command
        }
        #[cfg(windows)]
        {
            let mut command = tokio::process::Command::new("cmd.exe");
            command.args(["/d", "/c", "ping -n 60 127.0.0.1 >nul"]);
            command
        }
    }

    fn lone_sleeper() -> tokio::process::Command {
        #[cfg(unix)]
        {
            let mut command = tokio::process::Command::new("sleep");
            command.arg("60");
            command
        }
        #[cfg(windows)]
        {
            let mut command = tokio::process::Command::new("ping.exe");
            command.args(["-n", "60", "127.0.0.1"]);
            command
        }
    }

    /// The descendant's PID: echoed by the shell on Unix, read from the Job
    /// Object on Windows.
    async fn descendant(child: &mut tokio::process::Child, group: &ProcessGroup) -> u32 {
        #[cfg(unix)]
        {
            use tokio::io::AsyncBufReadExt;
            let _ = group;
            let stdout = child.stdout.take().unwrap();
            let mut line = String::new();
            tokio::io::BufReader::new(stdout).read_line(&mut line).await.unwrap();
            line.trim().parse().unwrap()
        }
        #[cfg(windows)]
        {
            let leader = child.id().unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(&pid) = group.process_ids().unwrap().iter().find(|&&pid| pid != leader) {
                    return pid;
                }
                assert!(Instant::now() < deadline, "the descendant never joined the job");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    #[tokio::test]
    async fn stopping_a_group_ends_descendants_but_not_outsiders() {
        let mut command = parent_of_a_sleeper();
        command.stdout(std::process::Stdio::piped()).kill_on_drop(true);
        let (mut leader, group) = ProcessGroup::spawn(&mut command).unwrap();
        let descendant = descendant(&mut leader, &group).await;
        assert!(exists(descendant));

        let mut outsider = lone_sleeper().kill_on_drop(true).spawn().unwrap();
        let outsider_pid = outsider.id().unwrap();

        group.stop(Stop::Kill).unwrap();
        let status = tokio::time::timeout(Duration::from_secs(10), leader.wait()).await.unwrap().unwrap();
        assert!(!status.success());
        assert!(gone_within(descendant, Duration::from_secs(10)).await, "the descendant outlived its group");
        assert!(exists(outsider_pid), "a process outside the group must survive");
        // Stopping a group that has ended is not an error.
        group.stop(Stop::Kill).unwrap();

        stop(outsider_pid, Stop::Kill).unwrap();
        outsider.wait().await.unwrap();
        assert!(gone_within(outsider_pid, Duration::from_secs(10)).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn group_liveness_survives_leader_exit_until_descendants_end() {
        let mut command = parent_of_a_sleeper();
        command.stdout(std::process::Stdio::piped()).kill_on_drop(true);
        let (mut leader, group) = ProcessGroup::spawn(&mut command).unwrap();
        let descendant = descendant(&mut leader, &group).await;
        let leader_pid = leader.id().unwrap();
        stop(leader_pid, Stop::Kill).unwrap();
        tokio::time::timeout(Duration::from_secs(10), leader.wait()).await.unwrap().unwrap();
        let retained = group_exists(group.id());
        let descendant_alive = exists(descendant);
        group.stop(Stop::Kill).unwrap();
        assert!(retained && descendant_alive, "a dead leader does not prove its private profile is unused");
        assert!(gone_within(descendant, Duration::from_secs(10)).await);
        assert!(!group_exists(group.id()));
        assert!(group_exists(0) && group_exists(-1), "invalid ownership records cannot authorize cleanup");
    }

    #[tokio::test]
    async fn stopping_a_missing_process_reports_not_found() {
        let mut child = lone_sleeper().spawn().unwrap();
        let pid = child.id().unwrap();
        stop(pid, Stop::Kill).unwrap();
        child.wait().await.unwrap();
        assert!(!exists(pid));
        assert_eq!(stop(pid, Stop::Kill).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn blocking_commands_join_a_group_too() {
        #[cfg(unix)]
        let mut command = {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "exit 7"]);
            command
        };
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd.exe");
            command.args(["/d", "/c", "exit 7"]);
            command
        };
        let (mut child, _group) = ProcessGroup::spawn_std(&mut command).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(7), "the resumed process runs to completion");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn dropping_the_group_ends_its_processes() {
        let mut command = parent_of_a_sleeper();
        let (mut leader, group) = ProcessGroup::spawn(&mut command).unwrap();
        let descendant = descendant(&mut leader, &group).await;
        drop(group);
        tokio::time::timeout(Duration::from_secs(10), leader.wait()).await.unwrap().unwrap();
        assert!(gone_within(descendant, Duration::from_secs(10)).await);
    }

    /// A child that writes `clean` to `$NOLI_MARKER` and exits 0 when asked
    /// to stop: on SIGTERM (Unix), or on SIGBREAK, Bun's name for a console
    /// break (Windows; OMP runs on Bun).
    fn graceful_child(marker: &std::path::Path) -> tokio::process::Command {
        #[cfg(unix)]
        let mut command = {
            let mut command = tokio::process::Command::new("sh");
            command.args(["-c", "trap 'printf clean > \"$NOLI_MARKER\"; exit 0' TERM; printf ready; while :; do sleep 0.05; done"]);
            command
        };
        #[cfg(windows)]
        let mut command = {
            let mut command = tokio::process::Command::new("bun");
            command.args(["-e", "process.on('SIGBREAK', () => { require('fs').writeFileSync(process.env.NOLI_MARKER, 'clean'); process.exit(0); }); process.stdout.write('ready'); setInterval(() => {}, 1000);"]);
            command
        };
        command.env("NOLI_MARKER", marker).stdout(std::process::Stdio::piped()).kill_on_drop(true);
        command
    }

    async fn ready(child: &mut tokio::process::Child) {
        use tokio::io::AsyncReadExt;
        let mut ready = [0u8; 5];
        child.stdout.as_mut().unwrap().read_exact(&mut ready).await.unwrap();
        assert_eq!(&ready, b"ready");
    }

    #[tokio::test]
    async fn terminating_a_group_lets_it_shut_down_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let (mut child, group) = ProcessGroup::spawn(&mut graceful_child(&marker)).unwrap();
        ready(&mut child).await;
        group.stop(Stop::Terminate).unwrap();
        let status = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.unwrap().unwrap();
        assert_eq!(status.code(), Some(0), "the child handled the request and exited by itself");
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "clean");
    }

    #[tokio::test]
    async fn a_registered_child_can_be_asked_to_exit() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let mut command = graceful_child(&marker);
        prepare_stoppable(&mut command);
        let mut child = command.spawn().unwrap();
        register_stoppable(&child).unwrap();
        ready(&mut child).await;
        stop(child.id().unwrap(), Stop::Terminate).unwrap();
        let status = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.unwrap().unwrap();
        assert_eq!(status.code(), Some(0));
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "clean");
    }

    /// Negative control: a console break goes only to registered groups,
    /// never to a PID that may share this process's group.
    #[cfg(windows)]
    #[tokio::test]
    async fn an_unregistered_child_is_never_sent_a_break() {
        let mut child = lone_sleeper().kill_on_drop(true).spawn().unwrap();
        let error = stop(child.id().unwrap(), Stop::Terminate).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(exists(child.id().unwrap()));
        child.kill().await.unwrap();
    }

    /// A break is never sent to a group whose leader has exited, even while
    /// its descendants run: that group ID could reach every console process.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_group_whose_leader_exited_is_never_sent_a_break() {
        let mut command = tokio::process::Command::new("cmd.exe");
        command.args(["/d", "/c", "start /b ping -n 60 127.0.0.1 >nul"]);
        let (mut leader, group) = ProcessGroup::spawn(&mut command).unwrap();
        let leader_pid = leader.id().unwrap();
        tokio::time::timeout(Duration::from_secs(10), leader.wait()).await.unwrap().unwrap();
        let left: Vec<u32> = group.process_ids().unwrap().into_iter().filter(|&pid| pid != leader_pid).collect();
        assert!(!left.is_empty(), "the descendant outlives its leader in the job");
        let error = group.stop(Stop::Terminate).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        group.stop(Stop::Kill).unwrap();
        for pid in left {
            assert!(gone_within(pid, Duration::from_secs(10)).await);
        }
    }

    /// The same for a registered child: once it has exited, no break.
    #[cfg(windows)]
    #[tokio::test]
    async fn an_exited_registered_child_is_never_sent_a_break() {
        let mut command = tokio::process::Command::new("cmd.exe");
        command.args(["/d", "/c", "exit 0"]);
        prepare_stoppable(&mut command);
        let mut child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        register_stoppable(&child).unwrap();
        child.wait().await.unwrap();
        assert_eq!(stop(pid, Stop::Terminate).unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
