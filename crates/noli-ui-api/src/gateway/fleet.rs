//! Domain grants and reserved Mesh-only gateway exchange envelopes.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub enum GatewayDomain {
    #[serde(rename = "gateway.policy")]
    Policy,
    #[serde(rename = "gateway.usage")]
    Usage,
    #[serde(rename = "gateway.secrets")]
    Secrets,
    /// Legacy grant retained for persisted journal compatibility; never serves requests.
    #[serde(rename = "gateway.serve")]
    Serve,
}

/// One paired machine's gateway domains, as the grants UI shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FleetGrantView {
    pub peer: String,
    pub machine_label: String,
    pub domains: Vec<GatewayDomain>,
    pub online: bool,
}

/// Why a paired machine may or may not join this host's Gateway replica, which
/// carries fleet credentials, policy, usage and telemetry (noli#205). Only the
/// host decides; a peer's own claims never do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FleetReplicaBasis {
    /// This host paired outward to control that machine.
    OutgoingServer,
    /// This host's owner allowed this incoming controller to replicate.
    HostApproved,
    /// An incoming controller the host has not allowed, such as a phone. It can
    /// still use this machine but never receives fleet credentials or settings.
    ControllerOnly,
}

/// One paired Mesh peer's replica eligibility on this host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FleetReplicaView {
    pub peer: String,
    pub machine_label: String,
    pub basis: FleetReplicaBasis,
    /// The peer is an incoming controller, so the host may change its decision.
    pub controller: bool,
    /// Fleet sync was attempted and refused because the host has not allowed
    /// it (noli#142). On an outgoing server, that server refused this device;
    /// on an incoming controller, this host refused it recently. Never shown
    /// as fleet sync on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refused: bool,
}

/// Reserved replication envelope. GW-SYNC owns its signed, bounded payload.
/// This is transport-only, not a user-facing status result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct GatewaySyncPayload(pub serde_json::Value);

