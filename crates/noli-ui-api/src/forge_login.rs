//! Targeted, ephemeral native sign-in. These values never enter command receipts
//! or broadcasts. Registration is public configuration, not an application secret.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeAccountId, ForgeCredentialScope, ForgeKind, ForgeOriginId, PreferenceSource};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgePublicRegistration {
    Github { client_id: String },
    Gitlab { client_id: String, redirect_uri: String },
}

/// Transient protocol text. Debug never prints a callback, state or user code.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ForgeLoginPrivate(pub String);
impl std::fmt::Debug for ForgeLoginPrivate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ForgeLoginPrivate([redacted])") }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeLoginConfiguration {
    pub origin: ForgeOriginId,
    pub provider: ForgeKind,
    /// Binds begin to the trusted origin and preference snapshot just read.
    pub revision: String,
    pub registration: Option<ForgePublicRegistration>,
    pub source: PreferenceSource,
    pub conflict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeLoginBegin {
    pub origin: ForgeOriginId,
    #[serde(default)]
    pub scope: ForgeCredentialScope,
    #[serde(default)]
    pub reconnect: Option<ForgeAccountId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeLoginFailureReason {
    UnauthorizedController,
    Disconnected,
    Cancelled,
    Expired,
    OriginOrAccountChanged,
    NotFound,
    Capacity,
    InvalidConfiguration,
    InvalidCallback,
    // Emitted locally by the native client, never by the remote login broker.
    CallbackBusy,
    CallbackResourceExhausted,
    CallbackUnavailable,
    Denied,
    Unsupported,
    Account,
    UnknownOutcome,
    #[serde(other)]
    Provider,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ForgeLoginState {
    Starting,
    AwaitingApproval { retry_after_ms: Option<u64>, slow_down: bool },
    Installing,
    Succeeded { account: ForgeAccountId },
    Failed { reason: ForgeLoginFailureReason },
}
impl ForgeLoginState {
    pub fn is_terminal(&self) -> bool { matches!(self, Self::Succeeded { .. } | Self::Failed { .. }) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum ForgeLoginChallenge {
    Github { verification_uri: ForgeLoginPrivate, user_code: ForgeLoginPrivate },
    Gitlab { authorization_url: ForgeLoginPrivate, redirect_uri: ForgeLoginPrivate },
}

/// Private RPC response for the authenticated controlling connection only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeLoginSnapshot {
    pub id: String,
    pub sequence: u64,
    pub origin: ForgeOriginId,
    pub scope: ForgeCredentialScope,
    pub expires_ms: i64,
    pub state: ForgeLoginState,
    pub challenge: Option<ForgeLoginChallenge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeLoginRequest {
    Configuration { origin: ForgeOriginId },
    Begin { request: ForgeLoginBegin, configuration_revision: String },
    /// Wait on the existing broker watch until a newer state or terminal result.
    Observe { id: String, after: u64 },
    Callback { id: String, redirect_uri: ForgeLoginPrivate, raw_query: ForgeLoginPrivate },
    Cancel { id: String },
}
impl ForgeLoginRequest {
    pub fn meta(&self) -> crate::CommandMeta {
        let name = match self {
            Self::Configuration { .. } => "forge.login.configuration",
            Self::Begin { .. } => "forge.login.begin",
            Self::Observe { .. } => "forge.login.observe",
            Self::Callback { .. } => "forge.login.callback",
            Self::Cancel { .. } => "forge.login.cancel",
        };
        crate::CommandMeta { name, effect: crate::Effect::Ephemeral, scope: crate::Scope::Admin, target: crate::Target::Server }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", content = "result", rename_all = "snake_case")]
pub enum ForgeLoginResponse {
    Configuration(ForgeLoginConfiguration),
    Snapshot(ForgeLoginSnapshot),
    Callback,
    Cancel,
}

/// Native-shell view. GitLab callback state and authorization URLs stay native.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeLoginView {
    pub id: String,
    pub sequence: u64,
    pub origin: ForgeOriginId,
    pub scope: ForgeCredentialScope,
    pub expires_ms: i64,
    pub state: ForgeLoginState,
    pub device: Option<ForgeLoginDeviceView>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeLoginDeviceView {
    pub verification_uri: ForgeLoginPrivate,
    pub user_code: ForgeLoginPrivate,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_debug_and_command_policy_do_not_disclose_or_persist_input() {
        let request = ForgeLoginRequest::Callback { id: "login".into(), redirect_uri: ForgeLoginPrivate("private-redirect-canary".into()), raw_query: ForgeLoginPrivate("private-query-canary".into()) };
        assert!(!format!("{request:?}").contains("canary"));
        assert_eq!(request.meta().effect, crate::Effect::Ephemeral);
        assert_eq!(request.meta().scope, crate::Scope::Admin);
    }
    #[test]
    fn begin_cannot_override_registration_or_default_account_scope() {
        let value = serde_json::json!({"origin":"https://gitlab.com"});
        let request: ForgeLoginBegin = serde_json::from_value(value).unwrap();
        assert_eq!(request.scope, ForgeCredentialScope::Fleet);
        assert!(serde_json::from_value::<ForgeLoginBegin>(serde_json::json!({"origin":"https://gitlab.com","client_id":"untrusted"})).is_err());
        assert!(serde_json::from_value::<ForgePublicRegistration>(serde_json::json!({"provider":"gitlab","client_id":"public","redirect_uri":"http://127.0.0.1:48901/callback","client_secret":"forbidden"})).is_err());
    }
}
