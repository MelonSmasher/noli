//! Remote-terminal latency over a link with added delay: the real server, the
//! real client connection, and a transport that holds every byte for half the
//! round trip in each direction (propagation delay, no bandwidth limit).
//!
//! `terminal_latency_report` measures terminal responsiveness:
//! open → first output for the client's start sequence, and keystroke →
//! echo received at a zsh line editor (raw mode, ECHO off). It runs the
//! account login shell and the zsh plugins installed for that account, so it
//! is ignored by default:
//!
//! ```text
//! NOLI_TERMINAL_RTT_MS=150 cargo test -p noli-server --test terminal_latency -- --ignored --nocapture
//! ```
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
// Unix only: terminals are unavailable on Windows until ConPTY (noli#304).
#![cfg(unix)]
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use noli_adapter_fake::FakeAgent;
use noli_client::transport::StageFn;
use noli_client::{ByteStream, ClientInfo, ConnectError, ConnectOptions, Machine, ServerConnection, StreamEvent, Transport};
use noli_protocol::Agent;
use noli_server::paths::ServerPaths;
use noli_server::runtime::AgentFactory;
use noli_server::{Config, Running};
use noli_ui_api::{
    ApprovalMode, ProjectSource, StreamItem, StreamRequest, TerminalItem, ThreadSettings, UiCommand,
    UiCommandResult,
};
use noli_wire::Limits;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Holds each direction's bytes for `one_way` before delivering them, in order.
#[derive(Debug)]
struct Delayed {
    socket: PathBuf,
    one_way: Duration,
}

async fn delay(mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin + Send + 'static, one_way: Duration) {
    let (tx, mut rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let writer = tokio::spawn(async move {
        while let Some((at, bytes)) = rx.recv().await {
            tokio::time::sleep_until(at).await;
            if to.write_all(&bytes).await.is_err() { return; }
        }
        let _ = to.shutdown().await;
    });
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match from.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(count) => { let _ = tx.send((Instant::now() + one_way, buffer[..count].to_vec())); }
        }
    }
    drop(tx);
    let _ = writer.await;
}

#[async_trait]
impl Transport for Delayed {
    fn describe(&self) -> String { format!("server behind {:?} each way", self.one_way) }
    async fn prepare(&self, _stage: StageFn<'_>) -> Result<(), ConnectError> { Ok(()) }
    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError> {
        let server = UnixStream::connect(&self.socket).await.map_err(|e| ConnectError::transient("connect", e.to_string()))?;
        let (client, proxy) = tokio::io::duplex(1 << 20);
        let (server_read, server_write) = server.into_split();
        let (proxy_read, proxy_write) = tokio::io::split(proxy);
        tokio::spawn(delay(proxy_read, server_write, self.one_way));
        tokio::spawn(delay(server_read, proxy_write, self.one_way));
        Ok(Box::new(client))
    }
    async fn shutdown(&self) {}
}

struct Fixture {
    dir: tempfile::TempDir,
    running: Option<Running>,
    conn: Arc<ServerConnection>,
}

async fn fixture(rtt: Duration) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let paths = ServerPaths::new(dir.path().join("srv"), dir.path().join("data"));
    support::managed_selection(&paths.data);
    let factory: AgentFactory = Arc::new(|_| Arc::new(FakeAgent::new()) as Arc<dyn Agent>);
    let running = noli_server::start(Config {
        paths: paths.clone(),
        secret_store: noli_ui_api::SecretStoreKind::File,
        limits: Limits::DEFAULT,
        agent: Some(factory),
    })
    .await
    .unwrap();
    // As the desktop shell configures its connections.
    let mut options = ConnectOptions::new(ClientInfo { name: "test".into(), version: "0".into(), device: "here".into(), kind: None });
    options.stream_window = 32;
    let transport = Delayed { socket: paths.socket(), one_way: rtt / 2 };
    let conn = Arc::new(ServerConnection::start(Machine::this_device(), Arc::new(transport), options));
    Fixture { dir, running: Some(running), conn }
}

impl Fixture {
    async fn thread(&self, name: &str) -> String {
        let folder = self.dir.path().join(name).to_string_lossy().into_owned();
        let result = self.conn.call(UiCommand::ProjectsAdd {
            source: ProjectSource::LocalFolder { path: folder, create: true },
            settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None },
        }, None).await.unwrap();
        let UiCommandResult::ProjectsAdd(added) = result else { panic!("{result:?}") };
        added.thread.unwrap().id
    }

    async fn stop(mut self) {
        self.conn.shutdown().await;
        let running = self.running.take().unwrap();
        running.shutdown();
        running.wait().await.unwrap();
    }
}

/// A terminal stream's items as they arrive, stamped on arrival.
struct Received {
    rx: mpsc::UnboundedReceiver<(Instant, TerminalItem)>,
    text: String,
    /// Arrival of the first item: the stream is attached and input can be sent.
    first_item: Option<Instant>,
    /// Arrival of the first non-empty output.
    first_output: Option<Instant>,
    /// Arrival time and data of every output item, with its echo fence.
    outputs: Vec<(Instant, u64, String)>,
    frames: usize,
}

impl Received {
    fn open(conn: &ServerConnection, terminal_id: &str) -> Self {
        let handle = conn.open(StreamRequest::Terminal { terminal_id: terminal_id.into(), after: None });
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(event) = handle.next().await {
                let StreamEvent::Items { items } = event else { continue };
                let at = Instant::now();
                for item in items {
                    if let StreamItem::Terminal(item) = item && tx.send((at, item)).is_err() { return; }
                }
            }
        });
        Self { rx, text: String::new(), first_item: None, first_output: None, outputs: Vec::new(), frames: 0 }
    }

    fn apply(&mut self, at: Instant, item: TerminalItem) {
        self.frames += 1;
        self.first_item.get_or_insert(at);
        match item {
            TerminalItem::Reset { data, .. } => {
                if !data.is_empty() { self.first_output.get_or_insert(at); }
                self.text = data;
            }
            TerminalItem::Output { data, echo_fence, .. } => {
                if !data.is_empty() { self.first_output.get_or_insert(at); }
                self.text.push_str(&data);
                self.outputs.push((at, echo_fence, data));
            }
            TerminalItem::Input(_) | TerminalItem::Exited { .. } => {}
        }
    }

    async fn until(&mut self, what: &str, limit: Duration, done: impl Fn(&Self) -> bool) {
        tokio::time::timeout(limit, async {
            while !done(self) {
                let (at, item) = self.rx.recv().await.expect("stream open");
                self.apply(at, item);
            }
        }).await.unwrap_or_else(|_| panic!("timed out waiting for {what}: {:?}", &self.text[self.text.floor_char_boundary(self.text.len().saturating_sub(800))..]));
    }

    /// Applies whatever arrives until nothing has for `quiet`; returns the last arrival.
    async fn quiet(&mut self, quiet: Duration) -> Option<Instant> {
        let mut last = None;
        while let Ok(Some((at, item))) = tokio::time::timeout(quiet, self.rx.recv()).await {
            last = Some(at);
            self.apply(at, item);
        }
        last
    }
}

fn ms(duration: Duration) -> String { format!("{:.0} ms", duration.as_secs_f64() * 1000.0) }

fn summary(samples: &[Duration]) -> String {
    let mut sorted = samples.to_vec();
    sorted.sort();
    format!("min {}, median {}, max {}", ms(sorted[0]), ms(sorted[sorted.len() / 2]), ms(sorted[sorted.len() - 1]))
}

/// Opens a terminal as the desktop client starts one and reports, from the
/// click: the `terminal.open` reply, the stream attached (first item), the
/// first output, and the shell gone quiet (its prompt drawn).
/// `resize_first`: the client's start sequence before this change, which
/// resized (one more round trip) before opening the stream.
async fn open_terminal(f: &Fixture, thread: &str, resize_first: bool) -> (String, Received, [Duration; 4]) {
    let (id, _, term, times) = open_marked(f, thread, resize_first).await;
    (id, term, times)
}

/// [`open_terminal`], also returning the shell-integration mark.
async fn open_marked(f: &Fixture, thread: &str, resize_first: bool) -> (String, Option<String>, Received, [Duration; 4]) {
    let clicked = Instant::now();
    let result = f.conn.call(UiCommand::TerminalOpen { thread_id: thread.into(), cols: 120, rows: 30, shell_integration: true }, None).await.unwrap();
    let opened = clicked.elapsed();
    let UiCommandResult::TerminalOpen(opened_result) = result else { panic!("{result:?}") };
    let id = opened_result.terminal_id;
    if resize_first {
        f.conn.call(UiCommand::TerminalResize { terminal_id: id.clone(), cols: 120, rows: 30 }, None).await.unwrap();
    }
    let mut term = Received::open(&f.conn, &id);
    term.until("first output", Duration::from_secs(30), |t| t.first_output.is_some()).await;
    let attached = term.first_item.unwrap() - clicked;
    let first = term.first_output.unwrap() - clicked;
    let ready = term.quiet(Duration::from_millis(1500)).await.map_or(first, |at| at - clicked);
    (id, opened_result.shell_mark, term, [opened, attached, first, ready])
}

/// A clean interactive zsh with the account's autosuggestion and syntax
/// highlighting plugins, a fixed prompt and one history entry, started with
/// Noli's zsh integration (`integration`, the server's installed scripts)
/// carrying `mark`, as the server starts a login zsh.
fn zsh_editor(folder: &Path, integration: &Path, mark: &str, history: &str) -> bool {
    let Some(home) = std::env::var_os("HOME") else { return false };
    let plugins = PathBuf::from(home).join(".oh-my-zsh/custom/plugins");
    let suggest = plugins.join("zsh-autosuggestions/zsh-autosuggestions.zsh");
    let highlight = plugins.join("fast-syntax-highlighting/fast-syntax-highlighting.plugin.zsh");
    if !Path::new("/bin/zsh").exists() { return false; }
    let home = folder.join("zsh-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("history"), format!(": 1:0;{history}\n")).unwrap();
    let mut rc = String::from("PS1='> '\nHISTFILE=\"$HOME/history\"\nHISTSIZE=10\nSAVEHIST=10\nsetopt EXTENDED_HISTORY\nfc -R \"$HOME/history\"\n");
    if suggest.exists() { rc.push_str(&format!("source '{}'\n", suggest.display())); }
    if highlight.exists() { rc.push_str(&format!("source '{}'\n", highlight.display())); }
    std::fs::write(home.join(".zshrc"), rc).unwrap();
    // Started by a short command: the account's line editor processes every typed byte.
    // The secret goes in a private file, as the server passes it; zsh removes it.
    let mark_file = folder.join("mark");
    std::fs::write(&mark_file, mark).unwrap();
    let script = format!(
        "#!/bin/sh\nexec env -i HOME='{}' ZDOTDIR='{}' NOLI_SHELL_MARK_FILE='{}' TERM=xterm-256color PATH=/usr/bin:/bin /bin/zsh -l\n",
        home.display(), integration.join("zsh").display(), mark_file.display(),
    );
    std::fs::write(folder.join("z"), script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(folder.join("z"), std::fs::Permissions::from_mode(0o755)).unwrap();
    true
}

/// Types `text` one byte per write, `spacing` apart and pipelined as the
/// client sends keystrokes (no write waits for another's reply). Returns each
/// keystroke's write → first output fenced at or after it, and the frames received.
async fn type_keys(f: &Fixture, id: &str, term: &mut Received, sequence: &mut u64, text: &str, spacing: Duration) -> (Vec<Duration>, usize) {
    term.quiet(Duration::from_millis(500)).await;
    let ready = term.outputs.len();
    let frames = term.frames;
    let mut sent = Vec::new();
    let mut writes = Vec::new();
    for byte in text.bytes() {
        *sequence += 1;
        let s = *sequence;
        sent.push((s, Instant::now()));
        let conn = f.conn.clone();
        let terminal_id = id.to_owned();
        writes.push(tokio::spawn(async move {
            conn.call(UiCommand::TerminalWrite { terminal_id, sequence: s, data: vec![byte] }, None).await.unwrap()
        }));
        tokio::time::sleep(spacing).await;
    }
    for write in writes { write.await.unwrap(); }
    let last = *sequence;
    term.until("every echo", Duration::from_secs(10), |t| t.outputs[ready..].iter().any(|o| o.1 >= last)).await;
    term.quiet(Duration::from_millis(500)).await;
    let echoes = sent.iter().map(|(s, at)| term.outputs[ready..].iter().find(|o| o.1 >= *s).expect("echo").0 - *at).collect();
    (echoes, term.frames - frames)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measures the account login shell and installed zsh plugins; run with --ignored --nocapture"]
async fn terminal_latency_report() {
    let rtt = Duration::from_millis(std::env::var("NOLI_TERMINAL_RTT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(150));
    let f = fixture(rtt).await;
    let thread = f.thread("latency").await;
    // Warm the connection; its handshake is not part of opening a terminal.
    f.conn.call(UiCommand::ServerInfo, None).await.unwrap();
    let probe = Instant::now();
    f.conn.call(UiCommand::ServerInfo, None).await.unwrap();
    eprintln!("link: added round trip {}, measured server.info round trip {}", ms(rtt), ms(probe.elapsed()));

    // Alternating, so shell caches warm both sequences alike.
    let rounds = std::env::var("NOLI_TERMINAL_OPENS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let mut samples: [[Vec<Duration>; 4]; 2] = Default::default();
    for _ in 0..rounds {
        for (sequence, resize_first) in [true, false].into_iter().enumerate() {
            let (id, _, times) = open_terminal(&f, &thread, resize_first).await;
            for (kind, time) in times.into_iter().enumerate() { samples[sequence][kind].push(time); }
            f.conn.call(UiCommand::TerminalClose { terminal_id: id }, None).await.unwrap();
        }
    }
    for (sequence, name) in ["open → resize → stream (before)", "open → stream (after)"].into_iter().enumerate() {
        let [opened, attached, first, ready] = &samples[sequence];
        eprintln!(
            "open, {name}, {rounds} rounds: terminal.open reply {}; stream attached {}; first output {}; prompt drawn (then quiet 1.5 s) {}",
            summary(opened), summary(attached), summary(first), summary(ready),
        );
    }

    // Keystroke → echo at the account's own prompt and line editor.
    let (id, mark, mut term, _) = open_marked(&f, &thread, false).await;
    eprintln!("account login shell integration: {}", if mark.as_ref().is_some_and(|mark| term.text.contains(&format!("133;B;noli={mark}"))) { "marked" } else { "no marks" });
    let mut sequence = 0;
    let typed = "ls -la";
    let (echoes, frames) = type_keys(&f, &id, &mut term, &mut sequence, typed, Duration::from_millis(60)).await;
    eprintln!("keystroke → echo received, account login shell, 60 ms apart: {} — {echoes:?}; {:.1} frames per keystroke", summary(&echoes), frames as f64 / typed.len() as f64);
    // Ctrl+U clears the line.
    sequence += 1;
    f.conn.call(UiCommand::TerminalWrite { terminal_id: id.clone(), sequence, data: vec![0x15] }, None).await.unwrap();

    // The same at a clean zsh with only the account's two plugins and Noli's
    // integration; its output is the replay fixture.
    let folder = f.dir.path().join("latency");
    let mark = mark.unwrap_or_else(|| "0123456789abcdef0123456789abcdef".into());
    if !zsh_editor(&folder, &f.dir.path().join("data/shell-integration"), &mark, "ls -la") {
        eprintln!("zsh is not installed: clean line editor skipped");
        return f.stop().await;
    }
    term.quiet(Duration::from_millis(500)).await;
    sequence += 1;
    f.conn.call(UiCommand::TerminalWrite { terminal_id: id.clone(), sequence, data: b"exec ./z\n".to_vec() }, None).await.unwrap();
    let input_mark = format!("\x1b]133;B;noli={mark}\x07");
    term.until("the clean zsh prompt", Duration::from_secs(30), |t| t.text.rsplit_once("exec ./z").is_some_and(|(_, after)| after.contains(&input_mark))).await;
    term.quiet(Duration::from_millis(500)).await;
    let ready = term.outputs.len();
    let prompt = term.text.rsplit_once('\n').map_or(term.text.as_str(), |(_, line)| line).to_owned();
    let (echoes, frames) = type_keys(&f, &id, &mut term, &mut sequence, typed, Duration::from_millis(60)).await;
    eprintln!("keystroke → echo received, clean zsh with autosuggestions, syntax highlighting and Noli's integration, 60 ms apart: {} — {echoes:?}; {:.1} frames per keystroke", summary(&echoes), frames as f64 / typed.len() as f64);
    if let Some(out) = std::env::var_os("NOLI_TERMINAL_FIXTURE_OUT") {
        // The prompt line, then output after it, each item with the keystroke count its fence covers.
        let base = sequence - typed.len() as u64;
        let items: Vec<serde_json::Value> = term.outputs[ready..].iter().map(|(_, fence, data)| {
            serde_json::json!({ "keys": fence.saturating_sub(base), "data": data })
        }).collect();
        let fixture = serde_json::json!({ "typed": typed, "mark": mark, "prompt": prompt, "items": items });
        std::fs::write(out, serde_json::to_vec_pretty(&fixture).unwrap()).unwrap();
    }
    f.conn.call(UiCommand::TerminalClose { terminal_id: id }, None).await.unwrap();
    f.stop().await;
}

/// Records `fixtures/zsh-suggestion-retype.json` for the presentation
/// package's replay test: eight lines of `echo abcdefghijklmnopqrst` typed one
/// key at a time (`NOLI_TERMINAL_SPACING_MS`, default 120 ms) at the clean
/// zsh of [`zsh_editor`], whose history holds that line, so
/// zsh-autosuggestions draws every typed character in grey before it is
/// typed. Every stream item is kept with its arrival time, input positions
/// counted in keystrokes (one byte each) from the first typed key.
///
/// ```text
/// NOLI_TERMINAL_FIXTURE_OUT=packages/presentation/src/xterm/fixtures/zsh-suggestion-retype.json \
///   NOLI_TERMINAL_RTT_MS=100 cargo test -p noli-server --test terminal_latency terminal_suggestion_fixture -- --ignored --nocapture
/// ```
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "records a replay fixture from the installed zsh plugins; run with --ignored --nocapture"]
async fn terminal_suggestion_fixture() {
    let rtt = Duration::from_millis(std::env::var("NOLI_TERMINAL_RTT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(100));
    let spacing = Duration::from_millis(std::env::var("NOLI_TERMINAL_SPACING_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(120));
    let Some(out) = std::env::var_os("NOLI_TERMINAL_FIXTURE_OUT") else { panic!("set NOLI_TERMINAL_FIXTURE_OUT") };
    const LINE: &str = "echo abcdefghijklmnopqrst";
    let f = fixture(rtt).await;
    let thread = f.thread("suggestion").await;
    let (id, mark, mut term, _) = open_marked(&f, &thread, false).await;
    let folder = f.dir.path().join("suggestion");
    let mark = mark.unwrap_or_else(|| "0123456789abcdef0123456789abcdef".into());
    assert!(zsh_editor(&folder, &f.dir.path().join("data/shell-integration"), &mark, LINE), "zsh is not installed");
    term.quiet(Duration::from_millis(500)).await;
    let mut sequence = 1;
    f.conn.call(UiCommand::TerminalWrite { terminal_id: id.clone(), sequence, data: b"exec ./z\n".to_vec() }, None).await.unwrap();
    let input_mark = format!("\x1b]133;B;noli={mark}\x07");
    term.until("the clean zsh prompt", Duration::from_secs(30), |t| t.text.rsplit_once("exec ./z").is_some_and(|(_, after)| after.contains(&input_mark))).await;
    term.quiet(Duration::from_millis(500)).await;
    let prompt = term.text.rsplit_once('\n').map_or(term.text.as_str(), |(_, line)| line).to_owned();
    let base = sequence;
    let start = Instant::now();
    let ms = |at: Instant| (at.saturating_duration_since(start).as_secs_f64() * 10_000.0).round() / 10.0;
    let mut typed = Vec::new();
    let mut writes = Vec::new();
    let mut items = Vec::new();
    let mut take = |term: &mut Received| {
        while let Ok((at, item)) = term.rx.try_recv() {
            let keys = |n: u64| n.saturating_sub(base);
            let value = match &item {
                TerminalItem::Output { data, echo_fence, discipline, .. } => serde_json::json!({ "at": ms(at), "type": "output", "keys": keys(*echo_fence), "discipline": discipline, "data": data }),
                TerminalItem::Input(state) => serde_json::json!({ "at": ms(at), "type": "input", "settled": keys(state.settled), "muted": keys(state.muted), "discipline": state.discipline }),
                TerminalItem::Reset { .. } | TerminalItem::Exited { .. } => continue,
            };
            items.push(value);
            term.apply(at, item);
        }
    };
    for _ in 0..8 {
        for byte in format!("{LINE}\r").bytes() {
            sequence += 1;
            typed.push(serde_json::json!({ "at": ms(Instant::now()), "key": (byte as char).to_string() }));
            let conn = f.conn.clone();
            let terminal_id = id.clone();
            let s = sequence;
            writes.push(tokio::spawn(async move { conn.call(UiCommand::TerminalWrite { terminal_id, sequence: s, data: vec![byte] }, None).await.unwrap() }));
            let pause = if byte == b'\r' { Duration::from_millis(1000) } else { spacing };
            let until = Instant::now() + pause;
            while Instant::now() < until {
                take(&mut term);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    }
    for write in writes { write.await.unwrap(); }
    let until = Instant::now() + Duration::from_millis(1000);
    while Instant::now() < until {
        take(&mut term);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let fixture = serde_json::json!({ "line": LINE, "mark": mark, "prompt": prompt, "rtt_ms": rtt.as_millis() as u64, "typed": typed, "items": items });
    std::fs::write(out, serde_json::to_vec_pretty(&fixture).unwrap()).unwrap();
    f.conn.call(UiCommand::TerminalClose { terminal_id: id }, None).await.unwrap();
    f.stop().await;
}
