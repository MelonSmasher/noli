//! GitHub App device authorization, private to the credential-owning server.
//!
//! The broker retains this session and returns only `challenge()` to its controlling
//! device. No callback or controller-to-server loopback connection is required.
//! Pass the complete acquired bundle to atomic account ingress. Before publishing,
//! ingress must verify `/user`, enumerate `/user/installations`, and retain those
//! installation IDs for installation-scoped repository validation. Reuse account
//! diagnostics for Projects. Acquisition itself proves neither repository access
//! nor installation membership.
//!
//! Protocol sources:
//! https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-user-access-token-for-a-github-app
//! https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/refreshing-user-access-tokens

use std::{fmt, time::Duration};
use noli_forge::{ForgeError, transport::{ApiRequest, ApiResponse, CaTrust, ForgeClient, ForgeRequester, NativeTransport}};
use noli_ui_api::{ForgeAuthMethod, ForgeKind, ForgeOrigin};
use serde::Deserialize;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;
use crate::forge_auth::{AcquiredForgeCredential, AcquiredGrant};

const MAX_DEVICE_LIFETIME: u64 = 900;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
type Result<T, E = GithubAuthorizationError> = std::result::Result<T, E>;

/// Fixed diagnostics only. Provider descriptions, URLs and response bodies must
/// never enter errors, events or logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GithubAuthorizationError {
    Cancelled,
    Expired,
    Denied,
    DeviceFlowDisabled,
    Unsupported,
    InvalidRegistration,
    InvalidDeviceCode,
    UnverifiedEmail,
    Reauthorize,
    InvalidResponse,
    Transport,
    /// The connection never opened: nothing reached GitHub and no grant was spent.
    NotSent,
    UnknownOutcome,
    AlreadyFinished,
}
impl fmt::Display for GithubAuthorizationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "GitHub sign-in was cancelled.",
            Self::Expired => "GitHub device authorization expired. Start sign-in again.",
            Self::Denied => "GitHub authorization was denied.",
            Self::DeviceFlowDisabled => "Device flow is disabled for this GitHub App registration.",
            Self::Unsupported => "This GitHub deployment does not support the requested device authorization operation.",
            Self::InvalidRegistration => "Configure this deployment's GitHub App public client ID.",
            Self::InvalidDeviceCode => "GitHub rejected the device code. Start sign-in again.",
            Self::UnverifiedEmail => "Verify your primary GitHub email before signing in.",
            Self::Reauthorize => "GitHub authorization must be renewed by signing in again.",
            Self::InvalidResponse => "GitHub returned an invalid authorization response.",
            Self::Transport => "GitHub authorization could not reach the configured deployment securely.",
            Self::NotSent => "GitHub could not be reached, so nothing was sent; the grant is unchanged.",
            Self::UnknownOutcome => "GitHub may have consumed the authorization grant. Do not replay it; sign in again.",
            Self::AlreadyFinished => "This GitHub authorization session has already finished.",
        })
    }
}
impl std::error::Error for GithubAuthorizationError {}

/// User-visible data, not a credential DTO. The broker must deliver it only to
/// the controlling authenticated user and remove it when the session terminates.
#[derive(Clone)]
pub(crate) struct GithubDeviceChallenge {
    pub(crate) verification_uri: String,
    pub(crate) user_code: String,
    pub(crate) expires_ms: i64,
}
impl fmt::Debug for GithubDeviceChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GithubDeviceChallenge([redacted])")
    }
}

#[derive(Debug)]
pub(crate) enum GithubDevicePoll {
    Pending { retry_after: Duration },
    SlowDown { retry_after: Duration },
    Authorized(AcquiredForgeCredential),
}

pub(crate) struct GithubDeviceAuthorization {
    client: ForgeClient,
    trust: Option<CaTrust>,
    client_id: Zeroizing<String>,
    device_code: Option<Zeroizing<String>>,
    challenge: GithubDeviceChallenge,
    deadline: Instant,
    next_poll: Instant,
    interval: Duration,
    cancel: CancellationToken,
    terminal: Option<GithubAuthorizationError>,
}
impl fmt::Debug for GithubDeviceAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GithubDeviceAuthorization([redacted])")
    }
}
impl Drop for GithubDeviceAuthorization {
    fn drop(&mut self) { self.cancel.cancel(); }
}

impl GithubDeviceAuthorization {
    /// Registration is explicit per deployment. No default app ID, version
    /// inference, OAuth App scopes or application secret is used.
    pub(crate) async fn begin(
        transport: &NativeTransport,
        origin: ForgeOrigin,
        trust: Option<CaTrust>,
        public_client_id: String,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        if cancel.is_cancelled() { return Err(GithubAuthorizationError::Cancelled); }
        validate_registration(&origin, &public_client_id)?;
        let client = transport.oauth_client(origin, trust.clone()).map_err(transport_error)?;
        let request = ApiRequest::github_device_begin(&public_client_id).map_err(transport_error)?;
        let started = Instant::now();
        let started_ms = crate::reactor::now_ms();
        let response = client.request(request, cancel).await.map_err(transport_error)?;
        if cancel.is_cancelled() { return Err(GithubAuthorizationError::Cancelled); }
        let (status, body) = private_body(response)?;
        let wire: DeviceResponse<'_> = serde_json::from_slice(&body).map_err(|_| GithubAuthorizationError::InvalidResponse)?;
        if let Some(error) = wire.error { return Err(provider_error(error)); }
        if status != 200 { return Err(GithubAuthorizationError::InvalidResponse); }
        let device_code = wire.device_code.filter(|v| valid_secret(v)).ok_or(GithubAuthorizationError::InvalidResponse)?;
        let user_code = wire.user_code.filter(|v| !v.is_empty() && v.len() <= 64 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).ok_or(GithubAuthorizationError::InvalidResponse)?;
        let verification_uri = wire.verification_uri.ok_or(GithubAuthorizationError::InvalidResponse)?;
        // Do not give the controlling device an arbitrary provider-supplied URL.
        let expected = format!("{}/login/device", client.origin().web_base.trim_end_matches('/'));
        if verification_uri != expected { return Err(GithubAuthorizationError::InvalidResponse); }
        let lifetime = wire.expires_in.filter(|v| *v > 0).ok_or(GithubAuthorizationError::InvalidResponse)?.min(MAX_DEVICE_LIFETIME);
        let interval = wire.interval.unwrap_or(5);
        if interval == 0 || interval > MAX_DEVICE_LIFETIME { return Err(GithubAuthorizationError::InvalidResponse); }
        let deadline = started + Duration::from_secs(lifetime);
        if Instant::now() >= deadline { return Err(GithubAuthorizationError::Expired); }
        Ok(Self {
            client,
            trust,
            client_id: Zeroizing::new(public_client_id),
            device_code: Some(Zeroizing::new(device_code.to_owned())),
            challenge: GithubDeviceChallenge { verification_uri: expected, user_code: user_code.to_owned(), expires_ms: expires_at(started_ms, lifetime)? },
            deadline,
            next_poll: Instant::now() + Duration::from_secs(interval),
            interval: Duration::from_secs(interval),
            cancel: cancel.child_token(),
            terminal: None,
        })
    }

    pub(crate) fn challenge(&self) -> Result<&GithubDeviceChallenge> {
        self.active()?;
        Ok(&self.challenge)
    }

    /// Cancelling the parent token also interrupts an in-flight native request.
    pub(crate) fn cancel(&mut self) {
        self.cancel.cancel();
        self.finish(GithubAuthorizationError::Cancelled);
    }

    fn active(&self) -> Result<()> {
        if self.cancel.is_cancelled() { return Err(GithubAuthorizationError::Cancelled); }
        if let Some(error) = self.terminal { return Err(error); }
        if Instant::now() >= self.deadline { return Err(GithubAuthorizationError::Expired); }
        Ok(())
    }

    fn finish(&mut self, error: GithubAuthorizationError) -> GithubAuthorizationError {
        self.device_code = None;
        self.terminal = Some(error);
        error
    }

    /// Calls before `retry_after` elapses do not send HTTP. One mutable session
    /// serializes polling. Dropping the future after dispatch burns the local
    /// grant rather than replaying a token response whose receipt is uncertain.
    pub(crate) async fn poll(&mut self) -> Result<GithubDevicePoll> {
        if let Err(error) = self.active() { return Err(self.finish(error)); }
        let now = Instant::now();
        if now < self.next_poll {
            return Ok(GithubDevicePoll::Pending { retry_after: self.next_poll.duration_since(now).min(self.deadline.duration_since(now)) });
        }
        let code = self.device_code.take().ok_or(GithubAuthorizationError::AlreadyFinished)?;
        self.terminal = Some(GithubAuthorizationError::UnknownOutcome);
        let request = ApiRequest::github_device_poll(&self.client_id, &code).map_err(transport_error)?;
        let started_ms = crate::reactor::now_ms();
        let response = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err(self.finish(GithubAuthorizationError::Cancelled)),
            _ = tokio::time::sleep_until(self.deadline) => return Err(self.finish(GithubAuthorizationError::Expired)),
            response = self.client.request(request, &self.cancel) => response,
        };
        if self.cancel.is_cancelled() { return Err(self.finish(GithubAuthorizationError::Cancelled)); }
        if Instant::now() >= self.deadline { return Err(self.finish(GithubAuthorizationError::Expired)); }
        let response = response.map_err(|error| self.finish(transport_error(error)))?;
        let (status, body) = private_body(response).map_err(|_| self.finish(GithubAuthorizationError::UnknownOutcome))?;
        // Only a pure protocol status can authorize another poll or prove a
        // rejection. Mixed or malformed receipts may follow token issuance.
        if let Ok(wire) = serde_json::from_slice::<OAuthStatus<'_>>(&body) {
            match wire.error {
                "authorization_pending" | "slow_down" if status == 200 || status == 400 => {
                    let slow = wire.error == "slow_down";
                    if slow {
                        let increased = self.interval.as_secs().saturating_add(5);
                        let interval = increased.max(wire.interval.unwrap_or(increased));
                        if interval > MAX_DEVICE_LIFETIME { return Err(self.finish(GithubAuthorizationError::Expired)); }
                        self.interval = Duration::from_secs(interval);
                    }
                    self.next_poll = Instant::now() + self.interval;
                    self.device_code = Some(code);
                    self.terminal = None;
                    let retry_after = self.interval.min(self.deadline.saturating_duration_since(Instant::now()));
                    Ok(if slow { GithubDevicePoll::SlowDown { retry_after } } else { GithubDevicePoll::Pending { retry_after } })
                }
                error => Err(self.finish(receipt_error(error))),
            }
        } else {
            let wire: TokenResponse<'_> = serde_json::from_slice(&body).map_err(|_| self.finish(GithubAuthorizationError::UnknownOutcome))?;
            let acquired = token_credential(status, wire, started_ms, self.client.origin().clone(), self.trust.clone(), self.client_id.clone(), Vec::new())
                .map_err(|_| self.finish(GithubAuthorizationError::UnknownOutcome))?;
            self.terminal = Some(GithubAuthorizationError::AlreadyFinished);
            Ok(GithubDevicePoll::Authorized(acquired))
        }
    }
}

/// Called only by the account service's single-flight/CAS/fleet-lease owner,
/// after durably setting refresh_pending. Consumption prevents a local retry;
/// the durable fence must survive process death and fence publication too.
/// Auth method alone is insufficient: browser-issued GitHub user tokens need
/// a secret and are deliberately rejected by this device-only path.
pub(crate) async fn refresh_device_credential(
    transport: &NativeTransport,
    account: &noli_ui_api::ForgeAccountId,
    credential: AcquiredForgeCredential,
    cancel: &CancellationToken,
) -> Result<AcquiredForgeCredential> {
    if cancel.is_cancelled() { return Err(GithubAuthorizationError::Cancelled); }
    if credential.grant != AcquiredGrant::GithubDevice || credential.method != ForgeAuthMethod::GithubApp || credential.redirect_uri.is_some() {
        return Err(GithubAuthorizationError::Reauthorize);
    }
    validate_registration(&credential.origin, &credential.public_client_id)?;
    let started_ms = crate::reactor::now_ms();
    if credential.refresh_expires_ms.is_some_and(|expiry| expiry <= started_ms) { return Err(GithubAuthorizationError::Reauthorize); }
    let refresh = credential.refresh.as_deref().filter(|v| valid_secret(v)).ok_or(GithubAuthorizationError::Reauthorize)?;
    let request = ApiRequest::github_device_refresh(&credential.public_client_id, refresh).map_err(transport_error)?;
    // Typed OAuth dispatch suppresses this bearer, while retaining the selected
    // account's scheduler identity across rotations.
    let actor = noli_forge::transport::ActorContext::Account {
        id: account.clone(),
        credential: noli_forge::transport::BearerCredential::new(&credential.access).map_err(transport_error)?,
    };
    let client = transport.client(credential.origin.clone(), credential.trust.clone(), actor).map_err(transport_error)?;
    let response = client.request(request, cancel).await.map_err(transport_error)?;
    // Rotation may have happened even if the controller left. Never publish or
    // retry the old refresh token on this path.
    if cancel.is_cancelled() { return Err(GithubAuthorizationError::UnknownOutcome); }
    let (status, body) = private_body(response).map_err(|_| GithubAuthorizationError::UnknownOutcome)?;
    // The strict status parser rejects token fields, even null ones. A receipt
    // containing both an error and token material cannot prove rejection.
    if let Ok(wire) = serde_json::from_slice::<OAuthStatus<'_>>(&body) {
        return Err(receipt_error(wire.error));
    }
    let wire: TokenResponse<'_> = serde_json::from_slice(&body).map_err(|_| GithubAuthorizationError::UnknownOutcome)?;
    let rotated = token_credential(status, wire, started_ms, credential.origin, credential.trust, credential.public_client_id, credential.installations)
        .map_err(|_| GithubAuthorizationError::UnknownOutcome)?;
    if rotated.refresh.is_none() { return Err(GithubAuthorizationError::UnknownOutcome); }
    Ok(rotated)
}

#[derive(Deserialize)]
struct DeviceResponse<'a> {
    device_code: Option<&'a str>,
    user_code: Option<&'a str>,
    verification_uri: Option<&'a str>,
    expires_in: Option<u64>,
    interval: Option<u64>,
    error: Option<&'a str>,
}
#[derive(Deserialize)]
struct TokenResponse<'a> {
    access_token: Option<&'a str>,
    refresh_token: Option<&'a str>,
    expires_in: Option<u64>,
    refresh_token_expires_in: Option<u64>,
    token_type: Option<&'a str>,
    scope: Option<&'a str>,
    #[serde(default, rename = "error", deserialize_with = "error_field_present")]
    error_present: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OAuthStatus<'a> {
    error: &'a str,
    interval: Option<u64>,
    #[serde(rename = "error_description")]
    _description: Option<&'a str>,
    #[serde(rename = "error_uri")]
    _uri: Option<&'a str>,
}

fn error_field_present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer)?;
    Ok(true)
}

fn receipt_error(error: &str) -> GithubAuthorizationError {
    match provider_error(error) {
        GithubAuthorizationError::InvalidResponse => GithubAuthorizationError::UnknownOutcome,
        error => error,
    }
}

fn token_credential(status: u16, wire: TokenResponse<'_>, started_ms: i64, origin: ForgeOrigin, trust: Option<CaTrust>, public_client_id: Zeroizing<String>, installations: Vec<String>) -> Result<AcquiredForgeCredential> {
    if status != 200 || wire.error_present || wire.token_type.is_none_or(|v| !v.eq_ignore_ascii_case("bearer")) || wire.scope.is_some_and(|v| !v.is_empty()) {
        return Err(GithubAuthorizationError::InvalidResponse);
    }
    let access = wire.access_token.filter(|v| valid_secret(v)).ok_or(GithubAuthorizationError::InvalidResponse)?;
    let (refresh, expires_ms, issued_ms, refresh_expires_ms) = match (wire.refresh_token, wire.expires_in, wire.refresh_token_expires_in) {
        (None, None, None) => (None, None, None, None),
        (Some(refresh), Some(access_lifetime), Some(refresh_lifetime)) if valid_secret(refresh) => {
            let access_expiry = expires_at(started_ms, access_lifetime)?;
            let refresh_expiry = expires_at(started_ms, refresh_lifetime)?;
            if access_expiry <= crate::reactor::now_ms() || refresh_expiry <= crate::reactor::now_ms() { return Err(GithubAuthorizationError::InvalidResponse); }
            (Some(Zeroizing::new(refresh.to_owned())), Some(access_expiry), Some(started_ms), Some(refresh_expiry))
        }
        _ => return Err(GithubAuthorizationError::InvalidResponse),
    };
    Ok(AcquiredForgeCredential { origin, trust, access: Zeroizing::new(access.to_owned()), refresh, expires_ms, issued_ms, refresh_expires_ms, public_client_id, redirect_uri: None, method: ForgeAuthMethod::GithubApp, grant: AcquiredGrant::GithubDevice, installations })
}

fn private_body(response: ApiResponse) -> Result<(u16, Zeroizing<Vec<u8>>)> {
    let body = Zeroizing::new(response.body.into_bytes().map_err(|_| GithubAuthorizationError::InvalidResponse)?);
    if response.truncation.is_some() || body.len() > MAX_RESPONSE_BYTES { return Err(GithubAuthorizationError::InvalidResponse); }
    Ok((response.status, body))
}
fn validate_registration(origin: &ForgeOrigin, client_id: &str) -> Result<()> {
    if origin.provider != ForgeKind::Github || client_id.is_empty() || client_id.len() > 256 || !client_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
        return Err(GithubAuthorizationError::InvalidRegistration);
    }
    Ok(())
}
fn valid_secret(value: &str) -> bool {
    !value.is_empty() && value.len() <= 16 * 1024 && value.bytes().all(|b| b.is_ascii_graphic())
}
fn expires_at(started_ms: i64, seconds: u64) -> Result<i64> {
    if seconds == 0 { return Err(GithubAuthorizationError::InvalidResponse); }
    let millis = seconds.checked_mul(1000).and_then(|v| i64::try_from(v).ok()).ok_or(GithubAuthorizationError::InvalidResponse)?;
    started_ms.checked_add(millis).ok_or(GithubAuthorizationError::InvalidResponse)
}
fn provider_error(error: &str) -> GithubAuthorizationError {
    match error {
        "access_denied" => GithubAuthorizationError::Denied,
        "expired_token" | "token_expired" => GithubAuthorizationError::Expired,
        "device_flow_disabled" => GithubAuthorizationError::DeviceFlowDisabled,
        "unsupported_grant_type" => GithubAuthorizationError::Unsupported,
        "incorrect_client_credentials" | "invalid_client" => GithubAuthorizationError::InvalidRegistration,
        "incorrect_device_code" | "bad_verification_code" => GithubAuthorizationError::InvalidDeviceCode,
        "bad_refresh_token" | "invalid_grant" => GithubAuthorizationError::Reauthorize,
        "unverified_user_email" => GithubAuthorizationError::UnverifiedEmail,
        _ => GithubAuthorizationError::InvalidResponse,
    }
}
fn transport_error(error: ForgeError) -> GithubAuthorizationError {
    match error {
        ForgeError::Cancelled(_) => GithubAuthorizationError::Cancelled,
        ForgeError::UnknownOutcome(_) => GithubAuthorizationError::UnknownOutcome,
        ForgeError::Unsupported(_) => GithubAuthorizationError::Unsupported,
        ForgeError::Unavailable(_) => GithubAuthorizationError::NotSent,
        _ => GithubAuthorizationError::Transport,
    }
}

#[cfg(test)]
#[path = "forge_github_auth_tests.rs"]
mod tests;
