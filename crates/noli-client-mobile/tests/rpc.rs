//! The facade end to end: `NoliClient` (the exported UniFFI object, called as
//! Rust) dials through the Mesh Core C ABI, receives socket-pair descriptors,
//! and runs Noli's client protocol against a real in-process server's
//! paired-application ingress: descriptor, WebSocket, hello/welcome, calls,
//! streams and batched delivery. Negative controls cover unpaired servers,
//! revoke closing the descriptor, removal, cancellation and lifecycle.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Unix only: the mobile core hands out socket descriptors (iOS, Android).
#![cfg(unix)]

mod support;

use std::time::Duration;

use noli_client_mobile::{ClientConfig, NoliClient, NoliClientError, PairedServer};
use serde_json::{Value, json};
use support::{Server, WAIT, core, number, parse};

/// One `NoliClient` per process at a time: these tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const SERVER: &str = "5c9fd5440000000000000000000000000000000000000000000000000000beef";

fn config(handle: u64) -> ClientConfig {
    ClientConfig { mesh_handle: handle, client_name: "Noli".into(), client_version: "test".into(), device: "test phone".into() }
}

fn paired(instance: &str) -> PairedServer {
    PairedServer { instance_id: instance.into(), name_override: None, hostname: None }
}

fn ui_error(error: NoliClientError) -> Value {
    let NoliClientError::Ui { json } = error;
    parse(&json)
}

/// Waits for a machine snapshot satisfying `done`, returning it.
async fn machines_until(client: &NoliClient, done: impl Fn(&Value) -> bool) -> Value {
    let mut after = "0".to_owned();
    tokio::time::timeout(WAIT, async {
        loop {
            let snapshot = parse(&client.next_machines(after.clone()).await.unwrap().expect("client running"));
            if done(&snapshot) {
                return snapshot;
            }
            after = snapshot["revision"].as_str().unwrap().to_owned();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("machines never satisfied the condition: {}", client.machines().unwrap()))
}

fn state<'a>(snapshot: &'a Value, instance: &str) -> &'a Value {
    snapshot["machines"].as_array().unwrap().iter().find(|view| view["machine"]["id"] == instance).map_or(&Value::Null, |view| &view["state"])
}

/// Pulls batches until one envelope satisfies `wanted`; returns the last
/// applied sequence number and that envelope.
async fn batch_until(client: &NoliClient, consumer: &str, mut applied: String, wanted: impl Fn(&Value) -> bool) -> (String, Value) {
    tokio::time::timeout(WAIT, async {
        loop {
            let batch = parse(&client.next_batch(consumer.into(), applied.clone()).await.unwrap().expect("consumer attached"));
            let seq = batch["seq"].as_str().expect("seq is a decimal string").to_owned();
            assert!(number(&batch["seq"]) > applied.parse::<u64>().unwrap(), "batches advance");
            applied = seq;
            if let Some(envelope) = batch["envelopes"].as_array().unwrap().iter().find(|envelope| wanted(envelope)) {
                return (applied, envelope.clone());
            }
        }
    })
    .await
    .expect("batch never arrived")
}

fn shell_items(envelope: &Value) -> Vec<Value> {
    envelope["event"]["items"].as_array().cloned().unwrap_or_default().into_iter().map(|item| item["item"].clone()).collect()
}

async fn add_project(client: &NoliClient, server: &Server, name: &str) -> Value {
    let call = json!({
        "command": {
            "command": "projects.add",
            "source": {"kind": "local_folder", "path": server.folder(name), "create": true},
            "settings": {"approval": "agent_default", "model": null, "thinking": null},
        },
        "expected": null,
    });
    parse(&client.call(SERVER.into(), call.to_string()).await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hello_call_and_stream_batches_over_core_descriptors() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(11, server.ingress(), &[SERVER]);
    let client = NoliClient::new(config(11)).unwrap();
    client.attach("js".into()).unwrap();
    client.set_servers(vec![paired(SERVER)]).await.unwrap();

    // hello/welcome over two fresh descriptors (descriptor GET, WebSocket).
    let snapshot = machines_until(&client, |s| state(s, SERVER)["state"] == "connected").await;
    let connected = state(&snapshot, SERVER);
    assert_eq!(connected["session"]["method"], "paired_key", "{connected}");
    // The current server grants every feature this library offers.
    let offered: Vec<String> = noli_wire::features::feature_names();
    assert_eq!(connected["features"], json!(offered), "{connected}");
    assert_eq!(connected["server"]["features"], json!(offered), "{connected}");
    assert!(core::dials(11) >= 2);
    assert!(number(&snapshot["revision"]) > 0);

    let info = parse(&client.call(SERVER.into(), json!({"command": {"command": "server.info"}, "expected": null}).to_string()).await.unwrap());
    assert_eq!(info["command"], "server.info");
    assert!(info["result"]["server_version"].is_string(), "{info}");

    let stream = client.open("js".into(), SERVER.into(), json!({"stream": "shell", "after": null}).to_string(), None).unwrap();
    let (applied, envelope) = batch_until(&client, "js", "0".into(), |e| e["event"]["kind"] == "items").await;
    assert_eq!(envelope["stream_id"], json!(stream), "stream ids cross as the same decimal string");
    assert_eq!(envelope["machine_id"], SERVER);
    let first = shell_items(&envelope);
    assert_eq!(first[0]["type"], "snapshot", "{envelope}");
    let start = number(&first[0]["position"]);

    // A mutation through the same client; its effect arrives on the stream.
    let added = add_project(&client, &server, "alpha").await;
    assert_eq!(added["command"], "projects.add", "{added}");
    let project_id = added["result"]["project"]["id"].as_str().unwrap().to_owned();
    let (applied, envelope) = batch_until(&client, "js", applied, |e| {
        shell_items(e).iter().any(|item| item["type"] == "project" && item["project"]["id"] == project_id.as_str())
    })
    .await;
    let position = shell_items(&envelope).iter().find(|item| item["type"] == "project").map(|item| number(&item["position"])).unwrap();
    assert!(position > start, "positions are exact decimal strings that advance");

    // Asking again with an older number returns the same unacknowledged batch.
    let previous = (applied.parse::<u64>().unwrap() - 1).to_string();
    let again = parse(&client.next_batch("js".into(), previous).await.unwrap().unwrap());
    assert_eq!(again["seq"], json!(applied));

    // Malformed input is refused before it reaches the server.
    let refused = ui_error(client.call(SERVER.into(), "{\"command\":{\"command\":\"no.such\"}}".into()).await.unwrap_err());
    assert_eq!(refused["code"], "call.invalid");
    let refused = ui_error(client.next_batch("js".into(), "1.5".into()).await.unwrap_err());
    assert_eq!(refused["code"], "batch.seq");
    let refused = ui_error(client.call("unknown".into(), json!({"command": {"command": "server.info"}, "expected": null}).to_string()).await.unwrap_err());
    assert_eq!(refused["code"], "machine.unknown");

    client.shutdown().await;
    tokio::time::timeout(WAIT, async {
        while core::live_tunnels(11) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("shutdown closes every descriptor, releasing the core's tunnels");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_stops_redialling_until_paired_again_and_streams_resume() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(12, server.ingress(), &[SERVER]);
    let client = NoliClient::new(config(12)).unwrap();
    client.attach("js".into()).unwrap();
    client.set_servers(vec![paired(SERVER)]).await.unwrap();
    machines_until(&client, |s| state(s, SERVER)["state"] == "connected").await;
    let stream = client.open("js".into(), SERVER.into(), json!({"stream": "shell", "after": null}).to_string(), None).unwrap();
    let (applied, _) = batch_until(&client, "js", "0".into(), |e| e["event"]["kind"] == "items").await;

    // The core ends the tunnel: the client reads EOF on its descriptor.
    core::revoke(12, SERVER);
    let (applied, interrupted) = batch_until(&client, "js", applied, |e| e["event"]["kind"] == "interrupted").await;
    assert_eq!(interrupted["stream_id"], json!(stream));
    // The drop itself is `connection_lost`; the redial is refused by the
    // server, which is terminal: `failed` with `mesh.denied`, not a retry.
    let snapshot = machines_until(&client, |s| state(s, SERVER)["state"] == "failed").await;
    let denied = state(&snapshot, SERVER);
    assert_eq!(denied["code"], "mesh.denied", "{denied}");
    assert!(denied["reason"].as_str().unwrap().contains("pair"), "{denied}");
    // Nothing redials by itself: not over time, and not when the host feeds
    // the same server list again (every Mesh Core status change does).
    let dials = core::dials(12);
    tokio::time::sleep(Duration::from_secs(3)).await;
    client.set_servers(vec![paired(SERVER)]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(core::dials(12), dials, "a refused phone redialled by itself");
    assert_eq!(state(&parse(&client.machines().unwrap()), SERVER)["code"], "mesh.denied");

    // Paired again: the host reconnects at once, and the durable stream
    // resumes on the same id with what changed while it was away.
    core::restore(12, SERVER);
    client.reconnect(SERVER.into()).unwrap();
    machines_until(&client, |s| state(s, SERVER)["state"] == "connected").await;
    let added = add_project(&client, &server, "beta").await;
    let project_id = added["result"]["project"]["id"].as_str().unwrap().to_owned();
    let (_, envelope) = batch_until(&client, "js", applied, |e| {
        shell_items(e).iter().any(|item| item["project"]["id"] == project_id.as_str())
    })
    .await;
    assert_eq!(envelope["stream_id"], json!(stream));

    // Revoked again, then the app's path: forget (the server leaves the
    // list) and pair again (it is listed anew), with no `reconnect`.
    core::revoke(12, SERVER);
    machines_until(&client, |s| state(s, SERVER)["code"] == "mesh.denied").await;
    client.set_servers(vec![]).await.unwrap();
    core::restore(12, SERVER);
    client.set_servers(vec![paired(SERVER)]).await.unwrap();
    machines_until(&client, |s| state(s, SERVER)["state"] == "connected").await;

    client.shutdown().await;
    server.stop().await;
}

/// The negative control for the refusal: an offline server is retried with
/// `mesh.unavailable` and reconnects by itself when it comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offline_server_is_retried_and_reconnects_by_itself() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(15, server.ingress(), &[SERVER]);
    let client = NoliClient::new(config(15)).unwrap();
    client.attach("js".into()).unwrap();
    client.set_servers(vec![paired(SERVER)]).await.unwrap();
    machines_until(&client, |s| state(s, SERVER)["state"] == "connected").await;

    core::offline(15, SERVER, true);
    let snapshot = machines_until(&client, |s| state(s, SERVER)["code"] == "mesh.unavailable").await;
    let offline = state(&snapshot, SERVER);
    assert_eq!(offline["state"], "reconnecting", "an offline server is retried: {offline}");
    assert!(offline["attempt"].is_u64(), "32-bit values stay numbers: {offline}");
    assert!(offline["retry_in_ms"].is_string(), "64-bit values cross as strings: {offline}");
    // It keeps trying: another attempt fails (after asking the core again)
    // and is scheduled for a retry.
    let (attempt, checks) = (offline["attempt"].as_u64().unwrap(), core::ready_checks(15));
    machines_until(&client, |s| {
        let next = state(s, SERVER);
        next["state"] == "reconnecting" && next["attempt"].as_u64().is_some_and(|next| next > attempt)
    })
    .await;
    assert!(core::ready_checks(15) > checks, "the supervisor stopped retrying an offline server");

    core::offline(15, SERVER, false);
    machines_until(&client, |s| state(s, SERVER)["state"] == "connected").await;

    client.shutdown().await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unpaired_and_removed_servers_fail_closed() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    let stranger = "f".repeat(64);
    core::register(13, server.ingress(), &[SERVER]);
    let client = NoliClient::new(config(13)).unwrap();
    client.attach("js".into()).unwrap();
    client.set_servers(vec![paired(SERVER), paired(&stranger)]).await.unwrap();

    // The core has no grant for `stranger`: failed, not a retry loop.
    let snapshot = machines_until(&client, |s| state(s, &stranger)["state"] == "failed" && state(s, SERVER)["state"] == "connected").await;
    assert_eq!(state(&snapshot, &stranger)["code"], "mesh.not_paired");
    let calls = (core::ready_checks(13), core::dials(13));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!((core::ready_checks(13), core::dials(13)), calls, "a missing grant is never retried by itself");

    // Removing a server ends its streams and closes its descriptors.
    let stream = client.open("js".into(), SERVER.into(), json!({"stream": "shell", "after": null}).to_string(), None).unwrap();
    let (applied, _) = batch_until(&client, "js", "0".into(), |e| e["event"]["kind"] == "items").await;
    assert!(core::live_tunnels(13) > 0);
    client.set_servers(vec![]).await.unwrap();
    let (_, ended) = batch_until(&client, "js", applied, |e| e["event"]["kind"] == "ended").await;
    assert_eq!(ended["stream_id"], json!(stream));
    assert_eq!(ended["event"]["end"]["reason"], "cancelled", "{ended}");
    assert_eq!(parse(&client.machines().unwrap())["machines"], json!([]));
    tokio::time::timeout(WAIT, async {
        while core::live_tunnels(13) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("removal closes the descriptors");

    // Closing twice, or a stream that is gone, is harmless; a bad id is not.
    client.close("js".into(), SERVER.into(), stream.clone()).unwrap();
    client.close("js".into(), SERVER.into(), stream).unwrap();
    assert_eq!(ui_error(client.close("js".into(), SERVER.into(), "-1".into()).unwrap_err())["code"], "stream.id");
    assert_eq!(
        ui_error(client.open("js".into(), SERVER.into(), json!({"stream": "shell", "after": null}).to_string(), None).unwrap_err())["code"],
        "machine.unknown"
    );

    client.shutdown().await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_during_a_dial_drops_the_late_descriptor() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(14, server.ingress(), &[SERVER]);
    core::slow(14, SERVER, Duration::from_millis(1500));
    let client = NoliClient::new(config(14)).unwrap();
    client.set_servers(vec![paired(SERVER)]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(core::dials(14), 1, "the dial is in flight");
    client.shutdown().await;
    // The blocked dial returns a descriptor after shutdown; it must be closed.
    tokio::time::sleep(Duration::from_millis(2000)).await;
    tokio::time::timeout(WAIT, async {
        while core::live_tunnels(14) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a descriptor that arrives after cancellation is closed");
    assert_eq!(core::dials(14), 1, "no dial after shutdown");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_client_per_process_and_stopped_clients_refuse_work() {
    let _turn = SERIAL.lock().await;
    assert_eq!(ui_error(NoliClient::new(config(0)).unwrap_err())["code"], "mesh.handle");
    // A core speaking another ABI is refused before anything starts.
    for other in [noli_client_mobile::mesh::ABI_VERSION - 1, noli_client_mobile::mesh::ABI_VERSION + 1] {
        core::report_abi(other);
        let refused = ui_error(NoliClient::new(config(15)).unwrap_err());
        core::report_abi(noli_client_mobile::mesh::ABI_VERSION);
        assert_eq!(refused["code"], "mesh.abi_mismatch", "{refused}");
    }
    let first = NoliClient::new(config(15)).unwrap();
    assert_eq!(ui_error(NoliClient::new(config(15)).unwrap_err())["code"], "client.already_running");
    first.attach("js".into()).unwrap();
    first.shutdown().await;
    assert_eq!(ui_error(first.set_servers(vec![paired(SERVER)]).await.unwrap_err())["code"], "client.stopped");
    assert_eq!(ui_error(first.attach("js".into()).unwrap_err())["code"], "client.stopped");
    assert_eq!(first.next_batch("js".into(), "0".into()).await.unwrap(), None);
    assert_eq!(first.next_machines("0".into()).await.unwrap(), None);
    // The slot is free again; dropping without shutdown frees it too.
    let second = NoliClient::new(config(15)).unwrap();
    drop(second);
    let third = NoliClient::new(config(15)).unwrap();
    third.shutdown().await;
}

/// A cancelled Kotlin coroutine (or Swift task) frees the call's future.
/// The wait it started must end too, not linger holding the hub and outbox.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_long_polls_release_their_waiters() {
    let _turn = SERIAL.lock().await;
    let client = NoliClient::new(config(16)).unwrap();
    client.attach("js".into()).unwrap();
    let baseline = client.hub_references();
    let revision = parse(&client.machines().unwrap())["revision"].as_str().unwrap().to_owned();
    for _ in 0..50 {
        // Nothing can arrive: no servers, no streams, no machine change.
        assert!(tokio::time::timeout(Duration::from_millis(5), client.next_batch("js".into(), "0".into())).await.is_err());
        assert!(tokio::time::timeout(Duration::from_millis(5), client.next_machines(revision.clone())).await.is_err());
    }
    tokio::time::timeout(WAIT, async {
        while client.hub_references() > baseline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} waiters still hold the hub", client.hub_references() - baseline));

    // Cancelled polls delivered nothing: the client still answers.
    client.set_servers(vec![]).await.unwrap();
    let snapshot = parse(&client.next_machines(revision).await.unwrap().unwrap());
    assert_eq!(snapshot["machines"], json!([]));
    client.shutdown().await;
}

/// What `capabilities()` reports is exactly the committed declaration the
/// contracts package ships as `CAPABILITIES`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capabilities_are_the_committed_contract() {
    let _turn = SERIAL.lock().await;
    let client = NoliClient::new(config(18)).unwrap();
    let committed = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../protocol/noli-capabilities.json")).unwrap();
    assert_eq!(parse(&client.capabilities().unwrap()), parse(&committed));
    client.shutdown().await;
}

/// The phone against a server from before negotiation: only what it granted
/// is usable, every gated family fails locally with
/// `capability/feature.unsupported`, and the server's recorded traffic shows
/// none of them was sent. The connection stays up; nothing is retried.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_server_never_receives_a_gated_command_or_stream() {
    let _turn = SERIAL.lock().await;
    let old = support::old::OldServer::start().await;
    core::register(17, old.ingress(), &[SERVER]);
    let client = NoliClient::new(config(17)).unwrap();
    client.attach("js".into()).unwrap();
    client.set_servers(vec![paired(SERVER)]).await.unwrap();
    let snapshot = machines_until(&client, |s| state(s, SERVER)["state"] == "connected").await;
    let connected = state(&snapshot, SERVER);
    assert_eq!(connected["features"], json!(["terminal.stream"]), "{connected}");
    assert_eq!(connected["server"].get("features"), Some(&json!([])), "an old descriptor advertises nothing: {connected}");

    let gated = [
        json!({"command": "tasks.dispatcher", "project_id": "p"}),
        json!({"command": "forge.resources", "thread_id": "t", "request": {"action": "resolve_review", "number": "1"}}),
        json!({"command": "forge.approvals", "subject": {"kind": "thread", "thread_id": "t"}, "request": {"op": "read", "operation_id": "o"}}),
        json!({"command": "queued.resume", "thread_id": "t"}),
        json!({"command": "inputs.answer", "thread_id": "t", "request_id": "r", "answer": {"kind": "forge_approval", "answer": {"operation_id": "o", "digest": "d", "decision": {"decision": "deny"}}}}),
        json!({"command": "preferences.get"}),
        json!({"command": "gateway", "request": {"op": "accounts.list"}}),
    ];
    for command in gated {
        let call = json!({"command": command, "expected": null}).to_string();
        let error = ui_error(client.call(SERVER.into(), call).await.unwrap_err());
        assert_eq!((error["class"].as_str(), error["code"].as_str()), (Some("capability"), Some("feature.unsupported")), "{command}: {error}");
    }
    for stream in [json!({"stream": "preferences"}), json!({"stream": "gateway"})] {
        let id = client.open("js".into(), SERVER.into(), stream.to_string(), None).unwrap();
        let (_, envelope) = batch_until(&client, "js", "0".into(), |e| e["stream_id"] == json!(id) && e["event"]["kind"] == "ended").await;
        assert_eq!(envelope["event"]["end"]["error"]["code"], "feature.unsupported", "{stream}: {envelope}");
    }
    // A baseline command still reaches the old server, after all of the above.
    let info = ui_error(client.call(SERVER.into(), json!({"command": {"command": "server.info"}, "expected": null}).to_string()).await.unwrap_err());
    assert_eq!(info["code"], "fixture.received");
    assert_eq!(old.requests(), ["server.info"], "no gated command was sent");
    assert!(old.opens().is_empty(), "no gated stream was opened");
    assert_eq!(state(&parse(&client.machines().unwrap()), SERVER)["state"], "connected");
    client.shutdown().await;
    old.stop();
}

/// noli-mobile#69: the app's automatic wakes never redial a server that
/// refused this phone; only the user's `reconnect` does. Wakes still retry a
/// machine that waits on its backoff.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wake_never_redials_a_denied_server_but_reconnect_does() {
    let _turn = SERIAL.lock().await;
    let server = Server::start().await;
    core::register(31, server.ingress(), &[SERVER]);
    let client = NoliClient::new(config(31)).unwrap();
    client.set_servers(vec![paired(SERVER)]).await.unwrap();
    machines_until(&client, |s| state(s, SERVER)["state"] == "connected").await;

    core::revoke(31, SERVER);
    machines_until(&client, |s| state(s, SERVER)["code"] == "mesh.denied").await;
    let dials = core::dials(31);
    for _ in 0..5 {
        client.wake(SERVER.into()).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(core::dials(31), dials, "a wake redialled a server that denied this phone");

    client.reconnect(SERVER.into()).unwrap();
    let deadline = tokio::time::Instant::now() + WAIT;
    while core::dials(31) == dials {
        assert!(tokio::time::Instant::now() < deadline, "reconnect never redialled");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // An offline server on its backoff is retried by a wake at once.
    core::restore(31, SERVER);
    core::offline(31, SERVER, true);
    client.reconnect(SERVER.into()).unwrap();
    machines_until(&client, |s| state(s, SERVER)["code"] == "mesh.unavailable").await;
    let checks = core::ready_checks(31);
    client.wake(SERVER.into()).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while core::ready_checks(31) == checks {
        assert!(tokio::time::Instant::now() < deadline, "a wake didn't retry a machine on its backoff");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    client.shutdown().await;
    server.stop().await;
}
