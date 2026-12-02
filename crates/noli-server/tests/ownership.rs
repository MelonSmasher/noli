//! Real-process regressions for the app's Unix ownership control pipe.
#![allow(clippy::expect_used, clippy::unwrap_used)]
// Unix only: process-group ownership by signal; Windows uses Job Objects (noli#304).
#![cfg(unix)]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn spawn(root: &std::path::Path, owned: bool) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noli-server"));
    command.args(["serve", "--secret-store", "file"]);
    if owned {
        command.arg("--owner-stdin").env("NOLI_OWNER_LAUNCH", "test-launch");
    }
    command
        .env("NOLI_SERVER_DIR", root.join("server"))
        .env("NOLI_DATA_DIR", root.join("data"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().unwrap()
}

fn wait_exit(child: &mut Child, owned: bool) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            use std::os::unix::process::ExitStatusExt;
            assert!(
                status.success() || (owned && status.signal() == Some(9)),
                "server exited with {status}"
            );
            return status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("owned server did not shut down after owner EOF");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn owner_eof_during_startup_exits_and_releases_instance() {
    let root = tempfile::tempdir().unwrap();
    let mut child = spawn(root.path(), true);
    child.stdin.take();
    wait_exit(&mut child, true);
    assert!(!root.path().join("server/server.sock").exists());
    // The same state can start again: no surviving process or held lock.
    let mut relaunched = spawn(root.path(), true);
    relaunched.stdin.take();
    wait_exit(&mut relaunched, true);
    assert!(root.path().join("data/noli.db").exists());
}

#[test]
fn shutdown_drain_receipt_is_written_before_the_owner_group_sweep() {
    use std::os::unix::process::ExitStatusExt;

    let root = tempfile::tempdir().unwrap();
    let mut child = spawn(root.path(), true);
    child.stdin.take();
    assert_eq!(wait_exit(&mut child, true).signal(), Some(9));
    assert_eq!(std::fs::read_to_string(root.path().join("server/server.drain")).unwrap(), "test-launch\nclean\n");
    assert!(!root.path().join("server/server.error").exists());
}

#[test]
fn independent_foreground_server_ignores_stdin_eof() {
    let root = tempfile::tempdir().unwrap();
    let mut child = spawn(root.path(), false);
    child.stdin.take();
    let socket = root.path().join("server/server.sock");
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "independent server exited on stdin EOF"
        );
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("independent server did not start");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(child.try_wait().unwrap().is_none());
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child.id() as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    wait_exit(&mut child, false);
}

/// The test process stands in for the previous server by holding its lock.
fn previous_server(root: &std::path::Path) -> (noli_server::paths::ServerPaths, noli_server::instance::InstanceLock) {
    let paths = noli_server::paths::ServerPaths::new(root.join("server"), root.join("data"));
    paths.create().unwrap();
    let lock = noli_server::instance::InstanceLock::acquire(&paths).unwrap();
    (paths, lock)
}

#[test]
fn a_relaunch_waits_for_the_previous_server_to_finish_shutting_down() {
    let root = tempfile::tempdir().unwrap();
    // Shutting down: the lock is held but the socket is closed.
    let (paths, previous) = previous_server(root.path());
    let mut child = spawn(root.path(), true);
    let beacon = format!("{}\nwaiting_for_previous_server\n", child.id());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(paths.startup_beacon()).is_ok_and(|text| text.starts_with(&beacon)) {
        assert!(child.try_wait().unwrap().is_none(), "the relaunched server exited instead of waiting");
        assert!(Instant::now() < deadline, "the relaunched server did not report its wait");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_secs(1));
    assert!(child.try_wait().unwrap().is_none(), "the relaunched server gave up while the previous one stopped");
    drop(previous);
    let deadline = Instant::now() + Duration::from_secs(20);
    while std::fs::read_to_string(paths.pidfile()).ok().as_deref() != Some(format!("{}\n", child.id()).as_str())
        || std::os::unix::net::UnixStream::connect(paths.socket()).is_err()
    {
        assert!(child.try_wait().unwrap().is_none(), "the relaunched server exited after the previous one stopped");
        assert!(Instant::now() < deadline, "the relaunched server did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!paths.exit_reason().exists());
    child.stdin.take();
    wait_exit(&mut child, true);
}

#[test]
fn an_owned_server_refused_by_a_live_server_records_why_for_its_owner() {
    use std::os::unix::process::ExitStatusExt;
    let root = tempfile::tempdir().unwrap();
    // Serving: the lock is held and the socket accepts.
    let (paths, _live) = previous_server(root.path());
    let _listener = std::os::unix::net::UnixListener::bind(paths.socket()).unwrap();
    let mut child = spawn(root.path(), true);
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "the refused server kept running");
        std::thread::sleep(Duration::from_millis(20));
    };
    // The process group is still removed; the reason survives it.
    assert_eq!(status.signal(), Some(9));
    assert_eq!(
        std::fs::read_to_string(paths.exit_reason()).unwrap(),
        format!(
            "{}\ntest-launch\nnoli-server: another Noli server (pid {}) is already running for this directory\n",
            child.id(),
            std::process::id(),
        ),
    );
}
