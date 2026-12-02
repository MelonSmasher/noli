use super::*;
use futures::FutureExt;
use noli_platform::ipc::LocalListener;

#[test]
fn bootstrap_secret_uses_private_file_and_is_cleaned_on_exit_and_drop() {
    let bridge = Bridge::create().unwrap();
    let env = bridge.env();
    assert!(!env.iter().any(|(key, _)| key == "NOLI_BRIDGE_TOKEN"));
    assert!(!env.iter().any(|(_, value)| value == &bridge.token));
    let path = PathBuf::from(
        &env.iter()
            .find(|(key, _)| key == "NOLI_BRIDGE_TOKEN_FILE")
            .unwrap()
            .1,
    );
    assert_eq!(path.parent(), Some(bridge.directory()));
    let metadata = std::fs::symlink_metadata(&path).unwrap();
    assert!(metadata.is_file());
    assert!(noli_platform::fs::is_private(&path).unwrap());
    assert!(noli_platform::fs::is_private(bridge.directory()).unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::metadata(bridge.directory())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    assert!(std::fs::read_to_string(&path).unwrap() == bridge.token);
    bridge.revoke_gateway();
    assert!(!path.exists());
    let bridge = Bridge::create().unwrap();
    let directory = bridge.directory().to_path_buf();
    drop(bridge);
    assert!(!directory.exists());
}

struct Fixture {
    rpc: Arc<Rpc>,
    bridge: Arc<Bridge>,
    listener: tokio::sync::Mutex<LocalListener>,
    child: tokio::process::Child,
    native: tokio::task::JoinHandle<()>,
    history_worker: tokio::task::JoinHandle<()>,
    exit: watch::Sender<bool>,
    settled: Arc<Mutex<bool>>,
    /// `get_state` commands OMP's stdin received.
    states: Arc<std::sync::atomic::AtomicUsize>,
}

/// A child that echoes each stdin line to stdout at once, standing in for
/// OMP's RPC stream.
fn echo_lines() -> Command {
    #[cfg(unix)]
    {
        let mut command = Command::new("sh");
        command.args(["-c", "while IFS= read -r line; do printf '%s\\n' \"$line\"; done"]);
        command
    }
    #[cfg(windows)]
    {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "while ($null -ne ($line = [Console]::In.ReadLine())) { [Console]::Out.WriteLine($line); [Console]::Out.Flush() }",
        ]);
        command
    }
}

impl Fixture {
    async fn new() -> Self {
        let bridge = Arc::new(Bridge::create().unwrap());
        let listener = LocalListener::bind(noli_platform::ipc::Endpoint::new(bridge.dir.path().join("omp-7.sock"))).unwrap();
        let mut child = echo_lines()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let (history, history_requests) = mpsc::unbounded_channel();
        let (exit, exited) = watch::channel(false);
        let settled = Arc::new(Mutex::new(true));
        let states = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let native_states = states.clone();
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()),
            state: Mutex::new(RpcState {
                session_id: Some("session-a".into()),
                ..RpcState::default()
            }),
            stdin: tokio::sync::Mutex::new(child.stdin.take()),
            next_id: AtomicU64::new(1),
            history,
            state_refresh: Arc::new(Notify::new()),
            exited,
            pid: Some(7),
            bridge: Some(bridge.clone()),
        });
        let history_worker = tokio::spawn(history_loop(rpc.clone(), history_requests, HistorySync::default()));
        let native_rpc = rpc.clone();
        let native_settled = settled.clone();
        let native = tokio::spawn(async move {
            while let Some(line) = lines.next_line().await.unwrap() {
                let command: Value = serde_json::from_str(&line).unwrap();
                let data = match command["type"].as_str().unwrap() {
                    "get_state" => {
                        native_states.fetch_add(1, Ordering::Relaxed);
                        let session = native_rpc.state.lock().session_id.clone().unwrap();
                        json!({"sessionId":session,"isStreaming":false,"isSettled":*native_settled.lock()})
                    }
                    "get_entries" => json!({"entries":[],"leafId":null}),
                    other => panic!("unexpected native fixture command {other}"),
                };
                handle_response(
                    &native_rpc,
                    &json!({"type":"response", "id":command["id"],
                    "success":true, "data":data}),
                );
            }
        });
        Self {
            rpc,
            bridge,
            listener: tokio::sync::Mutex::new(listener),
            child,
            native,
            history_worker,
            exit,
            settled,
            states,
        }
    }

    async fn accept(&self, state: &str) -> Peer {
        self.accept_with_output(state, None).await
    }

    async fn accept_with_output(&self, state: &str, output: Option<Value>) -> Peer {
        let stream = timeout(async { self.listener.lock().await.accept().await }).await.unwrap();
        let (reader, writer) = noli_platform::ipc::split(stream);
        let mut peer = Peer {
            reader: BufReader::new(reader),
            writer,
        };
        let hello = peer.request("hello").await;
        let session = self.rpc.state.lock().session_id.clone().unwrap();
        peer.reply(&hello, json!({"protocol":1,"pid":7,"sessionId":session,"capabilities":{"gateway.native.provenance":{"available":true,"api":"native-provenance-v1"}}}))
            .await;
        peer.baseline_with_output(state, output).await;
        peer
    }

    async fn close(mut self) {
        self.exit.send(true).unwrap();
        self.history_worker.abort();
        let _ = self.history_worker.await;
        self.native.abort();
        let _ = self.native.await;
        self.child.kill().await.unwrap();
        self.child.wait().await.unwrap();
    }
}

struct Peer {
    reader: BufReader<LocalReadHalf>,
    writer: OwnedWriteHalf,
}

impl Peer {
    async fn request(&mut self, method: &str) -> Value {
        let frame = timeout(read_frame(&mut self.reader)).await.unwrap();
        assert_eq!(frame["method"], method);
        frame
    }

    async fn reply(&mut self, request: &Value, result: Value) {
        write_frame(
            &mut self.writer,
            &json!({"type":"response","id":request["id"],"ok":true,"result":result}),
        )
        .await
        .unwrap();
    }

    async fn baseline(&mut self, state: &str) {
        self.baseline_with_output(state, None).await;
    }

    async fn baseline_with_output(&mut self, state: &str, output: Option<Value>) {
        let mut capabilities =
            json!({"agents.list":{"available":true,"api":"public","detail":"registry"}});
        if let Some(output) = output {
            capabilities["agents.output"] = output;
        }
        self.baseline_with(state, capabilities).await;
    }

    async fn baseline_with(&mut self, state: &str, capabilities: Value) {
        let request = self.request("capabilities.get").await;
        self.reply(&request, json!({"capabilities":capabilities}))
            .await;
        let request = self.request("agents.list").await;
        self.reply(
            &request,
            json!({"agents":[row(state)],"discovery":{
            "status":"complete","detail":"registry","restored":[],"pending":[]}}),
        )
        .await;
    }
}

async fn timeout<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(3), future)
        .await
        .expect("bridge fixture stalled")
}

fn row(state: &str) -> Value {
    json!({"id":"child","name":"worker","kind":"sub","state":state,"live":true,
        "streaming":state == "running","createdAt":1,"lastActivity":2})
}

fn work(settled: bool) -> Value {
    json!({"settled":settled,"streaming":false,"admittedSubmission":false,
        "queued":0,"hiddenQueued":0,"pendingAsyncWork":!settled,
        "jobs":if settled { json!([]) } else { json!([{"id":"job","kind":"task","label":"child","startedAt":1}]) },
        "undeliveredResults":0})
}

async fn next_controls(events: &mut BoxStream<'static, AgentEvent>) -> AgentsListResult {
    loop {
        if let Some(AgentEvent::Ext {
            ext: ExtEvent::OmpAgentControls { controls },
        }) = timeout(events.next()).await
        {
            return controls;
        }
    }
}

async fn next_work(events: &mut BoxStream<'static, AgentEvent>) -> WorkState {
    loop {
        if let Some(AgentEvent::Ext {
            ext: ExtEvent::OmpWork { work: Some(work) },
        }) = timeout(events.next()).await
        {
            return work;
        }
    }
}

#[tokio::test]
async fn delayed_work_read_coalesces_final_settled_wake() {
    let fixture = Fixture::new().await;
    let mut events = fixture.rpc.hub.subscribe();
    fixture.bridge.refresh_work(&fixture.rpc);
    let mut peer = fixture.accept("running").await;
    next_controls(&mut events).await;
    let first = peer.request("work.get").await;
    for _ in 0..4 {
        fixture.bridge.refresh_work(&fixture.rpc);
    }
    peer.reply(&first, work(false)).await;
    assert!(!next_work(&mut events).await.settled);
    let final_read = peer.request("work.get").await;
    peer.reply(&final_read, work(true)).await;
    let final_work = next_work(&mut events).await;
    assert!(final_work.settled);
    assert!(final_work.jobs.is_empty());
    assert!(!fixture.bridge.state.lock().work_running);
    fixture.close().await;
}

#[tokio::test]
async fn delayed_work_read_cannot_publish_across_status_epoch() {
    let fixture = Fixture::new().await;
    let mut events = fixture.rpc.hub.subscribe();
    fixture.bridge.refresh_work(&fixture.rpc);
    let mut peer = fixture.accept("running").await;
    next_controls(&mut events).await;
    let first = peer.request("work.get").await;
    handle_frame(&fixture.rpc, &json!({"type":"session_settled"}));
    assert!(matches!(
        events.next().await,
        Some(AgentEvent::SessionSettlement { settled: true })
    ));
    peer.reply(&first, work(false)).await;
    let second = peer.request("work.get").await;
    assert!(events.next().now_or_never().is_none());
    peer.reply(&second, work(true)).await;
    assert!(next_work(&mut events).await.settled);
    fixture.close().await;
}

/// #167: every bridge read on the session the adapter already tracks goes
/// straight to the bridge socket, never behind a native `get_state` on OMP's
/// stdout; a session switch still reconnects, and `hello` confirms the new
/// session.
#[tokio::test]
async fn bridge_reads_send_no_native_state_read_and_a_session_switch_reconnects() {
    let fixture = Fixture::new().await;
    let output = Some(json!({"available":true,"api":"public","detail":"transcript"}));
    let page = json!({"agentId":"child","text":"line","spans":[],"nextOffset":null,"revision":"sha256:abc"});
    let read = |fixture: &Fixture| {
        let (bridge, rpc) = (fixture.bridge.clone(), fixture.rpc.clone());
        tokio::spawn(async move { bridge.output(&rpc, "child".into(), None, Some(1), None).await })
    };
    let first = read(&fixture);
    let mut peer = fixture.accept_with_output("running", output.clone()).await;
    let request = peer.request("agents.output").await;
    peer.reply(&request, page.clone()).await;
    timeout(first).await.unwrap().unwrap();
    // Later reads reuse the connection, each with no native round trip.
    for _ in 0..3 {
        let again = read(&fixture);
        let request = peer.request("agents.output").await;
        assert_eq!(request["sessionId"], "session-a");
        peer.reply(&request, page.clone()).await;
        timeout(again).await.unwrap().unwrap();
    }
    // The roster reload also advertises paged history.
    let (bridge, rpc) = (fixture.bridge.clone(), fixture.rpc.clone());
    let list = tokio::spawn(async move { bridge.list(&rpc, None).await });
    peer.baseline_with("running", json!({
        "agents.list":{"available":true,"api":"public","detail":"registry"},
        "agents.output":{"available":true,"api":"public","detail":"transcript"},
        "history.entries":{"available":true,"api":"main-only-v1","detail":"paged"},
    })).await;
    timeout(list).await.unwrap().unwrap();
    let (bridge, rpc) = (fixture.bridge.clone(), fixture.rpc.clone());
    let work_read = tokio::spawn(async move { bridge.request(&rpc, "work.get", json!({}), false).await });
    let request = peer.request("work.get").await;
    peer.reply(&request, work(true)).await;
    timeout(work_read).await.unwrap().unwrap();
    let (bridge, rpc) = (fixture.bridge.clone(), fixture.rpc.clone());
    let history = tokio::spawn(async move { bridge.history_entries(&rpc, None, 0).await });
    let request = peer.request("history.entries").await;
    peer.reply(&request, json!({"sessionId":"session-a","leafId":null,"entries":[],"more":false})).await;
    assert!(timeout(history).await.unwrap().unwrap().is_some());
    assert_eq!(fixture.states.load(Ordering::Relaxed), 0);
    // A session switch reconnects; the new `hello` names the new session.
    fixture.rpc.state.lock().session_id = Some("session-b".into());
    let switched = read(&fixture);
    let mut current = fixture.accept_with_output("idle", output).await;
    let request = current.request("agents.output").await;
    assert_eq!(request["sessionId"], "session-b");
    current.reply(&request, page).await;
    timeout(switched).await.unwrap().unwrap();
    assert_eq!(fixture.states.load(Ordering::Relaxed), 0);
    fixture.close().await;
}

#[tokio::test]
async fn history_pages_resume_after_the_newest_recorded_entry_and_reassemble_fragments() {
    let fixture = Fixture::new().await;
    let mut events = fixture.rpc.hub.subscribe();
    let message = |id: &str, parent: &str, text: &str| json!({"id":id,"parentId":parent,"type":"message","message":{"role":"user","content":text}});
    let big = message("b", "a", &"é😀".repeat(64));
    let big_text = big.to_string();
    let split = big_text.char_indices().nth(40).unwrap().0;
    let (head, tail) = big_text.split_at(split);
    let total = big_text.encode_utf16().count() as u64;
    // `lost` was recorded, but the native session never persisted it.
    let mut sync = HistorySync::after(vec!["older".into(), "lost".into()]);
    let rpc = fixture.rpc.clone();
    let reader = tokio::spawn(async move { sync.fetch(&rpc).await.map(|()| sync.cursor) });
    let stream = timeout(async { fixture.listener.lock().await.accept().await }).await.unwrap();
    let (reader_half, writer) = noli_platform::ipc::split(stream);
    let mut peer = Peer { reader: BufReader::new(reader_half), writer };
    let hello = peer.request("hello").await;
    peer.reply(
        &hello,
        json!({"protocol":1,"pid":7,"sessionId":"session-a"}),
    )
    .await;
    peer.baseline_with(
        "idle",
        json!({
            "agents.list":{"available":true,"api":"public","detail":"registry"},
            "history.entries":{"available":true,"api":"main-only-v1","detail":"paged"},
        }),
    )
    .await;
    let page = |entries: Value, partial: Option<Value>, more: bool| {
        let mut page = json!({"sessionId":"session-a","leafId":"c","entries":entries,"more":more});
        if let Some(partial) = partial { page["partial"] = partial; }
        page
    };
    let request = peer.request("history.entries").await;
    assert_eq!(request["params"], json!({"since":"lost","maxBytes":524288}));
    write_frame(&mut peer.writer, &json!({"type":"response","id":request["id"],"ok":false,
        "error":{"code":"unknown_since","message":"Unknown entries cursor: lost"}})).await.unwrap();
    let request = peer.request("history.entries").await;
    assert_eq!(request["params"]["since"], "older");
    peer.reply(&request, page(json!([message("a", "older", "first")]), None, true)).await;
    let request = peer.request("history.entries").await;
    assert_eq!(request["params"], json!({"since":"a","maxBytes":524288}));
    peer.reply(&request, page(json!([]), Some(json!({"id":"b","offset":0,"total":total,"text":head})), true)).await;
    let request = peer.request("history.entries").await;
    let offset = head.encode_utf16().count() as u64;
    assert_eq!(request["params"], json!({"since":"a","offset":offset,"maxBytes":524288}));
    peer.reply(&request, page(json!([]), Some(json!({"id":"b","offset":offset,"total":total,"text":tail})), true)).await;
    let request = peer.request("history.entries").await;
    assert_eq!(request["params"]["since"], "b");
    peer.reply(&request, page(json!([message("c", "b", "last")]), None, false)).await;
    assert_eq!(timeout(reader).await.unwrap().unwrap(), Some("c".into()));
    let mut appended = Vec::new();
    loop {
        match timeout(events.next()).await.unwrap() {
            AgentEvent::HistoryAppended { entry } => appended.push(entry.id.0),
            AgentEvent::HistoryLeafChanged { leaf } => {
                assert_eq!(leaf.unwrap().0, "c");
                break;
            }
            AgentEvent::HistoryResyncRequired => panic!("an older recorded entry was still known"),
            _ => {}
        }
    }
    assert_eq!(appended, ["a", "b", "c"]);
    fixture.close().await;
}

#[tokio::test]
async fn history_falls_back_to_native_reads_while_the_bridge_cannot_page() {
    let fixture = Fixture::new().await;
    let mut sync = HistorySync::default();
    let rpc = fixture.rpc.clone();
    let reader = tokio::spawn(async move { sync.fetch(&rpc).await.map(|()| sync.leaf) });
    let stream = timeout(async { fixture.listener.lock().await.accept().await }).await.unwrap();
    let (reader_half, writer) = noli_platform::ipc::split(stream);
    let mut peer = Peer { reader: BufReader::new(reader_half), writer };
    let hello = peer.request("hello").await;
    peer.reply(
        &hello,
        json!({"protocol":1,"pid":7,"sessionId":"session-a"}),
    )
    .await;
    peer.baseline_with("idle", json!({
        "agents.list":{"available":true,"api":"public","detail":"registry"},
        "history.entries":{"available":false,"api":"main-only-v1","reason":"not_ready","detail":"main session not established"},
    })).await;
    // OMP's own get_entries (the native fixture) answers instead of failing the read.
    assert_eq!(timeout(reader).await.unwrap().unwrap(), Some(None));
    assert!(tokio::time::timeout(Duration::from_millis(100), read_frame(&mut peer.reader)).await.is_err(), "no history.entries request");
    fixture.close().await;
}

#[tokio::test]
async fn delayed_work_read_cannot_publish_across_session_epoch() {
    let fixture = Fixture::new().await;
    let mut events = fixture.rpc.hub.subscribe();
    fixture.bridge.refresh_work(&fixture.rpc);
    let mut old = fixture.accept("running").await;
    next_controls(&mut events).await;
    let first = old.request("work.get").await;
    fixture.rpc.state.lock().session_id = Some("session-b".into());
    old.reply(&first, work(false)).await;
    let mut current = fixture.accept("idle").await;
    next_controls(&mut events).await;
    let second = current.request("work.get").await;
    assert!(events.next().now_or_never().is_none());
    current.reply(&second, work(true)).await;
    assert!(next_work(&mut events).await.settled);
    assert_eq!(
        fixture
            .bridge
            .state
            .lock()
            .controls
            .as_ref()
            .unwrap()
            .agents[0]
            .state,
        ChildState::Idle
    );
    fixture.close().await;
}

#[tokio::test]
async fn reconnect_restores_finished_roster_and_incremental_events_without_manual_list() {
    let fixture = Fixture::new().await;
    let mut events = fixture.rpc.hub.subscribe();
    fixture.bridge.refresh_work(&fixture.rpc);
    let mut first = fixture.accept("running").await;
    let controls = next_controls(&mut events).await;
    assert_eq!(controls.agents[0].state, ChildState::Running);
    let request = first.request("work.get").await;
    first.reply(&request, work(false)).await;
    assert!(!next_work(&mut events).await.settled);
    let worker = tokio::spawn(state_loop(
        fixture.rpc.clone(),
        fixture.rpc.state_refresh.clone(),
    ));
    drop(first);
    let controls = next_controls(&mut events).await;
    assert!(!controls.capabilities["agents.list"].available);
    let mut second = fixture.accept("idle").await;
    let controls = next_controls(&mut events).await;
    assert!(controls.capabilities["agents.list"].available);
    assert_eq!(controls.agents[0].state, ChildState::Idle);
    let request = second.request("work.get").await;
    second.reply(&request, work(true)).await;
    assert!(next_work(&mut events).await.settled);
    write_frame(
        &mut second.writer,
        &json!({"event":"agent.changed","sessionId":"session-a","agent":row("running")}),
    )
    .await
    .unwrap();
    let controls = next_controls(&mut events).await;
    assert_eq!(controls.agents[0].state, ChildState::Running);
    worker.abort();
    let _ = worker.await;
    fixture.close().await;
}

#[tokio::test]
async fn barrier_orders_roster_and_work_before_admission_receipt() {
    let fixture = Fixture::new().await;
    let mut events = fixture.rpc.hub.subscribe();
    let rpc = fixture.rpc.clone();
    let synchronized = tokio::spawn(async move { rpc.synchronize(23).await });
    let mut peer = fixture.accept("running").await;
    peer.baseline("running").await;
    let request = peer.request("work.get").await;
    assert!(!synchronized.is_finished());
    peer.reply(&request, work(false)).await;
    timeout(synchronized).await.unwrap().unwrap();
    let mut running_child = false;
    let mut background_work = false;
    loop {
        match timeout(events.next()).await.unwrap() {
            AgentEvent::Ext {
                ext: ExtEvent::OmpAgentControls { controls },
            } => {
                running_child = controls
                    .agents
                    .iter()
                    .any(|row| row.state == ChildState::Running);
            }
            AgentEvent::Ext {
                ext: ExtEvent::OmpWork { work: Some(work) },
            } => {
                background_work = !work.settled && work.jobs.iter().any(|job| job.id == "job");
            }
            AgentEvent::Synchronized { token } => {
                assert_eq!(token, 23);
                assert!(running_child);
                assert!(background_work);
                break;
            }
            _ => {}
        }
    }
    fixture.close().await;
}

#[tokio::test]
async fn reconnect_during_work_response_retries_on_new_connection() {
    let fixture = Fixture::new().await;
    let mut events = fixture.rpc.hub.subscribe();
    fixture.bridge.refresh_work(&fixture.rpc);
    let mut first = fixture.accept("running").await;
    next_controls(&mut events).await;
    first.request("work.get").await;
    drop(first);
    let mut second = fixture.accept("idle").await;
    let request = second.request("work.get").await;
    second.reply(&request, work(true)).await;
    assert!(next_work(&mut events).await.settled);
    assert_eq!(
        fixture
            .bridge
            .state
            .lock()
            .controls
            .as_ref()
            .unwrap()
            .agents[0]
            .state,
        ChildState::Idle
    );
    fixture.close().await;
}

/// A failed write ends the connection on every platform (a named pipe has no
/// half-close to rely on), so the next request reconnects instead of reusing a
/// dead writer.
#[tokio::test]
async fn a_failed_write_drops_the_connection_and_the_next_request_reconnects() {
    let fixture = Fixture::new().await;
    let call = |params: Value| {
        let (bridge, rpc) = (fixture.bridge.clone(), fixture.rpc.clone());
        tokio::spawn(async move { bridge.request(&rpc, "work.get", params, false).await })
    };
    let first_call = call(json!({}));
    let mut first = fixture.accept("running").await;
    let request = first.request("work.get").await;
    first.reply(&request, work(true)).await;
    timeout(first_call).await.unwrap().unwrap();
    // Over the frame limit: the write fails before any byte is sent.
    let oversized = timeout(call(json!({"pad": "x".repeat(LIMIT)}))).await.unwrap();
    assert!(matches!(oversized, Err(AgentError::Transport { .. })), "{oversized:?}");
    // The dead connection is closed, not left half open.
    assert!(timeout(read_frame(&mut first.reader)).await.is_err());
    let retry = call(json!({}));
    let mut second = fixture.accept("idle").await;
    let request = second.request("work.get").await;
    second.reply(&request, work(true)).await;
    timeout(retry).await.unwrap().unwrap();
    fixture.close().await;
}

/// A long session retains every child, and the bridge lists them all in one
/// frame. The 1 MiB write limit must not cap what Noli reads: a roster of
/// over a thousand children failed every reconnect with "Bridge frame too
/// large", so the thread could not resume.
#[tokio::test]
async fn a_roster_larger_than_the_write_limit_loads_on_connect() {
    use tokio::io::AsyncWriteExt;
    let fixture = Fixture::new().await;
    let mut events = fixture.rpc.hub.subscribe();
    fixture.bridge.refresh_work(&fixture.rpc);
    let stream = timeout(async { fixture.listener.lock().await.accept().await }).await.unwrap();
    let (reader, writer) = noli_platform::ipc::split(stream);
    let mut peer = Peer { reader: BufReader::new(reader), writer };
    let hello = peer.request("hello").await;
    peer.reply(&hello, json!({"protocol":1,"pid":7,"sessionId":"session-a","capabilities":{"gateway.native.provenance":{"available":true,"api":"native-provenance-v1"}}})).await;
    let request = peer.request("capabilities.get").await;
    peer.reply(&request, json!({"capabilities":{"agents.list":{"available":true,"api":"public","detail":"registry"}}})).await;
    let request = peer.request("agents.list").await;
    let agents: Vec<Value> = (0..1200).map(|index| {
        let mut agent = row("parked");
        agent["id"] = json!(format!("child-{index}"));
        agent["activity"] = json!("d".repeat(1000));
        agent
    }).collect();
    let mut frame = serde_json::to_vec(&json!({"type":"response","id":request["id"],"ok":true,"result":{"agents":agents,
        "discovery":{"status":"complete","detail":"registry","restored":[],"pending":[]}}})).unwrap();
    assert!(frame.len() > LIMIT);
    frame.push(b'\n');
    timeout(peer.writer.write_all(&frame)).await.unwrap();
    assert_eq!(next_controls(&mut events).await.agents.len(), 1200);
    fixture.close().await;
}

/// Clients read a bridge value they don't know as `unknown`; the server pins
/// its bridge, so it refuses such a value instead of acting on, or keeping,
/// an `unknown` in its place.
#[tokio::test]
async fn a_roster_with_a_value_this_server_doesnt_know_is_refused() {
    let fixture = Fixture::new().await;
    let mut events = fixture.rpc.hub.subscribe();
    fixture.bridge.refresh_work(&fixture.rpc);
    let mut peer = fixture.accept("parked").await;
    next_controls(&mut events).await;
    let request = peer.request("work.get").await;
    peer.reply(&request, work(true)).await;
    let registry = json!({"agents.list":{"available":true,"api":"public","detail":"registry"}});
    let mut capabilities = registry.clone();
    capabilities["agents.kill.live"] = json!({"available":true,"api":"public-v2","detail":"kill"});
    let mut hibernating = row("parked");
    hibernating["state"] = json!("hibernating");
    let complete = json!({"status":"complete","detail":"registry","restored":[],"pending":[]});
    let mut deferred = complete.clone();
    deferred["status"] = json!("deferred");
    let cases = [
        (capabilities, json!([row("parked")]), complete.clone(), "public-v2"),
        (registry.clone(), json!([hibernating]), complete, "hibernating"),
        (registry, json!([row("parked")]), deferred, "deferred"),
    ];
    for (capabilities, agents, discovery, value) in cases {
        let bridge = fixture.bridge.clone();
        let rpc = fixture.rpc.clone();
        let listed = tokio::spawn(async move { bridge.list(&rpc, None).await });
        let request = peer.request("capabilities.get").await;
        peer.reply(&request, json!({"capabilities":capabilities})).await;
        if capabilities.get("agents.kill.live").is_none() {
            let request = peer.request("agents.list").await;
            peer.reply(&request, json!({"agents":agents,"discovery":discovery})).await;
        }
        match timeout(listed).await.unwrap() {
            Err(AgentError::Transport { message }) => assert!(message.contains(value), "{message}"),
            other => panic!("expected the roster with {value} to be refused, got {other:?}"),
        }
    }
    // A change event with such a value is dropped: the child stays parked
    // instead of turning `unknown`, and the next known change applies.
    let mut hibernating = row("running");
    hibernating["state"] = json!("hibernating");
    for (agent, state) in [(hibernating, ChildState::Parked), (row("running"), ChildState::Running)] {
        write_frame(&mut peer.writer, &json!({"type":"event","sessionId":"session-a","event":"agent.changed","agent":agent})).await.unwrap();
        assert_eq!(next_controls(&mut events).await.agents[0].state, state);
    }
    fixture.close().await;
}

#[tokio::test]
async fn authoritative_roster_state_is_not_replaced_by_old_progress_status() {
    let fixture = Fixture::new().await;
    let mut progress: SubagentInfo = serde_json::from_value::<Row>(row("running"))
        .unwrap()
        .view();
    progress.tool_count = 4;
    fixture
        .rpc
        .state
        .lock()
        .subagents
        .insert("child".into(), progress);
    let mut events = fixture.rpc.hub.subscribe();
    fixture.bridge.refresh_work(&fixture.rpc);
    let mut peer = fixture.accept("idle").await;
    let controls = next_controls(&mut events).await;
    assert_eq!(controls.agents[0].state, ChildState::Idle);
    assert_eq!(controls.agents[0].status, "idle");
    assert_eq!(controls.agents[0].tool_count, 4);
    let request = peer.request("work.get").await;
    peer.reply(&request, work(true)).await;
    assert!(next_work(&mut events).await.settled);
    fixture.close().await;
}

#[tokio::test]
async fn terminal_task_outcome_survives_roster_updates_until_a_new_task_starts() {
    for status in ["failed", "completed", "aborted"] {
        let fixture = Fixture::new().await;
        handle_subagent(&fixture.rpc, "subagent_lifecycle", &json!({"payload": {
            "id": "child", "agent": "task", "status": "started"
        }}));
        let mut events = fixture.rpc.hub.subscribe();
        fixture.bridge.refresh_work(&fixture.rpc);
        let mut peer = fixture.accept("parked").await;
        next_controls(&mut events).await;
        let request = peer.request("work.get").await;
        peer.reply(&request, work(true)).await;
        next_work(&mut events).await;

        handle_subagent(&fixture.rpc, "subagent_lifecycle", &json!({"payload": {
            "id": "child", "status": status
        }}));
        let controls = next_controls(&mut events).await;
        assert_eq!(controls.agents[0].status, status);
        assert_eq!(controls.agents[0].state, ChildState::Parked);

        for state in ["idle", "parked", "running"] {
            write_frame(&mut peer.writer, &json!({"type": "event", "sessionId": "session-a", "event": "agent.changed", "agent": row(state)})).await.unwrap();
            let controls = next_controls(&mut events).await;
            assert_eq!(controls.agents[0].status, status, "session metadata must not erase a task outcome");
        }

        let bridge = fixture.bridge.clone();
        let rpc = fixture.rpc.clone();
        let refreshed = tokio::spawn(async move { bridge.list(&rpc, Some(true)).await });
        peer.baseline("parked").await;
        let refreshed = timeout(refreshed).await.unwrap().unwrap();
        assert_eq!(refreshed.agents[0].status, status, "a full roster read must retain the task outcome");
        let controls = next_controls(&mut events).await;
        assert_eq!(controls.agents[0].status, status);

        handle_subagent(&fixture.rpc, "subagent_lifecycle", &json!({"payload": {
            "id": "child", "agent": "task", "status": "started"
        }}));
        let controls = next_controls(&mut events).await;
        assert_eq!(controls.agents[0].status, "parked", "a new task must not inherit the old outcome or stale running metadata");
        assert_eq!(controls.agents[0].state, ChildState::Parked);
        write_frame(&mut peer.writer, &json!({"type":"event","sessionId":"session-a","event":"agent.changed","agent":row("running")})).await.unwrap();
        let controls = next_controls(&mut events).await;
        assert_eq!(controls.agents[0].status, "running");
        assert_eq!(controls.agents[0].state, ChildState::Running);
        fixture.close().await;
    }
}

#[tokio::test]
async fn final_settlement_poll_discards_delayed_unsettled_work_snapshot() {
    let fixture = Fixture::new().await;
    *fixture.settled.lock() = false;
    let mut events = fixture.rpc.hub.subscribe();
    let worker = tokio::spawn(state_loop(
        fixture.rpc.clone(),
        fixture.rpc.state_refresh.clone(),
    ));
    fixture.rpc.refresh_state();
    let mut peer = fixture.accept("running").await;
    next_controls(&mut events).await;
    let old = peer.request("work.get").await;
    *fixture.settled.lock() = true;
    fixture.rpc.refresh_state();
    loop {
        if matches!(
            timeout(events.next()).await,
            Some(AgentEvent::SessionSettlement { settled: true })
        ) {
            break;
        }
    }
    peer.reply(&old, work(false)).await;
    let current = peer.request("work.get").await;
    assert!(events.next().now_or_never().is_none());
    peer.reply(&current, work(true)).await;
    assert!(next_work(&mut events).await.settled);
    worker.abort();
    let _ = worker.await;
    fixture.close().await;
}

#[tokio::test]
async fn output_pages_preserve_request_bounds_and_reject_cross_agent_or_oversized_replies() {
    let fixture = Fixture::new().await;
    let bridge = fixture.bridge.clone();
    let rpc = fixture.rpc.clone();
    let first = tokio::spawn(async move {
        bridge
            .output(&rpc, "child".into(), Some(100), Some(2), None)
            .await
    });
    let mut peer = fixture
        .accept_with_output(
            "parked",
            Some(json!({"available":true,"api":"public","detail":"transcript"})),
        )
        .await;
    let request = peer.request("agents.output").await;
    assert_eq!(
        request["params"],
        json!({"agentId":"child","offset":100,"limit":2})
    );
    peer.reply(
        &request,
        json!({"agentId":"child","text":"line 99\nline 100","spans":[],"nextOffset":98,"revision":"sha256:abc"}),
    )
    .await;
    assert_eq!(
        first.await.unwrap().unwrap(),
        (
            AgentOutput {
                agent_id: "child".into(),
                text: "line 99\nline 100".into(),
                spans: vec![],
                next_offset: Some(98),
            },
            Some("sha256:abc".into())
        )
    );
    let bridge = fixture.bridge.clone();
    let rpc = fixture.rpc.clone();
    // A frozen read sends and receives the snapshot revision.
    let revised = tokio::spawn(async move {
        bridge
            .output(
                &rpc,
                "child".into(),
                Some(100),
                Some(2),
                Some("sha256:abc".into()),
            )
            .await
    });
    let request = peer.request("agents.output").await;
    assert_eq!(request["params"], json!({"agentId":"child","offset":100,"limit":2,"revision":"sha256:abc"}));
    peer.reply(&request, json!({"agentId":"child","text":"line 99","spans":[],"nextOffset":98,"revision":"sha256:abc"})).await;
    assert_eq!(revised.await.unwrap().unwrap().1.as_deref(), Some("sha256:abc"));
    for reply in [
        json!({"agentId":"foreign","text":"private","spans":[],"nextOffset":null,"revision":"sha256:abc"}),
        json!({"agentId":"child","text":"x".repeat(65537),"spans":[],"nextOffset":null,"revision":"sha256:abc"}),
        json!({"agentId":"child","text":"1\n2\n3","spans":[],"nextOffset":null,"revision":"sha256:abc"}),
        json!({"agentId":"child","text":"1","spans":[],"nextOffset":100,"revision":"sha256:abc"}),
        json!({"agentId":"child","text":"1","spans":[],"nextOffset":null}),
        json!({"agentId":"child","text":"1","spans":[],"nextOffset":null,"revision":null}),
        json!({"agentId":"child","text":"1","spans":[],"nextOffset":null,"revision":7}),
        json!({"agentId":"child","text":"1","spans":[],"nextOffset":null,"revision":""}),
        json!({"agentId":"child","text":"1","spans":[],"nextOffset":null,"revision":"r".repeat(257)}),
    ] {
        let bridge = fixture.bridge.clone();
        let rpc = fixture.rpc.clone();
        let read = tokio::spawn(async move {
            bridge
                .output(&rpc, "child".into(), Some(100), Some(2), None)
                .await
        });
        let request = peer.request("agents.output").await;
        peer.reply(&request, reply).await;
        assert!(matches!(
            read.await.unwrap(),
            Err(AgentError::Transport { .. })
        ));
    }
    let bridge = fixture.bridge.clone();
    let rpc = fixture.rpc.clone();
    let denied = tokio::spawn(async move { bridge.output(&rpc, "child".into(), None, None, None).await });
    let request = peer.request("agents.output").await;
    write_frame(
        &mut peer.writer,
        &json!({"type":"response","id":request["id"],"ok":false,
        "error":{"code":"unknown_agent","message":"not owned"}}),
    )
    .await
    .unwrap();
    assert!(
        matches!(denied.await.unwrap(), Err(AgentError::Child { code, .. }) if code == "unknown_agent")
    );
    fixture.close().await;
}

#[tokio::test]
async fn output_requires_advertised_support_without_sending_output_requests() {
    for capability in [
        None,
        Some(
            json!({"available":false,"api":"public","reason":"export_missing",
            "detail":"Transcript export is missing"}),
        ),
    ] {
        let fixture = Fixture::new().await;
        let bridge = fixture.bridge.clone();
        let rpc = fixture.rpc.clone();
        let read =
            tokio::spawn(async move { bridge.output(&rpc, "child".into(), None, None, None).await });
        let mut peer = fixture
            .accept_with_output("parked", capability.clone())
            .await;
        let error = timeout(read).await.unwrap().unwrap_err();
        match error {
            AgentError::Capability { message } => {
                assert!(message.contains("agents.output"));
                if capability.is_some() {
                    assert!(message.contains("Transcript export is missing"));
                    assert!(message.contains("ExportMissing"));
                } else {
                    assert!(message.contains("does not advertise support"));
                }
            }
            other => panic!("unexpected output denial: {other:?}"),
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(50), read_frame(&mut peer.reader))
                .await
                .is_err(),
            "unavailable output must not dispatch a bridge request"
        );
        fixture.close().await;
    }
}

#[test]
fn roster_telemetry_preserves_unknown_and_observed_values() {
    let unknown = serde_json::from_value::<Row>(row("parked")).unwrap().view();
    assert_eq!(unknown.requests, None);
    assert_eq!(unknown.model, None);
    assert_eq!(unknown.effort, None);
    assert_eq!(unknown.context_tokens, None);
    assert_eq!(unknown.context_window, None);
    assert_eq!(unknown.input_tokens, None);
    assert_eq!(unknown.output_tokens, None);
    assert_eq!(unknown.session_cost, None);
    assert_eq!(unknown.tokens_per_second, None);
    let mut observed = row("running");
    observed["model"] = json!("provider/model");
    observed["effort"] = json!("high");
    observed["requests"] = json!(4);
    observed["contextTokens"] = json!(9000);
    observed["contextWindow"] = json!(200000);
    let observed = serde_json::from_value::<Row>(observed).unwrap().view();
    assert_eq!(observed.model.as_deref(), Some("provider/model"));
    assert_eq!(observed.effort.as_deref(), Some("high"));
    assert_eq!(observed.requests, Some(4));
    assert_eq!(observed.context_tokens, Some(9000));
    assert_eq!(observed.context_window, Some(200000));
}

#[derive(Debug, Default)]
struct Issuer {
    sessions: Mutex<Vec<String>>,
    revoked: Arc<AtomicU64>,
    exited: AtomicU64,
}
struct Lease {
    revoked: Arc<AtomicU64>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.revoked.fetch_add(1, Ordering::SeqCst);
    }
}
impl GatewayLease for Lease {
    fn token(&self) -> &str {
        "fixture-token"
    }
    fn expires_ms(&self) -> i64 {
        i64::MAX
    }
    fn register_request(&self, _: &str, _: &Value) -> Result<String, AgentError> {
        Ok("R".repeat(43))
    }
    fn producer_event(&self, method: &str, _: &Value) -> Result<(), AgentError> {
        if method == "producer.session" { Ok(()) } else { Err(AgentError::Transport { message: "fixture".into() }) }
    }
}
#[async_trait::async_trait]
impl GatewayBinding for Issuer {
    async fn bind(&self, session: &str) -> Result<Box<dyn GatewayLease>, AgentError> {
        self.sessions.lock().push(session.into());
        Ok(Box::new(Lease {
            revoked: self.revoked.clone(),
        }))
    }
    fn process_exited(&self) {
        self.exited.fetch_add(1, Ordering::SeqCst);
    }
}
impl Peer {
    async fn bind_gateway(&mut self, session: &str, success: bool) {
        write_frame(&mut self.writer, &json!({"type":"request","id":"gateway:1","method":"gateway.bind","params":{"sessionId":session}})).await.unwrap();
        let response = timeout(read_frame(&mut self.reader)).await.unwrap();
        assert_eq!(response["id"], "gateway:1");
        assert_eq!(response["ok"], success);
        if success {
            assert_eq!(response["result"]["expires_ms"], i64::MAX);
        }
    }
    async fn register_gateway(&mut self, session: &str, success: bool) {
        write_frame(&mut self.writer, &json!({"type":"request","id":"registration:1","method":"gateway.request.register","params":{"ompSessionId":session,"facts":{}}})).await.unwrap();
        let response = timeout(read_frame(&mut self.reader)).await.unwrap();
        assert_eq!(response["id"], "registration:1");
        assert_eq!(response["ok"], success);
        if success { assert_eq!(response["result"]["requestReference"], "R".repeat(43)); }
        // Producer facts share the same bound-session gate and reply shape.
        write_frame(&mut self.writer, &json!({"type":"request","id":"producer:1","method":"producer.session","params":{"ompSessionId":session}})).await.unwrap();
        let response = timeout(read_frame(&mut self.reader)).await.unwrap();
        assert_eq!(response["id"], "producer:1");
        assert_eq!(response["ok"], success);
        if success { assert_eq!(response["result"], json!({})); }
    }
}
#[tokio::test]
async fn gateway_binding_waits_for_ack_rebinds_and_revokes() {
    let fixture = Fixture::new().await;
    let issuer = Arc::new(Issuer::default());
    fixture.bridge.set_gateway(Some(issuer.clone()));
    let bridge = fixture.bridge.clone();
    let rpc = fixture.rpc.clone();
    let first = tokio::spawn(async move { bridge.ensure_bound(&rpc, "session-a").await });
    let mut peer = fixture.accept("idle").await;
    let ready = peer.request("gateway.ready").await;
    assert!(
        !first.is_finished(),
        "startup must wait for gateway acknowledgement"
    );
    peer.bind_gateway("foreign-session", false).await;
    assert!(issuer.sessions.lock().is_empty());
    peer.register_gateway("session-a", false).await;
    peer.bind_gateway("session-a", true).await;
    peer.reply(&ready, json!({"bound":true})).await;
    timeout(first).await.unwrap().unwrap();
    peer.register_gateway("foreign-session", false).await;
    peer.register_gateway("session-a", true).await;
    fixture.rpc.state.lock().session_id = Some("session-b".into());
    fixture.bridge.reset_session();
    assert_eq!(issuer.revoked.load(Ordering::SeqCst), 1);
    peer.register_gateway("session-a", false).await;
    peer.register_gateway("session-b", false).await;
    let bridge = fixture.bridge.clone();
    let rpc = fixture.rpc.clone();
    let next = tokio::spawn(async move { bridge.ensure_bound(&rpc, "session-b").await });
    let adopt = peer.request("session.adopt").await;
    assert_eq!(adopt["params"]["sessionId"], "session-b");
    peer.bind_gateway("session-b", true).await;
    // Ownership is installed by gateway.bind, not later by the adopt waiter.
    // A disconnect at this boundary must therefore see the new generation.
    peer.register_gateway("session-b", true).await;
    assert_eq!(fixture.bridge.connection.lock().as_ref().unwrap().generation.load(Ordering::Acquire), fixture.bridge.state.lock().generation);
    peer.reply(&adopt, json!({"bound":true})).await;
    let ready = peer.request("gateway.ready").await;
    peer.reply(&ready, json!({"bound":true})).await;
    timeout(next).await.unwrap().unwrap();
    peer.register_gateway("session-a", false).await;
    peer.register_gateway("session-b", true).await;
    assert_eq!(*issuer.sessions.lock(), ["session-a", "session-b"]);
    drop(peer);
    timeout(async {
        while issuer.revoked.load(Ordering::SeqCst) != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(issuer.exited.load(Ordering::SeqCst), 0, "a session switch or disconnect is not a process exit");
    // Process exit (`finish`): the lease is released and the binding told.
    fixture.bridge.revoke_gateway();
    assert_eq!(issuer.exited.load(Ordering::SeqCst), 1);
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_fast_path_and_session_checks_share_one_lock_order() {
    let bridge = Arc::new(Bridge::create().unwrap());
    let endpoint = noli_platform::ipc::Endpoint::new(bridge.dir.path().join("pair.sock"));
    let mut listener = LocalListener::bind(endpoint.clone()).unwrap();
    let (stream, _peer) = tokio::join!(noli_platform::ipc::connect(&endpoint), listener.accept());
    let (_reader, writer) = noli_platform::ipc::split(stream.unwrap());
    let connection = Arc::new(Connection {
        writer: tokio::sync::Mutex::new(Some(writer)),
        pending: Mutex::new(HashMap::new()),
        session: Mutex::new("session-a".into()),
        generation: AtomicU64::new(0),
        closed: AtomicBool::new(false),
        close: Notify::new(),
        producers: Mutex::default(),
    });
    *bridge.connection.lock() = Some(connection.clone());
    bridge.state.lock().controls = Some(AgentsListResult {
        agents: Vec::new(),
        capabilities: BridgeCapabilities::new(),
        discovery: DiscoveryReport { status: DiscoveryStatus::Unavailable, reason: None, detail: String::new(), restored: Vec::new(), pending: Vec::new() },
        definitions: Vec::new(),
    });
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut threads = Vec::new();
    // Fast path (`ready`) and slow-path reconciliation (`current`).
    for _ in 0..2 {
        let (bridge, stop) = (bridge.clone(), stop.clone());
        threads.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = bridge.ready("session-a");
                let connection = bridge.connection.lock().clone().unwrap();
                let _ = bridge.current(&connection, "session-b");
            }
        }));
    }
    // Readers that check the session while holding state (roster/output reads).
    {
        let (bridge, connection, stop) = (bridge.clone(), connection.clone(), stop.clone());
        threads.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let state = bridge.state.lock();
                let _ = state.generation == connection.generation.load(Ordering::Acquire) && connection.session.lock().as_str() == "session-a";
            }
        }));
    }
    // Session adoption writes.
    {
        let (connection, stop) = (connection.clone(), stop.clone());
        threads.push(std::thread::spawn(move || {
            let mut flip = false;
            while !stop.load(Ordering::Relaxed) {
                *connection.session.lock() = if flip { "session-a" } else { "session-b" }.into();
                flip = !flip;
            }
        }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop.store(true, Ordering::Relaxed);
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for thread in threads { thread.join().unwrap(); }
        let _ = done.send(());
    });
    finished.recv_timeout(Duration::from_secs(5)).expect("no lock-order deadlock between fast path, reconciliation and readers");
}

#[tokio::test]
async fn non_current_hello_protocol_is_rejected_before_controls_or_gateway_binding() {
    let fixture = Fixture::new().await;
    let bridge = fixture.bridge.clone(); let rpc = fixture.rpc.clone();
    let connecting = tokio::spawn(async move { bridge.ensure_bound(&rpc, "session-a").await });
    let stream = timeout(async { fixture.listener.lock().await.accept().await }).await.unwrap();
    let (reader, writer) = noli_platform::ipc::split(stream);
    let mut peer = Peer { reader: BufReader::new(reader), writer };
    let hello = peer.request("hello").await;
    peer.reply(
        &hello,
        json!({"protocol":2,"pid":7,"sessionId":"session-a"}),
    )
    .await;
    assert!(timeout(connecting).await.unwrap().is_err());
    assert!(fixture.bridge.lease.lock().is_none());
    drop(peer); fixture.close().await;
}

#[tokio::test]
async fn adversarial_native_provenance_is_required_before_gateway_binding() {
    for capability in [
        Value::Null,
        json!({"available":false,"api":"native-provenance-v1"}),
        json!({"available":true,"api":"native-provenance-v2"}),
        json!({"available":true,"api":"unknown"}),
    ] {
        let fixture = Fixture::new().await;
        fixture.bridge.set_gateway(Some(Arc::new(Issuer::default())));
        let bridge = fixture.bridge.clone(); let rpc = fixture.rpc.clone();
        let mut connecting = tokio::spawn(async move { bridge.ensure_bound(&rpc, "session-a").await });
        let stream = timeout(async { fixture.listener.lock().await.accept().await }).await.unwrap();
        let (reader, writer) = noli_platform::ipc::split(stream);
        let mut peer = Peer { reader: BufReader::new(reader), writer };
        let hello = peer.request("hello").await;
        peer.reply(&hello, json!({"protocol":1,"pid":7,"sessionId":"session-a","capabilities":{"gateway.native.provenance":capability}})).await;
        let outcome = tokio::time::timeout(Duration::from_millis(500), &mut connecting).await;
        connecting.abort();
        assert!(fixture.bridge.lease.lock().is_none());
        drop(peer); fixture.close().await;
        assert!(matches!(outcome, Ok(Ok(Err(_)))), "unsupported native provenance must fail before gateway controls or credential binding");
    }
}

struct RegistrationRaceLease {
    entered: Arc<Notify>,
    release: Arc<std::sync::Barrier>,
}
impl GatewayLease for RegistrationRaceLease {
    fn token(&self) -> &str { "race-fixture" }
    fn expires_ms(&self) -> i64 { i64::MAX }
    fn register_request(&self, _: &str, _: &Value) -> Result<String, AgentError> {
        self.entered.notify_one();
        self.release.wait();
        Ok("R".repeat(43))
    }
    fn producer_event(&self, _: &str, _: &Value) -> Result<(), AgentError> { Ok(()) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_registration_rechecks_renewal_adoption_and_disconnect_without_holding_locks() {
    for race in ["renewal", "adoption", "disconnect"] {
        let fixture = Fixture::new().await;
        let endpoint = noli_platform::ipc::Endpoint::new(fixture.bridge.dir.path().join("registration-race.sock"));
        let mut listener = LocalListener::bind(endpoint.clone()).unwrap();
        let (stream, _peer) = tokio::join!(noli_platform::ipc::connect(&endpoint), listener.accept());
        let (_reader, writer) = noli_platform::ipc::split(stream.unwrap());
        let connection = Arc::new(Connection {
            writer: tokio::sync::Mutex::new(Some(writer)), pending: Mutex::new(HashMap::new()),
            session: Mutex::new("session-a".into()), generation: AtomicU64::new(0),
            closed: AtomicBool::new(false), close: Notify::new(), producers: Mutex::default(),
        });
        let entered = Arc::new(Notify::new());
        let release = Arc::new(std::sync::Barrier::new(2));
        *fixture.bridge.lease.lock() = Some(Arc::new(RegistrationRaceLease { entered: entered.clone(), release: release.clone() }));
        let bridge = fixture.bridge.clone(); let rpc = fixture.rpc.clone(); let current = connection.clone();
        let registration = tokio::task::spawn_blocking(move || bridge.gateway_fact(&rpc, &current,
            &json!({"method":"gateway.request.register","params":{"ompSessionId":"session-a","facts":{}}})));
        timeout(entered.notified()).await;
        match race {
            "renewal" => *fixture.bridge.lease.lock() = Some(Arc::new(Lease { revoked: Arc::new(AtomicU64::new(0)) })),
            "adoption" => {
                fixture.rpc.state.lock().session_id = Some("session-b".into());
                fixture.bridge.reset_session();
            }
            _ => fixture.bridge.disconnected(&fixture.rpc, &connection),
        }
        release.wait();
        assert!(timeout(registration).await.unwrap().is_err(), "{race} must invalidate an in-progress registration");
        fixture.close().await;
    }
}
