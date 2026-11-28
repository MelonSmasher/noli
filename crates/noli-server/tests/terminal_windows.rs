//! A real ConPTY terminal through the same typed Runtime commands as RPC:
//! PowerShell runs commands, follows a resize, takes an interrupt, and
//! closing the terminal ends everything it started (its Job Object).
#![cfg(windows)]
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
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: "ConPTY".into(), path: dir.path().display().to_string(), is_git: false, default_branch: None },
        DecidedEvent::ThreadCreated { project_id: Some(project), title: "ConPTY".into(), workspace: ui::Workspace { kind: ui::WorkspaceKind::Checkout, path: dir.path().display().to_string(), branch: None, base: None }, settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None } },
    ], vec![]).unwrap();
    let runtime = Runtime::new(core, RuntimeConfig {
        identity: ServerIdentity { server_id: "conpty-test".into(), server_version: "test".into(), started_ms: 0 },
        data_dir: dir.path().into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
        secrets: Arc::from(noli_server::secrets::open(ui::SecretStoreKind::File, dir.path().join("secrets")).unwrap()), live: Arc::new(|_, _| {}),
    }).unwrap();
    (dir, runtime, thread.as_str().to_owned())
}

async fn sequence(runtime: &Arc<Runtime>, terminal_id: &str) -> u64 {
    let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: terminal_id.into(), after: 0 }).await.unwrap() else { panic!() };
    output.input_sequence + 1
}

async fn write(runtime: &Arc<Runtime>, terminal_id: &str, data: &str) {
    let sequence = sequence(runtime, terminal_id).await;
    let R::TerminalWrite(ack) = runtime.execute(C::TerminalWrite { terminal_id: terminal_id.into(), sequence, data: data.as_bytes().to_vec() }).await.unwrap() else { panic!() };
    assert_eq!(ack.sequence, sequence);
}

/// Reads until `marker` appears; PowerShell can take seconds to start, and
/// far longer on a loaded host.
async fn collect(runtime: &Arc<Runtime>, id: &str, cursor: &mut u64, text: &mut String, marker: &str) {
    tokio::time::timeout(SHELL_HANG, async {
        loop {
            let R::TerminalRead(output) = runtime.execute(C::TerminalRead { terminal_id: id.into(), after: *cursor }).await.unwrap() else { panic!("wrong result") };
            *cursor = output.offset;
            text.push_str(&output.data);
            if plain(text).contains(marker) { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap_or_else(|_| panic!("no {marker:?} in the shell output: {text}"));
}

/// `text` without the VT sequences ConPTY draws with.
fn plain(text: &str) -> String {
    strip_vt(text, false)
}

/// `plain`, split into screen rows: ConPTY may move to the next row with a
/// cursor position (CUP) instead of CRLF, so a CUP also ends a line.
fn rows(text: &str) -> String {
    strip_vt(text, true)
}

fn strip_vt(text: &str, cup_breaks: bool) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
            continue;
        }
        match chars.next() {
            // CSI: parameters, then one final byte in `@`..=`~`.
            Some('[') => {
                let end = chars.by_ref().find(|c| ('@'..='~').contains(c));
                if cup_breaks && matches!(end, Some('H' | 'f')) { plain.push('\n'); }
            }
            // OSC: up to BEL or ST.
            Some(']') => while let Some(c) = chars.next() {
                if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) { break; }
            },
            _ => {}
        }
    }
    plain
}

#[tokio::test]
async fn powershell_runs_resizes_interrupts_and_closing_ends_its_job() {
    // A server launched by a service, an SSH session or a new process group
    // inherits "ignore Ctrl+C", and its children would too. Start from there
    // on every host, so the interrupt below proves the terminal clears it.
    noli_platform::process::ignore_ctrl_c_for_test().unwrap();
    let (_dir, runtime, thread) = setup();
    let R::TerminalOpen(opened) = runtime.execute(C::TerminalOpen { thread_id: thread, cols: 80, rows: 24, shell_integration: true }).await.unwrap() else { panic!() };
    let id = opened.terminal_id;
    let mut cursor = 0;
    let mut text = String::new();
    // Joined markers never match the echoed command line itself.
    write(&runtime, &id, "'NOLI_' + 'READY'\r").await;
    collect(&runtime, &id, &mut cursor, &mut text, "NOLI_READY").await;
    write(&runtime, &id, "echo hi; 'ECHO_' + 'DONE'\r").await;
    collect(&runtime, &id, &mut cursor, &mut text, "ECHO_DONE").await;
    assert!(rows(&text).lines().any(|line| line.trim() == "hi"), "{text:?}");
    write(&runtime, &id, "Get-Process | Select -First 1; 'PROCESS_' + 'DONE'\r").await;
    collect(&runtime, &id, &mut cursor, &mut text, "PROCESS_DONE").await;
    assert!(text.contains("ProcessName"), "{text}");

    runtime.execute(C::TerminalResize { terminal_id: id.clone(), cols: 103, rows: 37 }).await.unwrap();
    write(&runtime, &id, "'SIZE_' + [Console]::WindowWidth + 'x' + [Console]::WindowHeight\r").await;
    collect(&runtime, &id, &mut cursor, &mut text, "SIZE_103x37").await;

    // Without the interrupt the ping would hold the prompt, and print its
    // statistics, only after OUTLIVES_HANG seconds.
    write(&runtime, &id, &format!("ping -n {OUTLIVES_HANG} 127.0.0.1\r")).await;
    // Interrupt ping itself, not the prompt that echoed its command line.
    collect(&runtime, &id, &mut cursor, &mut text, "Reply from").await;
    let sequence = sequence(&runtime, &id).await;
    let R::TerminalInterrupt(ack) = runtime.execute(C::TerminalInterrupt { terminal_id: id.clone(), sequence }).await.unwrap() else { panic!() };
    assert_eq!(ack.sequence, sequence);
    // ping reports its statistics when interrupted. PowerShell discards
    // input typed while it handles the interrupt, so wait for the prompt.
    collect(&runtime, &id, &mut cursor, &mut text, "Average =").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    write(&runtime, &id, "'INT_' + 'OK'\r").await;
    collect(&runtime, &id, &mut cursor, &mut text, "INT_OK").await;

    // A process the shell starts in the background belongs to its job.
    write(&runtime, &id, &format!("$p = Start-Process ping.exe '-n {OUTLIVES_HANG} 127.0.0.1' -PassThru -WindowStyle Hidden; 'CHILD=' + $p.Id + '=' + 'END'\r")).await;
    collect(&runtime, &id, &mut cursor, &mut text, "=END").await;
    let child: u32 = plain(&text).rsplit_once("CHILD=").and_then(|(_, rest)| rest.split('=').next()?.trim().parse().ok()).unwrap_or_else(|| panic!("{text:?}"));
    assert!(noli_platform::process::exists(child));
    runtime.execute(C::TerminalClose { terminal_id: id.clone() }).await.unwrap();
    let deadline = std::time::Instant::now() + SHELL_HANG;
    while noli_platform::process::exists(child) {
        assert!(std::time::Instant::now() < deadline, "pid {child}, started in the terminal, outlived it");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(runtime.execute(C::TerminalRead { terminal_id: id, after: 0 }).await.is_err());
    runtime.shutdown().await;
}
