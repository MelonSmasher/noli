// Drives the generated Kotlin bindings against a real noli-server
// (tests/hosts/run.sh): hello/welcome, a call, a stream batch with its
// checkpoint, an admitted operation's status, a typed error.
import codes.noli.mobile.client.ClientConfig
import codes.noli.mobile.client.NoliClient
import codes.noli.mobile.client.NoliClientException
import codes.noli.mobile.client.PairedServer
import kotlinx.coroutines.runBlocking
import kotlin.system.exitProcess

fun check(condition: Boolean, message: () -> String) {
    if (!condition) {
        System.err.println("kotlin host: ${message()}")
        exitProcess(1)
    }
}

/** The string value of `"key":"…"` (enough for these flat checks). */
fun field(json: String, key: String): String? =
    Regex("\"" + Regex.escape(key) + "\":\"([^\"]*)\"").find(json)?.groupValues?.get(1)

fun main() = runBlocking {
    val instance = System.getenv("NOLI_TEST_INSTANCE")
    val client = NoliClient(ClientConfig(7uL, "Noli", "kotlin-host", "kotlin host"))
    try {
        NoliClient(ClientConfig(7uL, "Noli", "kotlin-host", "again"))
        check(false) { "a second client started" }
    } catch (error: NoliClientException.Ui) {
        check(field(error.json, "code") == "client.already_running") { error.json }
    }
    client.attach("js")
    client.setServers(listOf(PairedServer(instance, null, null)))

    var after = "0"
    var connected: String? = null
    repeat(200) {
        if (connected != null) return@repeat
        val snapshot = client.nextMachines(after) ?: error("client stopped")
        after = field(snapshot, "revision")!!
        if (snapshot.contains("\"state\":\"connected\"")) connected = snapshot
    }
    check(connected?.contains("\"method\":\"paired_key\"") == true) { "never connected with a paired key: $connected" }

    val info = client.call(instance, """{"command":{"command":"server.info"},"expected":null}""")
    check(field(info, "command") == "server.info") { "server.info: $info" }

    val stream = client.open("js", instance, """{"stream":"shell","after":null}""", null)
    val batch = client.nextBatch("js", "0") ?: error("no batch")
    check(field(batch, "seq") == "1") { "seq: $batch" }
    check(field(batch, "stream_id") == stream) { "stream id: $batch" }
    check(field(batch, "type") == "snapshot" && field(batch, "position") != null) { "snapshot: $batch" }
    check(field(batch, "after") == field(batch, "position") && field(batch, "server_id") != null) { "checkpoint: $batch" }

    // Admitted and recorded, never dispatched: the server has no receipt.
    val operation = client.admit(instance, """{"command":{"command":"projects.cancel_clone","project_id":"p"},"expected":null}""")
    val status = client.operationStatus(operation)
    check(field(status, "state") == "uncertain" && field(status, "kind") == "not_received") { "status: $status" }

    try {
        client.call("nope", """{"command":{"command":"server.info"},"expected":null}""")
        check(false) { "unknown machine accepted" }
    } catch (error: NoliClientException.Ui) {
        check(field(error.json, "code") == "machine.unknown") { error.json }
    }
    client.close("js", instance, stream)
    client.shutdown()
    println("kotlin host ok: paired_key session, server.info, shell snapshot at position ${field(batch, "position")} on stream $stream")
}
