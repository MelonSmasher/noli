//! Durable discovery snapshots reuse gateway.db; adapters are process-local.
use std::sync::Arc;

use parking_lot::RwLock;

use crate::accounts::{AccountRecord, AccountState, AccountStore};
use crate::ledger::store::GatewayStore;
use crate::policy::RoutingPolicy;
use crate::provider::{ProviderAdapter, ProviderRegistry};
use crate::store::StoreError;
use crate::pricing::feed::{self, Feed};

use super::resolve::Catalog;

/// Shared catalog source. No credentials or second cache are stored here.
#[derive(Debug)]
pub struct CatalogStore {
    pub(crate) database: Arc<GatewayStore>,
    pub(crate) adapters: RwLock<ProviderRegistry>,
    pricing_feed: RwLock<Option<Arc<Feed>>>,
}

impl CatalogStore {
    /// Uses the gateway's existing durable snapshots and policy.
    pub fn new(database: Arc<GatewayStore>) -> Self {
        Self {
            database,
            adapters: RwLock::new(ProviderRegistry::new()),
            pricing_feed: RwLock::new(None),
        }
    }

    /// Shares the existing refresher so failures mark retained prices stale.
    pub fn set_pricing_feed(&self, feed: Arc<Feed>) {
        *self.pricing_feed.write() = Some(feed);
        self.database.bump_catalog_generation();
    }

    /// Registers the same adapter used by authentication and execution.
    pub fn register(
        &self,
        adapter: Arc<dyn ProviderAdapter>,
    ) -> Result<(), crate::provider::DuplicateProvider> {
        self.adapters.write().register(adapter)
    }
    /// Publishes a validated machine-local provider configuration.
    pub fn replace(&self, adapter: Arc<dyn ProviderAdapter>) {
        self.adapters.write().replace(adapter);
        self.database.bump_catalog_generation();
    }

    /// Shares the registered adapter Arcs with execution, preserving their
    /// credential identity and replay state rather than constructing duplicates.
    pub fn providers(&self) -> ProviderRegistry {
        self.adapters.read().clone()
    }

    /// Keeps discovered settings rows, with a strictly enabled-local serving view.
    /// Call from a blocking task: snapshots use pooled read-only connections.
    pub fn snapshot(&self, now_ms: i64) -> Result<Catalog, super::CatalogError> {
        let policy = self.database.policy()?.policy;
        self.snapshot_with_policy(&policy, now_ms)
    }

    /// Resolves a supplied unified policy using the same discovery snapshot
    /// path, for coherent router publication and pre-publication previews.
    pub fn snapshot_with_policy(
        &self,
        policy: &RoutingPolicy,
        now_ms: i64,
    ) -> Result<Catalog, super::CatalogError> {
        let accounts = self.database.list();
        let mut sources = Vec::new();
        for account in accounts {
            let adapter = self.adapters.read().get(account.family).cloned();
            let Some(adapter) = adapter else {
                continue;
            };
            if let Some(snapshot) = self.database.catalog_snapshot(&account.id)? {
                sources.push((account, snapshot, adapter));
            }
        }
        let mut catalog = Catalog::build(sources, policy, now_ms)?;
        let pricing = if let Some(feed) = self.pricing_feed.read().as_ref() {
            feed.snapshot(now_ms)?
        } else {
            feed::snapshot(&self.database, now_ms)?
        };
        catalog.capture_pricing(&pricing);
        Ok(catalog)
    }

    /// Loads the current policy without maintaining a competing policy store.
    pub fn policy(&self) -> Result<RoutingPolicy, StoreError> {
        Ok(self.database.policy()?.policy)
    }
}

pub(crate) fn enabled(account: &AccountRecord, policy: &RoutingPolicy) -> bool {
    account.state == AccountState::Ready
        && policy
            .accounts
            .get(&account.id)
            .is_none_or(|rule| rule.enabled)
}
