//! Recovery after the app's process dies, through the facade end to end
//! (`NoliClient` over Mesh Core descriptors to a real in-process server):
//! operations admitted and recorded before dispatch and resolved by their
//! server receipt afterwards, never resent by themselves; stream checkpoints
//! committed with their batch and reopened from; a server reset as a new
//! namespace for both; and delivery to a stalled consumer bounded in native
//! memory. "Killing" the app is dropping its `NoliClient` without shutdown:
//! its runtime and every descriptor go at once, as with process death.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Unix only: the mobile core hands out socket descriptors (iOS, Android).
#![cfg(unix)]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use noli_client_mobile::{ClientConfig, NoliClient, NoliClientError, PairedServer};
use noli_protocol::{AgentEvent, ContentBlock, EntryContent, HistoryEntry, NativeEntryId, Operation};
use serde_json::{Value, json};
use support::{Server, WAIT, core, number, parse};

/// One `NoliClient` per process at a time: these tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const SERVER: &str = "5c9fd5440000000000000000000000000000000000000000000000000000beef";

fn ui_error(error: NoliClientError) -> Value {
    let NoliClientError::Ui { json } = error;
    parse(&json)
}

/// A new app process: a client on node `handle`, paired with [`SERVER`],
/// connected, with consumer "js" attached. Returns the server id it sees.
async fn launch(handle: u64) -> (Arc<NoliClient>, String) {
    let client = NoliClient::new(ClientConfig {
        mesh_handle: handle,
        client_name: "Noli".into(),
        client_version: "test".into(),
        device: "test phone".into(),
    })
    .unwrap();
    client.attach("js".into()).unwrap();
    client
        .set_servers(vec![PairedServer { instance_id: SERVER.into(), name_override: None, hostname: None }])
        .await
        .unwrap();
    let mut after = "0".to_owned();
    let server_id = tokio::time::timeout(WAIT, async {
        loop {
            let snapshot = parse(&client.next_machines(after.clone()).await.unwrap().expect("client running"));
            let state = &snapshot["machines"][0]["state"];
            if state["state"] == "connected" {
                return state["server"]["server_id"].as_str().unwrap().to_owned();
            }
            after = snapshot["revision"].as_str().unwrap().to_owned();
        }
    })
    .await
    .expect("never connected");
    (client, server_id)
}

/// Process death: no shutdown, the runtime and its descriptors just go.
fn kill(client: Arc<NoliClient>) {
    assert_eq!(Arc::strong_count(&client), 1, "the app holds its only client");
    drop(client);
}

fn add_project(server: &Server, name: &str) -> String {
    json!({
        "command": {
            "command": "projects.add",
            "source": {"kind": "local_folder", "path": server.folder(name), "create": true},
            "settings": {"approval": "agent_default", "model": null, "thinking": null},
        },
        "expected": null,
    })
    .to_string()
}

fn prompt(thread: &str, text: &str) -> String {
    json!({
        "command": {"command": "turns.send", "turn_id": uuid::Uuid::now_v7().to_string(), "thread_id": thread, "text": text, "delivery": "prompt"},
        "expected": null,
    })
    .to_string()
}

/// Asks for the operation's status until it isn't running.
async fn settled(client: &NoliClient, operation: &str) -> Value {
    tokio::time::timeout(WAIT, async {
        loop {
            let status = parse(&client.operation_status(operation.into()).await.unwrap());
            if status["state"] != "running" {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the operation never settled")
}

fn sends(server: &Server, text: &str) -> usize {
    server.agent.received().iter().filter(|op| matches!(op, Operation::Send { text: t, .. } if t == text)).count()
}

/// One pulled batch: its sequence number and envelopes.
async fn pull(client: &NoliClient, applied: &str) -> (String, Vec<Value>) {
    let batch = tokio::time::timeout(WAIT, client.next_batch("js".into(), applied.into()))
        .await
        .expect("no batch arrived")
        .unwrap()
        .expect("consumer attached");
    let batch = parse(&batch);
    (batch["seq"].as_str().unwrap().to_owned(), batch["envelopes"].as_array().unwrap().clone())
}

fn items(envelope: &Value) -> Vec<Value> {
    envelope["event"]["items"].as_array().cloned().unwrap_or_default().into_iter().map(|item| item["item"].clone()).collect()
}

/// What a consumer committed and saw of one shell stream.
#[derive(Default, Debug)]
struct Shell {
    /// The last checkpoint of the stream in the batches applied so far.
    checkpoint: Option<Value>,
    snapshots: usize,
    /// Every positioned item's type and position, in order.
    positions: Vec<(String, u64)>,
    /// Project ids by the position their item came at.
    projects: BTreeMap<String, u64>,
}

impl Shell {
    fn apply(&mut self, stream: &Value, envelopes: &[Value]) {
        for envelope in envelopes.iter().filter(|envelope| envelope["stream_id"] == *stream) {
            if envelope["event"]["kind"] != "items" {
                continue;
            }
            for item in items(envelope) {
                let kind = item["type"].as_str().unwrap().to_owned();
                if kind == "snapshot" {
                    self.snapshots += 1;
                }
                let position = number(&item["position"]);
                if kind == "project" {
                    self.projects.insert(item["project"]["id"].as_str().unwrap().to_owned(), position);
                }
                self.positions.push((kind, position));
            }
            let checkpoint = &envelope["checkpoint"];
            assert!(checkpoint.is_object(), "a shell stream's items carry a checkpoint: {envelope}");
            assert!(checkpoint["after"].is_string(), "the position crosses as a decimal string: {checkpoint}");
            self.checkpoint = Some(checkpoint.clone());
        }
    }
}

/// Pulls and applies batches of `stream` after `applied` until `done`;
/// returns the last batch number pulled.
async fn read_shell(client: &NoliClient, stream: &Value, mut applied: String, shell: &mut Shell, done: impl Fn(&Shell) -> bool) -> String {
    tokio::time::timeout(WAIT, async {
        while !done(shell) {
            let (seq, envelopes) = pull(client, &applied).await;
            shell.apply(stream, &envelopes);
            applied = seq;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the stream never got there: {shell:?}"));
    applied
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_operation_killed_before_dispatch_is_uncertain_and_runs_once_on_explicit_retry() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(21, server.ingress(), &[SERVER]);
    let (client, server_id) = launch(21).await;

    // Only mutations are admitted. Terminal input is never journaled.
    let read = client.admit(SERVER.into(), json!({"command": {"command": "server.info"}, "expected": null}).to_string());
    assert_eq!(ui_error(read.unwrap_err())["code"], "operation.read");
    let input = json!({
        "command": {"command": "terminal.write", "terminal_id": "t", "sequence": "1", "data": [104, 105]},
        "expected": null,
    });
    assert_eq!(ui_error(client.admit(SERVER.into(), input.to_string()).unwrap_err())["code"], "operation.ephemeral");

    let call = add_project(&server, "alpha");
    let operation = client.admit(SERVER.into(), call.clone()).unwrap();
    let record = parse(&operation);
    assert!(!record["command_id"].as_str().unwrap().is_empty(), "{record}");
    assert_eq!(record["machine_id"], SERVER);
    assert_eq!(record["server_id"], server_id.as_str());
    assert_eq!(record["command"], "projects.add");
    assert_eq!(record["target"], json!({"kind": "server"}));

    // Killed with the operation recorded but not sent.
    kill(client);
    let (client, _) = launch(21).await;
    let status = parse(&client.operation_status(operation.clone()).await.unwrap());
    assert_eq!(status, json!({"state": "uncertain", "reason": {"kind": "not_received"}}));
    assert!(!std::path::Path::new(&server.folder("alpha")).exists(), "nothing ran");

    // The user retries explicitly, with the same operation: it runs once.
    let first = parse(&client.dispatch(operation.clone(), call.clone()).await.unwrap());
    let project = first["result"]["project"]["id"].as_str().unwrap().to_owned();
    let status = settled(&client, &operation).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["result"]["result"]["project"]["id"], project.as_str());
    let again = parse(&client.dispatch(operation.clone(), call).await.unwrap());
    assert_eq!(again["result"]["project"]["id"], project.as_str(), "a repeated dispatch answers from the receipt");

    // Under the same id, another command is refused before it is sent, and
    // the same command with another body by the server; neither runs.
    let other = json!({"command": {"command": "projects.cancel_clone", "project_id": project}, "expected": null});
    let refused = ui_error(client.dispatch(operation.clone(), other.to_string()).await.unwrap_err());
    assert_eq!(refused["code"], "operation.mismatch");
    let changed = add_project(&server, "beta");
    let refused = ui_error(client.dispatch(operation, changed).await.unwrap_err());
    assert_eq!((refused["class"].as_str(), refused["code"].as_str()), (Some("conflict"), Some("command.id_reused")));
    assert!(!std::path::Path::new(&server.folder("beta")).exists());

    let stream = json!(client.open("js".into(), SERVER.into(), json!({"stream": "shell", "after": null}).to_string(), None).unwrap());
    let (_, envelopes) = pull(&client, "0").await;
    let snapshot = envelopes.iter().filter(|e| e["stream_id"] == stream).flat_map(items).find(|item| item["type"] == "snapshot").unwrap();
    assert_eq!(snapshot["projects"].as_array().unwrap().len(), 1, "one project: {snapshot}");
    client.shutdown().await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_killed_after_dispatch_resolves_by_receipt_without_a_second_turn() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(22, server.ingress(), &[SERVER]);
    let (client, _) = launch(22).await;
    let added = parse(&client.call(SERVER.into(), add_project(&server, "alpha")).await.unwrap());
    let thread = added["result"]["thread"]["id"].as_str().unwrap().to_owned();

    let text = "hello from the phone";
    let call = prompt(&thread, text);
    let operation = client.admit(SERVER.into(), call.clone()).unwrap();
    assert_eq!(parse(&operation)["target"], json!({"kind": "thread", "thread_id": thread}));
    // The server receives and accepts the prompt; its answer never arrives
    // before the app is killed.
    core::hold(22, true);
    {
        let dispatch = client.dispatch(operation.clone(), call.clone());
        tokio::pin!(dispatch);
        let accepted = async {
            while sends(&server, text) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            result = &mut dispatch => panic!("the result got through the hold: {result:?}"),
            waited = tokio::time::timeout(WAIT, accepted) => waited.expect("the agent never got the prompt"),
        }
    }
    kill(client);
    core::hold(22, false);

    let (client, _) = launch(22).await;
    let status = settled(&client, &operation).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["result"]["command"], "turns.send");
    // An explicit retry answers from the receipt; the agent saw one turn.
    let again = parse(&client.dispatch(operation, call).await.unwrap());
    assert_eq!(again["command"], "turns.send");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(sends(&server, text), 1, "exactly one turn");

    // The conversation has the prompt once.
    let stream = json!(client.open("js".into(), SERVER.into(), json!({"stream": "thread", "thread_id": thread, "after": null}).to_string(), None).unwrap());
    let (_, envelopes) = pull(&client, "0").await;
    let snapshot = envelopes.iter().filter(|e| e["stream_id"] == stream).flat_map(items).find(|item| item["type"] == "snapshot").unwrap();
    let prompts = snapshot["snapshot"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["body"]["kind"] == "prompt" && item["body"]["text"] == text)
        .count();
    assert_eq!(prompts, 1, "{snapshot}");
    client.shutdown().await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_dropped_after_acceptance_resolves_in_process_without_a_second_turn() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(23, server.ingress(), &[SERVER]);
    let (client, _) = launch(23).await;
    let added = parse(&client.call(SERVER.into(), add_project(&server, "alpha")).await.unwrap());
    let thread = added["result"]["thread"]["id"].as_str().unwrap().to_owned();

    let text = "sent just before the tunnel dropped";
    let call = prompt(&thread, text);
    let operation = client.admit(SERVER.into(), call.clone()).unwrap();
    core::hold(23, true);
    let dispatch = client.dispatch(operation, call);
    tokio::pin!(dispatch);
    let accepted = async {
        while sends(&server, text) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        result = &mut dispatch => panic!("the result got through the hold: {result:?}"),
        waited = tokio::time::timeout(WAIT, accepted) => waited.expect("the agent never got the prompt"),
    }
    // The tunnel drops with the answer in it; the app reconnects.
    core::revoke(23, SERVER);
    core::hold(23, false);
    core::restore(23, SERVER);
    client.reconnect(SERVER.into()).unwrap();
    let result = parse(&tokio::time::timeout(WAIT, dispatch).await.expect("never resolved").unwrap());
    assert_eq!(result["command"], "turns.send");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(sends(&server, text), 1, "resolved by receipt, not sent again");
    client.shutdown().await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pruned_receipt_stays_uncertain_and_a_reset_server_is_another_namespace() {
    let _turn = SERIAL.lock().await;
    let mut server = Server::start().await;
    core::register(24, server.ingress(), &[SERVER]);
    let (client, old_id) = launch(24).await;
    let call = add_project(&server, "alpha");
    let operation = client.admit(SERVER.into(), call.clone()).unwrap();
    client.dispatch(operation.clone(), call.clone()).await.unwrap();
    kill(client);

    // The server dropped the stored result (retention); the receipt stays.
    server.expire_results().await;
    let (client, same_id) = launch(24).await;
    assert_eq!(same_id, old_id, "a restart keeps the server's identity");
    let status = parse(&client.operation_status(operation.clone()).await.unwrap());
    assert_eq!(status, json!({"state": "uncertain", "reason": {"kind": "result_expired", "succeeded": true}}));
    // An explicit retry runs nothing: the server refuses it.
    let retried = ui_error(client.dispatch(operation.clone(), call.clone()).await.unwrap_err());
    assert_eq!(retried["code"], "command.result_expired");
    kill(client);
    server.stop().await;

    // The machine is reset: same instance, a new server with new state.
    let reset = Server::start().await;
    core::register(24, reset.ingress(), &[SERVER]);
    let (client, new_id) = launch(24).await;
    assert_ne!(new_id, old_id);
    let status = parse(&client.operation_status(operation.clone()).await.unwrap());
    assert_eq!(status, json!({"state": "uncertain", "reason": {"kind": "server_changed", "server_id": new_id}}));
    let refused = ui_error(client.dispatch(operation, call).await.unwrap_err());
    assert_eq!(refused["code"], "operation.server_changed");
    assert!(!std::path::Path::new(&reset.folder("alpha")).exists(), "nothing was sent to the new server");
    client.shutdown().await;
    reset.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn committed_checkpoints_replay_exactly_the_uncommitted_after_process_death() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(25, server.ingress(), &[SERVER]);
    let shell = json!({"stream": "shell", "after": null}).to_string();

    // First process: commits the snapshot batch, receives alpha, dies before
    // committing it.
    let (client, server_id) = launch(25).await;
    let stream = json!(client.open("js".into(), SERVER.into(), shell.clone(), None).unwrap());
    let mut first = Shell::default();
    let applied = read_shell(&client, &stream, "0".into(), &mut first, |s| s.snapshots > 0).await;
    let committed = first.checkpoint.clone().expect("checkpoint");
    assert_eq!(committed["server_id"], server_id.as_str());
    let added = parse(&client.call(SERVER.into(), add_project(&server, "alpha")).await.unwrap());
    let alpha = added["result"]["project"]["id"].as_str().unwrap().to_owned();
    read_shell(&client, &stream, applied, &mut first, |s| s.projects.contains_key(&alpha)).await;
    kill(client);

    // Second process: reopens from what it committed and gets alpha again,
    // nothing at or before the checkpoint and no snapshot.
    let (client, _) = launch(25).await;
    let bare = json!({"stream": "shell", "after": committed["after"]}).to_string();
    let refused = ui_error(client.open("js".into(), SERVER.into(), bare, None).unwrap_err());
    assert_eq!(refused["code"], "stream.after_requires_checkpoint");
    let refused = ui_error(client.open("js".into(), SERVER.into(), shell.clone(), Some("{\"after\":1}".into())).unwrap_err());
    assert_eq!(refused["code"], "checkpoint.invalid");
    let gateway = json!({"stream": "gateway"}).to_string();
    let refused = ui_error(client.open("js".into(), SERVER.into(), gateway, Some(committed.to_string())).unwrap_err());
    assert_eq!(refused["code"], "stream.not_durable");

    let stream = json!(client.open("js".into(), SERVER.into(), shell.clone(), Some(committed.to_string())).unwrap());
    let mut second = Shell::default();
    read_shell(&client, &stream, "0".into(), &mut second, |s| s.projects.contains_key(&alpha)).await;
    assert_eq!(second.snapshots, 0, "{second:?}");
    let floor = number(&committed["after"]);
    assert!(second.positions.iter().all(|(_, p)| *p > floor), "nothing committed is replayed: {second:?}");
    assert_eq!(second.projects[&alpha], first.projects[&alpha], "the uncommitted change is replayed at its position");
    let committed = second.checkpoint.clone().expect("checkpoint");
    assert!(number(&committed["after"]) >= second.projects[&alpha]);
    kill(client);

    // Third process: alpha was committed, so it never comes again.
    let (client, _) = launch(25).await;
    let stream = json!(client.open("js".into(), SERVER.into(), shell.clone(), Some(committed.to_string())).unwrap());
    let added = parse(&client.call(SERVER.into(), add_project(&server, "beta")).await.unwrap());
    let beta = added["result"]["project"]["id"].as_str().unwrap().to_owned();
    let mut third = Shell::default();
    read_shell(&client, &stream, "0".into(), &mut third, |s| s.projects.contains_key(&beta)).await;
    assert_eq!(third.snapshots, 0, "{third:?}");
    assert!(!third.projects.contains_key(&alpha), "{third:?}");
    let committed = third.checkpoint.clone().expect("checkpoint");
    kill(client);
    server.stop().await;

    // A reset server never receives the old position: the stream starts
    // over with a snapshot in the new server's namespace.
    let reset = Server::start().await;
    core::register(25, reset.ingress(), &[SERVER]);
    let (client, new_id) = launch(25).await;
    assert_ne!(new_id, server_id);
    let stream = json!(client.open("js".into(), SERVER.into(), shell, Some(committed.to_string())).unwrap());
    let mut fresh = Shell::default();
    read_shell(&client, &stream, "0".into(), &mut fresh, |s| s.snapshots > 0).await;
    assert_eq!(fresh.positions.first().map(|(kind, _)| kind.as_str()), Some("snapshot"), "{fresh:?}");
    assert_eq!(fresh.checkpoint.as_ref().unwrap()["server_id"], new_id.as_str());
    client.shutdown().await;
    reset.stop().await;
}

/// A JS consumer that stops acknowledging (backgrounded, reloading, a slow
/// timeline) holds a bounded amount of native memory: the pump stops, the
/// stream stops granting credit, the server keeps the rest. Pulling again
/// delivers every durable item exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_consumer_bounds_native_memory_and_recovers_exactly() {
    const ENTRIES: usize = 40;
    const ENTRY_BYTES: usize = 200 << 10;
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(26, server.ingress(), &[SERVER]);
    let (client, _) = launch(26).await;
    let added = parse(&client.call(SERVER.into(), add_project(&server, "alpha")).await.unwrap());
    let thread = added["result"]["thread"]["id"].as_str().unwrap().to_owned();
    client.call(SERVER.into(), prompt(&thread, "start")).await.unwrap();
    tokio::time::timeout(WAIT, async {
        while sends(&server, "start") == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the agent never started");

    let request = json!({"stream": "thread", "thread_id": thread, "after": null}).to_string();
    let stream = json!(client.open("js".into(), SERVER.into(), request, None).unwrap());
    let (mut applied, mut seen) = ("0".to_owned(), BTreeMap::<String, usize>::new());
    let marker = |text: &str| text.split(':').next().map(str::to_owned);
    let tally = |envelopes: &[Value], seen: &mut BTreeMap<String, usize>| {
        for item in envelopes.iter().filter(|e| e["stream_id"] == stream).flat_map(items) {
            let timeline = match item["type"].as_str() {
                Some("timeline") => vec![item["item"].clone()],
                Some("snapshot") => item["snapshot"]["items"].as_array().cloned().unwrap_or_default(),
                _ => Vec::new(),
            };
            for entry in timeline.iter().filter(|entry| entry["body"]["kind"] == "assistant") {
                let text = entry["body"]["blocks"][0]["text"].as_str().unwrap_or_default();
                if let Some(id) = marker(text).filter(|id| id.starts_with("entry-")) {
                    *seen.entry(id).or_default() += 1;
                }
            }
        }
    };
    // The snapshot is applied; then the consumer stalls.
    let (seq, envelopes) = pull(&client, &applied).await;
    tally(&envelopes, &mut seen);
    applied = seq;

    let mut parent = None;
    for i in 0..ENTRIES {
        let id = NativeEntryId::new(format!("entry-{i:03}"));
        let text = format!("entry-{i:03}:{}", "x".repeat(ENTRY_BYTES));
        server.agent.push_event(AgentEvent::HistoryAppended {
            entry: HistoryEntry {
                id: id.clone(),
                parent: parent.replace(id),
                timestamp_ms: None,
                content: EntryContent::AssistantMessage {
                    blocks: vec![ContentBlock::Text { text }],
                    model: None,
                    response_id: None,
                    stop: None,
                    error: None,
                    usage: None,
                },
            },
        });
    }
    // The server records and publishes the entries at its own pace: on a
    // loaded disk the first reached the outbox 3–4 s after the push, so a
    // fixed 2 s sleep timed the server, not the bound (#272). Sample from the
    // push until the stall fills the outbox, and for at least those 2 s,
    // holding every sample to the bound.
    let bound = noli_client::PENDING_BYTES + ENTRY_BYTES + (64 << 10);
    let pushed = tokio::time::Instant::now();
    let mut stalled = client.delivery_stats("js").unwrap();
    loop {
        let held = stalled.pending_bytes + stalled.unacked_bytes;
        assert!(held <= bound, "{held} bytes wait natively for a stalled consumer (bound {bound}): {stalled:?}");
        if held >= 2 << 20 && pushed.elapsed() >= Duration::from_secs(2) {
            break;
        }
        assert!(pushed.elapsed() < WAIT, "the stall filled the outbox: {stalled:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
        stalled = client.delivery_stats("js").unwrap();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let later = client.delivery_stats("js").unwrap();
    assert!(later.pending_bytes + later.unacked_bytes <= bound, "{later:?}");

    tokio::time::timeout(WAIT, async {
        while seen.len() < ENTRIES {
            let (seq, envelopes) = pull(&client, &applied).await;
            tally(&envelopes, &mut seen);
            applied = seq;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("only {} of {ENTRIES} entries arrived", seen.len()));
    assert!(seen.values().all(|count| *count == 1), "every entry exactly once: {seen:?}");
    client.shutdown().await;
    server.stop().await;
}
