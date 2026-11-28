//! Exercises real PTYs through the same typed Runtime commands as RPC.
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::{sync::Arc, time::Duration};
use noli_core::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_server::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api::{self as ui, UiCommand as C, UiCommandResult as R};
#[path = "support/shell_wait.rs"]
mod shell_wait;
use shell_wait::{OUTLIVES_HANG, SHELL_HANG};

fn setup() -> (tempfile::TempDir, Arc<Runtime>, String) {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open_in_memory().unwrap());
    let thread = ThreadId::generate();
    let project = ProjectId::generate();
    core.apply(Some(&thread), &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: "PTY".into(), path: dir.path().display().to_string(), is_git: false, default_branch: None },
        DecidedEvent::ThreadCreated { project_id: Some(project), title: "PTY".into(), workspace: ui::Workspace { kind: ui::WorkspaceKind::Checkout, path: dir.path().display().to_string(), branch: None, base: None }, settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None } },
    ], vec![]).unwrap();
    let runtime = Runtime::new(core, RuntimeConfig {
        identity: ServerIdentity { server_id: "pty-test".into(), server_version: "test".into(), started_ms: 0 },
        data_dir: dir.path().into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
        secrets: Arc::from(noli_server::secrets::open(ui::SecretStoreKind::File, dir.path().join("secrets")).unwrap()), live: Arc::new(|_, _| {}),
    }).unwrap();
    (dir, runtime, thread.as_str().to_owned())
}
async fn open(runtime: &Arc<Runtime>, thread_id: &str) -> String {
    match runtime.execute(C::TerminalOpen { thread_id: thread_id.into(), cols: 80, rows: 24, shell_integration: true }).await.unwrap() { R::TerminalOpen(opened) => opened.terminal_id, other => panic!("{other:?}") }
}
async fn bytes(runtime: &Arc<Runtime>, terminal_id: &str, data: Vec<u8>) -> u64 {
    let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: terminal_id.into(), after: 0 }).await.unwrap() else { panic!() };
    let sequence = output.input_sequence + 1;
    let R::TerminalWrite(ack) = runtime.execute(C::TerminalWrite { terminal_id: terminal_id.into(), sequence, data }).await.unwrap() else { panic!() };
    assert_eq!(ack.sequence, sequence);
    sequence
}
async fn write(runtime: &Arc<Runtime>, terminal_id: &str, data: &str) {
    bytes(runtime, terminal_id, data.as_bytes().to_vec()).await;
}
async fn interrupt(runtime: &Arc<Runtime>, terminal_id: &str) {
    let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: terminal_id.into(), after: 0 }).await.unwrap() else { panic!() };
    let sequence = output.input_sequence + 1;
    let R::TerminalInterrupt(ack) = runtime.execute(C::TerminalInterrupt { terminal_id: terminal_id.into(), sequence }).await.unwrap() else { panic!() };
    assert_eq!(ack.sequence, sequence);
}
async fn collect(runtime: &Arc<Runtime>, id: &str, cursor: &mut u64, text: &mut String, marker: &str) {
    tokio::time::timeout(SHELL_HANG, async {
        loop {
            let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: id.into(), after: *cursor }).await.unwrap() else { panic!("wrong result") };
            *cursor = output.offset;
            text.push_str(&output.data);
            if text.contains(marker) { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap_or_else(|_| panic!("no {marker:?} in the shell output within {SHELL_HANG:?}: {text}"));
}
/// A command line that runs until something ends it, and prints
/// `<tag>_RUNNING` once it does. The marker comes from the `/bin/sh` the
/// shell has already exec'd, so a signal sent after it is seen reaches a
/// program with default handling. An interrupt sent sooner can land while
/// the shell's forked child still runs the shell's own handlers, before
/// its exec, and the shell drops it; on a loaded host that window is wide.
fn long_running(tag: &str) -> String {
    format!("/bin/sh -c 'printf \"%s_%s\\n\" {tag} RUNNING; exec sleep {OUTLIVES_HANG}'\n")
}
#[tokio::test]
async fn projectless_terminal_restores_private_cwd_and_refuses_replacement() {
    let (_dir, runtime, _) = setup();
    let R::ThreadsCreate(thread) = runtime.execute(C::ThreadsCreate {
        project_id: None, title: Some("Temporary terminal".into()), worktree: false, base: None,
        settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None },
    }).await.unwrap() else { panic!("thread"); };
    std::fs::remove_dir(&thread.workspace.path).unwrap();
    let id = open(&runtime, &thread.id).await;
    let mut cursor = 0;
    let mut text = String::new();
    write(&runtime, &id, "pwd -P > terminal-cwd.txt; printf 'RESTORE_%s\\n' DONE\n").await;
    collect(&runtime, &id, &mut cursor, &mut text, "RESTORE_DONE").await;
    let file = std::path::Path::new(&thread.workspace.path).join("terminal-cwd.txt");
    assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), thread.workspace.path);
    assert!(!std::path::Path::new(&thread.workspace.path).join(".git").exists());
    runtime.execute(C::TerminalClose { terminal_id: id }).await.unwrap();
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(&thread.workspace.path).unwrap();
    std::fs::write(&thread.workspace.path, "replacement").unwrap();
    let error = runtime.execute(C::TerminalOpen { thread_id: thread.id, cols: 80, rows: 24, shell_integration: true }).await.unwrap_err();
    assert_eq!(error.to_ui("test").code, "temporary_workspace_blocked");
    assert_eq!(std::fs::read_to_string(&thread.workspace.path).unwrap(), "replacement");
    std::fs::remove_file(&thread.workspace.path).unwrap();
    runtime.shutdown().await;
}

#[tokio::test]
async fn shell_workspace_input_resize_interrupt_exit_and_cleanup() {
    let (dir, runtime, thread) = setup();
    let id = open(&runtime, &thread).await;
    let mut cursor = 0;
    let mut text = String::new();
    // A split token avoids matching the echoed command instead of its result.
    write(&runtime, &id, "printf '\\nNOLI_%s\\n' READY\n").await;
    collect(&runtime, &id, &mut cursor, &mut text, "NOLI_READY").await;
    let cwd = dir.path().canonicalize().unwrap();
    write(&runtime, &id, "printf '\\nCWD=%s\\n' \"$(pwd -P)\"\n").await;
    collect(&runtime, &id, &mut cursor, &mut text, &format!("CWD={}", cwd.display())).await;
    runtime.execute(C::TerminalResize { terminal_id: id.clone(), cols: 103, rows: 37 }).await.unwrap();
    write(&runtime, &id, "stty size; printf 'SIZE_%s\\n' DONE\n").await;
    collect(&runtime, &id, &mut cursor, &mut text, "SIZE_DONE").await;
    assert!(text.contains("37 103"), "{text}");
    text.clear();
    write(&runtime, &id, &long_running("LONG")).await;
    collect(&runtime, &id, &mut cursor, &mut text, "LONG_RUNNING").await;
    interrupt(&runtime, &id).await;
    write(&runtime, &id, "printf 'INT_%s\\n' OK\n").await;
    collect(&runtime, &id, &mut cursor, &mut text, "INT_OK").await;
    write(&runtime, &id, "printf '\\342'; sleep 0.1; printf '\\202\\254\\n'; exit\n").await;
    tokio::time::timeout(SHELL_HANG, async {
        loop {
            let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: id.clone(), after: cursor }).await.unwrap() else { panic!() };
            cursor = output.offset;
            text.push_str(&output.data);
            if output.exited { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("the shell must exit");
    assert!(text.contains('€'), "{text}");
    assert!(!text.contains('\u{fffd}'), "{text}");
    let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: id.clone(), after: cursor }).await.unwrap() else { panic!() };
    assert_eq!(output.data, "");
    runtime.execute(C::TerminalClose { terminal_id: id.clone() }).await.unwrap();
    assert!(runtime.execute(C::TerminalRead { terminal_id: id, after: 0 }).await.is_err());

    // Close and shutdown end the shell even with a background job holding
    // the PTY. Whether zsh then hangs up its `&` job is zsh's own policy, and
    // under heavy load zsh sometimes exits without doing so (1 in 20 runs
    // under 24 CPU hogs on bombus, with any grace). Noli's part, waiting for
    // the shell to forward SIGHUP, is unit-tested in src/terminal.rs with a
    // stand-in shell and a grace of its own.
    for shutdown in [false, true] {
        let id = open(&runtime, &thread).await;
        let pidfile = dir.path().join(if shutdown { "shutdown.pid" } else { "close.pid" });
        // The job writes its own PID, its shell's, and a marker once it runs
        // its own program, so the shell has started it before the hangup.
        write(&runtime, &id, &format!("/bin/sh -c 'printf \"%s %s\" $$ $PPID > \"$1\"; printf \"PID_%s\\n\" SAVED; exec sleep {OUTLIVES_HANG}' job '{}' &\n", pidfile.display())).await;
        let mut cursor = 0;
        let mut text = String::new();
        collect(&runtime, &id, &mut cursor, &mut text, "PID_SAVED").await;
        let pids = std::fs::read_to_string(pidfile).unwrap().split(' ').map(|pid| pid.parse().unwrap()).collect::<Vec<i32>>();
        if shutdown { runtime.shutdown().await; } else { runtime.execute(C::TerminalClose { terminal_id: id.clone() }).await.unwrap(); }
        let shell = ends(pids[1], pids[0]).await;
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pids[0]), nix::sys::signal::Signal::SIGKILL);
        if let Err(state) = shell { panic!("the shell must end after {}: {state}", if shutdown { "shutdown" } else { "close" }); }
        assert!(runtime.execute(C::TerminalRead { terminal_id: id, after: 0 }).await.is_err());
    }
    assert!(runtime.execute(C::TerminalOpen { thread_id: thread, cols: 80, rows: 24, shell_integration: true }).await.is_err());
}

/// Waits up to [`SHELL_HANG`] for process `pid` to end. If it doesn't, the
/// error shows it and `other` (its job or its shell) as `ps` sees them, and
/// `pid` is killed, so a failing test leaves nothing running.
async fn ends(pid: i32, other: i32) -> Result<(), String> {
    let process = nix::unistd::Pid::from_raw(pid);
    let ended = tokio::time::timeout(SHELL_HANG, async {
        while nix::sys::signal::kill(process, None).is_ok() { tokio::time::sleep(Duration::from_millis(20)).await; }
    }).await.is_ok();
    if ended { return Ok(()); }
    let state = std::process::Command::new("ps").args(["-o", "pid,ppid,pgid,stat,command", "-p", &format!("{pid},{other}")]).output()
        .map_or_else(|error| error.to_string(), |ps| String::from_utf8_lossy(&ps.stdout).into_owned());
    let _ = nix::sys::signal::kill(process, nix::sys::signal::Signal::SIGKILL);
    Err(format!("{pid} still runs after {SHELL_HANG:?}:\n{state}"))
}

/// Closing a shell that ignores SIGHUP waits out its kill grace period;
/// meanwhile the closed terminal is already gone and other terminals open
/// and read as usual (the registry lock is not held across `stop()`).
#[tokio::test]
async fn slow_terminal_stop_does_not_block_other_terminals() {
    let (_dir, runtime, thread) = setup();
    let slow = open(&runtime, &thread).await;
    let (mut cursor, mut text) = (0, String::new());
    // An ignored signal survives exec, so the direct child outlives the hangup.
    write(&runtime, &slow, "trap '' HUP; printf 'HUP_%s\\n' IGNORED; exec sleep 30\n").await;
    collect(&runtime, &slow, &mut cursor, &mut text, "HUP_IGNORED").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let other = open(&runtime, &thread).await;
    let closing = tokio::spawn({
        let runtime = runtime.clone();
        let slow = slow.clone();
        async move { runtime.execute(C::TerminalClose { terminal_id: slow }).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while runtime.execute(C::TerminalRead { terminal_id: slow.clone(), after: 0 }).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }).await.expect("a closing terminal is unreachable at once");
    runtime.execute(C::TerminalRead { terminal_id: other.clone(), after: 0 }).await.unwrap();
    let opened = open(&runtime, &thread).await;
    runtime.execute(C::TerminalRead { terminal_id: opened.clone(), after: 0 }).await.unwrap();
    assert!(!closing.is_finished(), "the HUP-resistant shell is still being stopped");
    closing.await.unwrap().unwrap();
    for id in [other, opened] { runtime.execute(C::TerminalClose { terminal_id: id }).await.unwrap(); }
    runtime.shutdown().await;
}

#[tokio::test]
async fn archived_and_missing_workspaces_cannot_open() {
    let (dir, runtime, thread) = setup();
    let id = open(&runtime, &thread).await;
    runtime.execute(C::ThreadsArchive { thread_id: thread.clone() }).await.unwrap();
    assert!(runtime.execute(C::TerminalRead { terminal_id: id, after: 0 }).await.is_err());
    assert!(runtime.execute(C::TerminalOpen { thread_id: thread.clone(), cols: 80, rows: 24, shell_integration: true }).await.is_err());
    runtime.execute(C::ThreadsUnarchive { thread_id: thread.clone() }).await.unwrap();
    dir.close().unwrap();
    assert!(runtime.execute(C::TerminalOpen { thread_id: thread, cols: 80, rows: 24, shell_integration: true }).await.is_err());
}

#[tokio::test]
async fn archive_serializes_with_terminal_creation() {
    let (_dir, runtime, thread) = setup();
    let (opened, archived) = tokio::join!(
        runtime.execute(C::TerminalOpen { thread_id: thread.clone(), cols: 80, rows: 24, shell_integration: true }),
        runtime.execute(C::ThreadsArchive { thread_id: thread.clone() }),
    );
    archived.unwrap();
    if let Ok(R::TerminalOpen(opened)) = opened {
        assert!(runtime.execute(C::TerminalRead { terminal_id: opened.terminal_id, after: 0 }).await.is_err());
    }
    assert!(runtime.execute(C::TerminalOpen { thread_id: thread, cols: 80, rows: 24, shell_integration: true }).await.is_err());
}

#[tokio::test]
async fn saturated_paste_does_not_block_resize_or_interrupt() {
    let (_dir, runtime, thread) = setup();
    let id = open(&runtime, &thread).await;
    let mut cursor = 0;
    let mut text = String::new();
    write(&runtime, &id, &format!("stty -icanon -echo; {}; stty sane; printf 'BLOCK_%s\\n' OVER\n", long_running("BLOCK").trim_end())).await;
    collect(&runtime, &id, &mut cursor, &mut text, "BLOCK_RUNNING").await;
    let mut sequence = 2;
    let paste = vec![b'x'; 64 * 1024];
    let mut rejected = false;
    for _ in 0..32 {
        let result = tokio::time::timeout(Duration::from_secs(1), runtime.execute(C::TerminalWrite { terminal_id: id.clone(), sequence, data: paste.clone() })).await.expect("input acceptance must not block");
        if result.is_err() { rejected = true; break; }
        sequence += 1;
    }
    assert!(rejected, "server must bound accepted undelivered paste");
    tokio::time::timeout(Duration::from_secs(1), runtime.execute(C::TerminalResize { terminal_id: id.clone(), cols: 91, rows: 31 })).await.unwrap().unwrap();
    // The pending numbered frame did not arrive/was rejected. Interrupt may
    // consume its slot as well as its own, fencing a subsequent late arrival.
    let R::TerminalInterrupt(ack) = tokio::time::timeout(Duration::from_secs(1), runtime.execute(C::TerminalInterrupt { terminal_id: id.clone(), sequence: sequence + 1 })).await.unwrap().unwrap() else { panic!() };
    assert_eq!(ack.sequence, sequence + 1);
    let R::TerminalWrite(late) = runtime.execute(C::TerminalWrite { terminal_id: id.clone(), sequence, data: b"must not execute".to_vec() }).await.unwrap() else { panic!() };
    assert_eq!(late.sequence, ack.sequence);
    text.clear();
    write(&runtime, &id, "stty sane; printf 'PASTE_%s\\n' CANCELLED\n").await;
    collect(&runtime, &id, &mut cursor, &mut text, "PASTE_CANCELLED").await;
    assert!(!text.contains("must not execute"));
    runtime.shutdown().await;
}

#[tokio::test]
async fn unicode_mouse_bytes_and_raw_interrupt_reach_the_slave_unchanged() {
    let (dir, runtime, thread) = setup();
    let id = open(&runtime, &thread).await;
    let mut cursor = 0;
    let mut text = String::new();
    // The interrupt flushes input nothing has read yet, so it waits until the
    // payload has been read: RAW_TAKEN is printed only then, however late a
    // loaded host runs `head`.
    let capture = dir.path().join("raw-bytes");
    write(&runtime, &id, &format!("stty raw -echo; printf 'RAW_%s\\n' READY; head -c 9 > '{0}'; printf 'RAW_%s\\n' TAKEN; head -c 1 >> '{0}'; stty sane; od -An -tx1 '{0}'; printf 'RAW_%s\\n' DONE\n", capture.display())).await;
    collect(&runtime, &id, &mut cursor, &mut text, "RAW_READY").await;
    bytes(&runtime, &id, vec![0xe2, 0x82, 0xac, 0x1b, 0x5b, 0x4d, 0x20, 0xe1, 0xfe]).await;
    collect(&runtime, &id, &mut cursor, &mut text, "RAW_TAKEN").await;
    interrupt(&runtime, &id).await;
    collect(&runtime, &id, &mut cursor, &mut text, "RAW_DONE").await;
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(normalized.contains("e2 82 ac 1b 5b 4d 20 e1 fe 03"), "{text}");
    runtime.shutdown().await;
}

#[tokio::test]
async fn pipelined_writes_and_interrupt_with_window() {
    let (_dir, runtime, thread) = setup();
    let id = open(&runtime, &thread).await;
    let mut cursor = 0;
    let mut text = String::new();
    write(&runtime, &id, "printf 'PIPE_%s\\n' READY\n").await;
    collect(&runtime, &id, &mut cursor, &mut text, "PIPE_READY").await;
    let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: id.clone(), after: 0 }).await.unwrap() else { panic!() };
    let n = output.input_sequence;
    // Four frames in flight at once, issued last first: each is admitted
    // (held or applied) and the PTY sees them in sequence order.
    let parts = ["printf 'P_%s' ", "1; printf ", "'%s_Q\\n' ", "2\n"];
    let writes = parts.iter().enumerate().rev().map(|(i, part)| {
        runtime.execute(C::TerminalWrite { terminal_id: id.clone(), sequence: n + 1 + i as u64, data: part.as_bytes().to_vec() })
    });
    // Each ack is the highest sequence admitted in order when it was taken.
    for result in futures::future::join_all(writes).await {
        let R::TerminalWrite(ack) = result.unwrap() else { panic!() };
        assert!((n..=n + 4).contains(&ack.sequence), "{ack:?}");
    }
    let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: id.clone(), after: 0 }).await.unwrap() else { panic!() };
    assert_eq!(output.input_sequence, n + 4);
    collect(&runtime, &id, &mut cursor, &mut text, "P_12_Q").await;
    // A long-running command, then an interrupt that skips the in-flight
    // writes it fences; their late arrival is acknowledged and dropped.
    write(&runtime, &id, &long_running("LONG")).await;
    collect(&runtime, &id, &mut cursor, &mut text, "LONG_RUNNING").await;
    let fence = n + 5 + 1 + 3;
    let R::TerminalInterrupt(ack) = runtime.execute(C::TerminalInterrupt { terminal_id: id.clone(), sequence: fence }).await.unwrap() else { panic!() };
    assert_eq!(ack.sequence, fence);
    let R::TerminalWrite(late) = runtime.execute(C::TerminalWrite { terminal_id: id.clone(), sequence: fence - 1, data: b"echo must-not-run\n".to_vec() }).await.unwrap() else { panic!() };
    assert_eq!(late.sequence, fence);
    write(&runtime, &id, "printf 'AFTER_%s\\n' INT\n").await;
    text.clear();
    collect(&runtime, &id, &mut cursor, &mut text, "AFTER_INT").await;
    assert!(!text.contains("must-not-run"), "{text}");
    runtime.shutdown().await;
}

#[tokio::test]
async fn natural_shell_exit_releases_pty_but_detached_jobs_are_user_owned() {
    let (dir, runtime, thread) = setup();
    let id = open(&runtime, &thread).await;
    let survivor = dir.path().join("detached-completed");
    let ready = dir.path().join("detached-ready");
    let release = dir.path().join("detached-release");
    // Interactive zsh/bash may refuse the first `exit` while jobs are running.
    // Replacing the shell with an immediately exiting process exercises an
    // actual natural child exit without relying on shell-specific exit guards.
    // Deliberately retain inherited PTY descriptors: the output reader must
    // retire on shell exit rather than waiting for this HUP-resistant job.
    // The job holds them until the test releases it after seeing the exit, so
    // a reader that waited for the job would never report one; the job's own
    // 120 s limit only keeps a failed run from leaving it behind.
    write(&runtime, &id, &format!("/bin/sh -c 'trap \"\" HUP; printf ready > \"$1\"; end=$(($(date +%s) + 120)); while [ ! -f \"$2\" ] && [ $(date +%s) -lt $end ]; do sleep 0.05; done; printf survived > \"$3\"' job '{}' '{}' '{}' & while [ ! -f \"{}\" ]; do sleep 0.01; done; exec /bin/sh -c 'exit 0'\n", ready.display(), release.display(), survivor.display(), ready.display())).await;
    tokio::time::timeout(SHELL_HANG, async {
        loop {
            let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: id.clone(), after: 0 }).await.unwrap() else { panic!() };
            if output.exited { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("shell exit must close the PTY output despite detached jobs");
    assert!(!survivor.exists(), "the detached job still holds the PTY descriptors");
    runtime.execute(C::TerminalClose { terminal_id: id.clone() }).await.unwrap();
    assert!(runtime.execute(C::TerminalRead { terminal_id: id, after: 0 }).await.is_err());
    std::fs::write(&release, "").unwrap();
    tokio::time::timeout(SHELL_HANG, async {
        while !survivor.exists() { tokio::time::sleep(Duration::from_millis(20)).await; }
    }).await.expect("deliberately HUP-resistant job remains user-owned after shell exit");
    assert_eq!(std::fs::read_to_string(survivor).unwrap(), "survived");
    runtime.shutdown().await;
}
