use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::ErrorClass;
#[path = "diagnostics_commands.rs"]
mod command_names;
pub use command_names::DiagnosticsCommandName;
#[path = "diagnostics_upstream.rs"]
mod upstream_codes;
pub use upstream_codes::DiagnosticsUpstreamCode;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsFilter {
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub thread_id: Option<String>,
    pub subsystem: Option<DiagnosticsSubsystem>,
    pub limit: Option<u32>,
}

macro_rules! diagnostic_enum {
    ($name:ident { $($variant:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }
    };
}
diagnostic_enum!(DiagnosticsSubsystem { Rpc, Runtime, Gateway, Storage, Client, Mesh, Native, Forge, Editor });
diagnostic_enum!(DiagnosticsLayer { Dispatch, Runtime, Request, Attempt, Client, Ui });
diagnostic_enum!(DiagnosticsTransportCategory { Eof, CloseFrame, IoReset, IoAborted, IoBrokenPipe, IoTimedOut, IoOther, Tls, Protocol, Capacity, ReadFailure });
diagnostic_enum!(DiagnosticsOperation { RpcRead, RpcMutate, RpcRefresh, RpcEphemeral, AgentDispatch, AgentStart, AgentEventPersist, AgentTurnEnd, Recovery, ServerProbe, ServerStart, GatewayRequest, GatewayAttempt, ClientCall, ConnectionState, MeshRequest, UiError, UiUnhandledRejection, UiIpcFailure });
diagnostic_enum!(DiagnosticsOutcome { Started, Succeeded, Failed, Cancelled, Interrupted, Unknown });
diagnostic_enum!(DiagnosticsStatusSource { Reported, Inferred, Unknown });
diagnostic_enum!(DiagnosticsFailureKind { Timeout, Cancelled, Interrupted, Unauthorized, Internal, Upstream });
diagnostic_enum!(DiagnosticsTimeoutPhase { Admission, FirstEvent, StreamIdle, Delivery, Total });
diagnostic_enum!(DiagnosticsUpstreamPhase { HttpResponse, WebsocketHandshake, SseStream, WebsocketStream, Transport, Decode });
diagnostic_enum!(DiagnosticsUpstreamEvent { Error, ResponseFailed, ConnectionClosed, InvalidFrame });
diagnostic_enum!(DiagnosticsConnectionStage { StartingServer, Mesh, Handshake, Connected, Backoff, Failed });
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsStatus {
    pub http_status: Option<u16>,
    pub reported_status: Option<u16>,
    pub upstream_phase: Option<DiagnosticsUpstreamPhase>,
    pub upstream_event: Option<DiagnosticsUpstreamEvent>,
    pub upstream_code: Option<DiagnosticsUpstreamCode>,
    pub upstream_error_type: Option<DiagnosticsUpstreamCode>,
    pub source: DiagnosticsStatusSource,
    pub transport_category: Option<DiagnosticsTransportCategory>,
    pub websocket_close_code: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsEvent {
    pub timestamp_ms: i64,
    pub subsystem: DiagnosticsSubsystem,
    pub layer: DiagnosticsLayer,
    pub operation: DiagnosticsOperation,
    pub command_name: Option<DiagnosticsCommandName>,
    pub outcome: DiagnosticsOutcome,
    pub correlation_id: Option<String>,
    pub thread_id: Option<String>,
    pub request_id: Option<String>,
    pub attempt_id: Option<String>,
    pub binding_id: Option<String>,
    pub upstream_response_id: Option<String>,
    pub machine_id: Option<String>,
    pub duration_ms: Option<u64>,
    pub error_class: Option<ErrorClass>,
    pub failure_kind: Option<DiagnosticsFailureKind>,
    pub timeout_phase: Option<DiagnosticsTimeoutPhase>,
    pub connection_stage: Option<DiagnosticsConnectionStage>,
    pub status: Option<DiagnosticsStatus>,
    pub attempt_number: Option<u32>,
    pub retry: bool,
    pub fallback: bool,
    pub delivered_output: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiagnosticsRetention {
    pub max_age_ms: i64,
    pub max_bytes: u64,
    pub max_events: u32,
    pub oldest_available_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiagnosticsReport {
    pub version: u32,
    pub events: Vec<DiagnosticsEvent>,
    pub capture_until_ms: Option<i64>,
    pub retention: DiagnosticsRetention,
    pub truncated: bool,
}
