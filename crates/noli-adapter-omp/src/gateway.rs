//! Private, process-local gateway capability delivery. No secret is a launch argument.
use noli_protocol::AgentError;
use std::fmt;

/// Owns revocation of a capability when the bridge releases it.
pub trait GatewayLease: Send + Sync {
    fn token(&self) -> &str;
    fn expires_ms(&self) -> i64;
    /// Protocol-2 `gateway.request.register {ompSessionId, facts}` for one
    /// main-loop call of an announced OMP session. Implementations validate
    /// the out-of-band producer facts and return a fresh 43-character URL-safe
    /// reference, session-bound and bounded by the root lifetime and its TTL.
    /// omp-noli carries it only inside the private body tag that ingress
    /// strips. Called without bridge locks; no filesystem/network I/O.
    fn register_request(&self, omp_session: &str, facts: &serde_json::Value) -> Result<String, AgentError>;
    /// Protocol-2 `producer.session`, `producer.branch` and
    /// `producer.compaction` facts for the root-owned producer tree. Same
    /// locking and I/O constraints as `register_request`.
    fn producer_event(&self, method: &str, params: &serde_json::Value) -> Result<(), AgentError>;
}

/// Server-owned attribution and issuance; the adapter never invents core ids.
/// One binding per launched OMP process: every native session the process
/// binds goes through it.
#[async_trait::async_trait]
pub trait GatewayBinding: Send + Sync + fmt::Debug {
    async fn bind(&self, session: &str) -> Result<Box<dyn GatewayLease>, AgentError>;
    /// The OMP process exited (its lease is already released): end any
    /// process-scoped state. Nothing binds through this value afterwards.
    fn process_exited(&self) {}
}
