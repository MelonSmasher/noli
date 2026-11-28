//! `noli-server start`, `status` and `stop` as separate processes, the way a
//! user runs them, with a client session in between: a project and thread, a
//! terminal that runs commands, is resized and closed, and a folder listing.
//! `start` detaches the server; `stop` asks it to shut down gracefully:
//! SIGTERM on Unix, the private stop pipe on Windows, where a detached server
//! has no console to receive an event on.
//!
//! Each step is printed, so `--nocapture` gives a transcript.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use noli_client::{ClientInfo, ConnectOptions, LocalSocket, Machine, ServerConnection};
use noli_ui_api::{ApprovalMode, ProjectSource, ThreadSettings, UiCommand as C, UiCommandResult as R, WorkspaceContextRequest};

fn run(root: &Path, args: &[&str]) -> Output {
    // `start` hands its stderr to the server it detaches. A pipe would stay
    // open until that server exits, so `output()` would wait for it.
    let stderr = std::fs::OpenOptions::new().create(true).append(true).open(root.join("stderr.log")).unwrap();
    Command::new(env!("CARGO_BIN_EXE_noli-server"))
        .args(args)
        .env("NOLI_SERVER_DIR", root.join("server"))
        .env("NOLI_DATA_DIR", root.join("data"))
        .env("NOLI_SECRET_STORE", "file")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .output()
        .unwrap()
}

fn succeed(root: &Path, args: &[&str]) -> String {
    let output = run(root, args);
    let stderr = std::fs::read_to_string(root.join("stderr.log")).unwrap_or_default();
    let log = std::fs::read_to_string(root.join("server").join("logs").join("server.log")).unwrap_or_default();
    assert!(output.status.success(), "noli-server {args:?}: {}\nstderr:\n{stderr}\nlog:\n{log}", output.status);
    let stdout = String::from_utf8(output.stdout).unwrap();
    eprintln!("$ noli-server {}\n{}", args.join(" "), stdout.trim_end());
    stdout
}

fn status(root: &Path) -> serde_json::Value {
    serde_json::from_str(&succeed(root, &["status"])).unwrap()
}

/// `text` without the VT sequences a terminal draws with.
fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
            continue;
        }
        match chars.next() {
            // CSI: parameters, then one final byte in `@`..=`~`.
            Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
            // OSC: up to BEL or ST.
            Some(']') => while let Some(c) = chars.next() {
                if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) { break; }
            },
            _ => {}
        }
    }
    plain
}

struct Terminal<'a> {
    conn: &'a ServerConnection,
    id: String,
    cursor: u64,
    text: String,
}

impl Terminal<'_> {
    async fn write(&mut self, line: &str) {
        eprintln!("terminal> {line}");
        let R::TerminalRead(output) = self.conn.call(C::TerminalRead { terminal_id: self.id.clone(), after: 0 }, None).await.unwrap() else { panic!() };
        let sequence = output.input_sequence + 1;
        // A shell reads Enter as CR from a terminal, on every platform.
        let data = format!("{line}\r").into_bytes();
        let R::TerminalWrite(ack) = self.conn.call(C::TerminalWrite { terminal_id: self.id.clone(), sequence, data }, None).await.unwrap() else { panic!() };
        assert_eq!(ack.sequence, sequence);
    }

    /// Reads until `marker` appears; returns what arrived meanwhile.
    async fn until(&mut self, marker: &str) -> String {
        let start = self.text.len();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let R::TerminalRead(output) = self.conn.call(C::TerminalRead { terminal_id: self.id.clone(), after: self.cursor }, None).await.unwrap() else { panic!() };
            self.cursor = output.offset;
            self.text.push_str(&output.data);
            let seen = plain(&self.text[start..]);
            if seen.contains(marker) {
                for line in seen.lines().map(str::trim_end).filter(|line| !line.is_empty()) {
                    eprintln!("terminal< {line}");
                }
                return seen;
            }
            assert!(Instant::now() < deadline, "no {marker:?} in the terminal output: {:?}", plain(&self.text));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// A client session against the started server.
async fn session(root: &Path, socket: &str) {
    let conn = ServerConnection::start(
        Machine::this_device(),
        Arc::new(LocalSocket::connect_only(socket.into())),
        ConnectOptions::new(ClientInfo { name: "lifecycle".into(), version: "0".into(), device: "here".into(), kind: None }),
    );
    // A new project folder (made and `git init`ed by the server), its first
    // thread, Git status, a new file's diff, a context read and a file
    // search: no `sh` on any platform (noli#323).
    let folder = root.join("project");
    let settings = ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None };
    let added = conn.call(C::ProjectsAdd { source: ProjectSource::LocalFolder { path: folder.display().to_string(), create: true }, settings }, None).await.unwrap();
    let R::ProjectsAdd(added) = added else { panic!("{added:?}") };
    assert!(added.project.is_git, "{added:?}");
    let created = added.thread.expect("a project's first thread");
    let thread = created.id;
    eprintln!("client: added project {} with thread {thread} in {}", added.project.path, created.workspace.path);
    std::fs::write(Path::new(&added.project.path).join("notes.txt"), "one\ntwo\n").unwrap();
    let git = conn.call(C::WorkspaceGit { thread_id: thread.clone() }, None).await.unwrap();
    let R::WorkspaceGit(git) = git else { panic!("{git:?}") };
    // `error` names the missing review remote, which a new repository lacks.
    assert!(git.is_git && !git.has_commits && git.dirty && git.branch.is_some(), "{git:?}");
    eprintln!("client: Git status: branch {:?}, dirty {}", git.branch, git.dirty);
    let diff = conn.call(C::WorkspaceDiff { thread_id: thread.clone(), path: "notes.txt".into() }, None).await.unwrap();
    let R::WorkspaceDiff(diff) = diff else { panic!("{diff:?}") };
    assert!(diff.diff.contains("+two"), "{diff:?}");
    eprintln!("client: diff of notes.txt adds {} lines", diff.diff.lines().filter(|line| line.starts_with('+') && !line.starts_with("+++")).count());
    let request = WorkspaceContextRequest::File { path: "notes.txt".into(), line_start: Some(2), line_end: Some(2) };
    let context = conn.call(C::WorkspaceContext { thread_id: thread.clone(), request }, None).await.unwrap();
    let R::WorkspaceContext(context) = context else { panic!("{context:?}") };
    assert_eq!(context.text, "two\n");
    eprintln!("client: context read of notes.txt line 2: {:?}", context.text);
    let found = conn.call(C::WorkspaceSearchFiles { thread_id: thread.clone(), query: "notes".into() }, None).await.unwrap();
    let R::WorkspaceSearchFiles(found) = found else { panic!("{found:?}") };
    assert_eq!(found.paths, ["notes.txt"]);
    eprintln!("client: file search for \"notes\": {:?}", found.paths);

    let opened = conn.call(C::TerminalOpen { thread_id: thread, cols: 80, rows: 24, shell_integration: true }, None).await.unwrap();
    let R::TerminalOpen(opened) = opened else { panic!("{opened:?}") };
    eprintln!("client: opened terminal {}", opened.terminal_id);
    let mut terminal = Terminal { conn: &conn, id: opened.terminal_id, cursor: 0, text: String::new() };
    // Joined markers never match the echoed command line itself.
    #[cfg(windows)]
    {
        terminal.write("echo hi; 'ECHO_' + 'DONE'").await;
        let seen = terminal.until("ECHO_DONE").await;
        assert!(seen.lines().any(|line| line.trim() == "hi"), "{seen:?}");
        terminal.write("Get-Process | Select -First 1; 'PROCESS_' + 'DONE'").await;
        assert!(terminal.until("PROCESS_DONE").await.contains("ProcessName"));
    }
    #[cfg(unix)]
    {
        terminal.write("echo hi; echo ECHO_$((1 + 1))").await;
        let seen = terminal.until("ECHO_2").await;
        assert!(seen.lines().any(|line| line.trim() == "hi"), "{seen:?}");
    }

    conn.call(C::TerminalResize { terminal_id: terminal.id.clone(), cols: 103, rows: 37 }, None).await.unwrap();
    eprintln!("client: resized the terminal to 103x37");
    #[cfg(windows)]
    {
        terminal.write("'SIZE_' + [Console]::WindowWidth + 'x' + [Console]::WindowHeight").await;
        terminal.until("SIZE_103x37").await;
    }
    #[cfg(unix)]
    {
        terminal.write("echo SIZE_$(stty size | tr ' ' x)").await;
        terminal.until("SIZE_37x103").await;
    }

    // Closing the terminal ends what its shell started: its Job Object.
    #[cfg(windows)]
    let child = {
        terminal.write("$p = Start-Process ping.exe '-n 600 127.0.0.1' -PassThru -WindowStyle Hidden; 'CHILD=' + $p.Id + '=' + 'END'").await;
        let seen = terminal.until("=END").await;
        let child: u32 = seen.rsplit_once("CHILD=").and_then(|(_, rest)| rest.split('=').next()?.trim().parse().ok()).unwrap_or_else(|| panic!("{seen:?}"));
        assert!(noli_platform::process::exists(child));
        child
    };
    conn.call(C::TerminalClose { terminal_id: terminal.id.clone() }, None).await.unwrap();
    eprintln!("client: closed the terminal");
    #[cfg(windows)]
    {
        let deadline = Instant::now() + Duration::from_secs(10);
        while noli_platform::process::exists(child) {
            assert!(Instant::now() < deadline, "pid {child}, started in the terminal, outlived it");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        eprintln!("client: pid {child}, started in the terminal, ended with it");
    }
    assert!(conn.call(C::TerminalRead { terminal_id: terminal.id.clone(), after: 0 }, None).await.is_err());

    let listed = conn.call(C::FsListFolders { path: root.display().to_string() }, None).await.unwrap();
    let R::FsListFolders(listing) = listed else { panic!("{listed:?}") };
    let names: Vec<&str> = listing.entries.iter().map(|entry| entry.name.as_str()).collect();
    eprintln!("client: {} holds {names:?}", listing.path);
    assert!(names.contains(&"project"), "{listing:?}");
    let project = listing.entries.iter().find(|entry| entry.name == "project").unwrap();
    assert!(Path::new(&project.path).is_absolute() && Path::new(&project.path).ends_with("project"), "{listing:?}");
    conn.shutdown().await;
}

#[test]
fn start_status_a_client_session_and_stop() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    #[cfg(windows)]
    if noli_server::elevation::refuse_elevated().is_err() {
        let output = run(root, &["start"]);
        let stderr = std::fs::read_to_string(root.join("stderr.log")).unwrap();
        assert!(!output.status.success() && stderr.contains("non-elevated session"), "{stderr}");
        eprintln!("elevated: checked that start refuses; run unelevated for the lifecycle");
        return;
    }

    let before = status(root);
    assert_eq!((&before["running"], &before["accepting"], &before["pid"]), (&false.into(), &false.into(), &serde_json::Value::Null), "{before}");
    // Stopping a server that isn't running succeeds.
    succeed(root, &["stop"]);

    let socket = succeed(root, &["start"]);
    let running = status(root);
    assert_eq!((&running["running"], &running["accepting"]), (&true.into(), &true.into()), "{running}");
    assert_eq!(running["socket"].as_str().unwrap(), socket.trim(), "{running}");
    let pid = u32::try_from(running["pid"].as_u64().expect("a running server's pid")).unwrap();
    assert!(noli_platform::process::exists(pid));
    // A second start finds the same server rather than starting another.
    assert_eq!(succeed(root, &["start"]), socket);
    assert_eq!(status(root)["pid"], running["pid"]);
    // The stop endpoint publishes its pipe name only in a private key file.
    #[cfg(windows)]
    let stop_key = root.join("server").join("server-stop.sock");
    #[cfg(windows)]
    assert!(noli_platform::fs::is_private(&stop_key).unwrap(), "the stop pipe's key file is private");

    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(session(root, socket.trim()));

    succeed(root, &["stop"]);
    let stopped = status(root);
    assert_eq!((&stopped["running"], &stopped["accepting"]), (&false.into(), &false.into()), "{stopped}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while noli_platform::process::exists(pid) {
        assert!(Instant::now() < deadline, "pid {pid} outlived `stop`");
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("pid {pid} has exited");
    #[cfg(windows)]
    assert!(!stop_key.exists(), "the stopped server removed its stop pipe's key file");
    let log = std::fs::read_to_string(root.join("server").join("logs").join("server.log")).unwrap();
    #[cfg(windows)]
    assert!(log.contains("stop requested"), "{log}");
    #[cfg(unix)]
    assert!(log.contains("shutdown requested"), "{log}");
    succeed(root, &["stop"]);
}
