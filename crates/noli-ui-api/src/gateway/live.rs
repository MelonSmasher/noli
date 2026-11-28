//! Latest-state gateway updates. Reconnection replays current state, not history.
use super::{AccountView, FleetGrantView, LoginView, PolicyView, PricingStatus, UsageTotals};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadUsage {
    pub thread_id: String,
    pub totals: UsageTotals,
}

/// Emitted at most twice per second by the accounting owner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveUsage {
    pub threads: Vec<ThreadUsage>,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum GatewayItem {
    Accounts(Vec<AccountView>),
    Login(LoginView),
    Live(LiveUsage),
    Policy(PolicyView),
    Pricing(PricingStatus),
    Fleet(Vec<FleetGrantView>),
}
