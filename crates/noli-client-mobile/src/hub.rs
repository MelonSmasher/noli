//! The phone's paired machines and their supervised connections, behind one
//! API for the native module: calls and streams addressed by machine id, one
//! bounded, acknowledged outbox of stream events per consumer (see
//! [`noli_client::delivery`]), and machine status as revisioned snapshots.
//!
//! Each machine is a paired Noli server reached through Mesh Core
//! descriptors; its id is the server's instance id (its key fingerprint), so
//! cached state is keyed by identity, never by a display name. The host
//! supplies the list from the core's trust state; the hub never adds trust.
//! Connections, framing, request correlation, receipts, revisions, credit and
//! reconnects are `noli_client::ServerConnection`, exactly as on desktop.
//!
//! Recovery after the app's process dies is the app's own storage plus two
//! hooks: durable stream events carry the checkpoint to commit with them
//! (streams reopen from a committed checkpoint, never a bare position), and
//! mutations that must survive are admitted first, so the app records the
//! operation before it is sent and asks for its receipt after a restart.
//!
//! Locks here guard in-memory maps only and are never held across a dial,
//! a call, or a wait.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use noli_client::{
    ClientCall, ConnectOptions, ConnectionState, DeliveryStats, Machine, MachineView, Operation,
    OperationStatus, Outbox, ServerConnection, StreamBatch, StreamCheckpoint, StreamEnvelope,
    StreamEvent, StreamHandle, TransportSpec,
};
use noli_ui_api::{ErrorClass, Retry, StreamRequest, UiCommand, UiCommandResult, UiError};
use noli_wire::StreamEnd;
use parking_lot::Mutex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::mesh::MeshTransport;

/// A paired server the host wants connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedMachine {
    pub instance_id: String,
    pub name_override: Option<String>,
    pub hostname: Option<String>,
}

/// Every machine and its connection state, at `revision`. Revisions only
/// grow while a client runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MachinesSnapshot {
    pub revision: u64,
    pub machines: Vec<MachineView>,
}

struct Live {
    machine: Machine,
    conn: Arc<ServerConnection>,
    watcher: tokio::task::JoinHandle<()>,
}

struct OpenStream {
    machine_id: String,
    consumer: String,
    pump: tokio::task::JoinHandle<()>,
    close: Arc<dyn Fn() + Send + Sync>,
}

pub(crate) fn input_error(code: &str, message: impl Into<String>) -> UiError {
    UiError {
        class: ErrorClass::Input,
        code: code.into(),
        message: message.into(),
        correlation_id: uuid::Uuid::now_v7().to_string(),
        retry: Retry::Never,
    }
}

/// Forge sign-in needs the desktop's native callback flow.
fn refuse_forge_login(command: &UiCommand) -> Result<(), UiError> {
    if matches!(command, UiCommand::ForgeLogin { .. }) {
        return Err(input_error("forge.login.unsupported", "Sign in to forges from Noli on a computer."));
    }
    Ok(())
}

pub struct Hub {
    options: ConnectOptions,
    mesh_handle: u64,
    runtime: tokio::runtime::Handle,
    stopped: AtomicBool,
    /// Serializes [`Hub::set_machines`] so two server lists never interleave.
    reconcile: tokio::sync::Mutex<()>,
    live: Mutex<BTreeMap<String, Live>>,
    streams: Mutex<HashMap<u64, OpenStream>>,
    consumers: Mutex<HashMap<String, Arc<Outbox>>>,
    next_stream: AtomicU64,
    revision: watch::Sender<u64>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("machines", &self.live.lock().len())
            .field("streams", &self.streams.lock().len())
            .finish_non_exhaustive()
    }
}

impl Hub {
    /// Starts empty. Tasks run on `runtime`.
    pub fn new(options: ConnectOptions, mesh_handle: u64, runtime: tokio::runtime::Handle) -> Arc<Self> {
        Arc::new(Self {
            options,
            mesh_handle,
            runtime,
            stopped: AtomicBool::new(false),
            reconcile: tokio::sync::Mutex::new(()),
            live: Mutex::new(BTreeMap::new()),
            streams: Mutex::new(HashMap::new()),
            consumers: Mutex::new(HashMap::new()),
            next_stream: AtomicU64::new(1),
            revision: watch::channel(0).0,
        })
    }

    fn ensure_running(&self) -> Result<(), UiError> {
        if self.stopped.load(Ordering::SeqCst) {
            Err(input_error("client.stopped", "This client has shut down."))
        } else {
            Ok(())
        }
    }

    fn bump(&self) {
        self.revision.send_modify(|revision| *revision += 1);
    }

    /// Makes the connected set exactly `paired`: new servers start
    /// connecting, servers no longer listed are disconnected and their
    /// streams end with `cancelled`, and a changed name is shown without
    /// reconnecting. An id listed twice keeps its first entry.
    pub async fn set_machines(self: &Arc<Self>, paired: Vec<PairedMachine>) -> Result<(), UiError> {
        self.ensure_running()?;
        let _reconcile = self.reconcile.lock().await;
        let mut wanted: BTreeMap<String, Machine> = BTreeMap::new();
        for server in paired {
            if server.instance_id.is_empty() {
                return Err(input_error("machine.invalid", "A paired server needs its instance id."));
            }
            let mut machine = Machine {
                id: server.instance_id.clone(),
                label: String::new(),
                name_override: server.name_override,
                hostname: server.hostname,
                transport: TransportSpec::Mesh { instance_id: server.instance_id },
            };
            machine.resolve_label();
            wanted.entry(machine.id.clone()).or_insert(machine);
        }
        let removed: Vec<String> = {
            let mut live = self.live.lock();
            for (id, machine) in &wanted {
                if let Some(existing) = live.get_mut(id) {
                    existing.machine = machine.clone();
                }
            }
            live.keys().filter(|id| !wanted.contains_key(*id)).cloned().collect()
        };
        for id in &removed {
            self.disconnect(id).await;
        }
        {
            let mut live = self.live.lock();
            // Checked under `live`: `shutdown` marks stopped before it takes
            // this lock to collect connections, so none is added after.
            self.ensure_running()?;
            for (id, machine) in wanted {
                live.entry(id).or_insert_with(|| self.connect(machine));
            }
        }
        self.bump();
        Ok(())
    }

    fn connect(self: &Arc<Self>, machine: Machine) -> Live {
        let _runtime = self.runtime.enter();
        // A mobile machine's id is its server's instance id.
        let transport = Arc::new(MeshTransport::new(self.mesh_handle, machine.id.clone()));
        let conn = Arc::new(ServerConnection::start(machine.clone(), transport, self.options.clone()));
        let mut rx = conn.watch();
        let weak = Arc::downgrade(self);
        let watcher = tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                let Some(hub) = weak.upgrade() else { return };
                hub.bump();
            }
        });
        Live { machine, conn, watcher }
    }

    async fn disconnect(&self, id: &str) {
        // Remove eligibility before draining streams: `open` holds this lock
        // through stream insertion.
        let live = self.live.lock().remove(id);
        self.end_machine_streams(id);
        if let Some(live) = live {
            live.watcher.abort();
            live.conn.shutdown().await;
        }
    }

    fn end_machine_streams(&self, id: &str) {
        let ended: Vec<(u64, OpenStream)> = {
            let mut streams = self.streams.lock();
            let keys: Vec<u64> = streams.iter().filter(|(_, stream)| stream.machine_id == id).map(|(key, _)| *key).collect();
            keys.into_iter().filter_map(|key| streams.remove(&key).map(|stream| (key, stream))).collect()
        };
        for (stream_id, stream) in ended {
            (stream.close)();
            stream.pump.abort();
            let outbox = self.consumers.lock().get(&stream.consumer).cloned();
            if let Some(outbox) = outbox {
                outbox.push(StreamEnvelope {
                    machine_id: id.into(),
                    stream_id,
                    event: StreamEvent::Ended { end: StreamEnd::Cancelled },
                    checkpoint: None,
                });
            }
        }
    }

    /// Every machine with its connection state, in instance-id order.
    pub fn machines(&self) -> MachinesSnapshot {
        // Read the revision first: a change racing this read then shows up
        // as a newer revision to `next_machines`.
        let revision = *self.revision.borrow();
        let machines = self
            .live
            .lock()
            .values()
            .map(|live| {
                let state = live.conn.state();
                let mut machine = live.machine.clone();
                if let ConnectionState::Connected { server, .. } = &state
                    && !server.hostname.is_empty()
                {
                    machine.hostname = Some(server.hostname.clone());
                    machine.resolve_label();
                }
                MachineView { machine, state }
            })
            .collect();
        MachinesSnapshot { revision, machines }
    }

    /// Waits for a revision newer than `after`, then returns the snapshot.
    /// `None` once the client has shut down.
    pub async fn next_machines(&self, after: u64) -> Option<MachinesSnapshot> {
        let mut rx = self.revision.subscribe();
        loop {
            if self.stopped.load(Ordering::SeqCst) {
                return None;
            }
            if *rx.borrow_and_update() > after {
                return Some(self.machines());
            }
            if rx.changed().await.is_err() {
                return None;
            }
        }
    }

    fn connection(&self, id: &str) -> Result<Arc<ServerConnection>, UiError> {
        self.live
            .lock()
            .get(id)
            .map(|live| Arc::clone(&live.conn))
            .ok_or_else(|| input_error("machine.unknown", format!("No machine {id}.")))
    }

    /// The user's retry: skips a backoff wait or leaves any `failed`.
    pub fn reconnect(&self, id: &str) -> Result<(), UiError> {
        self.ensure_running()?;
        self.connection(id)?.reconnect();
        Ok(())
    }

    /// An automatic wakeup (`ServerConnection::wake`): retries the machine
    /// only if it waits for one, coalescing wakes during an attempt; never
    /// redials a failure only the user's `reconnect` ends.
    pub fn wake(&self, id: &str) -> Result<(), UiError> {
        self.ensure_running()?;
        self.connection(id)?.wake();
        Ok(())
    }

    /// Runs one command on a machine, with the same mutation identity,
    /// receipt recovery and revision checks as desktop. The command id of a
    /// mutation lives only in this process; use [`Hub::admit`] and
    /// [`Hub::dispatch`] for one the app must recover after a restart.
    pub async fn call(&self, machine_id: &str, call: ClientCall) -> Result<UiCommandResult, UiError> {
        self.ensure_running()?;
        refuse_forge_login(&call.command)?;
        let conn = self.connection(machine_id)?;
        conn.call(call.command, call.expected).await
    }

    /// Admits a mutation on a connected machine without sending it: the
    /// app stores the operation durably, then dispatches it.
    pub fn admit(&self, machine_id: &str, call: &ClientCall) -> Result<Operation, UiError> {
        self.ensure_running()?;
        refuse_forge_login(&call.command)?;
        self.connection(machine_id)?.admit(&call.command)
    }

    /// Sends an admitted operation (again, after an uncertain status and
    /// the user's explicit retry): its command id runs at most once.
    pub async fn dispatch(&self, operation: &Operation, call: ClientCall) -> Result<UiCommandResult, UiError> {
        self.ensure_running()?;
        refuse_forge_login(&call.command)?;
        let conn = self.connection(&operation.machine_id)?;
        conn.dispatch(operation, call.command, call.expected).await
    }

    /// What became of an operation, from its server's receipt; never sends
    /// it.
    pub async fn operation_status(&self, operation: &Operation) -> Result<OperationStatus, UiError> {
        self.ensure_running()?;
        let conn = self.connection(&operation.machine_id)?;
        conn.operation_status(operation).await
    }

    /// Registers consumer `label` (a JS runtime) with an empty outbox. A
    /// consumer that registers again (a reload) replaces its previous outbox:
    /// the old one's streams close and their undelivered events are freed.
    pub fn attach(&self, label: &str) -> Result<(), UiError> {
        let previous = {
            let mut consumers = self.consumers.lock();
            // shutdown marks stopped under this lock before draining consumers.
            self.ensure_running()?;
            consumers.insert(label.to_owned(), Arc::new(Outbox::default()))
        };
        if let Some(previous) = previous {
            previous.close();
            self.close_consumer_streams(label);
        }
        Ok(())
    }

    /// Forgets consumer `label`: its streams close and its undelivered
    /// events are freed.
    pub fn detach(&self, label: &str) {
        if let Some(outbox) = self.consumers.lock().remove(label) {
            outbox.close();
        }
        self.close_consumer_streams(label);
    }

    /// The batch after `applied` for consumer `label`, waiting for one.
    /// Asking acknowledges every batch up to `applied`; asking again with the
    /// same number after a lost response returns the same batch. `None` when
    /// the consumer is unknown, detached, or shut down.
    pub async fn next_batch(&self, label: &str, applied: u64) -> Option<StreamBatch> {
        let outbox = self.consumers.lock().get(label).cloned()?;
        outbox.next(applied).await
    }

    /// Consumer `label`'s outbox: what waits for it and what it hasn't
    /// acknowledged.
    pub fn delivery_stats(&self, label: &str) -> Option<DeliveryStats> {
        self.consumers.lock().get(label).map(|outbox| outbox.stats())
    }

    fn close_consumer_streams(&self, label: &str) {
        let closed: Vec<OpenStream> = {
            let mut streams = self.streams.lock();
            let keys: Vec<u64> = streams.iter().filter(|(_, stream)| stream.consumer == label).map(|(key, _)| *key).collect();
            keys.iter().filter_map(|key| streams.remove(key)).collect()
        };
        for stream in closed {
            (stream.close)();
            stream.pump.abort();
        }
    }

    /// Opens a stream on a machine for `consumer`; its events arrive in that
    /// consumer's batches tagged with the returned id until [`Hub::close`],
    /// [`Hub::detach`], or the machine leaves the paired set. A durable
    /// stream resumes only `from` a checkpoint the app committed, which names
    /// the server its position belongs to; a bare position in the request
    /// (`after`) is refused, since nothing says whose it is.
    pub fn open(
        self: &Arc<Self>,
        consumer: &str,
        machine_id: &str,
        request: StreamRequest,
        from: Option<StreamCheckpoint>,
    ) -> Result<u64, UiError> {
        self.ensure_running()?;
        if matches!(
            &request,
            StreamRequest::Shell { after: Some(_) }
                | StreamRequest::Thread { after: Some(_), .. }
                | StreamRequest::Terminal { after: Some(_), .. }
        ) {
            return Err(input_error(
                "stream.after_requires_checkpoint",
                "Resume a stream from the checkpoint its position came from (`from`), not a bare `after`.",
            ));
        }
        let outbox = self
            .consumers
            .lock()
            .get(consumer)
            .cloned()
            .ok_or_else(|| input_error("stream.consumer", "Attach this consumer before opening streams."))?;
        let live = self.live.lock();
        let connection = live
            .get(machine_id)
            .ok_or_else(|| input_error("machine.unknown", format!("No machine {machine_id}.")))?;
        let handle = match from {
            Some(from) => connection.conn.open_at(request, from)?,
            None => connection.conn.open(request),
        };
        let stream_id = self.next_stream.fetch_add(1, Ordering::Relaxed);
        self.pump(stream_id, consumer, outbox, machine_id, handle);
        Ok(stream_id)
    }

    /// Moves the stream's events into the consumer's outbox: it reads only
    /// while there is room and admits each event once it fits, so an
    /// unacknowledged consumer stops reading and credit and the server's
    /// buffer hold the backlog, not this process.
    fn pump(self: &Arc<Self>, stream_id: u64, consumer: &str, outbox: Arc<Outbox>, machine_id: &str, handle: StreamHandle) {
        let _runtime = self.runtime.enter();
        let handle = Arc::new(handle);
        let weak = Arc::downgrade(self);
        let id = machine_id.to_owned();
        let reader = Arc::clone(&handle);
        let mut streams = self.streams.lock();
        let pump = tokio::spawn(async move {
            while outbox.reserve().await {
                let Some((event, checkpoint)) = reader.next_checkpointed().await else { break };
                let ended = matches!(event, StreamEvent::Ended { .. });
                let admitted = outbox.admit(StreamEnvelope { machine_id: id.clone(), stream_id, event, checkpoint }).await;
                if ended || !admitted {
                    break;
                }
            }
            if let Some(hub) = weak.upgrade() {
                hub.streams.lock().remove(&stream_id);
            }
            reader.close();
        });
        streams.insert(
            stream_id,
            OpenStream {
                machine_id: machine_id.into(),
                consumer: consumer.into(),
                pump,
                close: Arc::new(move || handle.close()),
            },
        );
    }

    /// Closes one stream. Unknown, foreign or already closed streams are
    /// ignored, so closing twice is harmless.
    pub fn close(&self, consumer: &str, machine_id: &str, stream_id: u64) {
        let stream = {
            let mut streams = self.streams.lock();
            match streams.get(&stream_id) {
                Some(stream) if stream.machine_id == machine_id && stream.consumer == consumer => streams.remove(&stream_id),
                _ => None,
            }
        };
        if let Some(stream) = stream {
            (stream.close)();
            stream.pump.abort();
        }
    }

    /// Ends every connection and consumer. Paired servers keep running.
    pub async fn shutdown(&self) {
        {
            let _consumers = self.consumers.lock();
            self.stopped.store(true, Ordering::SeqCst);
        }
        let ids: Vec<String> = self.live.lock().keys().cloned().collect();
        for id in ids {
            self.disconnect(&id).await;
        }
        for (_, outbox) in self.consumers.lock().drain() {
            outbox.close();
        }
        // Wake `next_machines` waiters so they see the stop.
        self.bump();
    }
}
