//! Durable per-account discovery, policy resolution and caller-scoped projection.
pub mod discover;
pub mod context_pricing;
pub mod list;
pub mod resolve;
pub mod store;

pub use discover::DiscoveryWorker;
pub use list::{
    CatalogModel, CatalogSource, CatalogProjection, ModelObject, ModelsList, ProviderModelConfig,
    ProviderProjection,
};
pub use resolve::{Catalog, ResolvedModel};
pub use store::CatalogStore;

use serde::{Deserialize, Serialize};

/// Explicit per-model overrides, applied after provider discovery. Omission
/// preserves the discovered value; zero is rejected rather than guessed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityOverrides {
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u32>,
}
impl CapabilityOverrides {
    fn apply(&self, caps: &mut crate::provider::ModelCapabilities) {
        if self.context_window.is_some() {
            caps.context_window = self.context_window;
        }
        if self.max_output_tokens.is_some() {
            caps.max_output_tokens = self.max_output_tokens;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogError {
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    #[error("catalog selector is ambiguous: {0}")]
    Collision(String),
    #[error("invalid catalog policy: {0}")]
    InvalidPolicy(&'static str),
    #[error(transparent)]
    Gateway(#[from] crate::canonical::GatewayError),
}
