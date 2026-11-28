// Drives the generated Swift bindings against a real noli-server
// (tests/hosts/run.sh): hello/welcome, a call, a stream batch with its
// checkpoint, an admitted operation's status, a typed error.
import Foundation

func object(_ text: String) -> [String: Any] {
    (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any] ?? [:]
}

func check(_ condition: Bool, _ message: @autoclosure () -> String) {
    if !condition {
        FileHandle.standardError.write(Data("swift host: \(message())\n".utf8))
        exit(1)
    }
}

let instance = ProcessInfo.processInfo.environment["NOLI_TEST_INSTANCE"]!

func run() async throws {
    let client = try NoliClient(config: ClientConfig(meshHandle: 7, clientName: "Noli", clientVersion: "swift-host", device: "swift host"))
    do {
        _ = try NoliClient(config: ClientConfig(meshHandle: 7, clientName: "Noli", clientVersion: "swift-host", device: "again"))
        check(false, "a second client started")
    } catch NoliClientError.Ui(let json) {
        check(object(json)["code"] as? String == "client.already_running", json)
    }
    try client.attach(consumer: "js")
    try await client.setServers(servers: [PairedServer(instanceId: instance, nameOverride: nil, hostname: nil)])

    var after = "0"
    var session: [String: Any] = [:]
    for _ in 0..<200 {
        guard let text = try await client.nextMachines(after: after) else { check(false, "client stopped"); return }
        let snapshot = object(text)
        after = snapshot["revision"] as! String
        let state = ((snapshot["machines"] as! [[String: Any]]).first?["state"] as? [String: Any]) ?? [:]
        if state["state"] as? String == "connected" { session = state["session"] as! [String: Any]; break }
    }
    check(session["method"] as? String == "paired_key", "never connected with a paired key: \(session)")

    let info = object(try await client.call(machineId: instance, call: #"{"command":{"command":"server.info"},"expected":null}"#))
    check(info["command"] as? String == "server.info", "server.info: \(info)")

    let stream = try client.open(consumer: "js", machineId: instance, request: #"{"stream":"shell","after":null}"#, from: nil)
    guard let text = try await client.nextBatch(consumer: "js", applied: "0") else { check(false, "no batch"); return }
    let batch = object(text)
    let envelope = (batch["envelopes"] as! [[String: Any]])[0]
    check(batch["seq"] as? String == "1", "seq: \(text)")
    check(envelope["stream_id"] as? String == stream, "stream id: \(text)")
    let item = (((envelope["event"] as! [String: Any])["items"] as! [[String: Any]])[0]["item"]) as! [String: Any]
    check(item["type"] as? String == "snapshot" && item["position"] is String, "snapshot: \(item)")
    let checkpoint = envelope["checkpoint"] as? [String: Any] ?? [:]
    check(checkpoint["after"] as? String == item["position"] as? String && checkpoint["server_id"] is String, "checkpoint: \(text)")

    // Admitted and recorded, never dispatched: the server has no receipt.
    let operation = try client.admit(machineId: instance, call: #"{"command":{"command":"projects.cancel_clone","project_id":"p"},"expected":null}"#)
    let status = object(try await client.operationStatus(operation: operation))
    check(status["state"] as? String == "uncertain" && (status["reason"] as? [String: Any])?["kind"] as? String == "not_received", "status: \(status)")

    do {
        _ = try await client.call(machineId: "nope", call: #"{"command":{"command":"server.info"},"expected":null}"#)
        check(false, "unknown machine accepted")
    } catch NoliClientError.Ui(let json) {
        check(object(json)["code"] as? String == "machine.unknown", json)
    }
    try client.close(consumer: "js", machineId: instance, streamId: stream)
    await client.shutdown()
    print("swift host ok: paired_key session, server.info, shell snapshot at position \(item["position"]!) on stream \(stream)")
}

let done = DispatchSemaphore(value: 0)
Task {
    do { try await run() } catch { check(false, "\(error)") }
    done.signal()
}
done.wait()
