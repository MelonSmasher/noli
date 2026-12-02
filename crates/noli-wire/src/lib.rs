//! Noli client/server protocol, boundary D: how a client talks to a
//! `noli-server` over one connection.
//!
//! Modelled on T3 Code's server protocol (MIT, Copyright (c) 2026 T3 Tools
//! Inc.): every machine runs a `noli-server` that owns its state (projects,
//! threads, the journal, settings, agents) and keeps working with no client
//! connected. The Noli app is a client of every server, this device's
//! included, and shows them as one inbox. Where T3 is weak, this protocol
//! fixes it: authorization is re-checked for live connections, retried
//! commands are matched by content as well as id, settings changes are
//! checked against a revision, and every stream is bounded.
//!
//! This crate is the framing; `noli_ui_api` is the meaning (commands,
//! results, streams). Neither does I/O.
//!
//! # Transport
//! HTTP/1.1 and WebSocket over a local Unix socket or an authenticated mesh
//! tunnel. The app-owned Tailscale helper pins and verifies directional Noli
//! application keys before carrying these bytes. The transport determines
//! authentication (see [`AuthDescriptor`]); discovery and pairing are separate
//! from this authenticated RPC protocol.
//!
//! # HTTP
//! - `GET` [`DESCRIPTOR_PATH`] returns a [`ServerDescriptor`] without
//!   authentication, so a client can check what it reached before talking.
//! - `GET` [`WS_PATH`] upgrades to the RPC WebSocket.
//!
//! # WebSocket
//! One JSON [`ClientMessage`] or [`ServerMessage`] per text frame, at most
//! [`Limits::max_message_bytes`]. The set of message types is closed: an
//! unknown type, a malformed message or a broken rule below is a protocol
//! error, and the receiver sends `closing{protocol_error}` and closes. One
//! exception: a client that can't read a `result`, `items` or `end` it
//! correlates (for example a value a newer server added) fails only that
//! call, or cancels only that stream, and keeps the connection.
//! Behaviour beyond version 1 is added only through negotiated features
//! (`hello.features`), so neither side ever receives a message type it
//! doesn't know. The client lists what it understands; the server lists
//! what it implements in its descriptor and answers with the subset of the
//! client's list it also supports in `welcome.features`, and both sides use
//! only that subset. The features, the command families and streams behind
//! them, and the supported version ranges are in [`features`] and
//! [`FEATURES`].
//!
//! ## Handshake
//! The client's first message is `hello`. The server answers `welcome` or
//! `refused`, then closes if it refused. Nothing else is accepted before
//! `welcome`. `welcome` names the authenticated session, its scopes, the
//! limits that apply and the enabled features.
//!
//! ## Requests
//! `request` runs one [`CommandRequest`] under a client-chosen
//! [`RequestId`] and gets exactly one `result`. Results may arrive in any
//! order. A request id must not be in use by another unfinished request or
//! open stream on the connection; once its `result` or `end` has arrived it
//! may be reused, though clients should simply count up. The command's
//! scope must be in the session's scopes, otherwise the result is an `auth`
//! error. The command envelope rules (command ids, expected revisions,
//! receipts) are in
//! `noli_ui_api`.
//!
//! `cancel` ends a request early; its result is then a `cancelled` error,
//! unless it had already finished. Cancelling an accepted mutation doesn't
//! undo it: it finishes, and `commands.status` reports its outcome.
//! Cancelling is never a way to stop an agent; `turns.interrupt` is.
//!
//! `timeout_ms` bounds how long the server works on a request before failing
//! it with `unavailable/request.timeout`; the same mutation rule applies.
//!
//! ## Streams
//! `open` starts a [`StreamRequest`] with an initial `credit`: the number of
//! `items` frames the server may send before the client grants more.
//! The server sends `items` frames and finally `end`. Credit counts
//! `items` frames, not items: a client that stops granting it stops the
//! stream, and only that stream. `open` with `credit: 0` is allowed; nothing
//! is sent until a `credit` arrives.
//!
//! The terminal stream is durable by byte offset: each `output` item is one
//! position (its end offset) and a `reset` replaces everything before it,
//! so a client resuming `after` the end of the last output it rendered gets
//! exactly the bytes it missed. Its backlog is the PTY's bounded output ring;
//! a client that falls behind it gets a `reset{pruned}` instead of an
//! `overflow`.
//!
//! In a durable stream one journal change can produce several items with the
//! same position (a thread's summary and its timeline item, for example). A
//! frame always carries every item of the positions in it, so a position is
//! never split across frames: a client that resumes `after` the last
//! position of the last frame it fully applied misses nothing and gets
//! nothing twice. Because each stream subscribes before it snapshots, items
//! with a position at or below a snapshot's may still follow it; clients
//! drop them. Items without a position (`live`, latest-state values) are
//! always applied.
//!
//! While a stream has no credit, the server buffers its items up to
//! [`Limits::stream_buffer_items`] and [`Limits::stream_buffer_bytes`].
//! Latest-state streams replace a buffered item with a newer one, so they
//! never exceed it. In a thread stream, an unsent `stream_delta` joins the
//! buffered delta right before it when both are for the same message, block
//! and kind, and an unsent cumulative `tool_output` replaces the buffered
//! output of the same call unless that call started or ended, or the agent
//! process changed, after it; nothing merges across a non-live item. A client
//! applying the merged items reaches exactly the state the separate items
//! give. A durable stream that would exceed the limits ends with `overflow`
//! and the last position delivered; the client reopens it from there and
//! gets the whole live state first. A slow client never holds server memory
//! without bound.
//!
//! `cancel` with a stream's id ends it with `end{cancelled}`.
//!
//! ## Liveness
//! Either side may send `ping`; the other answers `pong` with the same
//! nonce. A side that hears nothing for [`Limits::idle_timeout_ms`] closes
//! the connection; clients ping every [`Limits::ping_interval_ms`] when idle.
//! Closing a connection ends its requests and streams; server work started
//! by a mutation continues.
//!
//! ## Closing
//! Before closing, the server sends `closing` with why: shutting down, the
//! session was revoked or expired, or the client broke the protocol. A
//! revoked or expired session's connections close immediately; nothing is
//! authorized from what was checked at connect time alone.

use noli_ui_api::{CommandRequest, Scope, StreamItem, StreamRequest, UiCommandResult, UiError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Wire protocol version: the newest this build speaks
/// ([`MIN_WIRE_VERSION`] is the oldest). Stays at 1 until the MVP is
/// committed.
pub const WIRE_VERSION: u32 = 1;

/// The discovery path.
pub const DESCRIPTOR_PATH: &str = "/.well-known/noli/server";
/// The RPC WebSocket path.
pub const WS_PATH: &str = "/ws";

pub mod features;
pub use features::{
    BASELINE_COMMANDS, BASELINE_STREAMS, Capabilities, FEATURE_FORGE_ACCOUNTS,
    FEATURE_FORGE_APPROVALS, FEATURE_FORGE_READ_CONSENT, FEATURE_FORGE_READS, FEATURE_FORGE_WRITES, FEATURE_GATEWAY,
    FEATURE_GATEWAY_USAGE_PROJECTS, FEATURE_INPUT_ACTIVITY, FEATURE_MESH_CONTROLLERS, FEATURE_PREFERENCES, FEATURE_PROVIDER_CLI_UPDATE_OFFERS, FEATURE_QUEUE, FEATURE_ROSTER_DELTAS,
    FEATURE_TASKS, FEATURE_TERMINAL_STREAM, FEATURES, Feature,
    FeatureDeclaration, MIN_WIRE_VERSION, UpdateRequired, VersionRange,
};

/// What a descriptor without `ui_api_versions` means: it predates the
/// field, and every such server speaks UI API 1 only.
const LEGACY_UI_API_VERSIONS: &[u32] = &[1];

/// Correlates a request or stream with what the server sends for it. Chosen
/// by the client, unique among the connection's unfinished requests and
/// open streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct RequestId(pub u64);

/// What answers at [`DESCRIPTOR_PATH`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServerDescriptor {
    /// Wire versions this server speaks.
    pub wire_versions: Vec<u32>,
    pub server_version: String,
    /// Stable id of this server's state (kept in its data dir), so a client
    /// recognises the same server across addresses and restarts. Journal
    /// positions belong to it.
    pub server_id: String,
    /// The machine's name for display.
    pub label: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub auth: AuthDescriptor,
    /// UI API versions this server speaks. Empty from a server that
    /// predates the field; see [`ServerDescriptor::spoken_ui_api_versions`].
    #[serde(default)]
    pub ui_api_versions: Vec<u32>,
    /// Every feature this server implements (see [`features`]); it enables
    /// the ones a client also offers. Empty from a server that predates
    /// feature advertisement: a client then uses only what `welcome`
    /// granted, never a guess.
    #[serde(default)]
    pub features: Vec<String>,
}

impl ServerDescriptor {
    /// The UI API versions the server speaks: `ui_api_versions`, or UI API
    /// 1 for a server that predates the field.
    pub fn spoken_ui_api_versions(&self) -> &[u32] {
        if self.ui_api_versions.is_empty() {
            LEGACY_UI_API_VERSIONS
        } else {
            &self.ui_api_versions
        }
    }
}

/// How a client can authenticate on the connection it used to fetch the
/// descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthDescriptor {
    /// Accepted methods, in the server's order of preference.
    pub methods: Vec<noli_ui_api::AuthMethod>,
}

/// A credential presented in `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Credential {
    /// A token from the server's token store.
    Bearer { token: String },
}

/// Who the client is, for the session list and logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClientInfo {
    /// e.g. `Noli`.
    pub name: String,
    pub version: String,
    /// The client's machine, e.g. `laptop`.
    pub device: String,
    /// What kind of Noli client this is, as the client presents itself.
    /// Absent from older clients and from tools; a server treats absence as
    /// unknown. Presentation only: it never grants or withholds access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ClientKind>,
}

pub use noli_ui_api::ClientKind;

/// The session a connection runs as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionGrant {
    pub session_id: String,
    pub method: noli_ui_api::AuthMethod,
    pub scopes: Vec<Scope>,
    /// Milliseconds since the Unix epoch; `None` if it doesn't expire.
    pub expires_ms: Option<i64>,
}

/// Limits the server enforces on this connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Limits {
    pub max_message_bytes: u64,
    /// Unfinished requests at once; more fail with `unavailable/limit`.
    pub max_requests: u32,
    /// Open streams at once; more end with `end{failed}`.
    pub max_streams: u32,
    /// Most changes a durable stream replays; beyond that it starts with a
    /// snapshot (`too_many`).
    pub max_replay_items: u32,
    pub stream_buffer_items: u32,
    pub stream_buffer_bytes: u64,
    pub ping_interval_ms: u64,
    pub idle_timeout_ms: u64,
}

impl Limits {
    /// What `noli-server` applies.
    pub const DEFAULT: Limits = Limits {
        max_message_bytes: 64 << 20,
        max_requests: 64,
        max_streams: 64,
        max_replay_items: 10_000,
        stream_buffer_items: 1_000,
        stream_buffer_bytes: 8 << 20,
        ping_interval_ms: 5_000,
        idle_timeout_ms: 20_000,
    };
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
// Keep boundary payloads inline rather than allocating a box for each frame.
#[allow(clippy::large_enum_variant)]
pub enum ClientMessage {
    Hello {
        wire_version: u32,
        client: ClientInfo,
        /// Required unless the connection authenticates by itself (peer
        /// credentials on the server's socket).
        credential: Option<Credential>,
        /// Optional behaviour the client understands (see [`FEATURES`]);
        /// the server enables the ones it also supports.
        features: Vec<String>,
    },
    Request {
        id: RequestId,
        /// Carried into the server's logs and errors' `correlation_id`.
        trace_id: Option<String>,
        timeout_ms: Option<u64>,
        request: CommandRequest,
    },
    Open {
        id: RequestId,
        stream: StreamRequest,
        credit: u32,
    },
    /// Allows `frames` more `items` frames on an open stream.
    Credit {
        id: RequestId,
        frames: u32,
    },
    Cancel {
        id: RequestId,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
// Keep boundary payloads inline rather than allocating a box for each frame.
#[allow(clippy::large_enum_variant)]
pub enum ServerMessage {
    Welcome {
        wire_version: u32,
        server: ServerDescriptor,
        session: SessionGrant,
        limits: Limits,
        /// The `hello.features` the server enabled.
        features: Vec<String>,
    },
    Refused {
        code: RefusedCode,
        message: String,
    },
    Result {
        id: RequestId,
        outcome: Outcome,
    },
    Items {
        id: RequestId,
        items: Vec<StreamItem>,
    },
    End {
        id: RequestId,
        end: StreamEnd,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    /// Sent just before the server closes the connection.
    Closing {
        reason: CloseReason,
        message: String,
    },
}

/// Why the handshake failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RefusedCode {
    /// No wire version in common; see the descriptor's `wire_versions`.
    WireVersion,
    /// No credential, or one the server doesn't accept.
    Unauthenticated,
    /// The credential was revoked or has expired.
    CredentialEnded,
    /// The server is shutting down.
    Unavailable,
    /// The first message wasn't a valid `hello`.
    ProtocolError,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
// Keep boundary payloads inline rather than allocating a box for each result.
#[allow(clippy::large_enum_variant)]
pub enum Outcome {
    Ok { result: UiCommandResult },
    Err { error: UiError },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StreamEnd {
    /// The stream has nothing more to send (its thread was deleted).
    Completed,
    /// The client cancelled it.
    Cancelled,
    /// The client fell too far behind. Reopen with `after: position`.
    Overflow {
        position: noli_ui_api::Cursor,
    },
    Failed {
        error: UiError,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    ShuttingDown,
    SessionRevoked,
    SessionExpired,
    IdleTimeout,
    ProtocolError,
}

/// Serializes a message for one WebSocket text frame.
pub fn encode<T: Serialize>(message: &T) -> Result<String, serde_json::Error> {
    serde_json::to_string(message)
}

/// Parses one WebSocket text frame.
pub fn decode<'a, T: Deserialize<'a>>(text: &'a str) -> Result<T, serde_json::Error> {
    serde_json::from_str(text)
}

/// Everything that crosses boundary D, as one schema root.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct WireSchemaRoot {
    pub client: ClientMessage,
    pub server: ServerMessage,
    pub descriptor: ServerDescriptor,
}

/// The wire protocol's JSON Schema, pretty-printed, with a trailing newline.
pub fn schema_json() -> String {
    let schema = schemars::schema_for!(WireSchemaRoot);
    let mut text = serde_json::to_string_pretty(&schema).unwrap_or_default();
    text.push('\n');
    text
}
