//! Official-client credential operations. No provider URLs, OAuth registrations,
//! token exchanges or client impersonation live in the Gateway.
use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::{GrantedScopes, OAuthTokenSet};
use crate::accounts::AccountRecord;
use crate::ids::AccountId;
use crate::provider::{Channel, ProviderFamily};

const NATIVE_STATE: &str = "native_client_credentials";
const MAX_CREDENTIAL_BYTES: usize = 256 * 1024;

/// Closed, credential-free failures from the official client's control channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OAuthError {
    #[error(transparent)]
    Endpoint(#[from] super::TokenEndpointError),
    #[error("Sign-in was cancelled.")]
    Cancelled,
    #[error("Sign-in timed out; please try again.")]
    TimedOut,
    #[error("Sign-in was declined.")]
    Declined,
    #[error("The official client could not reach its provider.")]
    Offline,
    #[error("Your sign-in has expired; please sign in again.")]
    Rejected,
    #[error("The official client could not complete authentication.")]
    Provider,
    #[error("Install or update the official client before signing in.")]
    Unsupported,
}

#[derive(Debug, Clone)]
pub struct LoginProgress {
    pub url: String,
    pub code: Option<String>,
    pub accepts_input: bool,
}
pub type PublishLogin = Arc<dyn Fn(LoginProgress) + Send + Sync>;

/// Live authority is checked at native dispatch, after any runtime/startup wait.
/// It gates dispatch only: a rotating client response still belongs to its
/// detached durability owner after the provider has received the operation.
#[derive(Clone)]
pub struct NativeRefreshContext {
    pub proxy: Option<crate::provider::ProxySpec>,
    pub valid: super::RejectionCheck,
}

/// Private, bounded input belongs to one native login attempt. The official
/// client alone validates authorization codes and exchanges them for tokens.
pub struct NativeLoginContext {
    pub proxy: Option<crate::provider::ProxySpec>,
    pub input: tokio::sync::mpsc::Receiver<Zeroizing<String>>,
}
impl Default for NativeLoginContext {
    fn default() -> Self {
        let (_, input) = tokio::sync::mpsc::channel(1);
        Self { proxy: None, input }
    }
}

/// The implementation invokes official clients in isolated account profiles.
/// Only a refresh-lease owner calls `refresh`; normal inference uses access-only
/// native credentials so subprocesses cannot race a fleet token rotation.
#[async_trait]
pub trait NativeCredentialClient: Send + Sync {
    async fn login(
        &self,
        family: ProviderFamily,
        account: &AccountId,
        context: NativeLoginContext,
        progress: PublishLogin,
        cancel: &CancellationToken,
    ) -> Result<OAuthTokenSet, OAuthError>;

    async fn refresh(
        &self,
        account: &AccountRecord,
        tokens: &OAuthTokenSet,
        force: bool,
        context: NativeRefreshContext,
        cancel: &CancellationToken,
    ) -> Result<OAuthTokenSet, OAuthError>;
}

pub fn supported(family: ProviderFamily, channel: &Channel) -> bool {
    *channel == Channel::Subscription && matches!(family, ProviderFamily::Anthropic | ProviderFamily::OpenAi)
}

fn string<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name)?.as_str().filter(|s| !s.is_empty() && s.len() <= 128 * 1024)
}

/// JWT expiry is scheduling metadata only. The official client authenticates
/// the credential; decoding an unsigned claim here grants no account authority.
fn jwt_expiry(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let bytes = Zeroizing::new(URL_SAFE_NO_PAD.decode(payload).ok()?);
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.get("exp")?.as_i64()?.checked_mul(1000)
}

/// Preserve the official credential object inside the existing encrypted vault
/// and mesh envelope. Ordinary account records contain only its SecretRef.
pub fn from_export(family: ProviderFamily, export: &Value, account: Option<&Value>) -> Result<OAuthTokenSet, OAuthError> {
    let data = export.get("data").ok_or(OAuthError::Provider)?;
    let (format, state, access, refresh, id_token, expires_ms) = match family {
        ProviderFamily::Anthropic => {
            let state = data.get("claudeAiOauth").unwrap_or(data);
            let access = string(state, "accessToken").ok_or(OAuthError::Rejected)?;
            let expiry = state.get("expiresAt").and_then(Value::as_i64).ok_or(OAuthError::Provider)?;
            ("claude-code", state, access, string(state, "refreshToken"), None, expiry)
        }
        ProviderFamily::OpenAi => {
            let state = data.get("tokens").ok_or(OAuthError::Provider)?;
            let access = string(state, "access_token").ok_or(OAuthError::Rejected)?;
            ("codex", state, access, string(state, "refresh_token"), string(state, "id_token"),
                jwt_expiry(access).ok_or(OAuthError::Provider)?)
        }
        _ => return Err(OAuthError::Unsupported),
    };
    if export.get("format").and_then(Value::as_str) != Some(format) || expires_ms <= 0 {
        return Err(OAuthError::Provider);
    }
    let serialized = serde_json::to_string(export).map_err(|_| OAuthError::Provider)?;
    if serialized.len() > MAX_CREDENTIAL_BYTES { return Err(OAuthError::Provider); }
    let mut extra = BTreeMap::from([(NATIVE_STATE.into(), serialized)]);
    if let Some(id) = string(state, "account_id") { extra.insert("account_id".into(), id.into()); }
    if let Some(account) = account {
        for (target, sources) in [("email", &["email"][..]), ("plan", &["planType", "subscriptionType", "plan"][..])] {
            if let Some(value) = sources.iter().find_map(|name| string(account, name))
                .filter(|s| s.len() <= 256 && !s.chars().any(char::is_control)) {
                extra.insert(target.into(), value.into());
            }
        }
    }
    let scopes = state.get("scopes").and_then(Value::as_array)
        .map(|scopes| GrantedScopes::Known(scopes.iter().filter_map(Value::as_str).map(str::to_owned).collect()))
        .unwrap_or_default();
    Ok(OAuthTokenSet {
        access: access.to_owned().into(), refresh: refresh.map(|s| s.to_owned().into()),
        id_token: id_token.map(|s| s.to_owned().into()), expires_ms, scopes, extra,
    })
}

/// Existing encrypted token records can be materialized for the official client
/// without repeating a provider login. This is a credential-format conversion,
/// never an OAuth refresh or a provider request. The client validates it on use.
pub fn export(family: ProviderFamily, tokens: &OAuthTokenSet) -> Result<Value, OAuthError> {
    if let Some(raw) = tokens.extra.get(NATIVE_STATE) {
        if raw.len() > MAX_CREDENTIAL_BYTES { return Err(OAuthError::Provider); }
        let export: Value = serde_json::from_str(raw).map_err(|_| OAuthError::Provider)?;
        let expected = match family { ProviderFamily::Anthropic => "claude-code", ProviderFamily::OpenAi => "codex", _ => return Err(OAuthError::Unsupported) };
        if export.get("format").and_then(Value::as_str) != Some(expected) { return Err(OAuthError::Provider); }
        return Ok(export);
    }
    match family {
        ProviderFamily::Anthropic => Ok(json!({"format":"claude-code","data":{"claudeAiOauth":{
            "accessToken":tokens.access.as_str(),"refreshToken":tokens.refresh.as_deref(),"expiresAt":tokens.expires_ms,
            "scopes":match &tokens.scopes { GrantedScopes::Known(scopes)=>scopes.iter().cloned().collect::<Vec<_>>(),GrantedScopes::Unknown=>Vec::new() }
        }}})),
        ProviderFamily::OpenAi => Ok(json!({"format":"codex","data":{"auth_mode":"chatgpt","tokens":{
            "access_token":tokens.access.as_str(),"refresh_token":tokens.refresh.as_deref(),
            "id_token":tokens.id_token.as_deref(),"account_id":tokens.extra.get("account_id")
        }}})),
        _ => Err(OAuthError::Unsupported),
    }
}
