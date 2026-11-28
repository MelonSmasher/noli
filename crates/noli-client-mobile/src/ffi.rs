//! The UniFFI surface: what the generated Swift and Kotlin bindings expose,
//! and nothing else. One local Expo module (noli-mobile) wraps it.
//!
//! - Values cross as JSON text in the dialect of [`crate::js`] (64-bit
//!   integers as decimal strings), typed by
//!   `protocol/noli-mobile-client.schema.json`. Stream ids, batch sequence
//!   numbers and machine revisions are decimal strings too.
//! - Async methods run on this client's own Tokio runtime; the foreign
//!   caller's executor only awaits completion. Synchronous methods take
//!   in-memory locks only. Nothing blocks the UI or JS thread, and Mesh Core
//!   dials run on the runtime's blocking pool.
//! - Stream events reach JavaScript in bounded, acknowledged batches
//!   (`next_batch`), never per packet or token.
//! - One client per process: a second `NoliClient` fails with
//!   `client.already_running` until the first has shut down or been freed,
//!   so a screen remount or development reload can't duplicate connections.

// UniFFI's generated scaffolding (`#[uniffi::export]`) is `unsafe` FFI glue.
#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use noli_client::{Backoff, ClientCall, ClientInfo, ClientKind, ConnectOptions, DeliveryStats, Operation, StreamCheckpoint};
use noli_ui_api::{ErrorClass, StreamRequest, UiError};

use crate::hub::{Hub, PairedMachine, input_error};
use crate::js::parse_u64;
use crate::mesh;
use crate::schema::codec;

/// Set while a [`NoliClient`] is alive and not shut down.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// How this app identifies itself and which Mesh Core node it dials through.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ClientConfig {
    /// The opaque handle `noli_mesh_open` returned. The host keeps the node
    /// open for the client's lifetime.
    pub mesh_handle: u64,
    /// Shown to servers in `hello`, e.g. "Noli".
    pub client_name: String,
    pub client_version: String,
    /// This device's name, e.g. "Alex's iPhone".
    pub device: String,
}

/// One paired server from Mesh Core's trust state.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PairedServer {
    /// The server's instance id (key fingerprint); also its machine id.
    pub instance_id: String,
    pub name_override: Option<String>,
    pub hostname: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum NoliClientError {
    /// A `UiError` (`error` in the mobile schema), as dialect JSON.
    #[error("{json}")]
    Ui { json: String },
}

impl From<UiError> for NoliClientError {
    fn from(error: UiError) -> Self {
        // Encoding a `UiError` can't fail; keep the plain JSON if it ever did.
        let json = codec().to_js("error", &error).unwrap_or_else(|_| serde_json::to_string(&error).unwrap_or_default());
        Self::Ui { json }
    }
}

fn internal(code: &str, message: impl Into<String>) -> NoliClientError {
    UiError { class: ErrorClass::Internal, ..input_error(code, message) }.into()
}

fn invalid(code: &str, error: impl std::fmt::Display) -> NoliClientError {
    input_error(code, error.to_string()).into()
}

fn number(code: &str, text: &str) -> Result<u64, NoliClientError> {
    parse_u64(text).ok_or_else(|| invalid(code, format!("Expected a decimal integer, got {text:?}.")))
}

/// Noli's Rust client for one app process: paired machines, calls, streams
/// and batched delivery. Construct once; call [`NoliClient::shutdown`] before
/// releasing it to close connections gracefully.
#[derive(uniffi::Object)]
pub struct NoliClient {
    hub: Arc<Hub>,
    handle: tokio::runtime::Handle,
    runtime: Option<tokio::runtime::Runtime>,
    /// Whether this instance still holds [`RUNNING`].
    holds: AtomicBool,
}

impl std::fmt::Debug for NoliClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoliClient").field("hub", &self.hub).finish_non_exhaustive()
    }
}

/// Aborts the spawned task when the foreign caller drops the call's future
/// (a cancelled Kotlin coroutine frees it); dropping a `JoinHandle` alone
/// would detach the task and keep its state alive.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl NoliClient {
    /// Runs bounded `work` on this client's runtime and waits for it. The
    /// work completes even if the caller stops waiting, so a dropped call
    /// never leaves a server list, command or shutdown half applied.
    async fn run<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Result<T, NoliClientError> {
        self.handle.spawn(work).await.map_err(|error| internal("client.task", error.to_string()))
    }

    /// Runs a long poll that may wait indefinitely (`next_machines`,
    /// `next_batch`). Dropping the call cancels the wait: nothing was
    /// delivered, so the next poll with the same number gets the same batch.
    async fn wait<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Result<T, NoliClientError> {
        let mut task = AbortOnDrop(self.handle.spawn(work));
        (&mut task.0).await.map_err(|error| internal("client.task", error.to_string()))
    }

    /// Strong references to this client's hub: one held by the client plus
    /// one per running task that uses it. For lifetime regression tests.
    #[doc(hidden)]
    pub fn hub_references(&self) -> usize {
        Arc::strong_count(&self.hub)
    }

    /// Consumer `consumer`'s outbox: queued and unacknowledged bytes. For
    /// bounded-delivery regression tests.
    #[doc(hidden)]
    pub fn delivery_stats(&self, consumer: &str) -> Option<DeliveryStats> {
        self.hub.delivery_stats(consumer)
    }

    fn release(&self) {
        if self.holds.swap(false, Ordering::SeqCst) {
            RUNNING.store(false, Ordering::SeqCst);
        }
    }
}

/// How this app's connections behave.
fn connect_options(name: String, version: String, device: String) -> ConnectOptions {
    let mut options = ConnectOptions::new(ClientInfo {
        name,
        version,
        device,
        // This crate is only Noli Mobile: servers list this controller as
        // a controller-only phone or tablet, never as a pairable server.
        kind: Some(ClientKind::Mobile),
    });
    // The phone never trial-calls: a family the server didn't grant
    // fails locally with `feature.unsupported` (see `capabilities`).
    options.gate_features = true;
    // noli-mobile#3's supervisor: 1 s doubling to 5 minutes, jittered. A
    // machine that stays off costs a dial every few minutes, not every 8 s;
    // the app wakes waiting machines on a network change and on its return
    // to the foreground, so a machine that comes back isn't left waiting out
    // a long step.
    options.backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(5 * 60));
    options
}

#[uniffi::export]
impl NoliClient {
    /// Starts the client's runtime. Fails if the linked Mesh Core speaks
    /// another ABI, the handle is 0, or another client is running.
    #[uniffi::constructor]
    pub fn new(config: ClientConfig) -> Result<Arc<Self>, NoliClientError> {
        let linked = mesh::linked_abi_version();
        if linked != mesh::ABI_VERSION {
            return Err(invalid(
                "mesh.abi_mismatch",
                format!("Mesh Core ABI {linked} is linked; this client needs ABI {}.", mesh::ABI_VERSION),
            ));
        }
        if config.mesh_handle == 0 {
            return Err(invalid("mesh.handle", "0 is never a valid Mesh Core handle."));
        }
        if RUNNING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(invalid("client.already_running", "Another Noli client is running in this process."));
        }
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(16)
            .thread_name("noli-client")
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                RUNNING.store(false, Ordering::SeqCst);
                return Err(internal("client.runtime", error.to_string()));
            }
        };
        let options = connect_options(config.client_name, config.client_version, config.device);
        let handle = runtime.handle().clone();
        let hub = Hub::new(options, config.mesh_handle, handle.clone());
        Ok(Arc::new(Self { hub, handle, runtime: Some(runtime), holds: AtomicBool::new(true) }))
    }

    /// Replaces the set of paired servers to keep connected (from Mesh Core
    /// status after enrolment, pairing, forget or reset). Servers no longer
    /// listed disconnect and their streams end with `cancelled`.
    pub async fn set_servers(&self, servers: Vec<PairedServer>) -> Result<(), NoliClientError> {
        let hub = Arc::clone(&self.hub);
        let paired = servers
            .into_iter()
            .map(|server| PairedMachine {
                instance_id: server.instance_id,
                name_override: server.name_override,
                hostname: server.hostname,
            })
            .collect();
        self.run(async move { hub.set_machines(paired).await }).await??;
        Ok(())
    }

    /// What this library speaks (`capabilities` in the mobile schema): its
    /// wire and UI API version ranges and every feature it offers, with the
    /// commands, streams and item variants each one gates. The same content
    /// as `CAPABILITIES` in the pinned contracts package, so the app can
    /// check both came from one contract revision. A connected machine's
    /// `state.features` is what its server granted of these; a gated
    /// command or stream without its feature fails with
    /// `capability/feature.unsupported` and is never sent.
    pub fn capabilities(&self) -> Result<String, NoliClientError> {
        codec()
            .to_js("capabilities", &noli_wire::features::capabilities())
            .map_err(|error| internal("client.encode", error.to_string()))
    }

    /// The current machine snapshot (`machines` in the mobile schema).
    pub fn machines(&self) -> Result<String, NoliClientError> {
        codec().to_js("machines", &self.hub.machines()).map_err(|error| internal("client.encode", error.to_string()))
    }

    /// Waits for a snapshot newer than revision `after` ("0" for the first).
    /// `None` once the client has shut down.
    pub async fn next_machines(&self, after: String) -> Result<Option<String>, NoliClientError> {
        let after = number("machines.revision", &after)?;
        let hub = Arc::clone(&self.hub);
        let Some(snapshot) = self.wait(async move { hub.next_machines(after).await }).await? else {
            return Ok(None);
        };
        codec().to_js("machines", &snapshot).map(Some).map_err(|error| internal("client.encode", error.to_string()))
    }

    /// The user's retry of a machine: skips a backoff wait or leaves any
    /// `failed`, a revoked or denied one too.
    pub fn reconnect(&self, machine_id: String) -> Result<(), NoliClientError> {
        Ok(self.hub.reconnect(&machine_id)?)
    }

    /// An automatic wakeup for a machine (a network change, the app back in
    /// the foreground, the mesh node back online). Retries it only if it
    /// waits on its backoff or for the node (`mesh.offline`); wakes during an
    /// attempt make at most one retry after it, and only if it ends that
    /// way. A connected machine, or one in a failure only `reconnect` ends
    /// (revoked, denied, incompatible), ignores it. Call it for every
    /// machine on each trigger: the client decides.
    pub fn wake(&self, machine_id: String) -> Result<(), NoliClientError> {
        Ok(self.hub.wake(&machine_id)?)
    }

    /// Runs one command (`call` in the mobile schema) and returns its result
    /// (`result`). A mutation keeps one command id across reconnects and is
    /// resolved with `commands.status`, never blindly resent. That id lives
    /// only in this process: a mutation the app must be able to account for
    /// after it is killed goes through `admit` and `dispatch` instead.
    pub async fn call(&self, machine_id: String, call: String) -> Result<String, NoliClientError> {
        let call: ClientCall = codec().from_js("call", &call).map_err(|error| invalid("call.invalid", error))?;
        let hub = Arc::clone(&self.hub);
        let result = self.run(async move { hub.call(&machine_id, call).await }).await??;
        codec().to_js("result", &result).map_err(|error| internal("client.encode", error.to_string()))
    }

    /// Admits a mutation (`call`) on a connected machine without sending
    /// it and returns its `operation`: the command id the server will key
    /// its receipt by, the machine, the server that will run it, the command
    /// name and its target. Store it durably (with whatever the app needs to
    /// show it), then `dispatch` it. Reads fail with `operation.read`;
    /// terminal input and other ephemeral commands fail with
    /// `operation.ephemeral` and are never journaled; an unconnected machine
    /// fails with `machine.offline`.
    pub fn admit(&self, machine_id: String, call: String) -> Result<String, NoliClientError> {
        let call: ClientCall = codec().from_js("call", &call).map_err(|error| invalid("call.invalid", error))?;
        let operation = self.hub.admit(&machine_id, &call)?;
        codec().to_js("operation", &operation).map_err(|error| internal("client.encode", error.to_string()))
    }

    /// Sends an admitted `operation` with its `call`, once, and returns the
    /// `result`. A result lost with the connection is read from the
    /// server's receipt; unlike `call`, a command the server never received
    /// is not sent again by itself: the dispatch fails with
    /// `unavailable/operation.not_received` and the app settles it with
    /// `operation_status`. A pruned receipt fails with
    /// `conflict/command.result_expired`. Dispatching the same operation again, only on the user's
    /// request after an uncertain status, runs it at most once, so the app
    /// keeps the exact call with the operation: another command name or
    /// target fails with `operation.mismatch`, any other difference with the
    /// server's `command.id_reused` (nothing runs). Fails with
    /// `operation.server_changed` (nothing sent) once the machine answers as
    /// another server.
    pub async fn dispatch(&self, operation: String, call: String) -> Result<String, NoliClientError> {
        let operation: Operation =
            codec().from_js("operation", &operation).map_err(|error| invalid("operation.invalid", error))?;
        let call: ClientCall = codec().from_js("call", &call).map_err(|error| invalid("call.invalid", error))?;
        let hub = Arc::clone(&self.hub);
        let result = self.run(async move { hub.dispatch(&operation, call).await }).await??;
        codec().to_js("result", &result).map_err(|error| internal("client.encode", error.to_string()))
    }

    /// What became of a stored `operation` (`operation_status` in the
    /// mobile schema), asked of its server after a restart. It never sends
    /// the operation: `uncertain` (not received, result expired, or a
    /// different server) is for the user to resolve.
    pub async fn operation_status(&self, operation: String) -> Result<String, NoliClientError> {
        let operation: Operation =
            codec().from_js("operation", &operation).map_err(|error| invalid("operation.invalid", error))?;
        let hub = Arc::clone(&self.hub);
        let status = self.run(async move { hub.operation_status(&operation).await }).await??;
        codec().to_js("operation_status", &status).map_err(|error| internal("client.encode", error.to_string()))
    }

    /// Registers a consumer (one JS runtime). Registering again replaces its
    /// outbox and closes its streams, as after a reload.
    pub fn attach(&self, consumer: String) -> Result<(), NoliClientError> {
        Ok(self.hub.attach(&consumer)?)
    }

    /// Forgets a consumer, closing its streams.
    pub fn detach(&self, consumer: String) {
        self.hub.detach(&consumer);
    }

    /// Opens a stream (`stream` in the mobile schema) for `consumer`; returns
    /// its id, which tags its envelopes. A durable stream (shell, thread,
    /// terminal) resumes `from` a `checkpoint` the app committed, never from
    /// a bare `after` in the request (`stream.after_requires_checkpoint`);
    /// on a server other than the checkpoint's it starts over with a
    /// snapshot.
    pub fn open(
        &self,
        consumer: String,
        machine_id: String,
        request: String,
        from: Option<String>,
    ) -> Result<String, NoliClientError> {
        let request: StreamRequest =
            codec().from_js("stream", &request).map_err(|error| invalid("stream.invalid", error))?;
        let from: Option<StreamCheckpoint> = from
            .map(|from| codec().from_js("checkpoint", &from))
            .transpose()
            .map_err(|error| invalid("checkpoint.invalid", error))?;
        Ok(self.hub.open(&consumer, &machine_id, request, from)?.to_string())
    }

    /// Closes a stream. Closing an unknown or already closed stream does
    /// nothing.
    pub fn close(&self, consumer: String, machine_id: String, stream_id: String) -> Result<(), NoliClientError> {
        let stream_id = number("stream.id", &stream_id)?;
        self.hub.close(&consumer, &machine_id, stream_id);
        Ok(())
    }

    /// The batch (`batch` in the mobile schema) after `applied`, waiting for
    /// one. Asking acknowledges every batch up to `applied` ("0" for none),
    /// so ask only after the previous batch is committed: its items and, per
    /// durable stream, its last envelope's `checkpoint`, in one transaction.
    /// Asking again with the same number returns the same batch. Until a
    /// batch is acknowledged no more than about 4 MiB waits here and the
    /// stream stops granting the server credit. `None` when the consumer is
    /// unknown, detached, or the client has shut down.
    pub async fn next_batch(&self, consumer: String, applied: String) -> Result<Option<String>, NoliClientError> {
        let applied = number("batch.seq", &applied)?;
        let hub = Arc::clone(&self.hub);
        let Some(batch) = self.wait(async move { hub.next_batch(&consumer, applied).await }).await? else {
            return Ok(None);
        };
        codec().to_js("batch", &batch).map(Some).map_err(|error| internal("client.encode", error.to_string()))
    }

    /// Closes every connection and consumer. Paired servers keep running.
    /// Afterwards calls fail with `client.stopped` and a new client may start.
    pub async fn shutdown(&self) {
        let hub = Arc::clone(&self.hub);
        let _ = self.run(async move { hub.shutdown().await }).await;
        self.release();
    }
}

impl Drop for NoliClient {
    fn drop(&mut self) {
        // Without `shutdown`, cancel everything at once: connection tasks
        // drop and close their descriptors.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phone_gates_features_and_backs_off_to_five_minutes() {
        let options = connect_options("Noli".into(), "1.0".into(), "phone".into());
        assert_eq!(options.client.kind, Some(ClientKind::Mobile));
        assert!(options.gate_features);
        assert_eq!(options.backoff, Backoff::new(Duration::from_secs(1), Duration::from_secs(300)));
        // The ladder restarts only after a connection that stayed up.
        assert_eq!(options.stable_after, Duration::from_secs(30));
    }
}
