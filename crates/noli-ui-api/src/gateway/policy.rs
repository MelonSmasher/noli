//! Unified routing policy projected to both the gateway and managed OMP.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleMode {
    #[default]
    ExpiringSoonest,
    Balanced,
    TakeTurns,
    OneAtATime,
    SubscriptionsFirst,
    SaveForLater,
    LowestCost,
    Fastest,
    YourOrder,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "scope", content = "machine_id", rename_all = "snake_case")]
pub enum PolicyScope {
    Fleet,
    #[default]
    /// The answering server's own exceptions. Clients address machines by
    /// transport, never by Gateway identity, so this is how the UI edits one.
    ThisMachine,
    Machine(String),
}

#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PolicyEdit {
    Set {
        field: String,
        value: serde_json::Value,
    },
    Default {
        field: String,
    },
    Inherit {
        field: String,
    },
}

impl std::fmt::Debug for PolicyEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Set { field, .. } => f
                .debug_struct("Set")
                .field("field", field)
                .finish_non_exhaustive(),
            Self::Default { field } => f.debug_struct("Default").field("field", field).finish(),
            Self::Inherit { field } => f.debug_struct("Inherit").field("field", field).finish(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConflictChoice {
    pub author_machine: String,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RoleRouteDto {
    pub primary: String,
    pub effort: Option<String>,
    pub fallbacks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FallbackTriggersDto {
    pub limit_reached: bool,
    pub unavailable: bool,
    pub overloaded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SwitchBack {
    WhenAvailable,
    Never,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct NativeToolPolicy {
    pub x_search: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModelRuleDto {
    #[serde(default)]
    pub max_concurrent: Option<u32>,
    #[serde(default)]
    pub native_tools: Option<NativeToolPolicy>,
    /// Disabled canonical concrete levels. Auto always remains available.
    #[serde(default)]
    pub disabled_efforts: Vec<String>,
    pub alias: Option<String>,
    pub display_name: Option<String>,
    pub hidden: bool,
    #[serde(default)]
    pub capabilities: Option<super::catalog::CapabilityOverrides>,
    pub payload_defaults: BTreeMap<String, serde_json::Value>,
    pub payload_overrides: BTreeMap<String, serde_json::Value>,
    pub payload_filters: Vec<String>,
    pub effort_map: BTreeMap<String, String>,
}

/// Transport credentials and proxy/header internals are deliberately not projected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AccountRuleDto {
    pub enabled: bool,
    pub order: u32,
    pub weight: u32,
    pub prefix: Option<String>,
    pub max_concurrent: Option<u32>,
    pub monthly_plan_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatienceDto {
    pub max_wait_s: u32,
    pub accounts_per_round: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageMode {
    #[default]
    Enabled,
    Disabled,
    EndpointsOnly,
    Passthrough,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrewalkPolicyDto {
    pub enabled: bool,
    pub target: String,
}
impl Default for PrewalkPolicyDto {
    fn default() -> Self { Self { enabled: false, target: "@smol".into() } }
}

/// Each omitted field independently inherits the machine policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrewalkOverride {
    pub enabled: Option<bool>,
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutoModelPolicyDto {
    pub enabled: bool,
    /// Select Auto Inference by default when creating a new thread.
    #[serde(default = "crate::auto_model_enabled_default")]
    pub default_for_new_threads: bool,
}
impl Default for AutoModelPolicyDto {
    fn default() -> Self { Self { enabled: true, default_for_new_threads: true } }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RoutingPolicyDto {
    #[serde(default)]
    pub schedule: ScheduleMode,
    #[serde(default = "crate::default_effort")]
    pub default_effort: String,
    #[serde(default)]
    pub image_generation: ImageMode,
    pub keep_conversations_together: bool,
    pub roles: BTreeMap<String, RoleRouteDto>,
    pub switch_models_when: FallbackTriggersDto,
    pub switch_back: SwitchBack,
    pub models: BTreeMap<String, ModelRuleDto>,
    /// Exact exposed model selectors; presentation only, with independent field edits.
    #[serde(default)]
    pub favorite_models: BTreeMap<String, bool>,
    /// Native OMP auto-compaction default; thread choices override it.
    #[serde(default = "crate::yes")]
    pub auto_compaction: bool,
    /// Native OMP Extended Context default (full window, premium pricing may apply).
    #[serde(default)]
    pub extended_context: bool,
    #[serde(default)]
    pub prewalk: PrewalkPolicyDto,
    #[serde(default)]
    pub auto_model: AutoModelPolicyDto,
    /// Claude subscriptions: one elected machine asks the official client for
    /// each account's usage and shares it. On by default. Off stops this
    /// machine reading usage; it still shows results from machines that read.
    #[serde(default = "crate::yes")]
    pub background_usage_polling: bool,
    /// Subscriptions serve first in every mode. On, a model's API keys serve
    /// once all its subscriptions are limited, cooling down or busy; off, the
    /// subscription limit is reported instead. On by default.
    #[serde(default = "crate::yes")]
    pub api_key_fallback: bool,
    pub accounts: BTreeMap<String, AccountRuleDto>,
    pub patience: PatienceDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyOverride {
    pub field: String,
    pub machine_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyConflictOption {
    pub value_label: String,
    pub author_label: String,
    pub author_machine: String,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyConflict {
    pub scope: PolicyScope,
    pub field: String,
    pub options: Vec<PolicyConflictOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RolePreview {
    pub suggested: bool,
    pub role_label: String,
    pub model_label: String,
    pub account_label: String,
    pub fallback_labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyView {
    pub revision: u64,
    pub policy: RoutingPolicyDto,
    /// Shared defaults before this machine's exceptions are applied.
    pub fleet_policy: RoutingPolicyDto,
    pub scope: PolicyScope,
    pub overrides: Vec<PolicyOverride>,
    pub conflicts: Vec<PolicyConflict>,
    pub preview: Vec<RolePreview>,
}
