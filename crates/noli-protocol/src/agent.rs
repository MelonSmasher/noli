//! The in-process form of the protocol, and the wire envelope for the
//! child-process form. Both carry the same `Operation`, `OperationResult` and
//! `AgentEvent` values.

use futures::stream::BoxStream;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::message::{AdapterInfo, AgentEvent, Operation, OperationResult};

/// Protocol version. Stays at 1 until the MVP is committed: pre-MVP changes are
/// not version bumps. After that, increment only for breaking changes.
pub const PROTOCOL_VERSION: u32 = 1;

/// Errors an adapter reports for an operation. Classes match ARCHITECTURE.md
/// section 9 for the subset an adapter can produce.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[serde(tag = "class", rename_all = "snake_case")]
pub enum AgentError {
    #[error("invalid input: {message}")]
    Input { message: String },
    #[error("capability unavailable: {message}")]
    Capability { message: String },
    #[error("conflict: {message}")]
    Conflict { message: String },
    #[error("agent error: {message}")]
    Agent { message: String },
    #[error("transport error: {message}")]
    Transport { message: String },
    #[error("internal adapter error: {message}")]
    Internal { message: String },
    #[error("{code}: {message}")]
    Child { code: String, message: String },
}

/// `AgentError::Child` code for a resume whose native session no longer
/// exists or is not the session the handle names. Only this outcome means a
/// binding is lost; every other resume failure leaves it resumable.
pub const SESSION_GONE: &str = "session_gone";

/// The in-process adapter interface. A child-process adapter is reached through
/// `noli-adapter-stdio`, which implements this same trait over the wire.
///
/// Rules (ARCHITECTURE.md section 1): adapters never retry non-idempotent
/// operations themselves, never interpret the core's workspace decisions, and
/// tag every event with native identifiers.
#[async_trait::async_trait]
pub trait Agent: Send + Sync {
    fn info(&self) -> AdapterInfo;

    async fn execute(&self, operation: Operation) -> Result<OperationResult, AgentError>;

    /// Events for the current session. Ends when the session ends.
    fn events(&self) -> BoxStream<'static, AgentEvent>;
}

/// Correlates a request with its response on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct RequestSeq(pub u64);

/// Messages from the core to a child-process adapter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostFrame {
    Hello {
        protocol_version: u32,
    },
    Request {
        seq: RequestSeq,
        operation: Operation,
    },
}

/// Messages from a child-process adapter to the core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdapterFrame {
    Hello { info: AdapterInfo },
    Response { seq: RequestSeq, outcome: Outcome },
    Event { event: AgentEvent },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Ok { result: OperationResult },
    Err { error: AgentError },
}

impl From<Result<OperationResult, AgentError>> for Outcome {
    fn from(value: Result<OperationResult, AgentError>) -> Self {
        match value {
            Ok(result) => Outcome::Ok { result },
            Err(error) => Outcome::Err { error },
        }
    }
}

impl From<Outcome> for Result<OperationResult, AgentError> {
    fn from(value: Outcome) -> Self {
        match value {
            Outcome::Ok { result } => Ok(result),
            Outcome::Err { error } => Err(error),
        }
    }
}
