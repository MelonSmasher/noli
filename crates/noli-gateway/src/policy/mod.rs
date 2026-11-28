//! Routing policy. The stored structure is [`model`]; its router projection
//! (`project_router.rs`) is owned by #90 and its managed OMP projection
//! (`project_omp.rs`) by #74a.

pub mod model;
pub mod project_router;
pub mod replicate;
mod resolve;
pub mod settings;

pub use model::{
    AccountRule, FallbackTriggers, ModelPattern, ModelRef, ModelRule, Patience, RoleName,
    PrewalkPolicy, RoleRoute, RoutingPolicy, ScheduleMode, SwitchBack,
};
pub use resolve::resolve_role;

/// Prescribed native roles exposed by Noli; users configure routes, not identities.
pub const MODEL_ROLES: &[&str] = &[
    "default", "smol", "slow", "plan", "judge", "vision", "task", "advisor",
    "review", "council-1", "council-2", "council-3",
    "tiny", "memory", "commit", "title",
];
