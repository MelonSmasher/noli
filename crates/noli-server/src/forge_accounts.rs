//! Native forge credentials, durable actor fences and detached refresh ownership.
//! No CLI discovery and no inference authentication dependency.
use std::{collections::BTreeMap, fmt, sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}}};
use async_trait::async_trait;
use noli_core::{Core, forge_cache::ForgeResourceCache};
use noli_forge::{ForgeError, transport::{ActorContext, ApiRequest, ApiResponse, BearerCredential, CaTrust, ForgeRequester, MutationMethod, NativeTransport}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;
use crate::secrets::SecretStore;
use crate::forge_auth::{AcquiredForgeCredential, AcquiredGrant};
#[path = "private_packages.rs"]
mod private_packages;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ForgeGrant { GitlabPkce, GithubDevice }

#[derive(Clone)]
pub(crate) struct ForgeCredentialTarget {
    origin: ForgeOrigin,
    trust: Option<CaTrust>,
    scope: ForgeCredentialScope,
    previous: Option<NativeForgeAccount>,
    origin_cancel: CancellationToken,
    account_cancel: Option<CancellationToken>,
}
impl fmt::Debug for ForgeCredentialTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeCredentialTarget([redacted])") }
}
impl ForgeCredentialTarget {
    pub(crate) fn origin(&self) -> &ForgeOrigin { &self.origin }
    pub(crate) fn trust(&self) -> Option<CaTrust> { self.trust.clone() }
    pub(crate) async fn cancelled(&self) {
        tokio::select! {
            _ = self.origin_cancel.cancelled() => {},
            _ = async { if let Some(cancel) = &self.account_cancel { cancel.cancelled().await } else { std::future::pending::<()>().await } } => {},
        }
    }
}

type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn storage(_: impl fmt::Display) -> ForgeError { ForgeError::Failed("Forge account storage is unavailable.".into()) }
fn revoked() -> ForgeError { ForgeError::Auth("Forge authorization changed. Select or reconnect this account.".into()) }
fn now_ms() -> i64 { crate::reactor::now_ms() }
pub(crate) fn secret_key(id: &ForgeAccountId) -> String { format!("forge.account.{}", id.0) }
/// Requests never send an access token this close to its expiry; they renew first.
const USABLE_MARGIN_MS: i64 = 30_000;
/// Lead before expiry for credentials stored without an issue time.
const RENEW_FALLBACK_LEAD_MS: i64 = 120_000;
/// A reachability probe result stands this long, so one renewal decision probes once.
const REACHABILITY_FRESH_MS: i64 = 30_000;
/// Bound on one reachability probe; it never holds a lock.
const REACHABILITY_PROBE: std::time::Duration = std::time::Duration::from_secs(10);

fn unreachable_origin(origin: &str) -> ForgeError {
    ForgeError::Unavailable(format!("This machine cannot reach {origin} right now, so it did not renew the credential; nothing was sent."))
}

fn origin_trust(core: &Core, origin: &ForgeOrigin) -> Result<Option<CaTrust>> {
    origin.ca_policy.as_ref().map(|reference| {
        let pem = core.forge_ca_policy(reference).map_err(storage)?.ok_or_else(|| ForgeError::Input("Origin CA certificate is missing.".into()))?;
        let trust = CaTrust::from_pem(&pem)?;
        if trust.policy_ref() != *reference { return Err(ForgeError::Input("Origin CA certificate identity does not match.".into())); }
        Ok(trust)
    }).transpose()
}

fn capability(result: Result<ApiResponse>, graphql_field: Option<&str>) -> ForgeAccountCapabilityState {
    match result {
        Ok(response) => match response.json::<serde_json::Value>() {
            Ok(value) if graphql_field.is_some() && value.get("errors").and_then(|v| v.as_array()).is_some_and(|e| !e.is_empty()) => {
                let denied = value["errors"].as_array().is_some_and(|errors| errors.iter().any(|error| {
                    matches!(error.get("type").and_then(|v| v.as_str()), Some("FORBIDDEN" | "INSUFFICIENT_SCOPES"))
                        || matches!(error.pointer("/extensions/code").and_then(|v| v.as_str()), Some("FORBIDDEN" | "ACCESS_DENIED"))
                }));
                if denied { ForgeAccountCapabilityState::PermissionDenied { reason: "The selected account lacks permission or token scope for this GraphQL operation.".into() } }
                else { ForgeAccountCapabilityState::Unknown { reason: "The GraphQL operation returned errors; instance version, token permissions or resource visibility may limit this feature.".into() } }
            }
            Ok(value) if graphql_field.is_some_and(|field| value.pointer(field).is_none_or(|v| v.is_null())) => ForgeAccountCapabilityState::Unknown { reason: "GraphQL returned no usable data for this capability.".into() },
            Ok(_) => ForgeAccountCapabilityState::Supported,
            Err(_) => ForgeAccountCapabilityState::Unknown { reason: "The capability response was incomplete or invalid.".into() },
        },
        Err(ForgeError::PermissionDenied(_)) => ForgeAccountCapabilityState::PermissionDenied { reason: "The selected account lacks permission or token scope for this operation.".into() },
        Err(ForgeError::Unsupported(_)) => ForgeAccountCapabilityState::Unsupported { reason: "This API is not configured or supported by the forge origin.".into() },
        Err(_) => ForgeAccountCapabilityState::Unknown { reason: "The capability probe did not complete; access has not been established.".into() },
    }
}

/// Private SecretStore codec. Never used as a public command, event or schema.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ForgeSecret {
    pub access: Zeroizing<String>,
    pub refresh: Option<Zeroizing<String>>,
    pub expires_ms: Option<i64>,
    /// When the provider issued `access`. Absent for credentials stored before it
    /// was recorded; serialization omits it then, so their bytes are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_ms: Option<i64>,
    #[serde(default)]
    pub refresh_expires_ms: Option<i64>,
    #[serde(default)]
    pub grant: Option<ForgeGrant>,
    pub public_client_id: Option<String>,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    pub revision: u64,
    /// Written before rotation dispatch. A restart cannot replay this refresh token.
    pub refresh_pending: bool,
    /// Account scopes were attested for this exact credential at installation.
    #[serde(default)]
    pub gitlab_scopes_verified: bool,
}
impl fmt::Debug for ForgeSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeSecret([redacted])") }
}
impl ForgeSecret {
    fn scoped(access: Zeroizing<String>) -> Self {
        Self { access, refresh: None, expires_ms: None, issued_ms: None, refresh_expires_ms: None, grant: None, public_client_id: None, redirect_uri: None, revision: 1, refresh_pending: false, gitlab_scopes_verified: false }
    }
    fn validate_grant(&self, provider: ForgeKind, method: ForgeAuthMethod) -> Result<()> {
        let Some(grant) = self.grant else { return Ok(()); };
        let valid = match grant {
            ForgeGrant::GitlabPkce => provider == ForgeKind::Gitlab && method == ForgeAuthMethod::OAuth && self.redirect_uri.as_ref().is_some_and(|uri| !uri.is_empty()) && self.refresh.is_some() && self.expires_ms.is_some(),
            ForgeGrant::GithubDevice => provider == ForgeKind::Github && method == ForgeAuthMethod::GithubApp && self.redirect_uri.is_none()
                && self.refresh.is_some() == self.expires_ms.is_some() && self.refresh.is_some() == self.refresh_expires_ms.is_some(),
        };
        if !valid || self.public_client_id.as_ref().is_none_or(String::is_empty)
            || self.refresh.as_ref().is_some_and(|value| value.is_empty() || value.len() > 16 * 1024 || value.chars().any(char::is_control)) { return Err(ForgeError::Auth("Invalid forge grant provenance or renewal metadata.".into())); }
        Ok(())
    }
    pub(crate) fn encode(&self) -> Result<Zeroizing<String>> { serde_json::to_string(self).map(Zeroizing::new).map_err(storage) }
    pub(crate) fn decode(value: &str) -> Result<Self> { serde_json::from_str(value).map_err(storage) }
    /// Whether a request may send this access token now.
    pub(crate) fn usable(&self, now: i64) -> bool {
        !self.refresh_pending && self.expires_ms.is_none_or(|expiry| expiry > now.saturating_add(USABLE_MARGIN_MS))
    }
    /// When the refresh lease holder renews ahead of expiry: 60% of the issued
    /// lifetime, or two minutes before expiry without an issue time, and never
    /// later than the point where requests stop using the token. Other fleet
    /// recipients therefore receive the replacement while their copy still works.
    pub(crate) fn renew_at(&self) -> Option<i64> {
        let expires = self.expires_ms?;
        let lifetime_point = self.issued_ms.filter(|issued| *issued < expires)
            .map_or(expires.saturating_sub(RENEW_FALLBACK_LEAD_MS), |issued| issued.saturating_add(expires.saturating_sub(issued).saturating_mul(3) / 5));
        Some(lifetime_point.min(expires.saturating_sub(USABLE_MARGIN_MS)))
    }
}
async fn github_ids(client: &(impl ForgeRequester + ?Sized), path: &str, pointer: &str, cancel: &CancellationToken) -> Result<Vec<String>> {
    let mut request = ApiRequest::get(path);
    request.query.push(("per_page".into(), "100".into()));
    let result = noli_forge::transport::paginate_rest::<serde_json::Value>(client, request, pointer, noli_forge::transport::PageLimits { max_items: 10_000, max_pages: 100 }, cancel).await?;
    if result.truncation.is_some() { return Err(ForgeError::PermissionDenied("GitHub installation access could not be fully verified within the native pagination limit.".into())); }
    let mut ids = result.items.into_iter().map(|item| {
        item.get("id").and_then(|id| id.as_u64().filter(|id| *id != 0).map(|id| id.to_string()).or_else(|| id.as_str().filter(|id| !id.is_empty() && id.len() <= 32 && id.bytes().all(|byte| byte.is_ascii_digit())).map(str::to_owned)))
            .ok_or_else(|| ForgeError::Failed("GitHub returned an invalid installation or repository identifier.".into()))
    }).collect::<Result<Vec<_>>>()?;
    ids.sort_unstable(); ids.dedup();
    Ok(ids)
}
fn github_installation_metadata(origin: &ForgeOrigin, item: &serde_json::Value, installation_id: String) -> ForgeGithubInstallationAccess {
    let app_slug=item["app_slug"].as_str().filter(|value| !value.is_empty() && value.len()<=100 && value.bytes().all(|byte|byte.is_ascii_alphanumeric()||byte==b'-')).map(str::to_owned);
    let configure_url=item["html_url"].as_str().filter(|value|value.len()<=2048).and_then(|value| {
        let url=reqwest::Url::parse(value).ok()?; let base=reqwest::Url::parse(&origin.web_base).ok()?;
        if url.scheme()!="https" || url.origin()!=base.origin() || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {return None;}
        let relative=url.path().strip_prefix(base.path().trim_end_matches('/'))?;
        let direct=format!("/settings/installations/{installation_id}");
        let organization=relative.strip_prefix("/organizations/").and_then(|path|path.split_once('/'));
        let organization_settings=organization.is_some_and(|(name,path)| !name.is_empty() && name.len()<=100 && name.bytes().all(|byte|byte.is_ascii_alphanumeric()||byte==b'-') && path==direct.trim_start_matches('/'));
        if relative!=direct && !organization_settings {return None;}
        Some(url.to_string())
    });
    let repository_selection=item["repository_selection"].as_str().filter(|value|matches!(*value,"all"|"selected")).map(str::to_owned);
    let permissions=item["permissions"].as_object().into_iter().flat_map(|values|values.iter()).filter_map(|(key,value)| {
        let value=value.as_str()?;
        (!key.is_empty() && key.len()<=64 && key.bytes().all(|byte|byte.is_ascii_lowercase()||byte==b'_') && matches!(value,"read"|"write"|"admin")).then(||(key.clone(),value.to_owned()))
    }).take(32).collect();
    ForgeGithubInstallationAccess {installation_id,app_slug,configure_url,repository_selection,permissions}
}
/// Installations visible to a GitHub App user token, read with at most `max_pages`
/// pages of 100. `None` when the listing did not fit in that budget.
struct GithubInstallations { ids: Vec<String>, metadata: Vec<ForgeGithubInstallationAccess>, pages: usize }
async fn list_github_installations(client: &(impl ForgeRequester + ?Sized), max_pages: usize, cancel: &CancellationToken) -> Result<Option<GithubInstallations>> {
    let mut request=ApiRequest::get("user/installations"); request.query.push(("per_page".into(),"100".into()));
    let result=noli_forge::transport::paginate_rest::<serde_json::Value>(client,request,"/installations",noli_forge::transport::PageLimits {max_items:max_pages*100,max_pages},cancel).await?;
    if result.truncation.is_some() {return Ok(None);}
    let mut ids=Vec::with_capacity(result.items.len()); let mut metadata=Vec::with_capacity(result.items.len().min(64));
    for item in result.items {
        let id=item.get("id").and_then(|id|id.as_u64().filter(|id|*id!=0).map(|id|id.to_string()).or_else(||id.as_str().filter(|id| !id.is_empty() && id.len()<=32 && id.bytes().all(|byte|byte.is_ascii_digit())).map(str::to_owned)))
            .ok_or_else(||ForgeError::Failed("GitHub returned an invalid installation identifier.".into()))?;
        if metadata.len()<64 {metadata.push(github_installation_metadata(client.origin(),&item,id.clone()));}
        ids.push(id);
    }
    ids.sort_unstable();ids.dedup();metadata.sort_unstable_by(|left,right|left.installation_id.cmp(&right.installation_id));metadata.dedup_by(|left,right|left.installation_id==right.installation_id);
    Ok(Some(GithubInstallations { ids, metadata, pages: result.pages }))
}
/// Sign-in enrollment: the complete listing or an error.
async fn github_installations(client: &(impl ForgeRequester + ?Sized), cancel: &CancellationToken) -> Result<(Vec<String>,Vec<ForgeGithubInstallationAccess>)> {
    let listed=list_github_installations(client,100,cancel).await?
        .ok_or_else(||ForgeError::PermissionDenied("GitHub installation access could not be fully verified within the native pagination limit.".into()))?;
    Ok((listed.ids,listed.metadata))
}
/// The App a GitHub App account signed in with, as far as Noli can name it. Only
/// Noli's bundled registration or a provider-reported slug yields an install page;
/// Noli never guesses a custom App's slug.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GithubApp { name: String, install_url: Option<String> }
/// `reported_slug` must come from validated installation metadata.
fn github_app(origin: &ForgeOrigin, public_client_id: Option<&str>, reported_slug: Option<&str>) -> GithubApp {
    use crate::noli_preferences::{NOLI_GITHUB_APP_SLUG, NOLI_GITHUB_CLIENT_ID, PUBLIC_GITHUB_ORIGIN};
    let public = origin.provider == ForgeKind::Github && origin.id.0 == PUBLIC_GITHUB_ORIGIN && origin.web_base.trim_end_matches('/') == PUBLIC_GITHUB_ORIGIN;
    let slug = reported_slug.or((public && public_client_id == Some(NOLI_GITHUB_CLIENT_ID)).then_some(NOLI_GITHUB_APP_SLUG));
    let name = match slug {
        Some(NOLI_GITHUB_APP_SLUG) if public => "Noli Tasks".to_owned(),
        Some(slug) => format!("The {slug} GitHub App"),
        None => "The GitHub App you signed in with".to_owned(),
    };
    let install_url = slug.map(|slug| format!("{}/apps/{slug}/installations/new", origin.web_base.trim_end_matches('/')));
    GithubApp { name, install_url }
}
/// Live evidence of what a GitHub App user token reaches, gathered only to explain a
/// repository GitHub hid or Noli did not admit. Never persisted or used as a grant.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GithubAppReach {
    /// The user can access no installation of the App.
    NotInstalled,
    /// Installations exist (bounded metadata), but none lists the repository.
    NotGranted(Vec<ForgeGithubInstallationAccess>),
    /// This installation lists the repository.
    Granted(String),
}
/// Provider pages one explanation may read in total, installation discovery and
/// repository listings together; beyond this the cause stays unknown.
const GITHUB_REACH_PAGES: usize = 50;
/// `None` when `budget` pages cannot settle the question.
async fn github_app_reach(client: &(impl ForgeRequester + ?Sized), repository: &noli_forge::origins::RepositorySelector, budget: usize, cancel: &CancellationToken) -> Result<Option<GithubAppReach>> {
    use noli_forge::origins::RepositorySelector;
    let listed = |item: &serde_json::Value| match repository {
        RepositorySelector::Path(path) => item["full_name"].as_str().is_some_and(|name| name.eq_ignore_ascii_case(path.trim_matches('/'))),
        RepositorySelector::Stable(StableRepositoryId::Github { repository_id, .. }) => item["id"].as_u64().is_some_and(|id| id.to_string() == *repository_id),
        RepositorySelector::Stable(StableRepositoryId::Gitlab { .. }) => false,
    };
    if budget == 0 || client.origin().provider != ForgeKind::Github || matches!(repository, RepositorySelector::Stable(StableRepositoryId::Gitlab { .. })) { return Ok(None); }
    let Some(GithubInstallations { ids, metadata, pages }) = list_github_installations(client, budget, cancel).await? else { return Ok(None); };
    if ids.is_empty() { return Ok(Some(GithubAppReach::NotInstalled)); }
    let mut budget = budget.saturating_sub(pages);
    for id in ids {
        if budget == 0 { return Ok(None); }
        let mut request = ApiRequest::get(format!("user/installations/{id}/repositories")); request.query.push(("per_page".into(), "100".into()));
        let page = noli_forge::transport::paginate_rest::<serde_json::Value>(client, request, "/repositories", noli_forge::transport::PageLimits { max_items: budget * 100, max_pages: budget }, cancel).await?;
        budget = budget.saturating_sub(page.pages);
        if page.items.iter().any(listed) { return Ok(Some(GithubAppReach::Granted(id))); }
        if page.truncation.is_some() { return Ok(None); }
    }
    Ok(Some(GithubAppReach::NotGranted(metadata)))
}
/// Says why a GitHub App account cannot open `repository`, ending with the provider
/// links that fix it. `enrolled` holds the installations captured at sign-in when
/// explaining admission; `None` (a provider 404) treats a granted repository as a
/// genuine miss. `None` keeps the original error.
fn github_app_access_error(app: &GithubApp, reach: &GithubAppReach, repository: &str, enrolled: Option<&[String]>) -> Option<ForgeError> {
    let GithubApp { name, install_url } = app;
    let install = install_url.as_deref().map(|url| format!(" {url}")).unwrap_or_default();
    let message = match reach {
        GithubAppReach::NotInstalled => format!("{name} isn't installed on any GitHub account, so GitHub hides private repositories from Noli. Install it{}, then reconnect this account.{install}",
            if install_url.is_some() { "" } else { " from the app's GitHub settings" }),
        GithubAppReach::NotGranted(installations) => {
            let configure: String = installations.iter().filter_map(|installation| installation.configure_url.as_deref()).map(|url| format!(" {url}")).collect();
            format!("{name} is installed, but none of its installations grants access to {repository}. Add the repository to an installation's repository access, or install the app on the account that owns it.{configure}{install}")
        }
        GithubAppReach::Granted(installation) if enrolled.is_some_and(|enrolled| !enrolled.contains(installation)) =>
            format!("{name} was installed for {repository} after this account signed in. Reconnect this account so Noli can use the installation."),
        GithubAppReach::Granted(_) => return None,
    };
    Some(ForgeError::PermissionDenied(message))
}
/// PAT, project and group tokens share GitLab's token-self endpoint. OAuth
/// grants never pass through this check. Persist only verified scope names.
async fn gitlab_token_scopes(client: &(impl ForgeRequester + ?Sized), cancel: &CancellationToken) -> Result<(u64, Vec<String>)> {
    #[derive(Deserialize)]
    struct TokenSelf { id: u64, user_id: u64, active: bool, revoked: bool, scopes: Vec<String> }
    let response = client.request(ApiRequest::get("personal_access_tokens/self"), cancel).await?;
    if response.status != 200 || response.truncation.is_some() { return Err(ForgeError::PermissionDenied("GitLab token scopes require a complete token-self response.".into())); }
    let token: TokenSelf = response.json().map_err(|_| ForgeError::PermissionDenied(
        "GitLab could not verify this token's identity and scopes through personal_access_tokens/self.".into()))?;
    if token.id == 0 || token.user_id == 0 || !token.active || token.revoked {
        return Err(ForgeError::Auth("This GitLab token is inactive, expired or revoked.".into()));
    }
    if !token.scopes.iter().any(|scope| scope == "read_api" || scope == "api") {
        return Err(ForgeError::PermissionDenied("This GitLab token needs read_api for reads or api for writes.".into()));
    }
    if token.scopes.len() > 64 || token.scopes.iter().any(|scope| scope.is_empty() || scope.len() > 128
        || !scope.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')) {
        return Err(ForgeError::PermissionDenied("GitLab returned invalid token scopes.".into()));
    }
    Ok((token.user_id, token.scopes))
}

/// Native OAuth token introspection binds the granted scopes to the access
/// credential and authenticated user, not the application's requested scopes.
async fn gitlab_oauth_scopes(client: &(impl ForgeRequester + ?Sized), cancel: &CancellationToken) -> Result<Option<(u64, Vec<String>)>> {
    #[derive(Deserialize)]
    struct TokenInfo { resource_owner_id: u64, scope: Vec<String> }
    let response = match client.request(ApiRequest::gitlab_token_info(), cancel).await {
        Ok(response) => response,
        Err(ForgeError::PermissionDenied(_) | ForgeError::NotFound(_) | ForgeError::Unsupported(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    if response.status != 200 || response.truncation.is_some() { return Ok(None); }
    let token: TokenInfo = match response.json() { Ok(token) => token, Err(_) => return Ok(None) };
    if token.resource_owner_id == 0 || token.scope.is_empty() || token.scope.len() > 64
        || token.scope.iter().enumerate().any(|(index, scope)| scope.is_empty() || scope.len() > 128
            || !scope.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') || token.scope[..index].contains(scope)) { return Ok(None); }
    Ok(Some((token.resource_owner_id, token.scope)))
}

fn decode_gitlab_refresh(response: ApiResponse, secret: &mut ForgeSecret, started_ms: i64, cancel: &CancellationToken) -> Result<()> {
    fn unknown() -> ForgeError { ForgeError::UnknownOutcome("GitLab may have consumed the refresh grant. Sign in again without replaying it.".into()) }
    fn error_present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<bool, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer)?;
        Ok(true)
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Rejection<'a> {
        #[serde(borrow)] error: &'a str,
        #[serde(borrow, rename = "error_description")] _description: Option<&'a str>,
        #[serde(borrow, rename = "error_uri")] _uri: Option<&'a str>,
    }
    #[derive(Deserialize)]
    struct Tokens<'a> {
        #[serde(borrow)] access_token: Option<&'a str>,
        #[serde(borrow)] refresh_token: Option<&'a str>,
        #[serde(borrow)] token_type: Option<&'a str>,
        expires_in: Option<u64>,
        created_at: Option<i64>,
        #[serde(default, rename = "error", deserialize_with = "error_present")]
        error_present: bool,
    }
    let body = Zeroizing::new(response.body.into_bytes().map_err(|_| unknown())?);
    if cancel.is_cancelled() || response.truncation.is_some() || body.len() > 64 * 1024 { return Err(unknown()); }
    if let Ok(rejection) = serde_json::from_slice::<Rejection<'_>>(&body) {
        return Err(match rejection.error {
            "invalid_grant" | "invalid_client" | "unauthorized_client" | "access_denied" => ForgeError::Auth("GitLab rejected this renewal grant. Sign in again.".into()),
            _ => unknown(),
        });
    }
    let tokens: Tokens<'_> = serde_json::from_slice(&body).map_err(|_| unknown())?;
    if response.status != 200 || tokens.error_present || tokens.token_type.is_none_or(|value| !value.eq_ignore_ascii_case("bearer")) { return Err(unknown()); }
    let access = tokens.access_token.filter(|value| !value.is_empty() && value.len() <= 16 * 1024 && !value.chars().any(char::is_control)).ok_or_else(unknown)?;
    let refresh = tokens.refresh_token.filter(|value| !value.is_empty() && value.len() <= 16 * 1024 && !value.chars().any(char::is_control)).ok_or_else(unknown)?;
    BearerCredential::new(access).map_err(|_| unknown())?;
    let duration = tokens.expires_in.filter(|seconds| *seconds > 0).and_then(|seconds| i64::try_from(seconds).ok()).and_then(|seconds| seconds.checked_mul(1000)).ok_or_else(unknown)?;
    let issued = match tokens.created_at {
        Some(seconds) if seconds > 0 => seconds.checked_mul(1000).ok_or_else(unknown)?.min(started_ms),
        Some(_) => return Err(unknown()),
        None => started_ms,
    };
    let expiry = issued.checked_add(duration).filter(|expiry| *expiry > now_ms()).ok_or_else(unknown)?;
    secret.access = Zeroizing::new(access.to_owned());
    secret.refresh = Some(Zeroizing::new(refresh.to_owned()));
    secret.expires_ms = Some(expiry);
    secret.issued_ms = Some(issued);
    Ok(())
}
/// Only the existing encrypted secret payload carries this record.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ForgeSyncPayload {
    pub account: NativeForgeAccount,
    pub origin: ForgeOrigin,
    pub ca_pem: Option<Vec<u8>>,
    pub secret: ForgeSecret,
}

impl fmt::Debug for ForgeSyncPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeSyncPayload([redacted])") }
}

/// Host bridge to the existing secure secret synchronization protocol. A fleet
/// refresh must obtain and retain its existing lease, not a second scheduler.
#[async_trait]
pub(crate) trait ForgeSecretSync: Send + Sync {
    async fn saved(&self, account: &NativeForgeAccount, secret: &ForgeSecret, origin: &ForgeOrigin) -> Result<()>;
    async fn withdraw(&self, account: &ForgeAccountId, retain_local: bool) -> Result<()>;
    fn may_access(&self, account: &NativeForgeAccount) -> bool;
    /// Pull and install the fleet's current credential, then decide whether this
    /// machine rotates it: `Some(epoch)` under the refresh lease it holds, `None`
    /// when the installed credential needs no rotation here (`ahead` asks whether
    /// the lease holder's renewal point has passed, otherwise whether the copy is
    /// still usable). An expiring copy whose lease another machine holds is a
    /// retryable [`ForgeError::Unavailable`].
    async fn before_refresh(&self, account: &NativeForgeAccount, ahead: bool) -> Result<Option<u64>>;
    async fn commit_refresh(&self, account: &NativeForgeAccount, origin: &ForgeOrigin, epoch: u64, expected: &str, replacement: &str) -> Result<bool>;
    async fn rejected(&self, account: &NativeForgeAccount) -> Result<()>;
    /// Revoked-account cleanup failed; the secret worker owns the retry.
    fn cleanup_failed(&self, _account: &ForgeAccountId) {}
}

type RefreshResult = Option<Result<()>>;
/// A credential renewal that requests are waiting on failed. Our own error text only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ForgeRenewalFailure {
    pub(crate) since_ms: i64,
    pub(crate) message: String,
}
#[cfg(test)]
struct ReceiptCommitPause {
    after_commit: bool,
    entered: Arc<tokio::sync::Notify>,
    release: std::sync::mpsc::Receiver<()>,
}
#[cfg(test)]
impl ReceiptCommitPause {
    fn wait(&self) -> Result<()> {
        self.entered.notify_one();
        self.release.recv_timeout(std::time::Duration::from_secs(10)).map_err(storage)
    }
}
#[derive(Default)]
struct State {
    account_cancels: BTreeMap<ForgeAccountId, CancellationToken>,
    origin_cancels: BTreeMap<ForgeOriginId, CancellationToken>,
    binding_cancels: BTreeMap<ForgeRepositoryRef, CancellationToken>,
    refreshing: BTreeMap<ForgeAccountId, (u64, watch::Receiver<RefreshResult>)>,
    /// The first failed request-time renewal per account and its latest error,
    /// until a request gets a usable credential, a renewal succeeds or the
    /// credential or authority changes. In memory only; `noli_forge_status` reports it.
    renewal_failures: BTreeMap<ForgeAccountId, ForgeRenewalFailure>,
    lifecycle: BTreeMap<ForgeAccountId, Arc<tokio::sync::Mutex<()>>>,
    /// The latest reachability probe per origin: (checked_ms, reachable).
    reachability: BTreeMap<ForgeOriginId, (i64, bool)>,
    #[cfg(test)]
    receipt_commit_pause: Option<ReceiptCommitPause>,
    #[cfg(test)]
    unreachable_for_test: std::collections::BTreeSet<ForgeOriginId>,
}

pub struct ForgeAccounts {
    core: Arc<Core>,
    secrets: Arc<dyn SecretStore>,
    transport: NativeTransport,
    cache: Arc<ForgeResourceCache>,
    state: Mutex<State>,
    pub(crate) ci_triggers: crate::runtime::forge_ci_actions::CiTriggerSelections,
    sync: OnceLock<Arc<dyn ForgeSecretSync>>,
    #[cfg(test)]
    refresh_waiters: watch::Sender<usize>,
}
impl fmt::Debug for ForgeAccounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("ForgeAccounts").finish_non_exhaustive() }
}
impl ForgeAccounts {
    pub fn new(core: Arc<Core>, secrets: Arc<dyn SecretStore>, transport: NativeTransport, cache: Arc<ForgeResourceCache>) -> Arc<Self> {
        Arc::new(Self { core, secrets, transport, cache, state: Mutex::default(), sync: OnceLock::new(), ci_triggers: Default::default(),
            #[cfg(test)] refresh_waiters: watch::channel(0).0 })
    }
    /// Consumers must fence each cache read/write with their authorized client.
    pub fn resource_cache(&self) -> &ForgeResourceCache { &self.cache }
    pub(crate) fn attach_sync(&self, sync: Arc<dyn ForgeSecretSync>) -> Result<()> {
        self.sync.set(sync).map_err(|_| ForgeError::Conflict("Forge secret sync is already attached.".into()))
    }
    /// The failed request-time renewal requests are still waiting on, if any.
    pub(crate) fn renewal_failure(&self, id: &ForgeAccountId) -> Option<ForgeRenewalFailure> {
        self.state.lock().renewal_failures.get(id).cloned()
    }
    fn renewal_recovered(&self, id: &ForgeAccountId) {
        self.state.lock().renewal_failures.remove(id);
    }
    fn renewal_failed(&self, id: &ForgeAccountId, error: &ForgeError) {
        let message = error.to_string();
        self.state.lock().renewal_failures.entry(id.clone())
            .and_modify(|failure| failure.message.clone_from(&message))
            .or_insert_with(|| ForgeRenewalFailure { since_ms: now_ms(), message });
    }
    #[cfg(test)]
    pub(crate) fn record_renewal_failure_for_test(&self, id: &ForgeAccountId, error: &ForgeError) {
        self.renewal_failed(id, error);
    }
    /// Whether this machine can reach the origin's API now, without spending any
    /// credential (`noli_forge::origins::reachable`). Checked before a renewal
    /// spends a single-use refresh token, and when another machine asks this
    /// lease holder to renew. A result stands for 30 s, so one decision probes once.
    pub(crate) async fn reachable(&self, origin: &ForgeOriginId) -> Result<()> {
        #[cfg(test)]
        if self.state.lock().unreachable_for_test.contains(origin) { return Err(unreachable_origin(&origin.0)); }
        let cached = self.state.lock().reachability.get(origin).copied();
        if let Some((checked, reachable)) = cached && now_ms().saturating_sub(checked) < REACHABILITY_FRESH_MS {
            return if reachable { Ok(()) } else { Err(unreachable_origin(&origin.0)) };
        }
        let (core, id) = (self.core.clone(), origin.clone());
        let (configured, trust) = tokio::task::spawn_blocking(move || -> Result<_> {
            let configured = core.forge_origin(&id).map_err(storage)?.ok_or_else(revoked)?;
            let trust = origin_trust(&core, &configured)?;
            Ok((configured, trust))
        }).await.map_err(storage)??;
        let client = self.transport.client(configured, trust, ActorContext::PublicMetadata)?;
        let probe = tokio::time::timeout(REACHABILITY_PROBE, noli_forge::origins::reachable(&client, &CancellationToken::new())).await;
        let reachable = matches!(probe, Ok(Ok(())));
        self.observe_reachability(origin, reachable);
        if reachable { Ok(()) } else { Err(unreachable_origin(&origin.0)) }
    }
    fn observe_reachability(&self, origin: &ForgeOriginId, reachable: bool) {
        self.state.lock().reachability.insert(origin.clone(), (now_ms(), reachable));
    }
    #[cfg(test)]
    pub(crate) fn set_unreachable_for_test(&self, origin: &ForgeOriginId, unreachable: bool) {
        let mut state = self.state.lock();
        if unreachable { state.unreachable_for_test.insert(origin.clone()); } else { state.unreachable_for_test.remove(origin); }
    }
    /// Whether a renewal of this account is in flight on this machine.
    pub(crate) fn renewing(&self, id: &ForgeAccountId) -> bool {
        self.state.lock().refreshing.contains_key(id)
    }
    pub(crate) fn sync_accounts(&self) -> Result<Vec<NativeForgeAccount>> {
        self.core.forge_accounts().map_err(storage)
    }
    pub(crate) fn sync_account(&self, id: &ForgeAccountId) -> Result<Option<NativeForgeAccount>> {
        self.core.forge_account(id).map_err(storage)
    }
    pub(crate) async fn sync_lock(&self, id: &ForgeAccountId) -> tokio::sync::OwnedMutexGuard<()> {
        self.lifecycle_gate(id).lock_owned().await
    }
    /// Caller holds the lifecycle lock. SecretStore I/O runs on a blocking worker.
    pub(crate) fn sync_payload(&self, id: &ForgeAccountId, local: &str) -> Result<Option<ForgeSyncPayload>> {
        let Some(account) = self.sync_account(id)? else { return Ok(None); };
        if account.scope != ForgeCredentialScope::Fleet || account.state != ForgeAccountState::Ready { return Ok(None); }
        let Some(value) = self.secrets.get(&secret_key(id)).map_err(storage)?.map(Zeroizing::new) else { return Ok(None); };
        let secret = ForgeSecret::decode(&value)?;
        let origin = self.core.forge_origin(&account.origin).map_err(storage)?.ok_or_else(revoked)?;
        self.sync_payload_with_secret(account, secret, local, origin).map(Some)
    }
    pub(crate) fn sync_origin_current(&self, origin: &ForgeOrigin) -> Result<bool> {
        Ok(self.core.forge_origin(&origin.id).map_err(storage)?.as_ref() == Some(origin))
    }
    pub(crate) fn sync_payload_with_secret(&self, mut account: NativeForgeAccount, secret: ForgeSecret, local: &str, origin: ForgeOrigin) -> Result<ForgeSyncPayload> {
        if account.origin != origin.id || !self.sync_origin_current(&origin)? { return Err(revoked()); }
        let ca_pem = origin.ca_policy.as_ref().map(|policy| self.core.forge_ca_policy(policy).map_err(storage)?.ok_or_else(revoked)).transpose()?;
        account.source_machine.get_or_insert_with(|| local.into());
        Ok(ForgeSyncPayload { account, origin, ca_pem, secret })
    }
    /// Caller holds the lifecycle lock. The journal closure must not reenter Core.
    /// Keep activation/origin authority locked through the exact-value vault CAS
    /// and journal append; publishing an older credential never advances a head.
    pub(crate) fn sync_publish<T>(&self, current: &NativeForgeAccount, payload: &ForgeSyncPayload, commit: Option<(&str, &str)>, journal: impl FnOnce() -> Result<T>) -> Result<Option<T>> {
        if current.state != ForgeAccountState::Ready || current.scope != ForgeCredentialScope::Fleet
            || current.id != payload.account.id || current.authorization_generation != payload.account.authorization_generation
            || current.origin != payload.account.origin || current.user_id != payload.account.user_id || current.method != payload.account.method
            || current.scopes != payload.account.scopes || current.installations != payload.account.installations { return Ok(None); }
        let mut shared = current.clone();
        let original = payload.account.source_machine.as_deref().ok_or_else(revoked)?;
        shared.source_machine.get_or_insert_with(|| original.into());
        let key = secret_key(&current.id);
        let mut outcome = None;
        self.core.compare_exchange_forge_account_guarded(current, &shared, Some(&payload.origin), || {
            let credential = (|| -> Result<bool> {
                if let Some((expected, replacement)) = commit {
                    return self.secrets.compare_exchange(&key, Some(expected), Some(replacement)).map_err(storage);
                }
                let Some(raw) = self.secrets.get(&key).map_err(storage)?.map(Zeroizing::new) else { return Ok(false); };
                if ForgeSecret::decode(&raw)? != payload.secret { return Ok(false); }
                self.secrets.compare_exchange(&key, Some(&raw), Some(&raw)).map_err(storage)
            })();
            match credential {
                Ok(false) => return Ok(false),
                Err(error) => { outcome = Some(Err(error)); return Ok(false); }
                Ok(true) => {},
            }
            outcome = Some(journal());
            Ok(outcome.as_ref().is_some_and(|result| result.is_ok()))
        }).map_err(storage)?;
        outcome.transpose()
    }
    /// Caller holds both the lifecycle lock and the admitted replica transaction.
    pub(crate) fn sync_install(&self, payload: ForgeSyncPayload, failed: bool) -> Result<bool> {
        let ForgeSyncPayload { mut account, origin, ca_pem, secret } = payload;
        if account.scope != ForgeCredentialScope::Fleet || account.state != ForgeAccountState::Ready
            || account.origin != origin.id || account.source_machine.as_deref().is_none_or(str::is_empty)
            || secret.revision == 0 {
            return Err(ForgeError::Input("Invalid synchronized forge credential.".into()));
        }
        BearerCredential::new(&secret.access)?;
        secret.validate_grant(origin.provider, account.method)?;
        let previous = self.sync_account(&account.id)?;
        if previous.as_ref().is_some_and(|old| old.scope == ForgeCredentialScope::ThisMachine || old.state == ForgeAccountState::Revoked) { return Ok(false); }
        let trust = match (&origin.ca_policy, ca_pem.as_deref()) {
            (Some(policy), Some(pem)) => {
                let trust = CaTrust::from_pem(pem)?;
                if trust.policy_ref() != *policy { return Err(revoked()); }
                Some(trust)
            }
            (None, None) => None,
            _ => return Err(revoked()),
        };
        self.transport.client(origin.clone(), trust, ActorContext::PublicMetadata)?;
        match self.core.forge_origin(&origin.id).map_err(storage)? {
            Some(existing) if existing != origin => return Err(ForgeError::Conflict("Configure the synchronized forge origin and trust policy on this machine first.".into())),
            Some(_) => {},
            None => {
                if let (Some(policy), Some(pem)) = (&origin.ca_policy, ca_pem.as_deref()) { self.core.put_forge_ca_policy(policy, pem).map_err(storage)?; }
                self.core.put_forge_origin(&origin).map_err(storage)?;
            }
        }
        if failed || secret.refresh_pending { account.state = ForgeAccountState::NeedsSignIn; }
        let key = secret_key(&account.id);
        let expected = self.secrets.get(&key).map_err(storage)?.map(Zeroizing::new);
        #[derive(Deserialize)]
        struct GrantMetadata { #[serde(default)] gitlab_scopes_verified: bool, refresh_pending: bool }
        let previous_secret = expected.as_ref().map(|raw| serde_json::from_str::<GrantMetadata>(raw).map_err(storage)).transpose()?;
        let changed_authority = previous.as_ref().is_some_and(|old| old.state != account.state
            || old.origin != account.origin || old.user_id != account.user_id || old.method != account.method
            || old.scopes != account.scopes || old.installations != account.installations
            || previous_secret.as_ref().is_some_and(|old| old.gitlab_scopes_verified != secret.gitlab_scopes_verified || old.refresh_pending != secret.refresh_pending));
        account.authorization_generation = match &previous {
            Some(old) if changed_authority => old.authorization_generation.checked_add(1).filter(|generation| i64::try_from(*generation).is_ok()).ok_or_else(revoked)?,
            Some(old) => old.authorization_generation,
            None => 1,
        };
        let replacement = if failed { None } else { Some(secret.encode()?) };
        if !self.secrets.compare_exchange(&key, expected.as_deref().map(String::as_str), replacement.as_deref().map(String::as_str)).map_err(storage)? { return Err(revoked()); }
        match self.core.compare_exchange_forge_account(previous.as_ref(), &account).map_err(storage) {
            Ok(true) => {},
            result => {
                self.secrets.compare_exchange(&key, replacement.as_deref().map(String::as_str), expected.as_deref().map(String::as_str)).map_err(storage)?;
                return Err(result.err().unwrap_or_else(revoked));
            }
        }
        if changed_authority {
            self.account_changed(&account.id);
            if let Some(old) = previous { self.cache.purge_account_generation(&account.id, old.authorization_generation).map_err(storage)?; }
        }
        if !failed && !secret.refresh_pending {
            self.cache.reauthorize(&account.id, account.authorization_generation).map_err(storage)?;
            if secret.usable(now_ms()) { self.renewal_recovered(&account.id); }
        }
        Ok(true)
    }
    /// Caller holds the lifecycle lock; an old receipt cannot purge a new activation.
    pub(crate) fn sync_withdraw(&self, id: &ForgeAccountId, retain_local: bool, issuer: bool) -> Result<()> {
        let Some(previous) = self.sync_account(id)? else { return Ok(()); };
        let mut account = previous.clone();
        if retain_local && issuer {
            if account.scope == ForgeCredentialScope::ThisMachine { return Ok(()); }
            account.scope = ForgeCredentialScope::ThisMachine;
        } else {
            account.state = if retain_local { ForgeAccountState::NeedsSignIn } else { ForgeAccountState::Revoked };
        }
        if account != previous {
            account.authorization_generation = previous.authorization_generation.checked_add(1).filter(|generation| i64::try_from(*generation).is_ok()).ok_or_else(revoked)?;
            if !self.core.compare_exchange_forge_account(Some(&previous), &account).map_err(storage)? { return Err(revoked()); }
            self.account_changed(id);
        }
        if !(retain_local && issuer) {
            let deletion = self.secrets.delete(&secret_key(id)).map_err(storage);
            let purge = self.cache.purge_account_generation(id, previous.authorization_generation).map_err(storage);
            deletion?;
            purge?;
        }
        Ok(())
    }
    /// The replica transaction supplies the lease fence; the SecretStore supplies CAS.
    pub(crate) fn sync_commit(&self, observed: &NativeForgeAccount, origin: &ForgeOrigin, expected: &str, replacement: &str) -> Result<bool> {
        let Some(current) = self.sync_account(&observed.id)? else { return Ok(false); };
        if current.state != ForgeAccountState::Ready || current.scope != ForgeCredentialScope::Fleet
            || current.authorization_generation != observed.authorization_generation
            || current.origin != observed.origin || current.user_id != observed.user_id || current.method != observed.method
            || current.scopes != observed.scopes || current.installations != observed.installations { return Ok(false); }
        self.core.compare_exchange_forge_account_guarded(&current, &current, Some(origin), || {
            self.secrets.compare_exchange(&secret_key(&observed.id), Some(expected), Some(replacement))
                .map_err(|_| noli_core::CoreError::InvalidInput("Forge credential persistence failed.".into()))
        }).map_err(storage)
    }
    pub(crate) async fn sync_reject(&self, id: &ForgeAccountId, revoke_remote: bool) -> Result<()> {
        let Some(previous) = self.sync_account(id)? else { return Ok(()); };
        if previous.state != ForgeAccountState::Ready { return Ok(()); }
        let secret = self.read_secret(id).await.ok();
        let mut account = previous.clone();
        account.state = ForgeAccountState::NeedsSignIn;
        account.authorization_generation = previous.authorization_generation.checked_add(1).filter(|generation| i64::try_from(*generation).is_ok()).ok_or_else(revoked)?;
        if !self.core.compare_exchange_forge_account(Some(&previous), &account).map_err(storage)? { return Err(revoked()); }
        self.account_changed(id);
        self.cache.purge_account_generation(id, previous.authorization_generation).map_err(storage)?;
        if revoke_remote && let Some((_, secret)) = secret { self.remote_revoke(&previous, &secret).await; }
        Ok(())
    }
    pub fn connections(&self) -> Result<Vec<ForgeConnection>> {
        let accounts = self.core.forge_accounts().map_err(storage)?;
        self.core.forge_origins().map_err(storage)?.into_iter().map(|origin| {
            let probe = self.core.forge_origin_probe(&origin.id).map_err(storage)?;
            let accounts = accounts.iter().filter(|a| a.origin == origin.id && a.state != ForgeAccountState::Revoked).cloned().collect();
            Ok(ForgeConnection { origin, probe, accounts })
        }).collect()
    }
    /// Rate-limit windows already observed for this account; no request is sent.
    pub(crate) fn rate_headroom(&self, origin: &ForgeOriginId, account: &ForgeAccountId) -> Vec<noli_forge::transport::RateHeadroom> {
        self.transport.rate_headroom(origin, account)
    }
    pub(crate) fn local_pressure(&self, origin: &ForgeOriginId, account: &ForgeAccountId) -> Option<noli_forge::transport::LocalPressure> {
        self.transport.local_pressure(origin, account)
    }
    fn account(&self, id: &ForgeAccountId) -> Result<NativeForgeAccount> {
        let account = self.core.forge_account(id).map_err(storage)?.filter(|a| a.state == ForgeAccountState::Ready).ok_or_else(revoked)?;
        if self.sync.get().is_some_and(|sync| !sync.may_access(&account)) { return Err(revoked()); }
        Ok(account)
    }
    fn trust(&self, origin: &ForgeOrigin) -> Result<Option<CaTrust>> {
        origin_trust(&self.core, origin)
    }
    async fn read_secret(&self, id: &ForgeAccountId) -> Result<(Zeroizing<String>, ForgeSecret)> {
        let store = self.secrets.clone();
        let key = secret_key(id);
        let value = tokio::task::spawn_blocking(move || store.get(&key)).await.map_err(storage)?.map_err(storage)?.map(Zeroizing::new).ok_or_else(revoked)?;
        let secret = ForgeSecret::decode(&value)?;
        Ok((value, secret))
    }
    async fn cas_secret(&self, id: &ForgeAccountId, expected: Option<Zeroizing<String>>, replacement: Option<Zeroizing<String>>) -> Result<bool> {
        let store = self.secrets.clone();
        let key = secret_key(id);
        tokio::task::spawn_blocking(move || store.compare_exchange(&key, expected.as_ref().map(|s| s.as_str()), replacement.as_ref().map(|s| s.as_str())))
            .await.map_err(storage)?.map_err(storage)
    }
    pub fn origin_changed(&self, origin: &ForgeOriginId) {
        if let Some(cancel) = self.state.lock().origin_cancels.remove(origin) { cancel.cancel(); }
    }
    pub fn account_changed(&self, account: &ForgeAccountId) {
        let mut state = self.state.lock();
        state.refreshing.remove(account);
        state.renewal_failures.remove(account);
        if let Some(cancel) = state.account_cancels.remove(account) { cancel.cancel(); }
    }
    pub fn bind_repository(&self, repository: &ForgeRepositoryRef, account: &ForgeAccountId) -> Result<ForgeActorBinding> {
        let previous = self.core.forge_actor_binding(repository).map_err(storage)?;
        let binding = self.core.bind_forge_actor(repository, account).map_err(storage)?;
        if previous.as_ref() != Some(&binding) {
            if let Some(cancel) = self.state.lock().binding_cancels.remove(repository) { cancel.cancel(); }
        }
        Ok(binding)
    }
    /// Automatic selection; `None` when a usable account was already selected, which is kept.
    pub(crate) fn bind_repository_if_unselected(&self, repository: &ForgeRepositoryRef, account: &ForgeAccountId) -> Result<Option<ForgeActorBinding>> {
        let binding = self.core.bind_forge_actor_if_unselected(repository, account).map_err(storage)?;
        // Clients authorized under a replaced (disconnected) selection must not continue.
        if binding.is_some() && let Some(cancel) = self.state.lock().binding_cancels.remove(repository) { cancel.cancel(); }
        Ok(binding)
    }
    pub async fn client_for_origin(self: &Arc<Self>, origin: &ForgeOriginId, account: &ForgeAccountId) -> Result<AuthorizedForgeClient> {
        self.authorize(origin, account, None).await
    }
    pub async fn client_for_repository(self: &Arc<Self>, repository: &ForgeRepositoryRef) -> Result<AuthorizedForgeClient> {
        self.client_for_repository_with_priority(repository, noli_forge::transport::Priority::Interactive, &CancellationToken::new()).await
    }
    pub(crate) async fn client_for_repository_with_priority(self: &Arc<Self>, repository: &ForgeRepositoryRef,
        priority: noli_forge::transport::Priority, cancel: &CancellationToken) -> Result<AuthorizedForgeClient> {
        let (core, selected) = (self.core.clone(), repository.clone());
        let binding = tokio::task::spawn_blocking(move || core.forge_actor_binding(&selected)).await.map_err(storage)?.map_err(storage)?
            .ok_or_else(|| ForgeError::Auth("Select an acting account for this repository.".into()))?;
        let account = binding.account.clone();
        let client = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ForgeError::Cancelled("Forge request cancelled.".into())),
            result = self.authorize(&repository.origin, &account, Some(binding)) => result?,
        };
        client.ensure_installation_access(repository, priority, cancel).await?;
        Ok(client)
    }
    /// Admission only for an already stored exact-context observation. This lease cannot send requests.
    pub(crate) async fn cache_lease_for_repository(self: &Arc<Self>, repository: &ForgeRepositoryRef) -> Result<ForgeCacheLease> {
        let binding = self.core.forge_actor_binding(repository).map_err(storage)?.ok_or_else(revoked)?;
        let client = self.authorize(&repository.origin, &binding.account.clone(), Some(binding)).await?;
        // Cache admission has no provider request to acquire the credential.
        // Inspect its durable pending fence once, including after a restart.
        let (raw, secret) = self.credential_snapshot(&client).await?;
        if secret.refresh_pending {
            self.renewal_rejected(&client, &raw).await?;
            return Err(revoked());
        }
        self.trust(&client.origin)?;
        let context = client.cache_context(repository).await?;
        Ok(ForgeCacheLease { client, context })
    }

    pub async fn diagnostics(self: &Arc<Self>, repository: &ForgeRepositoryRef, cancel: &CancellationToken) -> Result<ForgeAccountDiagnostics> {
        let client = self.client_for_repository_with_priority(repository, noli_forge::transport::Priority::Interactive, cancel).await?;
        let path = match &repository.id {
            StableRepositoryId::Github { repository_id, .. } => format!("repositories/{repository_id}"),
            StableRepositoryId::Gitlab { project_id } => format!("projects/{project_id}"),
        };
        let response = match client.request(ApiRequest::get(path), cancel).await {
            Ok(response) => response,
            Err(error) => return Err(client.explain_repository_not_found(error, &noli_forge::origins::RepositorySelector::Stable(repository.id.clone()), cancel).await),
        };
        let metadata: serde_json::Value = response.json()?;
        let mut permissions = BTreeMap::new();
        let mut limitations = Vec::new();
        let access_level = if client.origin.provider == ForgeKind::Gitlab {
            let levels = ["project_access", "group_access"].map(|key| metadata.pointer(&format!("/permissions/{key}/access_level")).and_then(|v| v.as_u64()));
            let level = levels.into_iter().flatten().max().and_then(|n| u32::try_from(n).ok());
            if let Some(level) = level {
                permissions.insert("read_repository".into(), level >= 20);
                permissions.insert("push".into(), level >= 30);
                permissions.insert("maintain".into(), level >= 40);
                limitations.push("GitLab access level does not establish protected-branch, feature-tier or operation-specific permission.".into());
            } else { limitations.push("GitLab omitted project/group access levels; permissions remain unknown.".into()); }
            level
        } else {
            if let Some(values) = metadata.get("permissions").and_then(|v| v.as_object()) {
                for (name, value) in values { if let Some(allowed) = value.as_bool() { permissions.insert(name.clone(), allowed); } }
            }
            if permissions.is_empty() { limitations.push("GitHub omitted repository permissions; write permission is not established.".into()); }
            limitations.push("Repository permissions do not establish fine-grained token permissions or organization Projects access.".into());
            None
        };
        let graphql_request = match &repository.id {
            StableRepositoryId::Github { .. } => ApiRequest::graphql_query("query { viewer { login } }", serde_json::json!({}), 1),
            StableRepositoryId::Gitlab { .. } => ApiRequest::graphql_query("query { currentUser { username } }", serde_json::json!({}), 1),
        }?;
        let graphql = capability(client.request(graphql_request, cancel).await, Some(if client.origin.provider == ForgeKind::Github { "/data/viewer" } else { "/data/currentUser" }));
        let projects = match &repository.id {
            StableRepositoryId::Github { node_id, .. } => {
                let request = ApiRequest::graphql_query("query($id: ID!) { node(id: $id) { ... on Repository { projectsV2(first: 1) { nodes { id } } } } }", serde_json::json!({"id":node_id}), 2)?;
                limitations.push("Projects check covers repository-linked Projects read access only, not all organization projects or project writes.".into());
                capability(client.request(request, cancel).await, Some("/data/node/projectsV2"))
            }
            StableRepositoryId::Gitlab { project_id } => {
                limitations.push("GitLab check covers native issue boards. Advanced board fields and group boards depend on instance version and tier.".into());
                capability(client.request(ApiRequest::get(format!("projects/{project_id}/boards")), cancel).await, None)
            }
        };
        let probe = noli_forge::origins::probe_origin(&client, cancel).await?;
        client.ensure_current().await?;
        self.core.put_forge_origin_probe(&probe, client.origin.revision).map_err(storage)?;
        limitations.extend(probe.limitations);
        Ok(ForgeAccountDiagnostics { actor: client.acting_identity(), repository: repository.clone(), checked_ms: now_ms(), permissions, access_level, projects, graphql, limitations })
    }
    async fn authorize(self: &Arc<Self>, origin: &ForgeOriginId, id: &ForgeAccountId, binding: Option<ForgeActorBinding>) -> Result<AuthorizedForgeClient> {
        let mut guard = self.lifecycle_gate(id).lock_owned().await;
        let (service, origin_id, account_id) = (self.clone(), origin.clone(), id.clone());
        let (account, origin) = tokio::task::spawn_blocking(move || {
            let account = service.account(&account_id)?;
            if account.origin != origin_id { return Err(revoked()); }
            let origin = service.core.forge_origin(&origin_id).map_err(storage)?.ok_or_else(revoked)?;
            Ok((account, origin))
        }).await.map_err(storage)??;
        let (account_cancel, origin_cancel, binding_cancel) = {
            let mut state = self.state.lock();
            (state.account_cancels.entry(id.clone()).or_default().clone(),
             state.origin_cancels.entry(origin.id.clone()).or_default().clone(),
             binding.as_ref().map(|b| state.binding_cancels.entry(b.repository.clone()).or_default().clone()))
        };
        let client = AuthorizedForgeClient { service: self.clone(), account, origin, binding, account_cancel, origin_cancel, binding_cancel, gitlab_scopes_verified: AtomicBool::new(false) };
        loop {
            client.ensure_authority().await?;
            let flight = self.refresh_flight(&client);
            let Some(flight) = flight else { break; };
            if flight.borrow().is_some() { return Err(revoked()); }
            drop(guard);
            self.wait_refresh(flight).await?;
            guard = self.lifecycle_gate(id).lock_owned().await;
        }
        self.cache.reauthorize(id, client.account.authorization_generation).map_err(storage)?;
        if let Err(error) = client.ensure_current().await {
            self.cache.purge_account_generation(id, client.account.authorization_generation).map_err(storage)?;
            return Err(error);
        }
        Ok(client)
    }

    pub(crate) fn prepare_acquired(&self, origin: &ForgeOriginId, scope: ForgeCredentialScope, reconnect: Option<&ForgeAccountId>) -> Result<ForgeCredentialTarget> {
        let origin = self.core.forge_origin(origin).map_err(storage)?.ok_or_else(|| ForgeError::Input("Configure the forge origin first.".into()))?;
        let previous = reconnect.map(|id| self.core.forge_account(id).map_err(storage)?.ok_or_else(revoked)).transpose()?;
        if previous.as_ref().is_some_and(|account| account.state == ForgeAccountState::Revoked || account.origin != origin.id || account.scope != scope) { return Err(revoked()); }
        let trust = self.trust(&origin)?;
        let mut state = self.state.lock();
        let origin_cancel = state.origin_cancels.entry(origin.id.clone()).or_default().clone();
        let account_cancel = previous.as_ref().map(|account| state.account_cancels.entry(account.id.clone()).or_default().clone());
        Ok(ForgeCredentialTarget { origin, trust, scope, previous, origin_cancel, account_cancel })
    }
    pub(crate) fn ensure_acquisition_current(&self, target: &ForgeCredentialTarget) -> Result<()> {
        if target.origin_cancel.is_cancelled() || target.account_cancel.as_ref().is_some_and(CancellationToken::is_cancelled)
            || !self.sync_origin_current(&target.origin)? { return Err(revoked()); }
        if let Some(previous) = &target.previous {
            if self.core.forge_account(&previous.id).map_err(storage)?.as_ref() != Some(previous) { return Err(revoked()); }
        }
        Ok(())
    }
    pub(crate) async fn connect_acquired(self: &Arc<Self>, target: ForgeCredentialTarget, mut acquired: AcquiredForgeCredential, cancel: &CancellationToken) -> Result<NativeForgeAccount> {
        self.ensure_acquisition_current(&target)?;
        if acquired.origin != target.origin || acquired.trust.as_ref().map(CaTrust::policy_ref) != target.trust.as_ref().map(CaTrust::policy_ref) { return Err(revoked()); }
        let grant = match (acquired.grant, acquired.method, acquired.origin.provider) {
            (AcquiredGrant::GitlabPkce, ForgeAuthMethod::OAuth, ForgeKind::Gitlab) if acquired.redirect_uri.as_ref().is_some_and(|uri| !uri.is_empty()) => ForgeGrant::GitlabPkce,
            (AcquiredGrant::GithubDevice, ForgeAuthMethod::GithubApp, ForgeKind::Github) if acquired.redirect_uri.is_none() => ForgeGrant::GithubDevice,
            _ => return Err(ForgeError::Auth("The acquired grant does not match this forge origin or authentication method.".into())),
        };
        if acquired.public_client_id.is_empty() || acquired.expires_ms.is_some_and(|expiry| expiry <= now_ms())
            || acquired.refresh_expires_ms.is_some_and(|expiry| expiry <= now_ms()) { return Err(revoked()); }
        let secret = ForgeSecret { access: acquired.access, refresh: acquired.refresh, expires_ms: acquired.expires_ms, issued_ms: acquired.issued_ms,
            refresh_expires_ms: acquired.refresh_expires_ms, grant: Some(grant), public_client_id: Some(std::mem::take(&mut *acquired.public_client_id)),
            redirect_uri: acquired.redirect_uri.map(|mut uri| std::mem::take(&mut *uri)), revision: 1, refresh_pending: false, gitlab_scopes_verified: false };
        secret.validate_grant(target.origin.provider, acquired.method)?;
        let service = self.clone(); let cancel = cancel.clone();
        tokio::spawn(async move { service.install_credential_owned(target, secret, acquired.method, &cancel).await }).await.map_err(storage)?
    }
    /// Explicit token ingress; token is never included in a public DTO or Core event.
    pub async fn connect_token(self: &Arc<Self>, origin_id: &ForgeOriginId, token: Zeroizing<String>, scope: ForgeCredentialScope, cancel: &CancellationToken) -> Result<NativeForgeAccount> {
        let target = self.prepare_acquired(origin_id, scope, None)?;
        let service = self.clone(); let cancel = cancel.clone();
        tokio::spawn(async move { service.install_credential_owned(target, ForgeSecret::scoped(token), ForgeAuthMethod::ScopedToken, &cancel).await }).await.map_err(storage)?
    }
    fn lifecycle_gate(&self, id: &ForgeAccountId) -> Arc<tokio::sync::Mutex<()>> {
        self.state.lock().lifecycle.entry(id.clone()).or_default().clone()
    }
    pub async fn reconnect_token(self: &Arc<Self>, id: &ForgeAccountId, token: Zeroizing<String>, cancel: &CancellationToken) -> Result<NativeForgeAccount> {
        let previous = self.core.forge_account(id).map_err(storage)?.ok_or_else(revoked)?;
        let target = self.prepare_acquired(&previous.origin, previous.scope, Some(id))?;
        let service = self.clone(); let cancel = cancel.clone();
        tokio::spawn(async move { service.install_credential_owned(target, ForgeSecret::scoped(token), ForgeAuthMethod::ScopedToken, &cancel).await }).await.map_err(storage)?
    }
    async fn install_credential_owned(self: &Arc<Self>, target: ForgeCredentialTarget, mut secret: ForgeSecret, method: ForgeAuthMethod, cancel: &CancellationToken) -> Result<NativeForgeAccount> {
        let id = target.previous.as_ref().map_or_else(|| ForgeAccountId(uuid::Uuid::new_v4().to_string()), |account| account.id.clone());
        let _guard = self.lifecycle_gate(&id).lock_owned().await;
        self.ensure_acquisition_current(&target)?;
        self.connection_current(&target.origin, cancel)?;
        let client = self.transport.client(target.origin.clone(), target.trust.clone(), ActorContext::Account { id: id.clone(), credential: BearerCredential::new(&secret.access)? })?;
        let combined = cancel.child_token();
        let validation = async {
            let response = client.request(ApiRequest::get("user"), &combined).await?;
            let (installations,installation_access) = if method == ForgeAuthMethod::GithubApp { github_installations(&client, &combined).await? } else { (Vec::new(),Vec::new()) };
            let token_scopes = match (target.origin.provider, method) {
                (ForgeKind::Gitlab, ForgeAuthMethod::ScopedToken) => Some(gitlab_token_scopes(&client, &combined).await?),
                (ForgeKind::Gitlab, ForgeAuthMethod::OAuth) => gitlab_oauth_scopes(&client, &combined).await?,
                _ => None,
            };
            Ok::<_, ForgeError>((response, installations, installation_access, token_scopes))
        };
        let (response, installations, installation_access, token_scopes) = tokio::select! {
            result = validation => result?,
            _ = target.cancelled() => { combined.cancel(); return Err(revoked()); },
            _ = cancel.cancelled() => { combined.cancel(); return Err(revoked()); },
        };
        self.ensure_acquisition_current(&target)?;
        let ForgeCredentialTarget { origin, scope, previous, .. } = target;
        let origin_id = &origin.id;
        let user: serde_json::Value = response.json()?;
        let user_id = user.get("id").and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
            .ok_or_else(|| ForgeError::Failed("Forge user response has no stable user ID.".into()))?;
        if previous.as_ref().is_some_and(|account| account.user_id != user_id) {
            return Err(ForgeError::Auth("The token belongs to a different forge user. Add it as a separate account.".into()));
        }
        let login_field = if origin.provider == ForgeKind::Github { "login" } else { "username" };
        let login = user.get(login_field).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| ForgeError::Failed("Forge user response has no account login.".into()))?.to_owned();
        secret.gitlab_scopes_verified = origin.provider == ForgeKind::Gitlab && token_scopes.is_some();
        let scopes = if let Some((token_user, scopes)) = token_scopes {
            if user_id.parse::<u64>().ok() != Some(token_user) { return Err(ForgeError::Auth("GitLab token ownership does not match the authenticated user.".into())); }
            scopes
        } else if origin.provider == ForgeKind::Github {
            response.headers.get("x-oauth-scopes").and_then(|v| v.to_str().ok()).map(|v| v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
        } else {
            // Missing native OAuth introspection is not a verified scope grant.
            Vec::new()
        };
        if cancel.is_cancelled() || self.core.forge_origin(origin_id).map_err(storage)?.as_ref() != Some(&origin) { return Err(revoked()); }
        let authorization_generation = match &previous {
            Some(account) => account.authorization_generation.checked_add(1).filter(|value| i64::try_from(*value).is_ok()).ok_or_else(|| ForgeError::Failed("Forge authorization generation exhausted.".into()))?,
            None => 1,
        };
        let app_install_url = if method == ForgeAuthMethod::GithubApp {
            github_app(&origin, secret.public_client_id.as_deref(), installation_access.iter().find_map(|installation| installation.app_slug.as_deref())).install_url
        } else { None };
        let account = NativeForgeAccount { id: id.clone(), origin: origin_id.clone(), user_id, login, method, scopes, installations, installation_access, app_install_url, verified_ms: now_ms(), scope, state: ForgeAccountState::Ready, source_machine: previous.as_ref().and_then(|account| account.source_machine.clone()), authorization_generation };
        let expected = if previous.is_some() {
            let store = self.secrets.clone(); let key = secret_key(&id);
            tokio::task::spawn_blocking(move || store.get(&key)).await.map_err(storage)?.map_err(storage)?.map(Zeroizing::new)
        } else { None };
        let revision = expected.as_ref().map(|value| ForgeSecret::decode(value)).transpose()?.map_or(Ok(1), |secret| secret.revision.checked_add(1).ok_or_else(|| ForgeError::Failed("Forge credential revision exhausted.".into())))?;
        if cancel.is_cancelled() || self.core.forge_origin(origin_id).map_err(storage)?.as_ref() != Some(&origin) { return Err(revoked()); }
        secret.revision = revision;
        let rollback = expected.clone();
        let encoded = secret.encode()?;
        if !self.cas_secret(&id, expected, Some(encoded.clone())).await? { return Err(ForgeError::Conflict("Forge credential changed while connecting.".into())); }
        let committed = if cancel.is_cancelled() { Ok(false) } else {
            self.core.compare_exchange_forge_account_authorized(previous.as_ref(), &account, &origin, None).map_err(storage)
        };
        match committed {
            Ok(true) => {},
            result => {
                if self.core.forge_account(&id).map_err(storage)? == previous {
                    self.cas_secret(&id, Some(encoded), rollback).await?;
                }
                return Err(result.err().unwrap_or_else(|| ForgeError::Conflict("Forge account identity already exists.".into())));
            }
        }
        if previous.is_some() { self.account_changed(&id); }
        self.cache.reauthorize(&id, authorization_generation).map_err(storage)?;
        if let Err(error) = self.connection_current(&origin, cancel) {
            self.discard_connection(&account, encoded).await?;
            return Err(error);
        }
        let publication = if let Some(sync) = self.sync.get() { sync.saved(&account, &secret, &origin).await } else { Ok(()) };
        if let Err(error) = self.connection_current(&origin, cancel) {
            self.discard_connection(&account, encoded).await?;
            return Err(error);
        }
        publication?;
        Ok(account)
    }

    fn connection_current(&self, origin: &ForgeOrigin, cancel: &CancellationToken) -> Result<()> {
        if cancel.is_cancelled() || !self.sync_origin_current(origin)? { return Err(revoked()); }
        Ok(())
    }

    /// The lifecycle owner discards only its activation and exact installed value.
    /// Keep the Core fence across SecretStore CAS so a newer activation is untouched.
    async fn discard_connection(&self, installed: &NativeForgeAccount, encoded: Zeroizing<String>) -> Result<()> {
        let core = self.core.clone(); let secrets = self.secrets.clone(); let installed = installed.clone();
        let discarded = tokio::task::spawn_blocking(move || -> Result<_> {
            let Some(current) = core.forge_account(&installed.id).map_err(storage)? else { return Ok(None); };
            if current.authorization_generation != installed.authorization_generation || current.state != ForgeAccountState::Ready { return Ok(None); }
            let mut account = current.clone(); account.state = ForgeAccountState::Revoked;
            account.authorization_generation = account.authorization_generation.checked_add(1).filter(|value| i64::try_from(*value).is_ok()).ok_or_else(revoked)?;
            let mut deletion_error = None;
            let changed = core.compare_exchange_forge_account_guarded(&current, &account, None, || {
                match secrets.compare_exchange(&secret_key(&account.id), Some(&encoded), None) {
                    Ok(changed) => Ok(changed),
                    Err(error) => {
                        // This activation remains fenced and recoverable if the vault is unavailable.
                        deletion_error = Some(storage(error));
                        Ok(true)
                    }
                }
            }).map_err(storage)?;
            Ok(changed.then_some((account, deletion_error)))
        }).await.map_err(storage)??;
        if let Some((account, deletion_error)) = discarded {
            self.account_changed(&account.id);
            let cleanup = self.cleanup_revoked(&account).await;
            if let Some(error) = deletion_error { return Err(error); }
            cleanup?;
        }
        Ok(())
    }

    /// Read only a published credential for this lease. Installers and imports
    /// retain the same gate through vault replacement, Core activation and rollback.
    async fn credential_snapshot(&self, client: &AuthorizedForgeClient) -> Result<(Zeroizing<String>, ForgeSecret)> {
        let _guard = self.wait_current_refresh(client).await?;
        let snapshot = self.read_secret(&client.account.id).await?;
        client.ensure_authority().await?;
        client.gitlab_scopes_verified.store(snapshot.1.gitlab_scopes_verified && !snapshot.1.refresh_pending, Ordering::Release);
        Ok(snapshot)
    }
    async fn credential(self: &Arc<Self>, client: &AuthorizedForgeClient) -> Result<(BearerCredential, u64)> {
        let (_, secret) = self.credential_snapshot(client).await?;
        let secret = if secret.usable(now_ms()) { secret } else {
            self.renew(client).await?;
            let (_, secret) = self.credential_snapshot(client).await?;
            if secret.refresh_pending || secret.expires_ms.is_some_and(|expiry| expiry <= now_ms()) { return Err(revoked()); }
            secret
        };
        self.renewal_recovered(&client.account.id);
        Ok((BearerCredential::new(&secret.access)?, secret.revision))
    }
    async fn authentication_rejected(&self, client: &AuthorizedForgeClient, revision: u64) -> Result<()> {
        let observed = &client.account;
        let _guard = self.lifecycle_gate(&observed.id).lock_owned().await;
        let Some(previous) = self.core.forge_account(&observed.id).map_err(storage)? else { return Ok(()); };
        if previous.state != ForgeAccountState::Ready || previous.authorization_generation != observed.authorization_generation { return Ok(()); }
        let (_, current) = self.read_secret(&observed.id).await?;
        if current.revision != revision || current.refresh_pending || client.ensure_current().await.is_err() { return Ok(()); }
        self.reject_account_owned(client, &previous).await
    }
    async fn renewal_rejected(&self, client: &AuthorizedForgeClient, expected: &str) -> Result<()> {
        let _guard = self.lifecycle_gate(&client.account.id).lock_owned().await;
        if client.ensure_authority().await.is_err() { return Ok(()); }
        let (current, _) = self.read_secret(&client.account.id).await?;
        // Installation and Fleet import hold this same lifecycle gate. A late
        // rejection cannot demote a replacement grant or a newer activation.
        if current.as_str() != expected { return Ok(()); }
        let Some(previous) = self.core.forge_account(&client.account.id).map_err(storage)? else { return Ok(()); };
        if client.ensure_authority().await.is_err() { return Ok(()); }
        self.reject_account_owned(client, &previous).await
    }
    /// Caller holds the existing account lifecycle gate and credential fence.
    async fn reject_account_owned(&self, client: &AuthorizedForgeClient, previous: &NativeForgeAccount) -> Result<()> {
        let mut account = previous.clone();
        account.state = ForgeAccountState::NeedsSignIn;
        account.authorization_generation = account.authorization_generation.checked_add(1).filter(|value| i64::try_from(*value).is_ok()).ok_or_else(|| ForgeError::Failed("Forge authorization generation exhausted.".into()))?;
        if self.core.compare_exchange_forge_account_authorized(Some(previous), &account, &client.origin, client.binding.as_ref()).map_err(storage)? {
            self.account_changed(&account.id);
            self.cache.purge_account_generation(&account.id, previous.authorization_generation).map_err(storage)?;
            if account.scope == ForgeCredentialScope::Fleet && let Some(sync) = self.sync.get() { sync.rejected(&account).await?; }
        }
        Ok(())
    }
    fn refresh_flight(&self, client: &AuthorizedForgeClient) -> Option<watch::Receiver<RefreshResult>> {
        self.state.lock().refreshing.get(&client.account.id)
            .filter(|(generation, _)| *generation == client.account.authorization_generation)
            .map(|(_, receiver)| receiver.clone())
    }
    async fn wait_refresh(&self, mut receiver: watch::Receiver<RefreshResult>) -> Result<()> {
        // Tests observe an actual flight join, not the first poll of a future
        // that may still be waiting for an off-worker Core read.
        #[cfg(test)]
        let _joined = {
            struct Joined<'a>(&'a watch::Sender<usize>);
            impl Drop for Joined<'_> { fn drop(&mut self) { self.0.send_modify(|count| *count -= 1); } }
            self.refresh_waiters.send_modify(|count| *count += 1);
            Joined(&self.refresh_waiters)
        };
        loop {
            if let Some(result) = receiver.borrow().clone() { return result; }
            receiver.changed().await.map_err(|_| ForgeError::Failed("Forge renewal owner stopped.".into()))?;
        }
    }
    /// Return the admitted lifecycle guard so credential reads need no second
    /// lock or pre-read authority check. Only live-owner waits release the gate.
    async fn wait_current_refresh(&self, client: &AuthorizedForgeClient) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        loop {
            let guard = self.lifecycle_gate(&client.account.id).lock_owned().await;
            client.ensure_authority().await?;
            let Some(flight) = self.refresh_flight(client) else { return Ok(guard); };
            if flight.borrow().is_some() { return Err(revoked()); }
            drop(guard);
            self.wait_refresh(flight).await?;
        }
    }
    async fn renew(self: &Arc<Self>, client: &AuthorizedForgeClient) -> Result<()> {
        self.renew_with(client, false).await
    }
    /// Rotates a fleet credential whose refresh lease this machine holds once its
    /// renewal point passes, before any recipient's copy expires. It joins the same
    /// single flight as request-time renewal; `before_refresh` rechecks the lease.
    pub(crate) async fn renew_ahead(self: &Arc<Self>, origin: &ForgeOriginId, id: &ForgeAccountId) -> Result<()> {
        let client = self.client_for_origin(origin, id).await?;
        self.renew_with(&client, true).await
    }
    async fn renew_with(self: &Arc<Self>, client: &AuthorizedForgeClient, ahead: bool) -> Result<()> {
        let guard = self.lifecycle_gate(&client.account.id).lock_owned().await;
        client.ensure_authority().await?;
        if let Some(receiver) = self.refresh_flight(client) {
            if receiver.borrow().is_some() { return Err(revoked()); }
            drop(guard);
            return self.wait_refresh(receiver).await;
        }
        let snapshot = self.read_secret(&client.account.id).await?;
        client.ensure_authority().await?;
        let now = now_ms();
        if snapshot.1.usable(now) && !(ahead && snapshot.1.renew_at().is_some_and(|at| now >= at)) { return Ok(()); }
        let (sender, receiver) = watch::channel(None);
        self.state.lock().refreshing.insert(client.account.id.clone(), (client.account.authorization_generation, receiver.clone()));
        let service = self.clone();
        let client = client.clone();
        let owned_flight = receiver.clone();
        tokio::spawn(async move {
            let mut pending = None;
            let result = service.rotate_owned(&client, snapshot, ahead, &mut pending).await;
            let _guard = service.lifecycle_gate(&client.account.id).lock_owned().await;
            // Cleanup failure must not replace a consumed grant's exact outcome.
            // Keep the flight until durable state proves its fence unnecessary.
            let retain = service.retain_refresh_fence(&client, pending.as_ref(), result.is_err()).await;
            if !retain {
                let mut state = service.state.lock();
                if state.refreshing.get(&client.account.id).is_some_and(|(generation, receiver)|
                    *generation == client.account.authorization_generation && receiver.same_channel(&owned_flight)) {
                    state.refreshing.remove(&client.account.id);
                }
            }
            // Requests wait only on request-time renewals; an early one that
            // fails leaves their still-usable credential in service.
            match &result {
                Ok(()) => service.renewal_recovered(&client.account.id),
                Err(error) if !ahead => service.renewal_failed(&client.account.id, error),
                Err(_) => {},
            }
            sender.send_replace(Some(result));
        });
        drop(guard);
        self.wait_refresh(receiver).await
    }
    /// Caller holds the lifecycle gate through this decision and notification.
    async fn retain_refresh_fence(&self, client: &AuthorizedForgeClient, pending: Option<&Zeroizing<String>>, failed: bool) -> bool {
        let previous = match self.core.forge_account(&client.account.id) {
            Ok(Some(account)) if account.state == ForgeAccountState::Ready
                && account.authorization_generation == client.account.authorization_generation => account,
            Ok(_) => return false,
            Err(_) => return true,
        };
        let Ok((current, secret)) = self.read_secret(&client.account.id).await else { return true; };
        if !secret.refresh_pending { return false; }
        if failed && pending.is_some_and(|expected| expected.as_str() == current.as_str()) && client.ensure_authority().await.is_ok() {
            let _ = self.reject_account_owned(client, &previous).await;
            return match self.core.forge_account(&client.account.id) {
                Ok(Some(account)) => account.state == ForgeAccountState::Ready
                    && account.authorization_generation == client.account.authorization_generation,
                Ok(None) => false,
                Err(_) => true,
            };
        }
        true
    }
    async fn rotate_owned(&self, client: &AuthorizedForgeClient, (original, mut secret): (Zeroizing<String>, ForgeSecret), ahead: bool, owned_pending: &mut Option<Zeroizing<String>>) -> Result<()> {
        if secret.refresh_pending {
            *owned_pending = Some(original);
            return Err(ForgeError::Auth("A previous token rotation has an unknown outcome. Reconnect this account.".into()));
        }
        let renewable = secret.grant.is_some() && secret.refresh.is_some() && secret.refresh_expires_ms.is_none_or(|expiry| expiry > now_ms());
        // An early renewal never demotes a still-usable credential; requests
        // reject a grant that cannot be renewed once they need its renewal.
        if ahead && (!renewable || secret.validate_grant(client.origin.provider, client.account.method).is_err()) { return Ok(()); }
        if let Err(error) = secret.validate_grant(client.origin.provider, client.account.method) {
            self.renewal_rejected(client, &original).await?;
            return Err(error);
        }
        if !renewable {
            self.renewal_rejected(client, &original).await?;
            return Err(ForgeError::Auth("This grant cannot be renewed. Sign in again.".into()));
        }
        let epoch = if client.account.scope == ForgeCredentialScope::Fleet {
            let Some(epoch) = self.sync.get().ok_or_else(|| ForgeError::Auth("Fleet credential renewal requires an active secure-sync lease.".into()))?.before_refresh(&client.account, ahead).await? else { return Ok(()); };
            Some(epoch)
        } else { None };
        // Refresh tokens are single-use on every supported forge. Never spend one
        // from a machine that cannot reach the forge, where a lost attempt would
        // demand a new sign-in; a fleet peer that can reach it renews instead.
        self.reachable(&client.origin.id).await?;
        secret.refresh_pending = true;
        let pending = secret.encode()?;
        // A storage failure can occur after the CAS reached durable storage.
        // Cleanup may demote only this exact attempted pending receipt.
        *owned_pending = Some(pending.clone());
        let staged = if let Some(epoch) = epoch {
            self.sync.get().ok_or_else(revoked)?.commit_refresh(&client.account, &client.origin, epoch, &original, &pending).await?
        } else {
            let _guard = self.lifecycle_gate(&client.account.id).lock_owned().await;
            client.ensure_authority().await?;
            self.cas_secret(&client.account.id, Some(original.clone()), Some(pending.clone())).await?
        };
        if !staged { return Err(ForgeError::Conflict("Forge refresh credential changed.".into())); }
        client.ensure_authority().await?;
        let combined = client.account_cancel.child_token();
        let response = self.refresh_grant(client, secret, &combined);
        tokio::pin!(response);
        let result = tokio::select! {
            result = &mut response => result,
            _ = client.cancelled() => { combined.cancel(); response.await },
        };
        if client.ensure_authority().await.is_err() {
            return match result {
                Err(error @ ForgeError::Cancelled(_)) => Err(error),
                _ => Err(ForgeError::UnknownOutcome("Forge renewal may have completed after authorization changed. Sign in again without replaying the old grant.".into())),
            };
        }
        let mut secret = match result {
            // The connection never opened, so the grant was not spent: restore it
            // instead of keeping the pending marker that demands a new sign-in.
            Err(error @ ForgeError::Unavailable(_)) => {
                self.observe_reachability(&client.origin.id, false);
                let restored = if let Some(epoch) = epoch {
                    self.sync.get().ok_or_else(revoked)?.commit_refresh(&client.account, &client.origin, epoch, &pending, &original).await
                } else {
                    let _guard = self.lifecycle_gate(&client.account.id).lock_owned().await;
                    self.cas_secret(&client.account.id, Some(pending.clone()), Some(original.clone())).await
                };
                if matches!(restored, Ok(true)) { *owned_pending = None; }
                return Err(error);
            }
            result => result?,
        };
        secret.revision = secret.revision.checked_add(1).ok_or_else(|| ForgeError::Failed("Forge credential revision exhausted.".into()))?;
        secret.refresh_pending = false;
        let replacement = secret.encode()?;
        let lost_receipt = || ForgeError::UnknownOutcome("Forge renewal completed but its receipt installation could not be confirmed under the original authority. Sign in again without replaying the old grant.".into());
        let committed = if let Some(epoch) = epoch {
            self.sync.get().ok_or_else(lost_receipt)?.commit_refresh(&client.account, &client.origin, epoch, &pending, &replacement).await
        } else { self.commit_local_receipt(client, pending, replacement).await };
        if !committed.map_err(|_| lost_receipt())? { return Err(lost_receipt()); }
        // The guarded receipt commit is the renewal's linearization point.
        // A later authority change is checked by the requesting client; it does
        // not turn an already installed receipt into an uncommitted outcome.
        Ok(())
    }
    async fn commit_local_receipt(&self, client: &AuthorizedForgeClient, pending: Zeroizing<String>, replacement: Zeroizing<String>) -> Result<bool> {
        let lifecycle = self.lifecycle_gate(&client.account.id);
        let core = self.core.clone(); let secrets = self.secrets.clone();
        let account = client.account.clone(); let origin = client.origin.clone();
        #[cfg(test)]
        let pause = self.state.lock().receipt_commit_pause.take();
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            if let Some(pause) = pause.as_ref().filter(|pause| !pause.after_commit) { pause.wait()?; }
            let guard = lifecycle.blocking_lock();
            let mut failure = None;
            let committed = core.compare_exchange_forge_account_guarded(&account, &account, Some(&origin), || {
                match secrets.compare_exchange(&secret_key(&account.id), Some(&pending), Some(&replacement)) {
                    Ok(changed) => Ok(changed),
                    Err(error) => { failure = Some(storage(error)); Ok(false) },
                }
            }).map_err(storage)?;
            drop(guard);
            if let Some(error) = failure { return Err(error); }
            // The Core guard has returned and released its lock before this
            // test-only delivery barrier permits a later authority change.
            #[cfg(test)]
            if let Some(pause) = pause.as_ref().filter(|pause| pause.after_commit) { pause.wait()?; }
            Ok(committed)
        }).await.map_err(storage)?
    }
    async fn refresh_grant(&self, client: &AuthorizedForgeClient, mut secret: ForgeSecret, cancel: &CancellationToken) -> Result<ForgeSecret> {
        match secret.grant.ok_or_else(revoked)? {
            ForgeGrant::GithubDevice => {
                let acquired = AcquiredForgeCredential { origin: client.origin.clone(), trust: self.trust(&client.origin)?,
                    access: secret.access, refresh: secret.refresh, expires_ms: secret.expires_ms, issued_ms: secret.issued_ms, refresh_expires_ms: secret.refresh_expires_ms,
                    public_client_id: Zeroizing::new(secret.public_client_id.ok_or_else(revoked)?), redirect_uri: None,
                    method: client.account.method, grant: AcquiredGrant::GithubDevice, installations: Vec::new() };
                let mut rotated = crate::forge_github_auth::refresh_device_credential(&self.transport, &client.account.id, acquired, cancel).await.map_err(|error| {
                    use crate::forge_github_auth::GithubAuthorizationError;
                    match error {
                        GithubAuthorizationError::UnknownOutcome => ForgeError::UnknownOutcome(error.to_string()),
                        GithubAuthorizationError::Cancelled => ForgeError::Cancelled(error.to_string()),
                        GithubAuthorizationError::Transport => ForgeError::Failed(error.to_string()),
                        GithubAuthorizationError::NotSent => ForgeError::Unavailable(error.to_string()),
                        _ => ForgeError::Auth(error.to_string()),
                    }
                })?;
                Ok(ForgeSecret { access: rotated.access, refresh: rotated.refresh, expires_ms: rotated.expires_ms, issued_ms: rotated.issued_ms, refresh_expires_ms: rotated.refresh_expires_ms,
                    public_client_id: Some(std::mem::take(&mut *rotated.public_client_id)), redirect_uri: None, grant: Some(ForgeGrant::GithubDevice), revision: secret.revision, refresh_pending: true, gitlab_scopes_verified: false })
            }
            ForgeGrant::GitlabPkce => {
                let request = ApiRequest::gitlab_pkce_refresh(secret.public_client_id.as_deref().ok_or_else(revoked)?, secret.refresh.as_deref().ok_or_else(revoked)?, secret.redirect_uri.as_deref().ok_or_else(revoked)?)?;
                let transport = self.transport.client(client.origin.clone(), self.trust(&client.origin)?, ActorContext::Account { id: client.account.id.clone(), credential: BearerCredential::new(&secret.access)? })?;
                let started_ms = now_ms();
                let response = transport.request(request, cancel).await?;
                decode_gitlab_refresh(response, &mut secret, started_ms, cancel)?;
                let rotated = self.transport.client(client.origin.clone(), self.trust(&client.origin)?, ActorContext::Account { id: client.account.id.clone(), credential: BearerCredential::new(&secret.access)? })?;
                let verified = gitlab_oauth_scopes(&rotated, cancel).await.map_err(|_| ForgeError::UnknownOutcome("The renewed GitLab token's grant could not be verified. Reconnect without replaying the refresh token.".into()))?;
                let same_grant = verified.as_ref().is_some_and(|(user, scopes)| client.account.user_id.parse::<u64>().ok() == Some(*user)
                    && scopes.len() == client.account.scopes.len() && scopes.iter().all(|scope| client.account.scopes.contains(scope)));
                if !same_grant { return Err(ForgeError::UnknownOutcome("The renewed GitLab token has missing, changed or unrelated grant evidence. Reconnect without replaying the refresh token.".into())); }
                secret.gitlab_scopes_verified = true;
                Ok(secret)
            }
        }
    }

    pub async fn set_scope(self: &Arc<Self>, id: &ForgeAccountId, scope: ForgeCredentialScope) -> Result<NativeForgeAccount> {
        let service = self.clone(); let id = id.clone();
        tokio::spawn(async move { service.set_scope_owned(&id, scope).await }).await.map_err(storage)?
    }
    async fn set_scope_owned(&self, id: &ForgeAccountId, scope: ForgeCredentialScope) -> Result<NativeForgeAccount> {
        let _guard = self.lifecycle_gate(id).lock_owned().await;
        let old = self.core.forge_account(id).map_err(storage)?.filter(|account| account.state != ForgeAccountState::Revoked).ok_or_else(revoked)?;
        if old.scope == scope { return Ok(old); }
        let sync = self.sync.get().ok_or_else(|| ForgeError::Failed("Secure credential synchronization is unavailable.".into()))?;
        if scope == ForgeCredentialScope::ThisMachine { sync.withdraw(id, true).await?; }
        let mut account = old.clone();
        account.scope = scope;
        account.authorization_generation = account.authorization_generation.checked_add(1).filter(|value| i64::try_from(*value).is_ok()).ok_or_else(|| ForgeError::Failed("Forge authorization generation exhausted.".into()))?;
        if !self.core.compare_exchange_forge_account(Some(&old), &account).map_err(storage)? { return Err(revoked()); }
        self.account_changed(id);
        self.cache.reauthorize(id, account.authorization_generation).map_err(storage)?;
        if scope == ForgeCredentialScope::Fleet && account.state == ForgeAccountState::Ready {
            let (_, secret) = self.read_secret(id).await?;
            let origin = self.core.forge_origin(&account.origin).map_err(storage)?.ok_or_else(revoked)?;
            sync.saved(&account, &secret, &origin).await?;
        }
        Ok(account)
    }

    pub async fn logout(self: &Arc<Self>, id: &ForgeAccountId) -> Result<ForgeLogoutResult> {
        let _guard = self.lifecycle_gate(id).lock_owned().await;
        let mut account = self.core.forge_account(id).map_err(storage)?.ok_or_else(revoked)?;
        if account.state != ForgeAccountState::Revoked {
            let previous = account.clone();
            account.state = ForgeAccountState::Revoked;
            account.authorization_generation = account.authorization_generation.checked_add(1).filter(|n| *n <= i64::MAX as u64).ok_or_else(|| ForgeError::Failed("Forge authorization generation exhausted.".into()))?;
            if !self.core.compare_exchange_forge_account(Some(&previous), &account).map_err(storage)? { return Err(revoked()); }
        }
        self.account_changed(id);
        let secret = self.read_secret(id).await.ok();
        let cleanup = self.cleanup_revoked(&account).await;
        let remote_revocation = if let Some((_, secret)) = &secret {
            self.remote_revoke(&account, secret).await
        } else { ForgeCapabilityState::Unknown { reason: "No local credential remains to revoke upstream.".into() } };
        Ok(ForgeLogoutResult { account: id.clone(), purged_rows: cleanup?, remote_revocation })
    }

    /// Caller holds the lifecycle lock. Revoked metadata is durable cleanup intent;
    /// the existing secret worker retries it after interruption or storage failure.
    pub(crate) async fn cleanup_revoked(&self, account: &NativeForgeAccount) -> Result<usize> {
        if account.state != ForgeAccountState::Revoked { return Err(revoked()); }
        let id = &account.id;
        let purge = self.cache.purge_account(id).map_err(storage);
        let store = self.secrets.clone();
        let key = secret_key(id);
        let deletion = tokio::task::spawn_blocking(move || store.delete(&key)).await.map_err(storage).and_then(|result| result.map_err(storage));
        let withdrawal = if account.scope == ForgeCredentialScope::Fleet {
            match self.sync.get() {
                Some(sync) => sync.withdraw(id, false).await,
                None => Err(ForgeError::Failed("Fleet withdrawal is unavailable; account is locally revoked.".into())),
            }
        } else { Ok(()) };
        // Do not let one failed step suppress another, or report success while any
        // required local cleanup or fleet withdrawal remains unfinished.
        let result = (|| { let purged_rows = purge?; deletion?; withdrawal?; Ok(purged_rows) })();
        if result.is_err() && let Some(sync) = self.sync.get() { sync.cleanup_failed(id); }
        result
    }
    async fn remote_revoke(&self, account: &NativeForgeAccount, secret: &ForgeSecret) -> ForgeCapabilityState {
        let result: Result<()> = async {
            let origin = self.core.forge_origin(&account.origin).map_err(storage)?.ok_or_else(revoked)?;
            if origin.provider != ForgeKind::Gitlab {
                return Err(ForgeError::Unsupported("This token has no configured public-client revoke endpoint. Revoke it in the forge's token settings.".into()));
            }
            let trust = self.trust(&origin)?;
            let request = match account.method {
                ForgeAuthMethod::ScopedToken => ApiRequest::mutation(MutationMethod::Delete, "personal_access_tokens/self", None),
                ForgeAuthMethod::OAuth => {
                    let app = secret.public_client_id.as_ref().ok_or_else(revoked)?;
                    ApiRequest::gitlab_oauth_revoke(app, &secret.access)?
                }
                ForgeAuthMethod::GithubApp => return Err(ForgeError::Unsupported("GitHub App credentials cannot belong to a GitLab origin.".into())),
            };
            let client = self.transport.client(origin, trust, ActorContext::Account { id: account.id.clone(), credential: BearerCredential::new(&secret.access)? })?;
            client.request(request, &CancellationToken::new()).await?;
            Ok(())
        }.await;
        match result {
            Ok(()) => ForgeCapabilityState::Supported,
            Err(ForgeError::Unsupported(reason)) => ForgeCapabilityState::Unsupported { reason },
            Err(_) => ForgeCapabilityState::Unknown { reason: "Remote revocation was not confirmed. Local authorization is revoked.".into() },
        }
    }
}

/// Deliberately has no ForgeRequester implementation or native client accessor.
pub(crate) struct ForgeCacheLease { client: AuthorizedForgeClient, context: ForgeCacheContext }
impl ForgeCacheLease {
    pub(crate) fn context(&self) -> &ForgeCacheContext { &self.context }
    /// Cache publication may keep readable children, but cannot reuse a legacy
    /// role-only write grant when the current credential has no verified scope.
    pub(crate) fn verified_gitlab_api_scope(&self) -> Result<Option<bool>> {
        let Some(noli_forge::transport::NativeAccountEvidence::Verified(account)) = self.client.native_account_evidence(&self.context)? else { return Ok(None); };
        if account.scopes.is_empty() { return Ok(None); }
        Ok(Some(account.scopes.iter().any(|scope| scope == "api")))
    }
    pub(crate) async fn ensure_current(&self) -> Result<()> {
        self.client.ensure_current().await?;
        self.client.service.trust(&self.client.origin)?;
        Ok(())
    }
}

/// A lease, not a raw HTTP client. Each page and response revalidates authority.
pub struct AuthorizedForgeClient {
    service: Arc<ForgeAccounts>,
    account: NativeForgeAccount,
    origin: ForgeOrigin,
    binding: Option<ForgeActorBinding>,
    account_cancel: CancellationToken,
    origin_cancel: CancellationToken,
    binding_cancel: Option<CancellationToken>,
    // Populated on this exact requester's existing credential acquisition, not
    // from account scopes alone. A clone re-acquires its own credential on I/O.
    gitlab_scopes_verified: AtomicBool,
}
impl Clone for AuthorizedForgeClient {
    fn clone(&self) -> Self {
        Self { service: self.service.clone(), account: self.account.clone(), origin: self.origin.clone(), binding: self.binding.clone(),
            account_cancel: self.account_cancel.clone(), origin_cancel: self.origin_cancel.clone(), binding_cancel: self.binding_cancel.clone(),
            gitlab_scopes_verified: AtomicBool::new(self.gitlab_scopes_verified.load(Ordering::Acquire)) }
    }
}
impl fmt::Debug for AuthorizedForgeClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("AuthorizedForgeClient").field("account", &self.account.id).field("origin", &self.origin.id).finish_non_exhaustive() }
}
impl AuthorizedForgeClient {
    pub fn account_id(&self) -> &ForgeAccountId { &self.account.id }
    pub fn authorization_generation(&self) -> u64 { self.account.authorization_generation }
    pub fn binding_generation(&self) -> Option<u64> { self.binding.as_ref().map(|b| b.generation) }
    pub async fn cache_context(&self, repository: &ForgeRepositoryRef) -> Result<ForgeCacheContext> {
        self.ensure_current().await?;
        if repository.origin != self.origin.id || self.binding.as_ref().is_some_and(|binding| binding.repository != *repository) { return Err(revoked()); }
        if self.binding.is_none() { self.ensure_installation_access(repository, noli_forge::transport::Priority::Interactive, &CancellationToken::new()).await?; }
        Ok(ForgeCacheContext { repository: repository.clone(), account: self.account.id.clone(), authorization_generation: self.authorization_generation(), binding_generation: self.binding_generation(), origin_revision: self.origin.revision, ca_policy: self.origin.ca_policy.clone() })
    }
    pub fn acting_identity(&self) -> ForgeActingIdentity {
        ForgeActingIdentity { origin: self.origin.id.clone(), account: self.account.id.clone(), user_id: self.account.user_id.clone(), login: self.account.login.clone(), authorization_generation: self.authorization_generation(), binding_generation: self.binding_generation() }
    }
    async fn ensure_installation_access(&self, repository: &ForgeRepositoryRef, priority: noli_forge::transport::Priority, cancel: &CancellationToken) -> Result<()> {
        if self.account.method != ForgeAuthMethod::GithubApp { return Ok(()); }
        if repository.origin != self.origin.id || self.binding.as_ref().is_some_and(|binding| binding.repository != *repository) { return Err(revoked()); }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ForgeError::Cancelled("Forge request cancelled.".into())),
            result = self.service.wait_current_refresh(self) => drop(result?),
        }
        let context = ForgeCacheContext { repository: repository.clone(), account: self.account.id.clone(),
            authorization_generation: self.authorization_generation(), binding_generation: self.binding_generation(),
            origin_revision: self.origin.revision, ca_policy: self.origin.ca_policy.clone() };
        let reader = crate::runtime::forge_reads::PriorityRequester::new(self, priority);
        let permission = noli_forge::forge_issues::github_installation_permission(&reader, &context, cancel).await?;
        self.ensure_current().await?;
        let unadmitted = match permission.repository_access {
            ForgeAccountPermission::Allowed => return Ok(()),
            ForgeAccountPermission::Denied { reason } => ForgeError::PermissionDenied(reason),
            // No installation was captured at sign-in: say whether one exists now.
            ForgeAccountPermission::Unknown { .. } if self.account.installations.is_empty() => ForgeError::Failed("Current GitHub App repository access could not be confirmed.".into()),
            ForgeAccountPermission::Unknown { .. } => return Err(ForgeError::Failed("Current GitHub App repository access could not be confirmed.".into())),
        };
        let selector = noli_forge::origins::RepositorySelector::Stable(repository.id.clone());
        Err(self.explain_github_app_access(&reader, &selector, Some(&self.account.installations), cancel).await.unwrap_or(unadmitted))
    }
    /// GitHub answers 404 for a private repository that no installation of the
    /// signed-in App grants. For a GitHub App account this checks
    /// `user/installations` and says whether the App is not installed or the
    /// repository is not granted, with the provider links that fix it. A genuine or
    /// unexplained miss keeps the original error.
    pub(crate) async fn explain_repository_not_found(&self, error: ForgeError, repository: &noli_forge::origins::RepositorySelector, cancel: &CancellationToken) -> ForgeError {
        if !matches!(error, ForgeError::NotFound(_)) { return error; }
        self.explain_github_app_access(self, repository, None, cancel).await.unwrap_or(error)
    }
    /// Failure path only: at most `GITHUB_REACH_PAGES` provider pages, plus a
    /// credential read when no installation reports the App's slug. Caller or
    /// authority cancellation ends it and keeps the original error.
    async fn explain_github_app_access(&self, reader: &(impl ForgeRequester + ?Sized), repository: &noli_forge::origins::RepositorySelector, enrolled: Option<&[String]>, cancel: &CancellationToken) -> Option<ForgeError> {
        use noli_forge::origins::RepositorySelector;
        if self.account.method != ForgeAuthMethod::GithubApp || self.origin.provider != ForgeKind::Github || cancel.is_cancelled() { return None; }
        let reach = github_app_reach(reader, repository, GITHUB_REACH_PAGES, cancel).await.ok()??;
        let reported = match &reach { GithubAppReach::NotGranted(installations) => installations.iter().find_map(|installation| installation.app_slug.clone()), _ => None };
        let client_id = if reported.is_none() {
            if cancel.is_cancelled() { return None; }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return None,
                _ = self.cancelled() => return None,
                secret = self.service.read_secret(&self.account.id) => secret.ok().and_then(|(_, secret)| secret.public_client_id),
            }
        } else { None };
        // Evidence gathered under changed authority must not explain anything.
        self.ensure_current().await.ok()?;
        let app = github_app(&self.origin, client_id.as_deref(), reported.as_deref());
        let label = match repository { RepositorySelector::Path(path) => path.trim_matches('/').to_owned(), RepositorySelector::Stable(_) => "this repository".to_owned() };
        github_app_access_error(&app, &reach, &label, enrolled)
    }
    pub async fn ensure_current(&self) -> Result<()> {
        if self.service.state.lock().refreshing.contains_key(&self.account.id) { return Err(revoked()); }
        self.ensure_authority().await
    }
    async fn ensure_authority(&self) -> Result<()> {
        let client = self.clone();
        tokio::task::spawn_blocking(move || client.ensure_authority_blocking()).await.map_err(storage)?
    }
    fn ensure_authority_blocking(&self) -> Result<()> {
        if self.account_cancel.is_cancelled() || self.origin_cancel.is_cancelled() || self.binding_cancel.as_ref().is_some_and(CancellationToken::is_cancelled) { return Err(revoked()); }
        let account = self.service.account(&self.account.id)?;
        if account.authorization_generation != self.account.authorization_generation || account.origin != self.origin.id
            || account.user_id != self.account.user_id || account.method != self.account.method
            || account.scopes != self.account.scopes || account.installations != self.account.installations
            || self.service.core.forge_origin(&self.origin.id).map_err(storage)?.as_ref() != Some(&self.origin) { return Err(revoked()); }
        if let Some(binding) = &self.binding {
            if self.service.core.forge_actor_binding(&binding.repository).map_err(storage)?.as_ref() != Some(binding) { return Err(revoked()); }
        }
        Ok(())
    }
    /// Observe the existing account/origin/binding cancellation lease for private-file cleanup.
    pub async fn revoked(&self) { self.cancelled().await }
    async fn cancelled(&self) {
        tokio::select! {
            _ = self.account_cancel.cancelled() => {},
            _ = self.origin_cancel.cancelled() => {},
            _ = async { if let Some(cancel) = &self.binding_cancel { cancel.cancelled().await } else { std::future::pending::<()>().await } } => {},
        }
    }
}
impl AuthorizedForgeClient {
    // Keep credential, transport and final-send revalidation state out of each
    // provider caller's frame. Nested final-send reads otherwise exhaust the
    // default worker stack when the independently sized provider families combine.
    pub(crate) fn request_with_before_send<F, Fut>(&self, request: ApiRequest, caller: &CancellationToken, before_send: F) -> impl Future<Output = Result<ApiResponse>> + Send
    where F: FnOnce() -> Fut + Send, Fut: Future<Output = Result<()>> + Send {
        Box::pin(self.request_authorized(request, caller, Some(before_send)))
    }

    async fn request_authorized<F, Fut>(&self, request: ApiRequest, caller: &CancellationToken, before_send: Option<F>) -> Result<ApiResponse>
    where F: FnOnce() -> Fut + Send, Fut: Future<Output = Result<()>> + Send {
        self.ensure_authority().await?;
        if caller.is_cancelled() { return Err(ForgeError::Cancelled("Forge request cancelled.".into())); }
        if request.is_mutation() && self.origin.provider == ForgeKind::Gitlab && self.account.method == ForgeAuthMethod::ScopedToken
            && !self.account.scopes.iter().any(|scope| scope == "api") {
            return Err(ForgeError::PermissionDenied("GitLab writes need a verified api scope. Reconnect this account with an api-scoped token to make changes.".into()));
        }
        let (credential, credential_revision) = tokio::select! {
            biased;
            _ = caller.cancelled() => return Err(ForgeError::Cancelled("Forge request cancelled.".into())),
            // Joined refresh owners can cancel this lease during durable cleanup.
            // Await their exact outcome; authority is checked again before I/O.
            result = self.service.credential(self) => result?,
        };
        self.ensure_current().await?;
        let (service, origin) = (self.service.clone(), self.origin.clone());
        let trust = tokio::task::spawn_blocking(move || service.trust(&origin)).await.map_err(storage)??;
        let client = self.service.transport.client(self.origin.clone(), trust, ActorContext::Account { id: self.account.id.clone(), credential })?;
        let mutation = request.is_mutation();
        let combined = caller.child_token();
        let response = async {
            match before_send {
                Some(before_send) => client.request_with_before_send(request, &combined, || async {
                    self.ensure_current().await?;
                    before_send().await
                }).await,
                None => client.request(request, &combined).await,
            }
        };
        tokio::pin!(response);
        let result = tokio::select! {
            result = &mut response => result,
            _ = self.cancelled() => { combined.cancel(); response.await },
        };
        if matches!(result, Err(ForgeError::UnknownOutcome(_))) { return result; }
        if self.ensure_current().await.is_err() || caller.is_cancelled() {
            // A completed mutation response cannot be published under lost authority.
            // Before-dispatch cancellation is already classified by the transport.
            return match result {
                Err(ForgeError::Cancelled(message)) => Err(ForgeError::Cancelled(message)),
                _ if mutation => Err(ForgeError::UnknownOutcome("Forge mutation may have completed after authorization or cancellation changed.".into())),
                _ => Err(revoked()),
            };
        }
        if matches!(result, Err(ForgeError::Auth(_))) {
            self.service.authentication_rejected(self, credential_revision).await?;
        }
        result
    }
}

impl ForgeRequester for AuthorizedForgeClient {
    fn origin(&self) -> &ForgeOrigin { &self.origin }
    fn native_account_evidence(&self, context: &ForgeCacheContext) -> Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>> {
        if self.account_cancel.is_cancelled() || self.origin_cancel.is_cancelled()
            || self.binding_cancel.as_ref().is_some_and(CancellationToken::is_cancelled)
            || context.account != self.account.id || context.authorization_generation != self.account.authorization_generation
            || context.repository.origin != self.origin.id || context.origin_revision != self.origin.revision
            || context.ca_policy != self.origin.ca_policy || context.binding_generation != self.binding_generation()
            || self.binding.as_ref().is_some_and(|binding| binding.repository != context.repository) { return Err(revoked()); }
        if self.service.state.lock().refreshing.contains_key(&self.account.id) { return Err(revoked()); }
        Ok(Some(if self.origin.provider != ForgeKind::Gitlab || self.gitlab_scopes_verified.load(Ordering::Acquire) { noli_forge::transport::NativeAccountEvidence::Verified(&self.account) }
            else { noli_forge::transport::NativeAccountEvidence::Unknown }))
    }
    fn request(&self, request: ApiRequest, caller: &CancellationToken) -> impl Future<Output = Result<ApiResponse>> + Send {
        Box::pin(self.request_authorized(request, caller, None::<fn() -> std::future::Ready<Result<()>>>))
    }
}

impl crate::runtime::Runtime {
    pub(crate) async fn forge_accounts_request(self: &Arc<Self>, request: ForgeAccountsRequest) -> crate::runtime::Result<ForgeAccountsResponse> {
        use crate::runtime::Failure;
        let service = self.forge_accounts();
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let publishes = !matches!(&request, ForgeAccountsRequest::Connections | ForgeAccountsRequest::CacheContext { .. }
            | ForgeAccountsRequest::ProjectConnections { .. } | ForgeAccountsRequest::SelectCiTrigger { .. } | ForgeAccountsRequest::RevokeCiTrigger { .. });
        let response = match request {
            ForgeAccountsRequest::Connections => ForgeAccountsResponse::Connections(service.connections().map_err(Failure::forge)?),
            ForgeAccountsRequest::ConfigureOrigin { mut origin, ca_pem } => {
                if let Some(pem) = ca_pem { origin.ca_policy = Some(self.register_forge_ca_policy(pem.as_bytes())?); }
                self.configure_forge_origin(&origin)?;
                let connection = service.connections().map_err(Failure::forge)?.into_iter().find(|connection| connection.origin.id == origin.id)
                    .ok_or_else(|| Failure::conflict("forge_origin_missing", "The forge origin was removed."))?;
                ForgeAccountsResponse::ConfigureOrigin(connection)
            }
            ForgeAccountsRequest::ConnectToken { origin, token, scope } => ForgeAccountsResponse::ConnectToken(service.connect_token(&origin, Zeroizing::new(token.0), scope, &cancel).await.map_err(Failure::forge)?),
            ForgeAccountsRequest::ReconnectToken { account, token } => ForgeAccountsResponse::ReconnectToken(service.reconnect_token(&account, Zeroizing::new(token.0), &cancel).await.map_err(Failure::forge)?),
            ForgeAccountsRequest::SetScope { account, scope } => ForgeAccountsResponse::SetScope(service.set_scope(&account, scope).await.map_err(Failure::forge)?),
            ForgeAccountsRequest::Logout { account } => ForgeAccountsResponse::Logout(service.logout(&account).await.map_err(Failure::forge)?),
            ForgeAccountsRequest::BindRepository { repository, account } => {
                service.client_for_origin(&repository.origin, &account).await.map_err(Failure::forge)?.ensure_current().await.map_err(Failure::forge)?;
                ForgeAccountsResponse::BindRepository(service.bind_repository(&repository, &account).map_err(Failure::forge)?)
            }
            ForgeAccountsRequest::SelectCiTrigger { .. } | ForgeAccountsRequest::RevokeCiTrigger { .. } => {
                return Err(Failure::forge(ForgeError::PermissionDenied("Private CI token selections require the authenticated local human RPC route.".into())));
            },
            ForgeAccountsRequest::ProjectConnections { refresh } => ForgeAccountsResponse::ProjectConnections(self.forge_project_connections(refresh).await?),
            ForgeAccountsRequest::Diagnostics { repository } => ForgeAccountsResponse::Diagnostics(service.diagnostics(&repository, &cancel).await.map_err(Failure::forge)?),
            ForgeAccountsRequest::CacheContext { repository } => {
                let binding = self.core().forge_actor_binding(&repository)?.ok_or_else(|| Failure::input("forge_actor_missing", "Select an acting account for this repository in Forge settings."))?;
                let owner = ForgeReadOwner::Repository { repository, account: binding.account };
                let (authority, lease) = self.forge_cache_authority(&owner).await?;
                self.ensure_forge_cache_authority(&owner, &authority, &lease).await?;
                ForgeAccountsResponse::CacheContext(lease.context().clone())
            },
        };
        if publishes {
            self.publish_forge_accounts()?;
            // Sign-in, revocation and account selection change the agents' forge block.
            self.refresh_forge_contexts();
            // New accounts and deployments can open repositories that were waiting for them.
            self.schedule_forge_auto_connect();
        }
        Ok(response)
    }
}

#[cfg(test)]
#[path = "forge_accounts_tests.rs"]
pub(crate) mod tests;
