//! Fleet-default, quality-preserving accounting views.
use super::QuotaWindowView;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "scope", content = "machines", rename_all = "snake_case")]
pub enum UsageMachines {
    #[default]
    Fleet,
    /// Usage originating on the answering server's sync instance.
    ThisMachine,
    Only(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsageQuery {
    pub from_ms: i64,
    pub to_ms: i64,
    #[serde(default)]
    pub machines: UsageMachines,
    pub accounts: Option<Vec<String>>,
    pub models: Option<Vec<String>>,
    pub thread_id: Option<String>,
    pub component: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageQuality {
    Reported,
    Partial,
    Estimated,
    #[default]
    Unknown,
}

/// Usage finality, independent from the reported/estimated counter basis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageCompleteness {
    #[default]
    Unknown,
    Partial,
    Complete,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Tok {
    pub value: Option<u64>,
    pub quality: UsageQuality,
    #[serde(default)]
    pub completeness: UsageCompleteness,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Money {
    pub usd: Option<f64>,
    pub quality: UsageQuality,
    #[serde(default)]
    pub completeness: UsageCompleteness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageResolution {
    Hour,
    Day,
}

/// Actual answered interval; retained buckets may widen the requested range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsageInterval {
    pub resolution: UsageResolution,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageTotals {
    pub interval: Option<UsageInterval>,
    pub requests: u64,
    pub attempts: u64,
    pub failures: u64,
    pub input: Tok,
    pub output: Tok,
    pub cache_read: Tok,
    pub cache_write: Tok,
    pub reasoning: Tok,
    pub api_charges_usd: Money,
    pub subscription_value_usd: Money,
    pub ttft_p50_ms: Option<u32>,
    pub latency_p50_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AccountQuotaView {
    /// The answering machine's account id, for account actions such as
    /// `accounts.check_now`. Absent from older servers.
    #[serde(default)]
    pub account_id: Option<String>,
    pub account_label: String,
    pub provider_label: String,
    #[serde(default = "unknown_provider")]
    pub provider: super::ProviderKind,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default = "subscription_kind")]
    pub kind: super::AccountKind,
    pub windows: Vec<QuotaWindowView>,
    #[serde(default)]
    pub credits: Vec<super::CreditBalanceView>,
    /// Claude only: the latest header-reported unified rate-limit state.
    #[serde(default)]
    pub rate_limit: Option<super::RateLimitView>,
}

fn unknown_provider() -> super::ProviderKind { super::ProviderKind::OpenAiCompatible }
fn subscription_kind() -> super::AccountKind { super::AccountKind::Subscription }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsageFreshness {
    pub machine_label: String,
    pub last_event_ms: Option<i64>,
    pub online: bool,
    /// Human freshness derived from the applied usage frontier, not request age.
    pub status_label: String,
}

/// Configured subscription value, not invoices. Only plans used in the answered
/// interval/filter are selected; each ledger account identity is billed once.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PlanSavings {
    pub accounts: u32,
    pub api_equivalent_usd: Money,
    pub configured_plan_cost_usd: Option<f64>,
    pub value_ratio: Option<f64>,
    /// Unpriced accounts this machine lists in Settings, by label.
    pub missing_price_accounts: Vec<String>,
    /// Used plans with no record on this machine: another machine's local
    /// sign-in or a removed one. Settings lists an account only while a
    /// connected machine holds it, so these are priced by their ledger ID.
    /// Priced ones stay listed so their price can be corrected.
    #[serde(default)]
    pub unlisted_accounts: Vec<UnlistedPlanAccount>,
    /// Multi-machine queries use shared prices, never the answering host's bill.
    pub uses_fleet_prices: bool,
    pub account_selection_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UnlistedPlanAccount {
    pub account_id: String,
    pub label: String,
    /// Effective monthly price for the answered scope; None is unpriced.
    pub monthly_plan_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageOverview {
    pub totals: UsageTotals,
    pub plan_savings: PlanSavings,
    pub quota: Vec<AccountQuotaView>,
    pub freshness: Vec<UsageFreshness>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Dimension {
    Machine,
    Project,
    Thread,
    Task,
    Account,
    Model,
    Provider,
    Component,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageBucket {
    Hour,
    Day,
    Week,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageRow {
    /// Raw ledger key. Model rows keep the recorded id (including historical
    /// shortcuts such as `default`, and `""` when no model was chosen).
    pub key: String,
    pub label: String,
    pub totals: UsageTotals,
    /// Model rows: provider families of the attempts in the row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<super::ProviderKind>,
    /// Model rows: display name from the gateway catalogs (retired models
    /// included). Absent when no catalog knows the id; never a shortcut's
    /// current target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsagePoint {
    pub start_ms: i64,
    pub totals: UsageTotals,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptView {
    pub account_label: String,
    pub status_label: String,
    /// Actual upstream response, independent of a local terminal cause.
    #[serde(default)]
    pub upstream_http_status: Option<u16>,
    pub ttft_ms: Option<u32>,
    pub latency_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RequestView {
    pub at_ms: i64,
    pub machine_label: String,
    pub thread_label: Option<String>,
    pub component_label: Option<String>,
    pub model_label: String,
    pub account_label: String,
    pub status_label: String,
    pub totals: UsageTotals,
    pub attempts: Vec<AttemptView>,
}

/// Opaque keyset cursor, not an offset into a changing fleet result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestCursor {
    pub at_ms: i64,
    pub machine_id: String,
    pub request_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RequestPage {
    pub rows: Vec<RequestView>,
    pub next: Option<RequestCursor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MessageUsage {
    pub response_id: String,
    pub model_label: String,
    /// All attempts for this response were covered by a subscription, not API charges.
    #[serde(default)]
    pub included: bool,
    pub totals: UsageTotals,
}

/// Most usage project rows one `usage.projects` read may resolve.
pub const USAGE_PROJECT_KEYS: usize = 64;

/// Display metadata for one usage project row (`UsageRow::key` of a project
/// breakdown), from the signed fleet project catalog. Only this machine's
/// projects and those of machines currently sharing usage with it resolve.
/// Never carries filesystem paths, remote URLs, credentials or thread content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsageProject {
    /// The usage row key this metadata answers.
    pub key: String,
    pub name: String,
    /// Canonical normalised upstream repository (`host/path`, lowercased),
    /// shared by every checkout of the same repository.
    pub repository_key: Option<String>,
    pub icon: Option<UsageProjectIcon>,
}

/// The project's 32px PNG thumbnail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsageProjectIcon {
    /// SHA256 of the original image bytes (64 lowercase hexadecimal digits).
    pub source_hash: String,
    /// `data:image/png;base64,…`
    pub data_url: String,
}

/// The wire rejects oversized batches before dispatch.
pub(super) fn project_keys<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    struct Keys;
    impl<'de> serde::de::Visitor<'de> for Keys {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "at most {USAGE_PROJECT_KEYS} usage project keys")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut keys = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(USAGE_PROJECT_KEYS));
            while let Some(key) = seq.next_element::<String>()? {
                if keys.len() == USAGE_PROJECT_KEYS {
                    return Err(serde::de::Error::custom(
                        "usage project reads cannot exceed 64 keys",
                    ));
                }
                keys.push(key);
            }
            Ok(keys)
        }
    }
    deserializer.deserialize_seq(Keys)
}

/// The wire rejects oversized pages before dispatch; zero is an empty page.
pub(super) fn request_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    let limit = u32::deserialize(deserializer)?;
    if limit > 200 {
        return Err(serde::de::Error::custom(
            "gateway request pages cannot exceed 200 rows",
        ));
    }
    Ok(limit)
}
