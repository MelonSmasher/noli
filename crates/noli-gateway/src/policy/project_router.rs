//! Immutable router projection. Catalog resolution is the only source of model identities.
use std::{collections::BTreeMap, sync::Arc};

use crate::{
    caller::{CallerIdentity, CallerKind},
    ids::AccountId,
    policy::{AccountRule, ModelRef, RoleName, RoutingPolicy, ScheduleMode},
    provider::{Channel, ModelCapabilities, ProviderFamily},
};

/// A resolved catalog entry, independent of the catalog refresh mechanism.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteModel {
    pub selector: String,
    pub upstream_model: String,
    pub account: AccountId,
    pub family: ProviderFamily,
    pub channel: Channel,
    pub capabilities: ModelCapabilities,
    pub prefix_pinned: bool,
    /// Effective per-model cap; absent means only the account cap applies.
    pub max_concurrent: Option<u32>,
}

#[derive(Debug, Clone, Copy)]
pub struct AffinityConfig {
    pub enabled: bool,
    pub ttl_ms: i64,
}

#[derive(Debug, Clone)]
pub struct RouterConfig {
    pub policy: Arc<RoutingPolicy>,
    /// The exact catalog used by execution for this policy generation.
    pub catalog: Arc<crate::catalog::Catalog>,
    pub mode: ScheduleMode,
    pub affinity: AffinityConfig,
    pub rounds: u32,
    pub models: BTreeMap<String, Vec<RouteModel>>,
}

impl RouterConfig {
    /// Entries must already have passed catalog exclusion/capability validation.
    /// Account enablement is enforced here again so a stale catalog cannot widen policy.
    pub fn compile(policy: RoutingPolicy, entries: impl IntoIterator<Item = RouteModel>) -> Self {
        let mut models = BTreeMap::<String, Vec<RouteModel>>::new();
        for entry in entries {
            if policy
                .accounts
                .get(&entry.account)
                .is_some_and(|rule| !rule.enabled || rule.weight == 0)
            {
                continue;
            }
            models
                .entry(entry.selector.clone())
                .or_default()
                .push(entry);
        }
        for entries in models.values_mut() {
            entries.sort_by(|a, b| a.account.cmp(&b.account));
            entries.dedup_by(|a, b| a.account == b.account && a.upstream_model == b.upstream_model);
        }
        Self {
            catalog: Arc::new(crate::catalog::Catalog::default()),
            mode: policy.schedule,
            affinity: AffinityConfig {
                enabled: policy.keep_conversations_together,
                ttl_ms: 3_600_000,
            },
            rounds: 3,
            policy: Arc::new(policy),
            models,
        }
    }

    pub fn from_catalog(
        policy: RoutingPolicy,
        catalog: crate::catalog::Catalog,
        now_ms: i64,
    ) -> Self {
        let scope = crate::caller::TokenScope {
            models: None,
            budget_usd_micros: None,
            expires_ms: i64::MAX,
        };
        let mut entries = Vec::new();
        for model in catalog.models().into_iter().filter(|model| model.available) {
            if let Ok(resolved) = catalog.resolve(&model.id, &scope, now_ms) {
                entries.extend(resolved.iter().map(|entry| RouteModel {
                    selector: entry.requested_model.clone(),
                    upstream_model: entry.upstream_model.clone(),
                    account: entry.account.clone(),
                    family: entry.family,
                    channel: entry.channel.clone(),
                    capabilities: entry.capabilities.clone(),
                    prefix_pinned: entry.prefix_pinned,
                    max_concurrent: entry.rule.max_concurrent,
                }));
            }
        }
        let mut config = Self::compile(policy, entries);
        config.catalog = Arc::new(catalog);
        config
    }

    pub fn account_rule(&self, account: &AccountId) -> &AccountRule {
        static DEFAULT: std::sync::LazyLock<AccountRule> =
            std::sync::LazyLock::new(AccountRule::default);
        self.policy.accounts.get(account).unwrap_or(&DEFAULT)
    }

    /// Managed OMP owns its model substitution, including remotely forwarded sessions.
    pub fn fallbacks(&self, role: &RoleName, caller: &CallerIdentity) -> &[ModelRef] {
        fn managed(caller: &CallerIdentity) -> bool {
            match &caller.kind {
                CallerKind::ManagedSession { .. } => true,
                CallerKind::Remote { origin, .. } => managed(origin),
                CallerKind::Background { .. } => false,
            }
        }
        if managed(caller) {
            return &[];
        }
        super::resolve_role(&self.policy, role, |model| {
            caller
                .scope
                .models
                .as_ref()
                .is_none_or(|scope| scope.contains(model.as_str()))
                && self
                    .models
                    .get(model.as_str())
                    .is_some_and(|models| !models.is_empty())
        })
        .map_or(&[], |route| route.fallbacks.as_slice())
    }
}
