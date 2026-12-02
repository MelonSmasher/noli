//! Gateway UI boundary: human status, labels, explicit effects and scopes.
use crate::{CommandMeta, Effect, Scope, Target};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub mod accounts;
pub use accounts::*;
pub mod login;
pub use login::*;
pub mod keys;
pub use keys::*;
pub mod policy;
pub use policy::*;
pub mod usage;
pub use usage::*;
pub mod pricing;
pub use pricing::*;
pub mod catalog;
pub use catalog::*;
pub mod comparison;
pub use comparison::*;
pub mod fleet;
pub use fleet::*;
pub mod live;
pub use live::*;

/// Closed operation inventory; credential inputs never receive durable receipts.
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op")]
pub enum GatewayRequest {
    #[serde(rename = "accounts.list")]
    AccountsList,
    /// Machine-local compatible endpoint declarations, editable without credentials.
    #[serde(rename = "compatible.get")]
    CompatibleGet,
    #[serde(rename = "compatible.set")]
    CompatibleSet { configuration: String },
    #[serde(rename = "accounts.update")]
    AccountsUpdate {
        account_id: String,
        label: Option<String>,
        enabled: Option<bool>,
        order: Option<u32>,
        weight: Option<u32>,
        sync: Option<SyncChoice>,
    },
    #[serde(rename = "accounts.remove")]
    AccountsRemove {
        account_id: String,
        everywhere: bool,
    },
    /// Claude subscription shown as usage-limited: let this machine's next
    /// request recheck it now (one fleet-leased real request) and, with
    /// background usage polling on, run the elected owner's next usage read.
    #[serde(rename = "accounts.check_now")]
    AccountsCheckNow { account_id: String },
    #[serde(rename = "login.providers")]
    LoginProviders,
    #[serde(rename = "login.start")]
    LoginStart {
        provider: LoginProvider,
        reconnect_account: Option<String>,
        sync: SyncChoice,
    },
    #[serde(rename = "login.cancel")]
    LoginCancel { login_id: String },
    /// Ephemeral private input for the exact active native sign-in attempt.
    #[serde(rename = "login.input")]
    LoginInput { login_id: String, code: KeySecret },
    #[serde(rename = "keys.check")]
    KeysCheck {
        secret: KeySecret,
        provider: Option<ProviderKind>,
        base_url: Option<String>,
        /// Anthropic workspace (`wrkspc_…`) for an organization-scoped key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<String>,
    },
    #[serde(rename = "keys.add")]
    KeysAdd {
        secret: KeySecret,
        provider: ProviderKind,
        label: Option<String>,
        base_url: Option<String>,
        sync: SyncChoice,
        /// Anthropic workspace (`wrkspc_…`) for an organization-scoped key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<String>,
    },
    #[serde(rename = "policy.get")]
    PolicyGet {
        #[serde(default)]
        scope: PolicyScope,
    },
    #[serde(rename = "policy.set")]
    PolicySet {
        expected: u64,
        scope: PolicyScope,
        edit: PolicyEdit,
    },
    #[serde(rename = "policy.resolve")]
    PolicyResolve {
        field: String,
        choose: ConflictChoice,
    },
    #[serde(rename = "policy.preview")]
    PolicyPreview {
        scope: PolicyScope,
        edit: PolicyEdit,
    },
    #[serde(rename = "policy.conflicts")]
    PolicyConflicts,
    #[serde(rename = "catalog.list")]
    CatalogList {
        #[serde(default)]
        scope: PolicyScope,
    },
    /// Current answering-machine candidates and shared server-computed frontier.
    #[serde(rename = "models.comparison")]
    ModelsComparison,
    #[serde(rename = "usage.overview")]
    UsageOverview { query: UsageQuery },
    #[serde(rename = "usage.breakdown")]
    UsageBreakdown {
        query: UsageQuery,
        by: Dimension,
        limit: u32,
    },
    #[serde(rename = "usage.series")]
    UsageSeries {
        query: UsageQuery,
        bucket: UsageBucket,
    },
    #[serde(rename = "usage.requests")]
    UsageRequests {
        query: UsageQuery,
        before: Option<RequestCursor>,
        #[serde(deserialize_with = "usage::request_limit")]
        #[schemars(range(max = 200))]
        limit: u32,
    },
    #[serde(rename = "usage.messages")]
    UsageMessages {
        thread_id: String,
        response_ids: Vec<String>,
    },
    /// Names, repositories and icons of up to 64 usage project rows, by row key.
    #[serde(rename = "usage.projects")]
    UsageProjects {
        #[serde(deserialize_with = "usage::project_keys")]
        #[schemars(length(max = 64))]
        keys: Vec<String>,
    },
    #[serde(rename = "pricing.list")]
    PricingList { model: Option<String> },
    #[serde(rename = "pricing.set")]
    PricingSet {
        model: String,
        rates: RatesInput,
        effective_from_ms: i64,
    },
    #[serde(rename = "pricing.refresh")]
    PricingRefresh,
    #[serde(rename = "fleet.grants")]
    FleetGrants,
    #[serde(rename = "fleet.grant")]
    FleetGrant {
        peer: String,
        domains: Vec<GatewayDomain>,
    },
    #[serde(rename = "fleet.revoke")]
    FleetRevoke {
        peer: String,
        domains: Vec<GatewayDomain>,
    },
    /// Every paired Mesh peer and whether it may replicate with this host.
    #[serde(rename = "fleet.replicas")]
    FleetReplicas,
    /// Host-local only: allow or stop an incoming controller's replication.
    /// Refused for Mesh callers, including the controller itself.
    #[serde(rename = "fleet.replica")]
    FleetReplica { peer: String, replicate: bool },
}

impl std::fmt::Debug for GatewayRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AccountsList => f.write_str("AccountsList"),
            Self::CompatibleGet => f.write_str("CompatibleGet"),
            Self::CompatibleSet { .. } => f.write_str("CompatibleSet"),
            Self::AccountsUpdate {
                account_id,
                label,
                enabled,
                order,
                weight,
                sync,
            } => f
                .debug_struct("AccountsUpdate")
                .field("account_id", account_id)
                .field("label", label)
                .field("enabled", enabled)
                .field("order", order)
                .field("weight", weight)
                .field("sync", sync)
                .finish(),
            Self::AccountsRemove {
                account_id,
                everywhere,
            } => f
                .debug_struct("AccountsRemove")
                .field("account_id", account_id)
                .field("everywhere", everywhere)
                .finish(),
            Self::AccountsCheckNow { account_id } => f
                .debug_struct("AccountsCheckNow")
                .field("account_id", account_id)
                .finish(),
            Self::LoginProviders => f.write_str("LoginProviders"),
            Self::LoginStart {
                provider,
                reconnect_account,
                sync,
            } => f
                .debug_struct("LoginStart")
                .field("provider", provider)
                .field("reconnect_account", reconnect_account)
                .field("sync", sync)
                .finish(),
            Self::LoginCancel { login_id } => f
                .debug_struct("LoginCancel")
                .field("login_id", login_id)
                .finish(),
            Self::LoginInput { login_id, .. } => f
                .debug_struct("LoginInput")
                .field("login_id", login_id)
                .finish_non_exhaustive(),
            // An endpoint URL may carry credentials in userinfo, path, query or fragment.
            Self::KeysCheck {
                secret,
                provider,
                base_url,
                workspace_id,
            } => f
                .debug_struct("KeysCheck")
                .field("secret", secret)
                .field("provider", provider)
                .field("base_url", &base_url.as_ref().map(|_| "[REDACTED]"))
                .field("workspace_id", workspace_id)
                .finish(),
            Self::KeysAdd {
                secret,
                provider,
                label,
                base_url,
                sync,
                workspace_id,
            } => f
                .debug_struct("KeysAdd")
                .field("secret", secret)
                .field("provider", provider)
                .field("label", label)
                .field("base_url", &base_url.as_ref().map(|_| "[REDACTED]"))
                .field("sync", sync)
                .field("workspace_id", workspace_id)
                .finish(),
            Self::PolicyGet { scope } => f.debug_struct("PolicyGet").field("scope", scope).finish(),
            Self::PolicySet {
                expected,
                scope,
                edit,
            } => f
                .debug_struct("PolicySet")
                .field("expected", expected)
                .field("scope", scope)
                .field("edit", edit)
                .finish(),
            Self::PolicyResolve { field, choose } => f
                .debug_struct("PolicyResolve")
                .field("field", field)
                .field("choose", choose)
                .finish(),
            Self::PolicyPreview { scope, .. } => f
                .debug_struct("PolicyPreview")
                .field("scope", scope)
                .finish_non_exhaustive(),
            Self::PolicyConflicts => f.write_str("PolicyConflicts"),
            Self::CatalogList { scope } => f.debug_struct("CatalogList").field("scope", scope).finish(),
            Self::ModelsComparison => f.write_str("ModelsComparison"),
            Self::UsageOverview { query } => f
                .debug_struct("UsageOverview")
                .field("query", query)
                .finish(),
            Self::UsageBreakdown { query, by, limit } => f
                .debug_struct("UsageBreakdown")
                .field("query", query)
                .field("by", by)
                .field("limit", limit)
                .finish(),
            Self::UsageSeries { query, bucket } => f
                .debug_struct("UsageSeries")
                .field("query", query)
                .field("bucket", bucket)
                .finish(),
            Self::UsageRequests {
                query,
                before,
                limit,
            } => f
                .debug_struct("UsageRequests")
                .field("query", query)
                .field("before", before)
                .field("limit", limit)
                .finish(),
            Self::UsageMessages {
                thread_id,
                response_ids,
            } => f
                .debug_struct("UsageMessages")
                .field("thread_id", thread_id)
                .field("response_ids", response_ids)
                .finish(),
            Self::UsageProjects { keys } => f
                .debug_struct("UsageProjects")
                .field("keys", keys)
                .finish(),
            Self::PricingList { model } => {
                f.debug_struct("PricingList").field("model", model).finish()
            }
            Self::PricingSet {
                model,
                rates,
                effective_from_ms,
            } => f
                .debug_struct("PricingSet")
                .field("model", model)
                .field("rates", rates)
                .field("effective_from_ms", effective_from_ms)
                .finish(),
            Self::PricingRefresh => f.write_str("PricingRefresh"),
            Self::FleetGrants => f.write_str("FleetGrants"),
            Self::FleetGrant { peer, domains } => f
                .debug_struct("FleetGrant")
                .field("peer", peer)
                .field("domains", domains)
                .finish(),
            Self::FleetRevoke { peer, domains } => f
                .debug_struct("FleetRevoke")
                .field("peer", peer)
                .field("domains", domains)
                .finish(),
            Self::FleetReplicas => f.write_str("FleetReplicas"),
            Self::FleetReplica { peer, replicate } => f
                .debug_struct("FleetReplica")
                .field("peer", peer)
                .field("replicate", replicate)
                .finish(),
        }
    }
}

impl GatewayRequest {
    /// Classify every operation independently; additions require an explicit decision.
    pub fn meta(&self) -> CommandMeta {
        let (effect, scope) = match self {
            Self::AccountsList => (Effect::Read, Scope::Read),
            Self::CompatibleGet => (Effect::Read, Scope::Admin),
            Self::CompatibleSet { .. } => (Effect::Mutate, Scope::Admin),
            Self::AccountsUpdate { .. } => (Effect::Mutate, Scope::Admin),
            Self::AccountsRemove { .. } => (Effect::Mutate, Scope::Admin),
            Self::AccountsCheckNow { .. } => (Effect::Refresh, Scope::Admin),
            Self::LoginProviders => (Effect::Read, Scope::Read),
            Self::LoginStart { .. } => (Effect::Ephemeral, Scope::Admin),
            Self::LoginCancel { .. } => (Effect::Ephemeral, Scope::Admin),
            Self::LoginInput { .. } => (Effect::Ephemeral, Scope::Admin),
            Self::KeysCheck { .. } => (Effect::Ephemeral, Scope::Admin),
            Self::KeysAdd { .. } => (Effect::Ephemeral, Scope::Admin),
            Self::PolicyGet { .. } => (Effect::Read, Scope::Read),
            Self::PolicySet { .. } => (Effect::Mutate, Scope::Admin),
            Self::PolicyResolve { .. } => (Effect::Mutate, Scope::Admin),
            Self::PolicyPreview { .. } => (Effect::Read, Scope::Read),
            Self::PolicyConflicts => (Effect::Read, Scope::Read),
            Self::CatalogList { .. } => (Effect::Read, Scope::Read),
            Self::ModelsComparison => (Effect::Read, Scope::Read),
            Self::UsageOverview { .. } => (Effect::Read, Scope::Read),
            Self::UsageBreakdown { .. } => (Effect::Read, Scope::Read),
            Self::UsageSeries { .. } => (Effect::Read, Scope::Read),
            Self::UsageRequests { .. } => (Effect::Read, Scope::Read),
            Self::UsageMessages { .. } => (Effect::Read, Scope::Read),
            Self::UsageProjects { .. } => (Effect::Read, Scope::Read),
            Self::PricingList { .. } => (Effect::Read, Scope::Read),
            Self::PricingSet { .. } => (Effect::Mutate, Scope::Admin),
            Self::PricingRefresh => (Effect::Refresh, Scope::Admin),
            Self::FleetGrants => (Effect::Read, Scope::Admin),
            Self::FleetGrant { .. } => (Effect::Mutate, Scope::Admin),
            Self::FleetRevoke { .. } => (Effect::Mutate, Scope::Admin),
            Self::FleetReplicas => (Effect::Read, Scope::Admin),
            Self::FleetReplica { .. } => (Effect::Mutate, Scope::Admin),
        };
        CommandMeta {
            name: "gateway",
            effect,
            scope,
            target: Target::Server,
        }
    }
}

/// Each response retains the operation tag, including operations returning unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", content = "result")]
#[allow(clippy::large_enum_variant)]
pub enum GatewayResponse {
    #[serde(rename = "accounts.list")]
    AccountsList(Vec<AccountView>),
    #[serde(rename = "compatible.get")]
    CompatibleGet(String),
    #[serde(rename = "compatible.set")]
    CompatibleSet,
    #[serde(rename = "accounts.update")]
    AccountsUpdate(AccountView),
    #[serde(rename = "accounts.remove")]
    AccountsRemove,
    #[serde(rename = "accounts.check_now")]
    AccountsCheckNow,
    #[serde(rename = "login.providers")]
    LoginProviders(Vec<LoginOption>),
    #[serde(rename = "login.start")]
    LoginStart(LoginView),
    #[serde(rename = "login.cancel")]
    LoginCancel,
    #[serde(rename = "login.input")]
    LoginInput,
    #[serde(rename = "keys.check")]
    KeysCheck(KeyCheck),
    #[serde(rename = "keys.add")]
    KeysAdd(AccountView),
    #[serde(rename = "policy.get")]
    PolicyGet(PolicyView),
    #[serde(rename = "policy.set")]
    PolicySet(PolicyView),
    #[serde(rename = "policy.resolve")]
    PolicyResolve(PolicyView),
    #[serde(rename = "policy.preview")]
    PolicyPreview(PolicyView),
    #[serde(rename = "policy.conflicts")]
    PolicyConflicts(Vec<PolicyConflict>),
    #[serde(rename = "catalog.list")]
    CatalogList(Vec<ModelView>),
    #[serde(rename = "models.comparison")]
    ModelsComparison(ModelComparison),
    #[serde(rename = "usage.overview")]
    UsageOverview(UsageOverview),
    #[serde(rename = "usage.breakdown")]
    UsageBreakdown(Vec<UsageRow>),
    #[serde(rename = "usage.series")]
    UsageSeries(Vec<UsagePoint>),
    #[serde(rename = "usage.requests")]
    UsageRequests(RequestPage),
    #[serde(rename = "usage.messages")]
    UsageMessages(Vec<MessageUsage>),
    #[serde(rename = "usage.projects")]
    UsageProjects(Vec<UsageProject>),
    #[serde(rename = "pricing.list")]
    PricingList(Vec<PriceView>),
    #[serde(rename = "pricing.set")]
    PricingSet(PriceView),
    #[serde(rename = "pricing.refresh")]
    PricingRefresh(PricingStatus),
    #[serde(rename = "fleet.grants")]
    FleetGrants(Vec<FleetGrantView>),
    #[serde(rename = "fleet.grant")]
    FleetGrant(FleetGrantView),
    #[serde(rename = "fleet.revoke")]
    FleetRevoke(FleetGrantView),
    #[serde(rename = "fleet.replicas")]
    FleetReplicas(Vec<FleetReplicaView>),
    #[serde(rename = "fleet.replica")]
    FleetReplica(Vec<FleetReplicaView>),
}
