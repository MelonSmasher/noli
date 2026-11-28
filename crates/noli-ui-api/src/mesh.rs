//! Host-local views of this machine's Noli Mesh controllers (noli#325).
//!
//! The Mesh helper's status says who may control this machine. These views
//! add what the server observed of each controller, so a device list can
//! tell a phone from a desktop that is also a server.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The application a client runs as, as it presents itself in `hello`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    /// The Noli desktop app, whose machine also runs a Noli server.
    Desktop,
    /// Noli Mobile: a controller-only phone or tablet. It never accepts
    /// incoming controllers and runs no server.
    Mobile,
}

/// What this machine can tell about a paired Mesh device's role. Derived
/// fail-closed: a role is claimed only from positive evidence, so nothing
/// offers pairing with, or lists as a server, a device that can't serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MeshPeerRole {
    /// Advertises Noli server ingress: this machine's Mesh discovery reached
    /// its server under the same application key. It can be paired with
    /// and controlled, and may also control this machine.
    ServerCapable,
    /// A known Noli Mobile controller with no server ingress. It can only
    /// control servers; there is nothing on it to pair with.
    ClientOnly,
    /// Neither: for example a controller whose server this machine hasn't
    /// reached, or one that hasn't connected since it was paired.
    Unknown,
}

/// One controller allowed to control this machine, with what this server
/// observed of it. `mesh.controllers` is host-local: Mesh callers are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeshControllerView {
    /// The controller's application key, as in Mesh status `controllers`.
    pub controller_id: String,
    pub role: MeshPeerRole,
    /// The kind its latest authenticated connection presented.
    pub kind: Option<ClientKind>,
    /// Its latest connection's client, e.g. `Noli 0.9.0 on Alex's iPhone`.
    pub client: Option<String>,
    /// An authenticated connection from it is open now.
    pub connected: bool,
    /// Milliseconds since the Unix epoch when its last connection closed;
    /// `None` if it hasn't connected to this server since it was paired.
    pub last_seen_ms: Option<i64>,
}
