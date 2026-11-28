//! Private, local control IPC for the independently supervised `noli-mesh`
//! helper. The helper owns enrollment, directional grants, TLS identities and
//! network connections; this crate never dials a peer address itself.
//!
//! The control endpoint is named by its socket path and reached through
//! [`noli_platform::ipc`]: a Unix socket, or on Windows the current-user
//! named pipe derived from that path.

use std::path::{Path, PathBuf};
use std::time::Duration;

use noli_platform::ipc::{Endpoint, LocalStream};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

mod pairing_hint;
pub use pairing_hint::{
    PAIRING_HINT_LIFETIME_MS, PAIRING_HINT_MAX_BYTES, PAIRING_HINT_NAME_MAX_CHARS, PAIRING_HINT_VERSION,
    PairingHint, PairingHintCode, PairingHintError, display_name,
};

const MAX_MESSAGE_BYTES: usize = 1 << 20;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);

/// Mesh Core 0.2 never uploads Tailscale client logs, so a tailnet that
/// requires network flow (audit) logs refuses the node. The helper reports this
/// state with an actionable `error`; it is terminal for that run, and
/// reconnecting only repeats the refusal. Disconnect, then connect re-checks
/// after the tailnet admin changes the policy.
pub const STATE_POLICY_REQUIRES_LOGS: &str = "policy_requires_logs";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeshStatus {
    pub enabled: bool,
    pub state: String,
    pub auth_url: Option<String>,
    pub error: Option<String>,
    pub instance_id: String,
    pub name: String,
    pub peers: Vec<MeshPeer>,
    pub servers: Vec<PairedServer>,
    pub controllers: Vec<Controller>,
    pub pairings: Vec<Pairing>,
    #[serde(default)]
    pub context_api: u32,
}

impl MeshStatus {
    /// An initial display state, not a claim about the running helper.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            state: "disabled".into(),
            auth_url: None,
            error: None,
            instance_id: String::new(),
            name: String::new(),
            peers: Vec::new(),
            servers: Vec::new(),
            controllers: Vec::new(),
            pairings: Vec::new(),
            context_api: 0,
        }
    }

    /// See [`STATE_POLICY_REQUIRES_LOGS`]: surface `error`, never retry.
    pub fn policy_requires_logs(&self) -> bool {
        self.state == STATE_POLICY_REQUIRES_LOGS
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeshPeer {
    pub peer_id: String,
    pub instance_id: String,
    pub name: String,
    pub online: bool,
    pub paired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PairedServer {
    pub instance_id: String,
    pub peer_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Controller {
    pub controller_id: String,
    pub name: String,
    pub created_ms: i64,
    #[serde(default)]
    pub generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Pairing {
    pub request_id: String,
    pub peer_id: String,
    pub instance_id: String,
    pub name: String,
    pub direction: String,
    pub code: String,
    pub state: String,
    pub expires_ms: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum MeshRequest {
    Status,
    Login,
    Disconnect,
    Logout,
    Discover,
    PairStart { peer_id: String },
    PairConfirm { request_id: String },
    PairApprove { request_id: String },
    PairReject { request_id: String },
    Revoke { controller_id: String },
    Forget { instance_id: String },
    Dial { instance_id: String },
}

/// Authenticated public SSH host identity returned by the paired helper.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshInfo {
    pub host_key: String,
}

// Deliberately private: these operations are not UI mesh management commands.
#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum SshRequest<'a> {
    SshInfo { instance_id: &'a str },
    SshDial { instance_id: &'a str },
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ContextRequest<'a> {
    ContextRequest {
        instance_id: &'a str,
        payload: &'a serde_json::Value,
    },
}

/// Errors deliberately omit raw responses and operating-system details. A
/// helper rejection is already a nonsecret protocol message, bounded here too.
#[derive(Debug, thiserror::Error)]
pub enum MeshError {
    #[error("The Noli mesh helper is unavailable. Local projects are still available.")]
    Unavailable,
    #[error("The Noli mesh helper did not respond in time.")]
    Timeout,
    #[error("The Noli mesh helper returned an invalid control response.")]
    InvalidResponse,
    #[error("The Noli mesh control request is too large.")]
    RequestTooLarge,
    #[error("The Noli mesh helper returned an oversized control response.")]
    ResponseTooLarge,
    #[error("{0}")]
    Rejected(String),
}

impl MeshError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable => "mesh.unavailable",
            Self::Timeout => "mesh.timeout",
            Self::Rejected(_) => "mesh.rejected",
            Self::InvalidResponse | Self::ResponseTooLarge => "mesh.protocol",
            Self::RequestTooLarge => "mesh.request_too_large",
        }
    }

    pub fn transient(&self) -> bool {
        // A disabled helper or offline paired server may come back without
        // editing the registry. The helper always enforces the grant on dial.
        matches!(self, Self::Unavailable | Self::Timeout | Self::Rejected(_))
    }
}

#[derive(Debug, Clone)]
pub struct MeshClient {
    endpoint: Endpoint,
}

impl MeshClient {
    pub fn new(socket: PathBuf) -> Self {
        Self { endpoint: Endpoint::new(socket) }
    }

    /// The control socket path the endpoint is named by.
    pub fn socket_path(&self) -> &Path {
        self.endpoint.path()
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub async fn status(&self) -> Result<MeshStatus, MeshError> {
        serde_json::from_value(self.request(MeshRequest::Status).await?)
            .map_err(|_| MeshError::InvalidResponse)
    }

    pub async fn request(&self, request: MeshRequest) -> Result<serde_json::Value, MeshError> {
        self.control_request(&request).await
    }

    /// Requests only the scoped inspect/check/read/confirm endpoint; no pairing or RPC
    /// tunnel is created. Dropping this future closes its cancellation socket.
    pub async fn context_request(
        &self,
        instance_id: &str,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value, MeshError> {
        self.control_request(&ContextRequest::ContextRequest { instance_id, payload })
            .await
    }

    pub async fn ssh_info(&self, instance_id: &str) -> Result<SshInfo, MeshError> {
        serde_json::from_value(
            self.control_request(&SshRequest::SshInfo { instance_id })
                .await?,
        )
        .map_err(|_| MeshError::InvalidResponse)
    }

    /// SSH bytes travel only over the helper's authenticated mesh tunnel.
    pub async fn dial_ssh(&self, instance_id: &str) -> Result<LocalStream, MeshError> {
        self.dial_request(&SshRequest::SshDial { instance_id })
            .await
    }

    async fn control_request(
        &self,
        request: &impl Serialize,
    ) -> Result<serde_json::Value, MeshError> {
        tokio::time::timeout(CONTROL_TIMEOUT, async {
            let mut stream = self.send(request).await?;
            let mut line = Vec::new();
            // This connection is not returned to a caller, so buffering here
            // is safe. Taking before read_until bounds even a missing newline.
            BufReader::new((&mut stream).take((MAX_MESSAGE_BYTES + 1) as u64))
                .read_until(b'\n', &mut line)
                .await
                .map_err(|_| MeshError::Unavailable)?;
            decode_response(&line)
        })
        .await
        .map_err(|_| MeshError::Timeout)?
    }

    /// Opens one authenticated stream to an outgoing paired server. Read only
    /// the control line: the next byte can already be server HTTP/WebSocket
    /// traffic and must remain in the returned stream.
    pub async fn dial(&self, instance_id: &str) -> Result<LocalStream, MeshError> {
        self.dial_request(&MeshRequest::Dial {
            instance_id: instance_id.into(),
        })
        .await
    }

    async fn dial_request(&self, request: &impl Serialize) -> Result<LocalStream, MeshError> {
        tokio::time::timeout(CONTROL_TIMEOUT, async {
            let mut stream = self.send(request).await?;
            let mut line = Vec::with_capacity(64);
            loop {
                // Only the tiny dial envelope is read this way. Buffered
                // status responses above do not pay a syscall per byte.
                let byte = stream
                    .read_u8()
                    .await
                    .map_err(|_| MeshError::InvalidResponse)?;
                line.push(byte);
                if line.len() > MAX_MESSAGE_BYTES {
                    return Err(MeshError::ResponseTooLarge);
                }
                if byte == b'\n' {
                    break;
                }
            }
            if !decode_response(&line)?.is_null() {
                return Err(MeshError::InvalidResponse);
            }
            Ok(stream)
        })
        .await
        .map_err(|_| MeshError::Timeout)?
    }

    async fn send(&self, request: &impl Serialize) -> Result<LocalStream, MeshError> {
        let mut bytes = serde_json::to_vec(request).map_err(|_| MeshError::RequestTooLarge)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(MeshError::RequestTooLarge);
        }
        let mut stream = noli_platform::ipc::connect(&self.endpoint)
            .await
            .map_err(|_| MeshError::Unavailable)?;
        stream
            .write_all(&bytes)
            .await
            .map_err(|_| MeshError::Unavailable)?;
        Ok(stream)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlResponse {
    ok: bool,
    #[serde(default, deserialize_with = "present_value")]
    value: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present_value")]
    error: Option<serde_json::Value>,
}

// Unlike Option's normal decoder, keep explicit null distinct from a missing
// field so malformed success/error envelopes never become successful dials.
fn present_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

fn decode_response(line: &[u8]) -> Result<serde_json::Value, MeshError> {
    if line.len() > MAX_MESSAGE_BYTES {
        return Err(MeshError::ResponseTooLarge);
    }
    if line.last() != Some(&b'\n') {
        return Err(MeshError::InvalidResponse);
    }
    let response: ControlResponse =
        serde_json::from_slice(line).map_err(|_| MeshError::InvalidResponse)?;
    match (response.ok, response.value, response.error) {
        (true, Some(value), None) => Ok(value),
        (false, None, Some(serde_json::Value::String(message)))
            if !message.is_empty()
                && message.len() <= 1024
                && !message.chars().any(char::is_control) =>
        {
            Err(MeshError::Rejected(message))
        }
        _ => Err(MeshError::InvalidResponse),
    }
}
