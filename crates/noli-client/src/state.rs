//! What the client reports to its UI: each machine's connection state,
//! stream events tagged with the machine they came from, and the records a
//! consumer persists to recover after its process dies (stream checkpoints
//! and admitted operations).

use noli_ui_api::{CommandId, Cursor, StreamItem, Target, UiCommand, UiCommandResult, UiError};
#[cfg(feature = "desktop")]
use noli_ui_api::StreamRequest;
use noli_wire::{ServerDescriptor, SessionGrant, StreamEnd};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::machine::Machine;

/// Where a connection attempt is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectStage {
    /// Starting this device's server.
    StartingServer,
    /// This device's server is migrating a database before it opens its socket.
    UpgradingDatabase,
    /// This device's previous server is still shutting down; the new one
    /// starts as soon as it exits.
    WaitingForPreviousServer,
    /// Opening an authenticated tunnel to a paired mesh server.
    Mesh,
    /// Talking to the server: descriptor, WebSocket, `hello`.
    Handshake,
}

/// A machine's connection, as the UI shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectionState {
    Connecting {
        /// 1 for the first try after a (re)start, then counting failures.
        attempt: u32,
        stage: ConnectStage,
    },
    Connected {
        server: Box<ServerDescriptor>,
        session: Box<SessionGrant>,
        /// The negotiated features (`noli_wire::features`): what the server
        /// granted that this build knows. A gated command family is usable
        /// only when its feature is here; `server.features` minus these is
        /// what the server has that this app would need an update for.
        #[serde(default)]
        features: Vec<String>,
    },
    /// The last attempt failed with something that may pass (network,
    /// server restarting); the next one starts after `retry_in_ms`.
    Reconnecting {
        attempt: u32,
        code: String,
        reason: String,
        retry_in_ms: u64,
    },
    /// Retrying wouldn't help until something changes (credentials, pinned
    /// key, an incompatible server); `machine_reconnect` tries again. No
    /// version in common is `server_update_required` or
    /// `client_update_required`.
    Failed { code: String, reason: String },
}

/// A known machine and its connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MachineView {
    pub machine: Machine,
    pub state: ConnectionState,
}

/// What happened on an open stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
// Keep boundary payloads inline rather than allocating a box for each snapshot.
#[allow(clippy::large_enum_variant)]
pub enum StreamEvent {
    /// Items in order. A durable stream resumed after a reconnect continues
    /// exactly after the last item delivered, or starts with a snapshot
    /// whose reason says why it couldn't.
    Items { items: Vec<StreamItem> },
    /// The connection dropped. The stream reopens by itself once the
    /// machine reconnects; a latest-state stream then sends the full state.
    Interrupted { reason: String },
    /// The stream is over and won't reopen (`completed`, or `failed`).
    Ended { end: StreamEnd },
}

/// A stream event, tagged with its machine and the stream the UI opened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StreamEnvelope {
    pub machine_id: String,
    pub stream_id: u64,
    pub event: StreamEvent,
    /// For a durable stream's `items`, delivered to a consumer that persists
    /// (the mobile facade): where the stream resumes once this envelope and
    /// everything before it on the stream is applied. Absent for other
    /// events and streams, and on desktop, which keeps no stream state
    /// across restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<StreamCheckpoint>,
}

/// A durable stream's resume point: a position in the journal of the server
/// `server_id` (its descriptor's id). A consumer that caches a stream
/// commits a batch's items and the batch's last checkpoint for that stream
/// in one transaction, then acknowledges the batch; after a restart it
/// reopens the stream from the checkpoint it committed, so what it received
/// but never committed is sent again and nothing it committed is.
///
/// Positions mean nothing to another server: a stream opened from a
/// checkpoint of a server that no longer answers (reset or reinstalled, so
/// a new id) starts over with a snapshot, and the consumer replaces what it
/// cached under the old id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamCheckpoint {
    pub server_id: String,
    pub after: Cursor,
}

/// A call from the UI: the client adds the command id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClientCall {
    pub command: UiCommand,
    /// The revision the UI last saw of the command's target; the server
    /// refuses the change with `conflict/revision.stale` if it moved on.
    pub expected: Option<noli_ui_api::Cursor>,
}

/// A mutation admitted for dispatch, before anything is sent: the minimal
/// record a consumer stores durably first, so that after its process dies
/// it asks the server what became of the command
/// ([`crate::ServerConnection::operation_status`]) instead of sending a
/// replacement. Only mutations are admitted; reads need no record and
/// ephemeral commands (terminal input) are never journaled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Operation {
    /// The command id the server keys its receipt by, forever.
    pub command_id: CommandId,
    pub machine_id: String,
    /// The server that receives it. Only its receipts can answer for the
    /// command; another server behind the same machine can't.
    pub server_id: String,
    /// The command's name, e.g. `turns.send`.
    pub command: String,
    pub target: OperationTarget,
}

/// What an operation changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OperationTarget {
    Server,
    Settings,
    Project { project_id: String },
    Thread { thread_id: String },
}

impl From<Target> for OperationTarget {
    fn from(target: Target) -> Self {
        match target {
            Target::Server => Self::Server,
            Target::Settings => Self::Settings,
            Target::Project(project_id) => Self::Project { project_id },
            Target::Thread(thread_id) => Self::Thread { thread_id },
        }
    }
}

/// What became of an admitted operation, from its server's receipt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
// Keep boundary payloads inline rather than allocating a box for each result.
#[allow(clippy::large_enum_variant)]
pub enum OperationStatus {
    /// Accepted and still running; ask again.
    Running,
    Succeeded { result: UiCommandResult },
    Failed { error: UiError },
    /// What happened can't be settled from the receipt. Show it and let the
    /// user decide; never resend by itself.
    Uncertain { reason: Uncertainty },
}

/// Why an operation's outcome is uncertain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Uncertainty {
    /// The server has no receipt: it never accepted the command. It may
    /// still have been on its way when the process died, so retry only on
    /// the user's request, by dispatching the same operation again: one
    /// command id runs at most once.
    NotReceived,
    /// It finished (`succeeded` says how) but the server no longer keeps
    /// its result. Dispatching it again runs nothing; read the current state.
    ResultExpired { succeeded: bool },
    /// The machine now answers as another server (`server_id`: reset or
    /// reinstalled), which has no receipts of the old one, so the outcome
    /// is unknowable. Check the current state before doing it again as a new
    /// operation.
    ServerChanged { server_id: String },
}

// Desktop only: the mobile facade publishes its own root without the helper
// administration (`mesh_request`) and the native forge sign-in view.
/// Everything the client crate puts in front of a UI, as one schema root.
#[cfg(feature = "desktop")]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ClientSchemaRoot {
    pub machine: MachineView,
    pub mesh_status: noli_mesh::MeshStatus,
    pub mesh_request: noli_mesh::MeshRequest,
    /// What a pairing QR code encodes (noli#27); a phone decodes it with
    /// the contracts package's `decodePairingHint`.
    pub pairing_hint: noli_mesh::PairingHint,
    /// The desktop's `mesh_pairing_hint` result: a hint with its QR modules.
    pub pairing_hint_code: noli_mesh::PairingHintCode,
    pub envelope: StreamEnvelope,
    pub batch: crate::delivery::StreamBatch,
    pub call: ClientCall,
    pub stream: StreamRequest,
    pub item: StreamItem,
    pub result: UiCommandResult,
    pub error: UiError,
    pub forge_login_view: noli_ui_api::ForgeLoginView,
}

/// The desktop client API's JSON Schema, pretty-printed, with a trailing newline.
#[cfg(feature = "desktop")]
pub fn schema_json() -> String {
    let schema = schemars::schema_for!(ClientSchemaRoot);
    let mut text = serde_json::to_string_pretty(&schema).unwrap_or_default();
    text.push('\n');
    text
}
