//! The unified routing policy (plan §7.3).
//!
//! One stored structure drives both the Gateway router (#90,
//! `policy/project_router.rs`) and the managed OMP `modelRoles` /
//! `fallbackChains` overlay (#74a, `policy/project_omp.rs`). It syncs
//! fleet-wide as field-path ops with per-machine overrides (plan §6.3).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::canonical::Effort;
use crate::ids::AccountId;
use crate::provider::ProxySpec;
use crate::redact::MapKeys;

macro_rules! policy_name {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wraps the text unchanged.
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// The text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

policy_name!(
    /// A model role (`default`, `smol`, `slow`, `review`, `council-1` through
    /// `council-3`, `title`, `commit`, …), the same names OMP `modelRoles` uses.
    /// Review inherits slow then default; council roles require explicit routes.
    RoleName
);
policy_name!(
    /// A Gateway catalog model id as clients request it (alias or
    /// `provider/model`).
    ModelRef
);
policy_name!(
    /// A model id or `*` wildcard pattern a [`ModelRule`] applies to.
    ModelPattern
);

/// How the router picks an account on a cold pick (plan §7.5).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleMode {
    /// Use subscription allowances with the soonest future reset first.
    #[default]
    ExpiringSoonest,
    /// Spread work so no account runs out first (headroom-weighted WRR).
    Balanced,
    /// Rotate accounts every request (strict round-robin).
    TakeTurns,
    /// Use one account until it hits its limit, then the next (fill-first).
    OneAtATime,
    /// Retained for stored and replicated policies: every mode now uses plan
    /// allowances before paid API keys, so this behaves exactly like Balanced.
    SubscriptionsFirst,
    /// Pace plans so they last until reset.
    SaveForLater,
    /// Pick the cheapest way to run each request.
    LowestCost,
    /// Prefer the quickest-answering account.
    Fastest,
    /// Follow the user's order and weights.
    YourOrder,
}

impl ScheduleMode {
    /// Every mode, in picker order.
    pub const ALL: [ScheduleMode; 9] = [
        ScheduleMode::ExpiringSoonest,
        ScheduleMode::Balanced,
        ScheduleMode::TakeTurns,
        ScheduleMode::OneAtATime,
        ScheduleMode::SubscriptionsFirst,
        ScheduleMode::SaveForLater,
        ScheduleMode::LowestCost,
        ScheduleMode::Fastest,
        ScheduleMode::YourOrder,
    ];
}

/// The model chain for one role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleRoute {
    /// Preferred model.
    pub primary: ModelRef,
    /// Effort applied to the role (`provider/model:effort` in OMP).
    pub effort: Option<Effort>,
    /// Models tried in order when the primary cannot serve.
    pub fallbacks: Vec<ModelRef>,
}

/// When to move to the next model in a role chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FallbackTriggers {
    /// Every account for the model reached its usage limit.
    pub limit_reached: bool,
    /// The model is unavailable (not found, disabled, failing).
    pub unavailable: bool,
    /// Every account for the model is overloaded.
    pub overloaded: bool,
}

impl Default for FallbackTriggers {
    fn default() -> Self {
        Self {
            limit_reached: true,
            unavailable: true,
            overloaded: false,
        }
    }
}

/// Whether to return to the primary model after falling back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchBack {
    /// Return once the primary is available again (OMP `cooldown-expiry`).
    #[default]
    WhenAvailable,
    /// Stay on the fallback (OMP `never`).
    Never,
}

/// Catalog and payload rules for matching models.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRule {
    /// Per-account cap for each resolved upstream model; None is unlimited.
    #[serde(default)]
    pub max_concurrent: Option<u32>,
    /// Provider-hosted tools; None inherits a broader model rule.
    #[serde(default)]
    pub native_tools: Option<crate::provider::NativeToolPolicy>,
    /// Concrete effort choices excluded by this selector; Auto is not an effort.
    #[serde(default)]
    pub disabled_efforts: BTreeSet<Effort>,
    /// Name clients may use instead of the model id.
    pub alias: Option<String>,
    /// Display name in pickers.
    pub display_name: Option<String>,
    /// Excluded from the catalog and from routing.
    pub hidden: bool,
    /// Explicit catalog limits applied after provider discovery.
    #[serde(default)]
    pub capabilities: Option<crate::catalog::CapabilityOverrides>,
    /// Body fields set when the client omitted them, by JSON path.
    pub payload_defaults: BTreeMap<String, serde_json::Value>,
    /// Body fields always set, by JSON path.
    pub payload_overrides: BTreeMap<String, serde_json::Value>,
    /// Body fields removed, by JSON path.
    pub payload_filters: Vec<String>,
    /// Requested effort → upstream effort spelling for this model.
    pub effort_map: BTreeMap<Effort, String>,
}

/// Per-account routing rules.
///
/// `proxy` and `headers` are machine-only: they are rejected for the fleet
/// scope and never shown to the UI. `Debug` hides proxy credentials and
/// header values.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountRule {
    /// Whether the account may serve requests here.
    pub enabled: bool,
    /// Position in "your order" and fill-first (lower first).
    pub order: u32,
    /// Relative share in weighted modes.
    pub weight: u32,
    /// Model prefix that pins requests to this account (`work/claude-…`).
    pub prefix: Option<String>,
    /// Concurrent request cap; `None` is unlimited.
    pub max_concurrent: Option<u32>,
    /// Monthly plan price for value reporting.
    pub monthly_plan_usd: Option<f64>,
    /// Machine-only outbound proxy.
    pub proxy: Option<ProxySpec>,
    /// Machine-only extra headers.
    pub headers: BTreeMap<String, String>,
}

impl Default for AccountRule {
    fn default() -> Self {
        Self {
            enabled: true,
            order: 0,
            weight: 1,
            prefix: None,
            max_concurrent: None,
            monthly_plan_usd: None,
            proxy: None,
            headers: BTreeMap::new(),
        }
    }
}

impl fmt::Debug for AccountRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountRule")
            .field("enabled", &self.enabled)
            .field("order", &self.order)
            .field("weight", &self.weight)
            .field("prefix", &self.prefix)
            .field("max_concurrent", &self.max_concurrent)
            .field("monthly_plan_usd", &self.monthly_plan_usd)
            .field("proxy", &self.proxy)
            .field("headers", &MapKeys(&self.headers))
            .finish()
    }
}

/// How long a request may look for an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patience {
    /// Longest total wait for an account, in seconds (CPA
    /// `max-retry-interval`).
    pub max_wait_s: u32,
    /// Accounts tried per round; `None` tries every candidate (CPA
    /// `max-retry-credentials`).
    pub accounts_per_round: Option<u32>,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            max_wait_s: 30,
            accounts_per_round: None,
        }
    }
}

/// One native handoff from this planning selector to the retained composer implementation model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrewalkPolicy {
    pub enabled: bool,
    pub target: String,
}
impl Default for PrewalkPolicy {
    fn default() -> Self { Self { enabled: false, target: "@smol".into() } }
}

/// Joint model/effort selection; independent from manual native Auto effort.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoModelPolicy {
    pub enabled: bool,
    /// Select Auto Inference by default when creating a new thread.
    #[serde(default = "auto_model_default_for_new_threads")]
    pub default_for_new_threads: bool,
}
impl Default for AutoModelPolicy {
    fn default() -> Self { Self { enabled: true, default_for_new_threads: true } }
}

fn auto_model_default_for_new_threads() -> bool { true }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingPolicy {
    /// Cold-pick account scheduling.
    #[serde(default)]
    pub schedule: ScheduleMode,
    /// Default chat effort, or `auto` to let managed OMP choose dynamically.
    #[serde(default = "default_effort")]
    pub default_effort: String,
    /// Keep a conversation on the same account (affinity).
    pub keep_conversations_together: bool,
    /// Role → model chain.
    pub roles: BTreeMap<RoleName, RoleRoute>,
    /// When a role moves to its next model.
    pub switch_models_when: FallbackTriggers,
    /// Whether to return to the primary model.
    pub switch_back: SwitchBack,
    /// Model rules by pattern.
    pub models: BTreeMap<ModelPattern, ModelRule>,
    /// Exact exposed selectors favored in pickers; never grants routing access.
    #[serde(default)]
    pub favorite_models: BTreeMap<String, bool>,
    /// Native OMP auto-compaction default; thread choices override it.
    #[serde(default = "auto_compaction_default")]
    pub auto_compaction: bool,
    /// Native OMP Extended Context default; off keeps standard-pricing windows.
    #[serde(default)]
    pub extended_context: bool,
    #[serde(default)]
    pub prewalk: PrewalkPolicy,
    /// Signed fleet default with independent machine enablement override.
    #[serde(default)]
    pub auto_model: AutoModelPolicy,
    /// Claude subscriptions only: one elected machine per account asks the
    /// official client for usage and shares the result with the fleet. On by
    /// default, like Codex usage checks. Off stops this machine reading usage;
    /// it still shows results read by machines that have it on.
    #[serde(default = "background_usage_polling_default")]
    pub background_usage_polling: bool,
    /// Every mode serves a model from its subscription accounts first. On, a
    /// model whose subscription accounts are all limited, cooling down or busy
    /// falls back to its API-key (metered) accounts; off, it reports the
    /// subscription limit instead. Models without subscriptions are unaffected.
    #[serde(default = "api_key_fallback_default")]
    pub api_key_fallback: bool,
    /// Account rules by account.
    pub accounts: BTreeMap<AccountId, AccountRule>,
    /// Account search bounds.
    pub patience: Patience,
    /// Enabled image surfaces; shared by HTTP, internal tasks and fleet routing.
    #[serde(default)]
    pub image_generation: crate::images::ImageMode,
}

impl Default for RoutingPolicy {
    fn default() -> Self {
        Self {
            schedule: ScheduleMode::default(),
            keep_conversations_together: true,
            default_effort: default_effort(),
            roles: BTreeMap::new(),
            switch_models_when: FallbackTriggers::default(),
            switch_back: SwitchBack::default(),
            models: BTreeMap::new(),
            favorite_models: BTreeMap::new(),
            auto_compaction: true,
            extended_context: false,
            prewalk: PrewalkPolicy::default(),
            auto_model: AutoModelPolicy::default(),
            background_usage_polling: true,
            api_key_fallback: true,
            accounts: BTreeMap::new(),
            patience: Patience::default(),
            image_generation: crate::images::ImageMode::default(),
        }
    }
}

fn auto_compaction_default() -> bool { true }

fn background_usage_polling_default() -> bool { true }

fn api_key_fallback_default() -> bool { true }

fn default_effort() -> String {
    "auto".into()
}
