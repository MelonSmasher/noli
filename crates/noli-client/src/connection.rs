// Ported from T3 Code (MIT, Copyright (c) 2026 T3 Tools Inc.): packages/client-runtime/src/connection/supervisor.ts

//! One machine's supervised connection to its server.
//!
//! Supervisor modelled on T3 Code's connection supervisor (MIT, Copyright
//! (c) 2026 T3 Tools Inc.): connect, run, and on failure retry with jittered
//! exponential backoff ([`Backoff`]: 1, 2, 4, 8 … s ceilings up to
//! [`ConnectOptions::backoff`]'s cap, each delay between half the ceiling and
//! the ceiling). The ladder restarts only after a connection that stayed up
//! 30 s, or when a wait is skipped: by [`ServerConnection::reconnect`] (the
//! user's retry) or [`ServerConnection::wake`] (automatic triggers, which
//! the supervisor coalesces). Each [`ConnectError`] says what may end it
//! ([`ConnectRetry`]): the ladder; only this device changing (mobile's
//! stopped mesh node), a `Failed` wait with no timer that a wake or a
//! reconnect ends; or nothing but the user (credentials, host key, an
//! incompatible server, a revoked or denied session), a `Failed` wait only
//! `reconnect` ends.
//!
//! Across reconnects:
//! - Streams reopen by themselves. Durable ones resume after the last
//!   position of the last fully received frame, so nothing is missed or
//!   applied twice; latest-state ones restart from current state. Positions
//!   belong to the server that issued them: a stream whose position came
//!   from another server starts over with a snapshot.
//! - A mutation keeps its [`CommandId`]. If the connection drops before its
//!   result, the client asks `commands.status` on the next connection and
//!   resends only if the server never received it.
//!
//! Across process death (a consumer that persists, like the mobile app):
//! - Each durable `items` event carries its [`StreamCheckpoint`]; the
//!   consumer commits it with the items and reopens from it
//!   ([`ServerConnection::open_at`]).
//! - A mutation is admitted first ([`ServerConnection::admit`]): the
//!   consumer stores the [`Operation`] durably, then dispatches it once
//!   ([`ServerConnection::dispatch`] reads a lost result's receipt but never
//!   resends one the server didn't receive). After a restart it asks
//!   [`ServerConnection::operation_status`]; an unknown or expired receipt
//!   stays explicitly uncertain until the user retries.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use noli_ui_api::{
    CommandId, CommandRequest, CommandStatus, Cursor, Effect, ErrorClass, Retry, StreamRequest,
    UiCommand, UiCommandResult, UiError,
};
use noli_wire::features::{command_feature, stream_feature};
use noli_wire::{
    ClientInfo, ClientMessage, CloseReason, Feature, Outcome, RequestId, ServerMessage, StreamEnd,
};
use parking_lot::Mutex;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::backoff::Backoff;
use crate::credentials::{CredentialProvider, NoCredentials};
use crate::machine::Machine;
use crate::protocol::{self, Socket, Welcome};
use crate::state::{
    ConnectStage, ConnectionState, Operation, OperationStatus, StreamCheckpoint, StreamEvent,
    Uncertainty,
};
use crate::streams::{self, Mark, StreamQueue};
use crate::transport::{ConnectError, ConnectRetry, Transport};

/// How a connection behaves. [`ConnectOptions::new`] has the defaults.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub client: ClientInfo,
    pub credentials: Arc<dyn CredentialProvider>,
    /// Delays before retries after a failure that may pass. The default
    /// caps at 8 s: desktop has no network-change or foreground wakeup, so a
    /// longer cap would leave a returning machine unseen for minutes. Mobile
    /// caps at 5 minutes and wakes waiting machines on those signals.
    pub backoff: Backoff,
    /// A connection that stayed up this long restarts the backoff ladder.
    pub stable_after: Duration,
    /// How long a call waits for a connecting machine before failing.
    pub call_wait: Duration,
    /// How long the descriptor and handshake may take.
    pub handshake_timeout: Duration,
    /// `items` frames a stream may have in flight or waiting for its
    /// consumer.
    pub stream_window: u32,
    /// How often `commands.status` is asked while a mutation still runs.
    pub status_poll: Duration,
    /// Refuse, without sending, every command and stream whose feature
    /// (`noli_wire::features`) the server didn't grant: the caller gets a
    /// `capability/feature.unsupported` error or a failed stream. Mobile sets
    /// it, so it never trial-calls a family an older server lacks (an
    /// unknown command closes the whole connection). Off by default: desktop
    /// and server-to-server peers are exempt and need a server from the
    /// same Noli release or newer for the gated families. `terminal.stream` is gated
    /// either way.
    pub gate_features: bool,
}

impl ConnectOptions {
    pub fn new(client: ClientInfo) -> Self {
        Self {
            client,
            credentials: Arc::new(NoCredentials),
            backoff: Backoff::new(Duration::from_secs(1), Duration::from_secs(8)),
            stable_after: Duration::from_secs(30),
            call_wait: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(15),
            stream_window: 16,
            status_poll: Duration::from_millis(500),
            gate_features: false,
        }
    }
}

/// A supervised connection to one machine's server. Dropping it stops the
/// supervisor and any helper process; the server keeps running.
#[derive(Debug)]
pub struct ServerConnection {
    shared: Arc<Shared>,
    supervisor: tokio::task::JoinHandle<()>,
}

#[derive(Debug)]
struct Shared {
    machine: Machine,
    transport: Arc<dyn Transport>,
    opts: ConnectOptions,
    state: watch::Sender<ConnectionState>,
    session: Mutex<Option<mpsc::UnboundedSender<Out>>>,
    streams: Mutex<HashMap<u64, StreamEntry>>,
    next_stream: AtomicU64,
    /// Explicit retries ([`ServerConnection::reconnect`]) and shutdown.
    reconnect: Notify,
    /// Where the supervisor is, for [`ServerConnection::wake`].
    wakes: Mutex<Wakes>,
    /// Ends a wait for a wake. Only `notify_waiters`, never a stored permit:
    /// a wake that finds no wait leaves nothing behind.
    woken: Notify,
    stopped: AtomicBool,
    shutdown: tokio_util::sync::CancellationToken,
    /// The server this client last talked to; positions and receipts
    /// belong to it. Set before its session is installed, so read under the
    /// `session` lock it names the server behind the current session.
    server_id: Mutex<Option<Arc<str>>>,
}

#[derive(Debug)]
struct StreamEntry {
    request: StreamRequest,
    durable: bool,
    cursor: Option<Cursor>,
    /// The server `cursor` belongs to; `None` until the first connection
    /// for a stream opened before any.
    namespace: Option<Arc<str>>,
    queue: Arc<StreamQueue>,
}

/// From callers to the running session.
#[derive(Debug)]
enum Out {
    Request {
        // Boxed: requests dwarf the other messages on this channel.
        request: Box<CommandRequest>,
        reply: oneshot::Sender<Outcome>,
        cancel_key: Option<u64>,
    },
    Open(u64),
    Close(u64),
    CancelRequest(u64),
    Credit(u64),
}

/// The connection dropped before the result arrived.
struct Dropped;

/// What a mutation whose result was lost does when its server never
/// received it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resend {
    /// `call`: send it again (same command id) on the next connection.
    IfNotReceived,
    /// `dispatch` of a journaled operation: never; the caller settles it.
    Never,
}

/// Observes one existing RPC session. It never asks the supervisor to reconnect
/// or resolve a receipt, and retaining it cannot keep the receiver alive.
#[derive(Clone)]
pub struct PinnedConnection {
    link: mpsc::UnboundedSender<Out>,
    shared: std::sync::Weak<Shared>,
}
impl std::fmt::Debug for PinnedConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("PinnedConnection") }
}
impl PinnedConnection {
    /// Completes when this exact session ends, never a replacement session.
    pub async fn closed(&self) { self.link.closed().await; }

    /// Sends once on this pinned session. Dropping the call cancels only its
    /// exact request; session loss never reconnects, replays or resolves a receipt.
    pub async fn call_connected(&self, command: UiCommand, expected: Option<Cursor>) -> Result<UiCommandResult, UiError> {
        // A short weak upgrade reuses the connection's cancellation-key counter
        // without allocating a counter per pin or retaining the receiver owner.
        let key = self.shared.upgrade().ok_or_else(|| client_error(
            ErrorClass::Unavailable, "peer.outcome_unknown", "The pinned peer connection ended.",
        ))?.next_stream.fetch_add(1, Ordering::Relaxed);
        let request = CommandRequest {
            command_id: (command.meta().effect == Effect::Mutate)
                .then(|| CommandId(uuid::Uuid::now_v7().to_string())),
            expected, command,
        };
        let outcome = send_connected_request(&self.link, request, key).await.map_err(|_| client_error(
            ErrorClass::Unavailable, "peer.outcome_unknown",
            "The peer connection ended before acknowledgement. The request was not replayed.",
        ))?;
        into_result(outcome)
    }
}
// Desktop forge sign-in also observes this same pinned session directly.
#[cfg(feature = "desktop")]
impl PinnedConnection {
    pub(crate) async fn forge_login(&self, request: noli_ui_api::ForgeLoginRequest) -> Result<noli_ui_api::ForgeLoginResponse, UiError> {
        let request = CommandRequest { command_id: None, expected: None, command: UiCommand::ForgeLogin { request } };
        let outcome = send_request(&self.link, request).await.map_err(|_| client_error(
            ErrorClass::Unavailable, "forge.login.connection_lost",
            "The controlling connection ended. Sign-in was not replayed; reload accounts before starting again.",
        ))?;
        match into_result(outcome)? {
            UiCommandResult::ForgeLogin(response) => Ok(response),
            _ => Err(client_error(ErrorClass::Internal, "forge.login.result", "Unexpected sign-in response.")),
        }
    }
}

impl ServerConnection {
    /// Starts connecting at once.
    pub fn start(machine: Machine, transport: Arc<dyn Transport>, opts: ConnectOptions) -> Self {
        let (state, _) = watch::channel(ConnectionState::Connecting {
            attempt: 1,
            stage: ConnectStage::Handshake,
        });
        let shared = Arc::new(Shared {
            machine,
            transport,
            opts,
            state,
            session: Mutex::new(None),
            streams: Mutex::new(HashMap::new()),
            next_stream: AtomicU64::new(1),
            reconnect: Notify::new(),
            wakes: Mutex::new(Wakes::default()),
            woken: Notify::new(),
            stopped: AtomicBool::new(false),
            shutdown: tokio_util::sync::CancellationToken::new(),
            server_id: Mutex::new(None),
        });
        let supervisor = tokio::spawn(supervise(Arc::clone(&shared)));
        Self { shared, supervisor }
    }

    pub fn machine(&self) -> &Machine {
        &self.shared.machine
    }

    pub fn state(&self) -> ConnectionState {
        self.shared.state.borrow().clone()
    }

    /// Changes to [`Self::state`].
    pub fn watch(&self) -> watch::Receiver<ConnectionState> {
        self.shared.state.subscribe()
    }

    /// Pin the current sender under the same lock that installs/removes it.
    /// An offline machine is not connected on behalf of the caller.
    pub fn pin_commands(&self) -> Result<PinnedConnection, UiError> {
        let session = self.shared.session.lock();
        if !self.shared.stopped.load(Ordering::SeqCst)
            && matches!(&*self.shared.state.borrow(), ConnectionState::Connected { .. })
            && let Some(link) = session.as_ref().filter(|link| !link.is_closed())
        {
            return Ok(PinnedConnection { link: link.clone(), shared: Arc::downgrade(&self.shared) });
        }
        Err(client_error(ErrorClass::Unavailable, "forge.login.connection_required", "Connect to the selected machine before signing in."))
    }

    /// Sends once on the currently connected session. This never waits for a
    /// connection, replays a request, or resolves a receipt after transport loss.
    /// Callers of mutations must reconcile their durable operation identity.
    pub async fn call_connected(
        &self,
        command: UiCommand,
        expected: Option<Cursor>,
    ) -> Result<UiCommandResult, UiError> {
        let pinned = self.pin_commands().map_err(|_| client_error(
            ErrorClass::Unavailable, "peer.connection_required",
            "The paired machine has no connected session.",
        ))?;
        pinned.call_connected(command, expected).await
    }

    /// The user's retry: skips a backoff wait, restarting the ladder at its
    /// first step, or leaves `Failed`, whatever the failure (a revoked or
    /// denied session too). Asked during an attempt or a session, it applies
    /// to the next wait.
    pub fn reconnect(&self) {
        self.shared.reconnect.notify_one();
    }

    /// An automatic wakeup (on mobile: a network change, the app returning to
    /// the foreground, the mesh node coming back online). It retries only a
    /// machine waiting for one: on its backoff (restarting the ladder), or
    /// in a failure only this device can end ([`ConnectRetry::Wake`]). Any
    /// number of wakes during an attempt make at most one retry, as soon as
    /// that attempt ends, and only if it ends that way too; an attempt that
    /// ends in a failure retrying can't fix (revoked, denied, incompatible)
    /// drops it. A connected machine, or one stopped in such a failure,
    /// ignores it: only [`Self::reconnect`] retries those.
    pub fn wake(&self) {
        let mut wakes = self.shared.wakes.lock();
        match wakes.phase {
            Phase::Waiting => self.shared.woken.notify_waiters(),
            Phase::Attempting => wakes.on_settle = true,
            Phase::Connected | Phase::Stopped => {}
        }
    }

    /// Stops the supervisor and transport-owned resources, including an
    /// app-owned local server. Independent servers keep running.
    pub async fn shutdown(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.shutdown.cancel();
        self.shared.session.lock().take();
        self.shared.reconnect.notify_one();
        for entry in self.shared.streams.lock().drain() {
            entry.1.queue.close();
        }
        self.shared.transport.shutdown().await;
    }

    /// Runs one command, waiting for the machine to connect if it's
    /// connecting. A mutation gets a [`CommandId`] here, once: if the
    /// connection drops before its result, it is resolved with
    /// `commands.status` and resent only if the server never received it.
    /// The id lives only in this process; a mutation that must survive the
    /// process goes through [`Self::admit`] and [`Self::dispatch`].
    pub async fn call(
        &self,
        command: UiCommand,
        expected: Option<Cursor>,
    ) -> Result<UiCommandResult, UiError> {
        let mutate = command.meta().effect == Effect::Mutate;
        let request = CommandRequest {
            command_id: mutate.then(|| CommandId(uuid::Uuid::now_v7().to_string())),
            expected,
            command,
        };
        self.send_call(request, None, Resend::IfNotReceived).await
    }

    /// Admits a mutation for dispatch without sending anything: allocates
    /// its command id and names the connected server that will run it. The
    /// caller stores the returned [`Operation`] durably, then calls
    /// [`Self::dispatch`]. Needs a live connection (an operation is never
    /// queued for an offline machine). Reads and refreshes are refused
    /// (`input/operation.read`: repeating them is safe), and so are ephemeral
    /// commands (`input/operation.ephemeral`): terminal input never enters
    /// an operation journal or a retry queue.
    pub fn admit(&self, command: &UiCommand) -> Result<Operation, UiError> {
        let meta = command.meta();
        match meta.effect {
            Effect::Mutate => {}
            Effect::Ephemeral => {
                return Err(client_error(
                    ErrorClass::Input,
                    "operation.ephemeral",
                    format!("{} is ephemeral: it is sent once on a live connection with `call` and never journaled or retried.", meta.name),
                ));
            }
            Effect::Read | Effect::Refresh => {
                return Err(client_error(
                    ErrorClass::Input,
                    "operation.read",
                    format!("{} is safe to repeat and needs no operation; call it directly.", meta.name),
                ));
            }
        }
        let server_id = {
            let session = self.shared.session.lock();
            let state = self.shared.state.borrow();
            let ConnectionState::Connected { features, .. } = &*state else {
                return Err(offline(&self.shared.machine, &not_connected(&state)));
            };
            let server = self.shared.server_id.lock().clone();
            let (Some(_), Some(server)) = (session.as_ref().filter(|link| !link.is_closed()), server) else {
                return Err(offline(&self.shared.machine, "it is reconnecting"));
            };
            let needed = command_feature(command);
            if self.shared.opts.gate_features
                && needed.is_some_and(|needed| !features.iter().any(|name| name == needed.name))
            {
                return Err(unsupported(needed));
            }
            server.to_string()
        };
        Ok(Operation {
            command_id: CommandId(uuid::Uuid::now_v7().to_string()),
            machine_id: self.shared.machine.id.clone(),
            server_id,
            command: meta.name.to_owned(),
            target: meta.target.into(),
        })
    }

    /// Sends an admitted operation's command with its command id, once. A
    /// result lost with its connection is read from the server's receipt
    /// (`commands.status`); unlike [`Self::call`], a command the server
    /// never received is not sent again on the next connection: the
    /// dispatch fails with `unavailable/operation.not_received` and the
    /// operation stays the caller's to settle ([`Self::operation_status`])
    /// and to send again only on the user's request. Dispatching an
    /// operation again runs it at most once, so it must be the same call:
    /// another command name or target fails here with
    /// `input/operation.mismatch`, and any other difference is refused by
    /// the server, which binds the id to the exact command and expected
    /// revision (`conflict/command.id_reused`; nothing runs). Fails with
    /// `conflict/operation.server_changed`, sending nothing, once the
    /// machine answers as another server than the one admitted.
    pub async fn dispatch(
        &self,
        operation: &Operation,
        command: UiCommand,
        expected: Option<Cursor>,
    ) -> Result<UiCommandResult, UiError> {
        self.check_operation(operation, Some(&command))?;
        let request = CommandRequest {
            command_id: Some(operation.command_id.clone()),
            expected,
            command,
        };
        self.send_call(request, Some(&operation.server_id), Resend::Never).await
    }

    /// What became of an admitted operation, from its server's receipt, for
    /// a consumer that lost track of it (its process died). Asks once and
    /// never sends the operation itself: a missing or expired receipt, or a
    /// different server, is [`OperationStatus::Uncertain`].
    pub async fn operation_status(&self, operation: &Operation) -> Result<OperationStatus, UiError> {
        self.check_operation(operation, None)?;
        let status = CommandRequest {
            command_id: None,
            expected: None,
            command: UiCommand::CommandsStatus { command_id: operation.command_id.clone() },
        };
        loop {
            let (link, server) = self.wait_connected().await?;
            if *server != *operation.server_id {
                return Ok(OperationStatus::Uncertain {
                    reason: Uncertainty::ServerChanged { server_id: server.to_string() },
                });
            }
            let outcome = match send_request(&link, status.clone()).await {
                Ok(outcome) => outcome,
                // A read: safe to ask again.
                Err(Dropped) => continue,
            };
            return Ok(match command_status(outcome)? {
                CommandStatus::NotReceived => OperationStatus::Uncertain { reason: Uncertainty::NotReceived },
                CommandStatus::Running => OperationStatus::Running,
                CommandStatus::Succeeded { result } => OperationStatus::Succeeded { result },
                CommandStatus::Failed { error } => OperationStatus::Failed { error },
                CommandStatus::Finished { succeeded } => OperationStatus::Uncertain {
                    reason: Uncertainty::ResultExpired { succeeded },
                },
            });
        }
    }

    /// `operation` belongs to this machine and, given `command`, is that
    /// command.
    fn check_operation(&self, operation: &Operation, command: Option<&UiCommand>) -> Result<(), UiError> {
        let mismatch = |why: String| Err(client_error(ErrorClass::Input, "operation.mismatch", why));
        if operation.command_id.0.is_empty() {
            return mismatch("The operation has no command id.".into());
        }
        if operation.machine_id != self.shared.machine.id {
            return mismatch(format!("The operation is for machine {}, not {}.", operation.machine_id, self.shared.machine.id));
        }
        if let Some(command) = command {
            let meta = command.meta();
            if meta.effect != Effect::Mutate
                || meta.name != operation.command
                || crate::state::OperationTarget::from(meta.target) != operation.target
            {
                return mismatch(format!("The operation admitted {}; this is a different command or target.", operation.command));
            }
        }
        Ok(())
    }

    /// Sends `request` until it has an outcome. With `pin`, only to that
    /// server: another one answering fails with `operation.server_changed`.
    async fn send_call(
        &self,
        request: CommandRequest,
        pin: Option<&str>,
        resend: Resend,
    ) -> Result<UiCommandResult, UiError> {
        loop {
            let link = self.wait_pinned(pin).await?;
            match send_request(&link, request.clone()).await {
                Ok(outcome) => return into_result(outcome),
                Err(Dropped) if request.command_id.is_some() => {
                    return self.resolve(&request, pin, resend).await;
                }
                Err(Dropped) if request.command.meta().effect == Effect::Ephemeral => {
                    return Err(client_error(
                        ErrorClass::Unavailable,
                        "terminal.input_uncertain",
                        "The input acknowledgement was lost. Read the terminal input sequence before retrying.",
                    ));
                }
                // Reads and refreshes are safe to send again.
                Err(Dropped) => continue,
            }
        }
    }

    /// What became of a mutation whose result was lost with its connection.
    async fn resolve(
        &self,
        request: &CommandRequest,
        pin: Option<&str>,
        resend: Resend,
    ) -> Result<UiCommandResult, UiError> {
        let Some(command_id) = request.command_id.clone() else {
            return Err(client_error(
                ErrorClass::Internal,
                "command.no_id",
                "No command id.",
            ));
        };
        let status = CommandRequest {
            command_id: None,
            expected: None,
            command: UiCommand::CommandsStatus { command_id },
        };
        loop {
            let link = self.wait_pinned(pin).await?;
            let outcome = match send_request(&link, status.clone()).await {
                Ok(outcome) => outcome,
                Err(Dropped) => continue,
            };
            match command_status(outcome)? {
                CommandStatus::NotReceived if resend == Resend::Never => {
                    return Err(client_error(
                        ErrorClass::Unavailable,
                        "operation.not_received",
                        "The connection dropped before the server received it, so nothing ran. Send it again only on the user's request.",
                    ));
                }
                CommandStatus::NotReceived => match send_request(&link, request.clone()).await {
                    Ok(outcome) => return into_result(outcome),
                    // Dropped again: ask again on the next connection.
                    Err(Dropped) => continue,
                },
                CommandStatus::Running => tokio::time::sleep(self.shared.opts.status_poll).await,
                CommandStatus::Succeeded { result } => return Ok(result),
                CommandStatus::Failed { error } => return Err(error),
                CommandStatus::Finished { succeeded } => {
                    return Err(client_error(
                        ErrorClass::Conflict,
                        "command.result_expired",
                        if succeeded {
                            "It finished, but its result is no longer available."
                        } else {
                            "It failed, and why is no longer available."
                        },
                    ));
                }
            }
        }
    }

    /// [`Self::wait_connected`], refusing a server other than `pin`.
    async fn wait_pinned(&self, pin: Option<&str>) -> Result<mpsc::UnboundedSender<Out>, UiError> {
        let (link, server) = self.wait_connected().await?;
        if pin.is_some_and(|pin| *server != *pin) {
            return Err(client_error(
                ErrorClass::Conflict,
                "operation.server_changed",
                format!(
                    "{} now answers as a different Noli server (reset or reinstalled) with no record of this operation. Check its current state before doing it again.",
                    self.shared.machine.label
                ),
            ));
        }
        Ok(link)
    }

    /// The current session and the server behind it.
    async fn wait_connected(&self) -> Result<(mpsc::UnboundedSender<Out>, Arc<str>), UiError> {
        let deadline = Instant::now() + self.shared.opts.call_wait;
        let mut rx = self.shared.state.subscribe();
        loop {
            if self.shared.stopped.load(Ordering::SeqCst) {
                return Err(client_error(
                    ErrorClass::Unavailable,
                    "machine.removed",
                    format!("{} was removed.", self.shared.machine.label),
                ));
            }
            let state = rx.borrow_and_update().clone();
            match state {
                ConnectionState::Connected { .. } => {
                    // The server id is set before its session is installed
                    // and the session is removed before the next server's id
                    // is set, so under this lock they match.
                    let session = self.shared.session.lock();
                    if let (Some(link), Some(server)) = (session.clone(), self.shared.server_id.lock().clone()) {
                        return Ok((link, server));
                    }
                }
                ConnectionState::Failed { reason, .. } => {
                    return Err(offline(&self.shared.machine, &reason));
                }
                ConnectionState::Connecting { .. } | ConnectionState::Reconnecting { .. } => {}
            }
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) | Err(_) => {
                    let reason = not_connected(&rx.borrow());
                    return Err(offline(&self.shared.machine, &reason));
                }
            }
        }
    }

    /// Opens a stream. It opens on the server whenever the machine is
    /// connected, and reopens after every reconnect until closed. A
    /// position in `request` is taken to be from the server this client
    /// last talked to.
    pub fn open(&self, request: StreamRequest) -> StreamHandle {
        let cursor = streams::initial_cursor(&request);
        let namespace = self.shared.server_id.lock().clone();
        self.insert_stream(request, cursor, namespace)
    }

    /// Opens a durable stream resuming after `from`, a checkpoint a
    /// consumer committed, possibly in an earlier process; `from` replaces
    /// the request's own position. If the machine answers as another server
    /// than `from.server_id`, the stream starts over with a snapshot.
    /// Streams without positions fail with `input/stream.not_durable`.
    pub fn open_at(&self, request: StreamRequest, from: StreamCheckpoint) -> Result<StreamHandle, UiError> {
        if !streams::is_durable(&request) {
            return Err(client_error(
                ErrorClass::Input,
                "stream.not_durable",
                "Only shell, thread and terminal streams resume from a checkpoint.",
            ));
        }
        Ok(self.insert_stream(request, Some(from.after), Some(Arc::from(from.server_id))))
    }

    fn insert_stream(&self, request: StreamRequest, cursor: Option<Cursor>, namespace: Option<Arc<str>>) -> StreamHandle {
        let key = self.shared.next_stream.fetch_add(1, Ordering::Relaxed);
        let queue = Arc::new(StreamQueue::default());
        self.shared.streams.lock().insert(
            key,
            StreamEntry {
                durable: streams::is_durable(&request),
                cursor,
                namespace,
                request,
                queue: Arc::clone(&queue),
            },
        );
        if let Some(link) = self.shared.session.lock().as_ref() {
            let _ = link.send(Out::Open(key));
        }
        StreamHandle {
            key,
            queue,
            shared: Arc::downgrade(&self.shared),
        }
    }
}

impl Drop for ServerConnection {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.shutdown.cancel();
        self.shared.session.lock().take();
        self.supervisor.abort();
    }
}

/// The consumer's end of a stream. Reading an `items` event grants the
/// server more credit while the frames and bytes waiting stay under the
/// window, so a consumer that stops reading stops only its own stream.
#[derive(Debug)]
pub struct StreamHandle {
    key: u64,
    queue: Arc<StreamQueue>,
    shared: std::sync::Weak<Shared>,
}

impl StreamHandle {
    pub fn id(&self) -> u64 {
        self.key
    }

    /// The next event; `None` once the stream is closed or ended.
    pub async fn next(&self) -> Option<StreamEvent> {
        self.pop().await.map(|(event, _)| event)
    }

    /// The next event with, for a durable stream's `items`, the checkpoint
    /// to commit with it; `None` once the stream is closed or ended.
    pub async fn next_checkpointed(&self) -> Option<(StreamEvent, Option<StreamCheckpoint>)> {
        let (event, mark) = self.pop().await?;
        let checkpoint = mark.map(|(server, after)| StreamCheckpoint { server_id: server.to_string(), after });
        Some((event, checkpoint))
    }

    async fn pop(&self) -> Option<(StreamEvent, Option<Mark>)> {
        let (event, mark, frame) = self.queue.pop().await?;
        if frame
            && let Some(shared) = self.shared.upgrade()
            && let Some(link) = shared.session.lock().as_ref()
        {
            let _ = link.send(Out::Credit(self.key));
        }
        Some((event, mark))
    }

    /// Stops the stream; pending events are dropped and freed.
    pub fn close(&self) {
        self.queue.close();
        if let Some(shared) = self.shared.upgrade() {
            shared.streams.lock().remove(&self.key);
            if let Some(link) = shared.session.lock().as_ref() {
                let _ = link.send(Out::Close(self.key));
            }
        }
    }
}

async fn send_request(
    link: &mpsc::UnboundedSender<Out>,
    request: CommandRequest,
) -> Result<Outcome, Dropped> {
    let (reply, rx) = oneshot::channel();
    link.send(Out::Request {
        request: Box::new(request),
        reply,
        cancel_key: None,
    })
    .map_err(|_| Dropped)?;
    rx.await.map_err(|_| Dropped)
}

struct ConnectedRequestGuard<'a> {
    link: &'a mpsc::UnboundedSender<Out>,
    key: Option<u64>,
}
impl Drop for ConnectedRequestGuard<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key { let _ = self.link.send(Out::CancelRequest(key)); }
    }
}

async fn send_connected_request(link: &mpsc::UnboundedSender<Out>, request: CommandRequest, key: u64) -> Result<Outcome, Dropped> {
    let (reply, rx) = oneshot::channel();
    link.send(Out::Request { request: Box::new(request), reply, cancel_key: Some(key) }).map_err(|_| Dropped)?;
    let mut guard = ConnectedRequestGuard { link, key: Some(key) };
    let outcome = rx.await.map_err(|_| Dropped);
    guard.key = None;
    outcome
}

struct PendingRequest {
    reply: oneshot::Sender<Outcome>,
    cancel_key: Option<u64>,
}

fn into_result(outcome: Outcome) -> Result<UiCommandResult, UiError> {
    match outcome {
        Outcome::Ok { result } => Ok(result),
        Outcome::Err { error } => Err(error),
    }
}

/// The answer to `commands.status`.
fn command_status(outcome: Outcome) -> Result<CommandStatus, UiError> {
    match into_result(outcome)? {
        UiCommandResult::CommandsStatus(state) => Ok(*state),
        other => Err(client_error(
            ErrorClass::Internal,
            "result_mismatch",
            format!("commands.status answered {other:?}"),
        )),
    }
}

/// Why a machine that isn't connected isn't.
fn not_connected(state: &ConnectionState) -> String {
    match state {
        ConnectionState::Reconnecting { reason, .. } | ConnectionState::Failed { reason, .. } => reason.clone(),
        ConnectionState::Connecting { .. } | ConnectionState::Connected { .. } => "it is still connecting".into(),
    }
}

fn client_error(class: ErrorClass, code: &str, message: impl Into<String>) -> UiError {
    UiError {
        class,
        code: code.into(),
        message: message.into(),
        correlation_id: uuid::Uuid::now_v7().to_string(),
        retry: Retry::Never,
    }
}

/// A command or stream the server didn't grant the feature for. Final: the
/// app hides the surface or asks for a server update.
fn unsupported(needed: Option<&'static Feature>) -> UiError {
    let name = needed.map_or("", |feature| feature.name);
    client_error(
        ErrorClass::Capability,
        "feature.unsupported",
        format!("This server doesn't support {name}. Update Noli on that machine to use it."),
    )
}

fn offline(machine: &Machine, reason: &str) -> UiError {
    UiError {
        retry: Retry::Reconnect,
        ..client_error(
            ErrorClass::Unavailable,
            "machine.offline",
            format!("{} isn't connected: {reason}", machine.label),
        )
    }
}

// ---------------------------------------------------------------------------
// Supervisor
// ---------------------------------------------------------------------------

/// Limits "connection ended" lines (PERFORMANCE.md section 10): an unreachable
/// machine retries indefinitely (every 8 s on desktop), so an identical end is
/// logged once, then at most hourly; a different end, or the first end after
/// a successful connection, is logged at once.
#[derive(Debug, Default)]
struct EndLog(Option<(String, String, Instant, u64)>);

impl EndLog {
    const INTERVAL: Duration = Duration::from_secs(3600);
    /// `Some(suppressed repeats)` when this end should be logged at `now`.
    fn admit(&mut self, code: &str, reason: &str, now: Instant) -> Option<u64> {
        if let Some((last_code, last_reason, at, suppressed)) = self.0.as_mut()
            && last_code == code && last_reason == reason && now.duration_since(*at) < Self::INTERVAL
        {
            *suppressed += 1;
            return None;
        }
        let suppressed = self.0.take().map_or(0, |(.., suppressed)| suppressed);
        self.0 = Some((code.to_owned(), reason.to_owned(), now, 0));
        Some(suppressed)
    }
    /// A connection ends the run of identical failures.
    fn connected(&mut self) { self.0 = None; }
}

/// Where the supervisor is, as [`ServerConnection::wake`] needs it.
#[derive(Debug, Default)]
struct Wakes {
    phase: Phase,
    /// A wake came during the attempt in flight: retry as soon as it ends,
    /// if it ends in something a wake may retry.
    on_settle: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Connecting, or deciding what follows an attempt or a session.
    #[default]
    Attempting,
    Connected,
    /// On the backoff ladder or in a [`ConnectRetry::Wake`] failure.
    Waiting,
    /// In a [`ConnectRetry::Reconnect`] failure.
    Stopped,
}

impl Wakes {
    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.on_settle = false;
    }
}

/// Waits after a failure a wake may retry: up to `delay` (no timer when
/// `None`), until a wake, or until an explicit reconnect. Returns whether it
/// was woken; a wake during the attempt that just ended counts at once.
async fn wait_for_wake(shared: &Shared, delay: Option<Duration>) -> bool {
    // Registered before the phase says Waiting, so a wake that sees it
    // reaches this wait; `notify_waiters` stores nothing for later.
    let woken = shared.woken.notified();
    tokio::pin!(woken);
    woken.as_mut().enable();
    {
        let mut wakes = shared.wakes.lock();
        if std::mem::take(&mut wakes.on_settle) {
            return true;
        }
        wakes.phase = Phase::Waiting;
    }
    let timer = async {
        match delay {
            Some(delay) => tokio::time::sleep(delay).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = timer => false,
        () = &mut woken => true,
        () = shared.reconnect.notified() => true,
    }
}

async fn supervise(shared: Arc<Shared>) {
    let mut failures: u32 = 0;
    let mut logged = EndLog::default();
    while !shared.stopped.load(Ordering::SeqCst) {
        let attempt = failures.saturating_add(1);
        shared.wakes.lock().enter(Phase::Attempting);
        shared.state.send_replace(ConnectionState::Connecting {
            attempt,
            stage: ConnectStage::Handshake,
        });
        let result = match connect_once(&shared, attempt).await {
            Ok((socket, welcome)) => {
                // A connection ends the run of identical failures.
                logged.connected();
                // Connected: earlier wakes are answered, later ones ignored.
                shared.wakes.lock().enter(Phase::Connected);
                let started = Instant::now();
                let end = run_connected(&shared, socket, welcome).await;
                shared.wakes.lock().enter(Phase::Attempting);
                if started.elapsed() >= shared.opts.stable_after {
                    failures = 0;
                }
                end
            }
            Err(e) => e,
        };
        if shared.stopped.load(Ordering::SeqCst) {
            break;
        }
        if let Some(suppressed) = logged.admit(&result.code, &result.reason, Instant::now()) {
            tracing::info!(
                machine = %shared.machine.id,
                code = %result.code,
                reason = %result.reason,
                retry = ?result.retry,
                suppressed,
                "connection ended"
            );
        }
        match result.retry {
            // Retrying can't help: wakes from the attempt are dropped, and
            // only an explicit reconnect leaves this.
            ConnectRetry::Reconnect => {
                shared.wakes.lock().enter(Phase::Stopped);
                shared.state.send_replace(ConnectionState::Failed {
                    code: result.code,
                    reason: result.reason,
                });
                shared.reconnect.notified().await;
                failures = 0;
            }
            // No timer: a failure only this device can end (mobile's
            // `mesh.offline`, a stopped node) makes no attempt until woken,
            // so a backgrounded app with a suspended node stops retrying.
            ConnectRetry::Wake => {
                shared.state.send_replace(ConnectionState::Failed {
                    code: result.code,
                    reason: result.reason,
                });
                wait_for_wake(&shared, None).await;
                failures = 0;
            }
            ConnectRetry::Backoff => {
                failures = failures.saturating_add(1);
                let delay = shared.opts.backoff.next(failures);
                shared.state.send_replace(ConnectionState::Reconnecting {
                    attempt: failures,
                    code: result.code,
                    reason: result.reason,
                    retry_in_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                });
                if wait_for_wake(&shared, Some(delay)).await {
                    failures = 0;
                }
            }
        }
    }
    shared.transport.shutdown().await;
}

async fn connect_once(
    shared: &Arc<Shared>,
    attempt: u32,
) -> Result<(Socket, Welcome), ConnectError> {
    let state = shared.state.clone();
    let stage = move |stage| {
        state.send_replace(ConnectionState::Connecting { attempt, stage });
    };
    shared.transport.prepare(&stage).await?;
    stage(ConnectStage::Handshake);
    let handshake = async {
        let descriptor = protocol::fetch_descriptor(shared.transport.connect().await?).await?;
        let wire_version = protocol::compatible(&descriptor)?;
        let credential = shared
            .opts
            .credentials
            .credential(&shared.machine, &descriptor)
            .await
            .map_err(|reason| ConnectError::fatal("unauthenticated", reason))?;
        protocol::handshake(
            shared.transport.connect().await?,
            wire_version,
            shared.opts.client.clone(),
            credential,
        )
        .await
    };
    tokio::time::timeout(shared.opts.handshake_timeout, handshake)
        .await
        .map_err(|_| {
            ConnectError::transient("timeout", "The server didn't finish the handshake.")
        })?
}

/// Runs one connected session, then reports why it ended.
async fn run_connected(shared: &Arc<Shared>, socket: Socket, welcome: Welcome) -> ConnectError {
    // Positions belong to one server. A different one behind the same
    // address (reinstalled, or another machine) starts every durable stream
    // from scratch: each stream checks its position's server when it opens
    // on this session (`Session::open`).
    let server: Arc<str> = Arc::from(welcome.server.server_id.as_str());
    {
        let mut known = shared.server_id.lock();
        if known.as_deref().is_some_and(|id| *id != *server) {
            tracing::warn!(machine = %shared.machine.id, "a different server answered; reloading");
        }
        *known = Some(Arc::clone(&server));
    }
    let (tx, rx) = mpsc::unbounded_channel();
    *shared.session.lock() = Some(tx);
    shared.state.send_replace(ConnectionState::Connected {
        server: Box::new(welcome.server.clone()),
        session: Box::new(welcome.session.clone()),
        features: welcome.features.iter().map(|feature| feature.name.to_owned()).collect(),
    });
    let end = tokio::select! {
        biased;
        _ = shared.shutdown.cancelled() => ConnectError::transient("stopped", "The connection was stopped."),
        end = Session::new(shared, &welcome, server).run(socket, rx) => end,
    };
    shared.session.lock().take();
    for entry in shared.streams.lock().values() {
        entry.queue.interrupted(end.reason.clone());
    }
    end
}

struct WireStream {
    id: RequestId,
    granted: u64,
    received: u64,
}

struct Session<'a> {
    shared: &'a Arc<Shared>,
    /// The server's id: the namespace of every position on this session.
    server: Arc<str>,
    window: u32,
    ping_interval: Duration,
    idle_timeout: Duration,
    /// What the server granted. Without `terminal.stream` the request is
    /// unknown there and would close the connection.
    features: Vec<&'static Feature>,
    /// [`ConnectOptions::gate_features`].
    gate: bool,
    next_id: u64,
    pending: HashMap<RequestId, PendingRequest>,
    cancellable: HashMap<u64, RequestId>,
    by_wire: HashMap<RequestId, u64>,
    by_key: HashMap<u64, WireStream>,
    outbox: Vec<ClientMessage>,
    closing: Option<(CloseReason, String)>,
}

impl<'a> Session<'a> {
    fn new(shared: &'a Arc<Shared>, welcome: &Welcome, server: Arc<str>) -> Self {
        Self {
            shared,
            server,
            window: shared.opts.stream_window.max(1),
            ping_interval: Duration::from_millis(welcome.limits.ping_interval_ms.max(10)),
            idle_timeout: Duration::from_millis(welcome.limits.idle_timeout_ms.max(20)),
            features: welcome.features.clone(),
            gate: shared.opts.gate_features,
            next_id: 1,
            pending: HashMap::new(),
            cancellable: HashMap::new(),
            by_wire: HashMap::new(),
            by_key: HashMap::new(),
            outbox: Vec::new(),
            closing: None,
        }
    }

    /// The feature `needed` was granted, or isn't needed.
    fn granted(&self, needed: Option<&'static Feature>) -> bool {
        needed.is_none_or(|needed| self.features.iter().any(|feature| feature.name == needed.name))
    }

    fn id(&mut self) -> RequestId {
        let id = RequestId(self.next_id);
        self.next_id += 1;
        id
    }

    async fn run(mut self, socket: Socket, mut rx: mpsc::UnboundedReceiver<Out>) -> ConnectError {
        let (mut sink, mut source) = socket.split();
        let keys: Vec<u64> = self.shared.streams.lock().keys().copied().collect();
        for key in keys {
            self.open(key);
        }
        let mut last_rx = Instant::now();
        let mut last_ping = Instant::now();
        let mut nonce = 0u64;
        let mut tick = tokio::time::interval(self.ping_interval / 2);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            for message in self.outbox.drain(..) {
                if let Err(e) = send(&mut sink, &message).await {
                    return ConnectError::transient(
                        "connection_lost",
                        format!("The connection dropped: {e}"),
                    );
                }
            }
            tokio::select! {
                frame = source.next() => {
                    last_rx = Instant::now();
                    match frame {
                        Some(Ok(Message::Text(text))) => {
                            if let Err(end) = self.receive(&text) {
                                return end;
                            }
                        }
                        Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                        Some(Ok(Message::Binary(_))) => {
                            return ConnectError::transient("protocol_error", "The server sent a binary frame.");
                        }
                        Some(Ok(Message::Close(_))) | None => return self.closed(),
                        Some(Err(e)) => {
                            return ConnectError::transient("connection_lost", format!("The connection dropped: {e}"));
                        }
                    }
                }
                out = rx.recv() => match out {
                    Some(out) => self.handle(out),
                    None => return ConnectError::transient("stopped", "The connection was stopped."),
                },
                _ = tick.tick() => {
                    let quiet = last_rx.elapsed();
                    if quiet >= self.idle_timeout {
                        return ConnectError::transient(
                            "idle_timeout",
                            format!("The server sent nothing for {} s.", quiet.as_secs()),
                        );
                    }
                    if quiet >= self.ping_interval && last_ping.elapsed() >= self.ping_interval {
                        nonce += 1;
                        last_ping = Instant::now();
                        self.outbox.push(ClientMessage::Ping { nonce });
                    }
                }
            }
        }
    }

    fn closed(&self) -> ConnectError {
        match &self.closing {
            Some((reason, message)) => {
                let text = if message.is_empty() {
                    "The server closed the connection.".to_owned()
                } else {
                    message.clone()
                };
                match reason {
                    CloseReason::SessionRevoked => ConnectError::fatal("session_revoked", text),
                    CloseReason::SessionExpired => ConnectError::fatal("session_expired", text),
                    CloseReason::ShuttingDown => {
                        ConnectError::transient("server_shutting_down", text)
                    }
                    CloseReason::IdleTimeout => ConnectError::transient("idle_timeout", text),
                    CloseReason::ProtocolError => ConnectError::transient("protocol_error", text),
                }
            }
            None => ConnectError::transient("connection_lost", "The server closed the connection."),
        }
    }

    fn handle(&mut self, out: Out) {
        match out {
            Out::Request { request, reply, cancel_key } => {
                if cancel_key.is_some() && reply.is_closed() { return; }
                let needed = command_feature(&request.command);
                if self.gate && !self.granted(needed) {
                    let _ = reply.send(Outcome::Err { error: unsupported(needed) });
                    return;
                }
                let id = self.id();
                if let Some(key) = cancel_key { self.cancellable.insert(key, id); }
                self.pending.insert(id, PendingRequest { reply, cancel_key });
                self.outbox.push(ClientMessage::Request {
                    id,
                    trace_id: Some(uuid::Uuid::now_v7().to_string()),
                    timeout_ms: None,
                    request: *request,
                });
            }
            Out::CancelRequest(key) => {
                if let Some(id) = self.cancellable.remove(&key) {
                    self.pending.remove(&id);
                    self.outbox.push(ClientMessage::Cancel { id });
                }
            },
            Out::Open(key) => self.open(key),
            Out::Close(key) => {
                if let Some(wire) = self.by_key.remove(&key) {
                    // `by_wire` keeps the id until `end` so late items are
                    // recognised and dropped.
                    self.outbox.push(ClientMessage::Cancel { id: wire.id });
                }
            }
            Out::Credit(key) => self.top_up(key),
        }
    }

    /// Opens (or reopens) stream `key` on this connection.
    fn open(&mut self, key: u64) {
        if self.by_key.contains_key(&key) {
            return;
        }
        let (stream, credit) = {
            let mut streams = self.shared.streams.lock();
            let Some(entry) = streams.get_mut(&key) else {
                return;
            };
            let needed = stream_feature(&entry.request);
            let terminal = matches!(entry.request, StreamRequest::Terminal { .. });
            if (terminal || self.gate) && !self.granted(needed) {
                // Also after a reconnect to a downgraded server: the app
                // falls back to reading the terminal, and hides other
                // surfaces or asks for a server update.
                if let Some(entry) = streams.remove(&key) {
                    entry.queue.ended(StreamEnd::Failed {
                        error: if terminal {
                            client_error(
                                ErrorClass::Unavailable,
                                "terminal.stream_unsupported",
                                "This server's terminal needs an update for streaming; using compatibility mode.",
                            )
                        } else {
                            unsupported(needed)
                        },
                    });
                }
                return;
            }
            // A position from another server means nothing here: start over
            // with a snapshot. A stream opened before any connection takes
            // this first server's.
            if entry.namespace.as_deref().is_none_or(|namespace| *namespace != *self.server) {
                if entry.namespace.is_some() {
                    entry.cursor = None;
                }
                entry.namespace = Some(Arc::clone(&self.server));
            }
            let stream = if entry.durable {
                streams::resume(&entry.request, entry.cursor)
            } else {
                entry.request.clone()
            };
            let (frames, full) = entry.queue.load();
            let credit = if full { 0 } else { self.window.saturating_sub(frames) };
            (stream, credit)
        };
        let id = self.id();
        self.by_wire.insert(id, key);
        self.by_key.insert(
            key,
            WireStream {
                id,
                granted: u64::from(credit),
                received: 0,
            },
        );
        self.outbox.push(ClientMessage::Open { id, stream, credit });
    }

    /// Grants credit so that frames in flight plus frames waiting for the
    /// consumer stay at the window, and none while the waiting frames'
    /// bytes are at [`streams::QUEUE_BYTES`].
    fn top_up(&mut self, key: u64) {
        let (queued, full) = match self.shared.streams.lock().get(&key) {
            Some(entry) => entry.queue.load(),
            None => return,
        };
        let Some(wire) = self.by_key.get_mut(&key) else {
            return;
        };
        if full {
            return;
        }
        let in_flight = wire.granted.saturating_sub(wire.received);
        let target = u64::from(self.window).saturating_sub(u64::from(queued));
        if target > in_flight {
            let frames = u32::try_from(target - in_flight).unwrap_or(u32::MAX);
            wire.granted += u64::from(frames);
            self.outbox.push(ClientMessage::Credit {
                id: wire.id,
                frames,
            });
        }
    }

    fn receive(&mut self, text: &str) -> Result<(), ConnectError> {
        let message = match protocol::decode(text) {
            Ok(message) => message,
            Err(error) => return self.unreadable(text, &error),
        };
        match message {
            ServerMessage::Result { id, outcome } => {
                if let Some(pending) = self.pending.remove(&id) {
                    if let Some(key) = pending.cancel_key { self.cancellable.remove(&key); }
                    let _ = pending.reply.send(outcome);
                }
            }
            ServerMessage::Items { id, items } => {
                let Some(&key) = self.by_wire.get(&id) else {
                    return Err(ConnectError::transient(
                        "protocol_error",
                        "The server sent items for a stream that isn't open.",
                    ));
                };
                if let Some(wire) = self.by_key.get_mut(&key)
                    && wire.id == id
                {
                    wire.received += 1;
                } else {
                    // Closed by the consumer; the `end` is on its way.
                    return Ok(());
                }
                let delivered = {
                    let mut streams = self.shared.streams.lock();
                    match streams.get_mut(&key) {
                        Some(entry) => {
                            let (items, mark) = if entry.durable {
                                let items = streams::filter_frame(&mut entry.cursor, items);
                                let mark = entry.cursor.map(|after| (Arc::clone(&self.server), after));
                                (items, mark)
                            } else {
                                (items, None)
                            };
                            if items.is_empty() {
                                false
                            } else {
                                entry.queue.push_items(items, text.len(), mark);
                                true
                            }
                        }
                        None => false,
                    }
                };
                if !delivered {
                    // Nothing for the consumer: its frame of credit is due now.
                    self.top_up(key);
                }
            }
            ServerMessage::End { id, end } => {
                let Some(key) = self.by_wire.remove(&id) else {
                    return Ok(());
                };
                let current = self.by_key.get(&key).is_some_and(|w| w.id == id);
                if !current {
                    return Ok(());
                }
                self.by_key.remove(&key);
                match end {
                    StreamEnd::Overflow { .. } => {
                        // Fell behind: resume from what was applied.
                        self.open(key);
                    }
                    end => {
                        if let Some(entry) = self.shared.streams.lock().remove(&key) {
                            entry.queue.ended(end);
                        }
                    }
                }
            }
            ServerMessage::Ping { nonce } => self.outbox.push(ClientMessage::Pong { nonce }),
            ServerMessage::Pong { .. } => {}
            ServerMessage::Closing { reason, message } => self.closing = Some((reason, message)),
            ServerMessage::Welcome { .. } | ServerMessage::Refused { .. } => {
                return Err(ConnectError::transient(
                    "protocol_error",
                    "The server sent a second handshake.",
                ));
            }
        }
        Ok(())
    }

    /// A frame that doesn't decode as this client's protocol, most likely
    /// from a newer server with a value this build doesn't know. Only the
    /// request or stream it belongs to fails; the connection and everything
    /// else on it carry on. A frame of any other kind still closes the
    /// connection.
    fn unreadable(&mut self, text: &str, error: &serde_json::Error) -> Result<(), ConnectError> {
        #[derive(serde::Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum Frame {
            Result { id: RequestId },
            Items { id: RequestId },
            End { id: RequestId },
        }
        let Ok(frame) = serde_json::from_str::<Frame>(text) else {
            return Err(ConnectError::transient(
                "protocol_error",
                format!("The server sent an invalid message: {error}"),
            ));
        };
        let failure = || {
            client_error(
                ErrorClass::Capability,
                "protocol.unreadable",
                format!(
                    "{} sent something this version of Noli can't read ({error}). Update Noli on this device to see it.",
                    self.shared.machine.label
                ),
            )
        };
        let (id, ended) = match frame {
            Frame::Result { id } => {
                if let Some(pending) = self.pending.remove(&id) {
                    if let Some(key) = pending.cancel_key { self.cancellable.remove(&key); }
                    let _ = pending.reply.send(Outcome::Err { error: failure() });
                }
                return Ok(());
            }
            Frame::Items { id } => (id, false),
            Frame::End { id } => (id, true),
        };
        let key = if ended { self.by_wire.remove(&id) } else { self.by_wire.get(&id).copied() };
        let Some(key) = key else {
            return if ended {
                Ok(())
            } else {
                Err(ConnectError::transient(
                    "protocol_error",
                    "The server sent items for a stream that isn't open.",
                ))
            };
        };
        if !self.by_key.get(&key).is_some_and(|wire| wire.id == id) {
            // Closed by the consumer; the `end` is on its way or was this.
            return Ok(());
        }
        self.by_key.remove(&key);
        if !ended {
            // `by_wire` keeps the id until `end` so late items are dropped.
            self.outbox.push(ClientMessage::Cancel { id });
        }
        if let Some(entry) = self.shared.streams.lock().remove(&key) {
            entry.queue.ended(StreamEnd::Failed { error: failure() });
        }
        Ok(())
    }
}

async fn send(
    sink: &mut futures_util::stream::SplitSink<Socket, Message>,
    message: &ClientMessage,
) -> Result<(), tokio_tungstenite::tungstenite::Error> {
    let text = noli_wire::encode(message).map_err(|e| {
        tokio_tungstenite::tungstenite::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            e,
        ))
    })?;
    sink.send(Message::text(text)).await
}

#[cfg(test)]
mod end_log_tests {
    use super::*;

    #[test]
    fn identical_ends_log_once_then_hourly_changes_and_recovery_log_at_once() {
        let mut log = EndLog::default();
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        assert_eq!(log.admit("server_unreachable", "refused", at(0)), Some(0));
        // Backoff retries every 8 s: 449 more identical ends in the hour.
        let quiet = (1..450).filter(|n| log.admit("server_unreachable", "refused", at(n * 8)).is_some()).count();
        assert_eq!(quiet, 0);
        assert_eq!(log.admit("server_unreachable", "refused", at(3600)), Some(449), "hourly, with the suppressed count");
        assert_eq!(log.admit("mesh.unavailable", "refused", at(3608)), Some(0), "a different end logs at once");
        assert_eq!(log.admit("mesh.unavailable", "refused", at(3616)), None);
        log.connected();
        assert_eq!(log.admit("mesh.unavailable", "refused", at(3624)), Some(0), "the first end after a connection logs");
    }
}

// Exercises the pinned forge sign-in session over the desktop local socket.
#[cfg(all(test, feature = "desktop"))]
mod pinned_tests {
    use super::*;
    use axum::{Router, extract::{State, ws::{WebSocket, WebSocketUpgrade}}, response::IntoResponse, routing::get};
    use noli_ui_api::{AuthMethod, ForgeKind, ForgeLoginConfiguration, ForgeLoginRequest, ForgeLoginResponse, ForgeOriginId, PreferenceSource, Scope};
    use noli_wire::{AuthDescriptor, Limits, ServerDescriptor, SessionGrant};

    #[derive(Default)]
    struct Peer {
        generation: watch::Sender<u64>,
        connections: AtomicU64,
        requests: AtomicU64,
        hold: AtomicBool,
        requested: Notify,
        cancelled: Notify,
        cancellations: AtomicU64,
        telemetry: AtomicBool,
        recovery_data: AtomicU64,
    }
    fn descriptor() -> ServerDescriptor {
        ServerDescriptor { wire_versions: vec![noli_wire::WIRE_VERSION], server_version: "test".into(), server_id: "pinned-test".into(),
            label: "pinned-test".into(), hostname: "fixture".into(), os: "test".into(), arch: "test".into(),
            auth: AuthDescriptor { methods: vec![AuthMethod::PeerCredentials] }, ui_api_versions: vec![1], features: Vec::new() }
    }
    async fn upgrade(State(peer): State<Arc<Peer>>, ws: WebSocketUpgrade) -> impl IntoResponse {
        ws.on_upgrade(move |socket| serve(peer, socket))
    }
    async fn serve(peer: Arc<Peer>, mut socket: WebSocket) {
        use axum::extract::ws::Message;
        let mut generation = peer.generation.subscribe(); generation.borrow_and_update();
        let Some(Ok(Message::Text(_))) = socket.recv().await else { return; };
        let number = peer.connections.fetch_add(1, Ordering::SeqCst);
        let welcome = ServerMessage::Welcome { wire_version: noli_wire::WIRE_VERSION, server: descriptor(),
            session: SessionGrant { session_id: number.to_string(), method: AuthMethod::PeerCredentials,
                scopes: vec![Scope::Read, Scope::Operate, Scope::Admin], expires_ms: None }, limits: Limits::DEFAULT, features: vec![] };
        socket.send(Message::Text(noli_wire::encode(&welcome).unwrap().into())).await.unwrap();
        let mut held = None;
        loop {
            let frame = tokio::select! { _ = generation.changed() => return, frame = socket.recv() => frame };
            let Some(Ok(Message::Text(text))) = frame else { return; };
            match noli_wire::decode::<ClientMessage>(&text).unwrap() {
                ClientMessage::Request { id, request, .. } => {
                    assert!(request.command_id.is_none()); assert!(request.expected.is_none());
                    peer.requests.fetch_add(1, Ordering::SeqCst);
                    peer.requested.notify_one();
                    if peer.hold.load(Ordering::SeqCst) { held = Some(id); continue; }
                    let outcome = match request.command {
                        UiCommand::ForgeLogin { request: ForgeLoginRequest::Configuration { origin } } => Outcome::Ok {
                            result: UiCommandResult::ForgeLogin(ForgeLoginResponse::Configuration(ForgeLoginConfiguration {
                                origin, provider: ForgeKind::Gitlab, revision: "1:0".into(), registration: None, source: PreferenceSource::Default, conflict: false,
                            })),
                        },
                        UiCommand::GatewaySync { payload } => {
                            if payload.0.get("recovery").is_some() {
                                peer.recovery_data.fetch_add(1, Ordering::SeqCst);
                            }
                            if !peer.telemetry.load(Ordering::SeqCst)
                                || payload.0["account_telemetry"].as_u64() != Some(1)
                            {
                                Outcome::Err {
                                    error: client_error(
                                        ErrorClass::Input,
                                        "gateway.telemetry_invalid",
                                        "Synthetic capability rejection.",
                                    ),
                                }
                            } else {
                                Outcome::Ok {
                                    result: UiCommandResult::GatewaySync(payload),
                                }
                            }
                        }
                        _ => panic!("unexpected command or receipt replay"),
                    };
                    socket.send(Message::Text(noli_wire::encode(&ServerMessage::Result { id, outcome }).unwrap().into())).await.unwrap();
                },
                ClientMessage::Cancel { id } => {
                    assert_eq!(held.take(), Some(id), "cancel must name the exact pending request");
                    peer.cancellations.fetch_add(1, Ordering::SeqCst);
                    peer.cancelled.notify_one();
                },
                ClientMessage::Pong { .. } => {},
                ClientMessage::Ping { nonce } => {
                    socket.send(Message::Text(noli_wire::encode(&ServerMessage::Pong { nonce }).unwrap().into())).await.unwrap();
                },
                _ => panic!("unexpected pinned traffic"),
            }
        }
    }
    async fn connected(connection: &ServerConnection, previous: Option<&str>) {
        let mut state = connection.watch();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let ConnectionState::Connected { session, .. } = state.borrow_and_update().clone()
                    && Some(session.session_id.as_str()) != previous { return; }
                state.changed().await.unwrap();
            }
        }).await.unwrap();
    }

    // Unix only: the fixture server listens through axum's Unix socket support.
    #[cfg(unix)]
    #[tokio::test]
    async fn pinned_sender_cannot_reconnect_rebind_replay_or_survive_shutdown() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("server.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let peer = Arc::new(Peer::default());
        let app = Router::new().route(noli_wire::DESCRIPTOR_PATH, get(|| async { axum::Json(descriptor()) }))
            .route(noli_wire::WS_PATH, get(upgrade)).with_state(peer.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let mut options = ConnectOptions::new(ClientInfo { name: "pinned-test".into(), version: "test".into(), device: "fixture".into(), kind: None });
        options.backoff = Backoff::new(Duration::from_millis(1), Duration::from_millis(1));
        let connection = ServerConnection::start(Machine::this_device(), Arc::new(crate::transport::LocalSocket::connect_only(socket)), options);
        connected(&connection, None).await;
        let pinned = connection.pin_commands().unwrap();
        let request = || ForgeLoginRequest::Configuration { origin: ForgeOriginId("https://git.example".into()) };
        pinned.forge_login(request()).await.unwrap();
        peer.generation.send_modify(|generation| *generation += 1);
        tokio::time::timeout(Duration::from_secs(5), pinned.closed()).await.unwrap();
        connected(&connection, Some("0")).await;
        assert_eq!(pinned.forge_login(request()).await.unwrap_err().code, "forge.login.connection_lost");
        assert_eq!(peer.requests.load(Ordering::SeqCst), 1);
        let replacement = connection.pin_commands().unwrap();
        replacement.forge_login(request()).await.unwrap();
        assert_eq!(peer.requests.load(Ordering::SeqCst), 2);
        connection.shutdown().await;
        tokio::time::timeout(Duration::from_secs(5), replacement.closed()).await.unwrap();
        assert!(replacement.forge_login(request()).await.is_err());
        assert_eq!(peer.requests.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connected_call_drop_sends_exact_cancel_without_redial_or_replay() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("server.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let peer = Arc::new(Peer::default());
        peer.hold.store(true, Ordering::SeqCst);
        let app = Router::new().route(noli_wire::DESCRIPTOR_PATH, get(|| async { axum::Json(descriptor()) }))
            .route(noli_wire::WS_PATH, get(upgrade)).with_state(peer.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let options = ConnectOptions::new(ClientInfo { name: "connected-call-test".into(), version: "test".into(), device: "fixture".into(), kind: None });
        let connection = Arc::new(ServerConnection::start(Machine::this_device(), Arc::new(crate::transport::LocalSocket::connect_only(socket)), options));
        connected(&connection, None).await;
        let request = || UiCommand::ForgeLogin { request: ForgeLoginRequest::Configuration { origin: ForgeOriginId("https://git.example".into()) } };
        let caller = connection.clone();
        let command = request();
        let pending = tokio::spawn(async move { caller.call_connected(command, None).await });
        tokio::time::timeout(Duration::from_secs(5), peer.requested.notified()).await.unwrap();
        pending.abort();
        assert!(pending.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(5), peer.cancelled.notified()).await.unwrap();
        assert_eq!(peer.requests.load(Ordering::SeqCst), 1);
        assert_eq!(peer.cancellations.load(Ordering::SeqCst), 1);
        assert_eq!(peer.connections.load(Ordering::SeqCst), 1);
        peer.hold.store(false, Ordering::SeqCst);
        connection.call_connected(request(), None).await.unwrap();
        assert_eq!(peer.requests.load(Ordering::SeqCst), 2);
        assert_eq!(peer.cancellations.load(Ordering::SeqCst), 1, "completed requests do not cancel");
        connection.shutdown().await;
        assert!(connection.call_connected(request(), None).await.is_err());
        assert_eq!(peer.requests.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pinned_telemetry_capability_cannot_authorize_a_reconnected_peer_without_it() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("server.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let peer = Arc::new(Peer::default());
        peer.telemetry.store(true, Ordering::SeqCst);
        let app = Router::new()
            .route(
                noli_wire::DESCRIPTOR_PATH,
                get(|| async { axum::Json(descriptor()) }),
            )
            .route(noli_wire::WS_PATH, get(upgrade))
            .with_state(peer.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut options = ConnectOptions::new(ClientInfo {
            name: "pinned-telemetry".into(),
            version: "test".into(),
            device: "fixture".into(),
            kind: None,
        });
        options.backoff = Backoff::new(Duration::from_millis(1), Duration::from_millis(1));
        let connection = ServerConnection::start(Machine::this_device(), Arc::new(crate::transport::LocalSocket::connect_only(socket)), options);
        connected(&connection, None).await;
        let command = |recovery| UiCommand::GatewaySync {
            payload: noli_ui_api::GatewaySyncPayload(if recovery {
                serde_json::json!({"account_telemetry":1,"recovery":{"credits_available":true}})
            } else {
                serde_json::json!({"account_telemetry":1,"kind":"inspect"})
            }),
        };
        let pinned = connection.pin_commands().unwrap();
        pinned.call_connected(command(false), None).await.unwrap();
        peer.telemetry.store(false, Ordering::SeqCst);
        peer.generation.send_modify(|generation| *generation += 1);
        tokio::time::timeout(Duration::from_secs(5), pinned.closed()).await.unwrap();
        connected(&connection, Some("0")).await;
        assert!(pinned.call_connected(command(true), None).await.is_err());
        assert_eq!(
            peer.requests.load(Ordering::SeqCst),
            1,
            "old positive cannot send data on a replacement session"
        );
        assert_eq!(peer.recovery_data.load(Ordering::SeqCst), 0);
        let replacement = connection.pin_commands().unwrap();
        let rejection = replacement
            .call_connected(command(false), None)
            .await
            .unwrap_err();
        assert_eq!(
            (rejection.class, rejection.code.as_str()),
            (ErrorClass::Input, "gateway.telemetry_invalid")
        );
        assert_eq!(
            peer.recovery_data.load(Ordering::SeqCst),
            0,
            "new session negotiates without new data fields"
        );
        peer.telemetry.store(true, Ordering::SeqCst);
        peer.generation.send_modify(|generation| *generation += 1);
        tokio::time::timeout(Duration::from_secs(5), replacement.closed())
            .await
            .unwrap();
        connected(&connection, Some("1")).await;
        let capable = connection.pin_commands().unwrap();
        capable.call_connected(command(false), None).await.unwrap();
        capable.call_connected(command(true), None).await.unwrap();
        assert_eq!(peer.recovery_data.load(Ordering::SeqCst), 1);
        connection.shutdown().await;
        assert!(capable.call_connected(command(true), None).await.is_err());
        assert_eq!(peer.recovery_data.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
