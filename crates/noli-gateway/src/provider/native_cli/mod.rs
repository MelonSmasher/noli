//! Official subscription clients. OMP remains the sole agent runtime.
mod adapter;
mod host;

pub use adapter::NativeAdapter;
pub use host::{MAX_NATIVE_LOGINS, NativeClientHost, NativeRuntime, NativeRuntimeResolver};

/// Set only by authenticated ingress, never from provider/request headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContext {
    pub session: String,
    pub purpose: RequestPurpose,
    /// Managed ingress verified the actual OMP dispatch-session cache key or
    /// its authenticated conversation-side owner's key. Official Codex owns
    /// native cache affinity; arbitrary explicit keys reject.
    pub omit_omp_cache_key: bool,
    /// Managed ingress verified exact session-only metadata against the
    /// authenticated OMP producer. Official Claude owns upstream metadata.
    pub omit_omp_session_metadata: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestPurpose {
    Main,
    Subagent,
    Compaction,
    Auxiliary,
}
