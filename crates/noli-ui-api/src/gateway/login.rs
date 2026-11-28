//! Sign-in progress. The client, never the server, opens authorization links.
use super::AccountView;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Distinct sign-in clients; one provider family can have several channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoginProvider {
    Claude,
    Codex,
    CodexDevice,
    GeminiCli,
    Antigravity,
    Xai,
    Kimi,
    KimiAi,
    Meta,
    Devin,
    Cursor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum LoginMethod {
    Browser,
    Code,
    Unsupported { why: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoginOption {
    pub provider: LoginProvider,
    pub label: String,
    pub method: LoginMethod,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum LoginFailure {
    Cancelled,
    TimedOut,
    Declined,
    NotThisMachine,
    Offline,
    ProviderError,
    AlreadyConnected { account_id: String },
    NotAvailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "phase", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum LoginPhase {
    Starting,
    OpenBrowser {
        url: String,
        code: Option<String>,
        /// The native client can receive a manual authorization code for this attempt.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        accepts_input: bool,
    },
    WaitingForApproval,
    Finishing,
    Done {
        account: AccountView,
        models: u32,
        /// Authentication is durable even when optional model discovery failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
    },
    Failed {
        reason: LoginFailure,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LoginView {
    pub login_id: String,
    pub provider_label: String,
    pub phase: LoginPhase,
    pub started_ms: i64,
    pub updated_ms: i64,
}
