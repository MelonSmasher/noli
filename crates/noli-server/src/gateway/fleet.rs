//! Paired gateway locality regressions. Mesh synchronizes credentials, never inference.

// Unix only: the fake Mesh helper splices half-closed Unix sockets.
#[cfg(all(test, unix))]
#[path = "fleet_tests.rs"]
mod tests;
