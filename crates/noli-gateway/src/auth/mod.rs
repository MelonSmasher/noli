//! Credential material, the vault and access contracts.
//!
//! Secret types never implement `Serialize`, hold their text in
//! [`Zeroizing`] buffers and print `<redacted>` in `Debug`. Sign-in flows,
//! refresh and key checks are owned here; provider stories own inference adapters.
//!
//! Actual grants distinguish unknown scopes from known empty scopes and retain
//! the vault's nonsecret material revision. Rotating flights outlive cancelled
//! waiters; vault/publication predicates fence their own material and lease at
//! mutation time. Rejection predicates additionally require a live consumer.
//! Token endpoint failures retain their own status/category/retry-after and are
//! never inference failures. Only the executor may send an inference replay.

use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;
use http::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::ids::AccountId;
use crate::redact::{MapKeys, Redacted};

pub mod keycheck;
pub mod lifecycle;
pub mod native;
pub mod refresh;

/// Actual provider-reported grants, never the requested authorization scopes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GrantedScopes {
    #[default]
    Unknown,
    Known(std::collections::BTreeSet<String>),
}

impl GrantedScopes {
    pub fn contains(&self, scope: &str) -> Option<bool> {
        match self {
            Self::Unknown => None,
            Self::Known(scopes) => Some(scopes.contains(scope)),
        }
    }
}

/// Tokens from an OAuth sign-in.
#[derive(Clone)]
pub struct OAuthTokenSet {
    /// Bearer access token.
    pub access: Zeroizing<String>,
    /// Refresh token, when the provider issues one.
    pub refresh: Option<Zeroizing<String>>,
    /// Access token expiry (Unix ms).
    pub expires_ms: i64,
    /// Actual grants; absence in legacy storage is explicitly unknown.
    pub scopes: GrantedScopes,
    /// OpenID Connect id token, when issued.
    pub id_token: Option<Zeroizing<String>>,
    /// Provider-specific values needed on requests (account or project ids).
    /// Treated as sensitive.
    pub extra: BTreeMap<String, String>,
}

impl fmt::Debug for OAuthTokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokenSet")
            .field("access", &Redacted)
            .field("refresh", &self.refresh.as_ref().map(|_| Redacted))
            .field("expires_ms", &self.expires_ms)
            .field("id_token", &self.id_token.as_ref().map(|_| Redacted))
            .field("extra", &MapKeys(&self.extra))
            .finish()
    }
}

/// A credential as stored in the vault.
#[derive(Clone)]
pub enum SecretMaterial {
    /// Explicitly unauthenticated custom endpoint; contains no credential.
    NoKey,
    /// A provider API key.
    ApiKey(Zeroizing<String>),
    /// OAuth tokens.
    OAuth(OAuthTokenSet),
    /// A service-account JSON document (Vertex).
    ServiceAccount(Zeroizing<String>),
}

impl fmt::Debug for SecretMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretMaterial::NoKey => f.write_str("NoKey"),
            SecretMaterial::ApiKey(_) => f.debug_tuple("ApiKey").field(&Redacted).finish(),
            SecretMaterial::OAuth(tokens) => f.debug_tuple("OAuth").field(tokens).finish(),
            SecretMaterial::ServiceAccount(_) => {
                f.debug_tuple("ServiceAccount").field(&Redacted).finish()
            }
        }
    }
}

/// The vault key of an account's credential: `gateway.account.<AccountId>`.
/// Databases store only this reference.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretRef(String);

impl SecretRef {
    /// Key prefix shared by every account credential.
    pub const PREFIX: &'static str = "gateway.account.";

    /// The reference for `account`.
    pub fn for_account(account: &AccountId) -> Self {
        Self(format!("{}{account}", Self::PREFIX))
    }

    /// The vault key.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The account this reference belongs to, when it has the standard form.
    pub fn account(&self) -> Option<AccountId> {
        self.0
            .strip_prefix(Self::PREFIX)
            .filter(|id| !id.is_empty())
            .map(AccountId::new)
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A vault backend failure. Never contains secret material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VaultError {
    /// The platform secret store failed.
    #[error("secret store unavailable: {0}")]
    Unavailable(String),
    /// A stored entry could not be decoded.
    #[error("stored credential for {0} is unreadable")]
    Corrupt(SecretRef),
    /// Another write changed this credential before the operation committed.
    #[error("stored credential for {0} changed during the operation")]
    Conflict(SecretRef),
}

/// Encrypted-at-rest storage for [`SecretMaterial`] (#82 implements it over
/// the server's `SecretStore`).
#[async_trait]
pub trait CredentialVault: Send + Sync {
    /// Reads a credential.
    async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError>;
    /// Reads material and its durable revision in one backend read. The caller
    /// serializes this snapshot with account mutations; legacy stores return None.
    async fn snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<refresh::CredentialGeneration>)>, VaultError> {
        Ok(self.get(key).await?.map(|material| (material, None)))
    }
    /// Material and revision for consumers outside account-mutation serialization.
    /// This read must never publish or roll back the shared generation cache.
    /// Vaults whose guarded `snapshot` publishes revisions must override it.
    async fn read_snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<refresh::CredentialGeneration>)>, VaultError> {
        self.snapshot(key).await
    }
    /// Guarded lifecycle admission of native credentials. Versioned stores may
    /// CAS-promote supported original records without changing their material.
    /// The caller holds the account mutation permit until this method returns.
    async fn ensure_versioned_snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<refresh::CredentialGeneration>)>, VaultError> {
        self.snapshot(key).await
    }
    /// Memory-only durable revision cache. Never reads credentials on a route.
    fn cached_generation(&self, _key: &SecretRef) -> Option<refresh::CredentialGeneration> { None }
    /// Exclusive synchronous startup only, already off async workers. None is
    /// explicit unsupported/unversioned storage, not a synthesized durable stamp.
    fn load_generation_blocking(&self, _key: &SecretRef) -> Result<Option<refresh::CredentialGeneration>, VaultError> { Ok(None) }
    /// Writes a credential, replacing any previous value.
    async fn put(&self, key: &SecretRef, material: &SecretMaterial) -> Result<(), VaultError>;
    /// Evaluates the predicate at the actual backend mutation, after any queue
    /// wait. False writes nothing; the predicate must perform no I/O or await.
    async fn put_if(&self, key: &SecretRef, material: &SecretMaterial, valid: RejectionCheck) -> Result<bool, VaultError>;
    /// Deletes a credential; deleting a missing one succeeds.
    async fn delete(&self, key: &SecretRef) -> Result<(), VaultError>;
}

/// How a credential is attached to upstream requests.
#[derive(Clone)]
pub enum AuthHeader {
    /// No authentication header for an explicitly keyless custom endpoint.
    None,
    /// `Authorization: Bearer <token>`.
    Bearer(Zeroizing<String>),
    /// A provider-specific header (`x-api-key`, `x-goog-api-key`, …).
    Header {
        /// Header name.
        name: HeaderName,
        /// Header value.
        value: Zeroizing<String>,
    },
}

impl AuthHeader {
    /// The optional header to send, marked sensitive so HTTP stacks never log it.
    pub fn to_header(
        &self,
    ) -> Result<Option<(HeaderName, HeaderValue)>, http::header::InvalidHeaderValue> {
        let (name, mut value) = match self {
            AuthHeader::None => return Ok(None),
            AuthHeader::Bearer(token) => {
                let bearer = Zeroizing::new(format!("Bearer {}", token.as_str()));
                (http::header::AUTHORIZATION, HeaderValue::from_str(&bearer)?)
            }
            AuthHeader::Header { name, value } => (name.clone(), HeaderValue::from_str(value)?),
        };
        value.set_sensitive(true);
        Ok(Some((name, value)))
    }
}

impl fmt::Debug for AuthHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthHeader::None => f.write_str("None"),
            AuthHeader::Bearer(_) => f.debug_tuple("Bearer").field(&Redacted).finish(),
            AuthHeader::Header { name, .. } => f
                .debug_struct("Header")
                .field("name", name)
                .field("value", &Redacted)
                .finish(),
        }
    }
}


/// Usable credentials for one account at one moment.
#[derive(Clone)]
pub struct AccessGrant {
    /// How to authenticate.
    pub header: AuthHeader,
    /// When the credential stops working (Unix ms); `None` for keys.
    pub expires_ms: Option<i64>,
    /// Opaque identity of the credential material used for this attempt.
    pub generation: refresh::CredentialGeneration,
    pub scopes: GrantedScopes,
}

impl fmt::Debug for AccessGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccessGrant")
            .field("header", &self.header)
            .field("expires_ms", &self.expires_ms)
            .finish()
    }
}

/// Conditional inference rejection result. Auth never sends inference itself.
#[derive(Debug, Clone)]
pub struct RejectedGrant {
    pub grant: AccessGrant,
    pub material_changed: bool,
    /// Recovery-time eligibility, not a send permit. The executor also compares
    /// the actual rejected bearer with this grant (a stale generation can be a
    /// same-token re-save) and calls `AccessProvider::replay_eligible` at dispatch.
    pub replay_eligible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenErrorCategory {
    Rejected,
    Declined,
    Expired,
    AccountHold,
    InvalidScope,
    RateLimited,
    Unavailable,
    InvalidResponse,
    Unsupported,
    Transport,
    Cancelled,
}

/// Safe endpoint metadata; never retains a body, URL or credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("credential endpoint failed ({category:?}, status {status:?})")]
pub struct TokenEndpointError {
    pub status: Option<u16>,
    pub category: TokenErrorCategory,
    pub retry_after: Option<std::time::Duration>,
}

/// Why credentials could not be produced. Never contains secret material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// The account does not exist.
    #[error("unknown account {0}")]
    UnknownAccount(AccountId),
    /// The account has no stored credential.
    #[error("no credential stored for account {0}")]
    MissingCredential(AccountId),
    /// The refresh token was rejected; the user must sign in again.
    #[error("sign-in expired for account {0}")]
    NeedsSignIn(AccountId),
    /// Another machine holds the refresh lease and has not published a
    /// fresh token yet.
    #[error("waiting for another machine to refresh account {0}")]
    AwaitingRefresh(AccountId),
    /// The provider could not be reached for a refresh.
    #[error("token refresh failed: {0}")]
    Refresh(String),
    #[error(transparent)]
    TokenEndpoint(#[from] TokenEndpointError),
    /// The vault failed.
    #[error(transparent)]
    Vault(#[from] VaultError),
}

/// Hands out current credentials, refreshing OAuth tokens single-flight.
#[async_trait]
pub trait AccessProvider: Send + Sync {
    /// Current credentials for `account`, refreshing first when needed.
    async fn access(&self, account: &AccountId) -> Result<AccessGrant, AuthError>;
    /// Drops cached credentials so the next `access` reloads or refreshes.
    fn invalidate(&self, account: &AccountId);
    /// Invalidates only the material rejected by inference, preserving the
    /// baseline deferred refresh path without quarantine or immediate replay.
    /// False means stale, non-admitted, or a non-stateful implementation.
    async fn invalidate_rejected(&self, _account: &AccountId, _generation: refresh::CredentialGeneration) -> Result<bool, AuthError> {
        Ok(false)
    }
    /// None for static providers; otherwise the current material stamp without I/O.
    fn current_generation(&self, _account: &AccountId) -> Option<refresh::CredentialGeneration> {
        None
    }
    /// Persist only this stamp; local/legacy generations are not restart evidence.
    fn persistent_generation(&self, _account: &AccountId) -> Option<refresh::CredentialGeneration> { None }
    /// Memory-only authority for a queued inference dispatch, including current
    /// account enablement, credential generation and fleet access admission.
    /// Unlike replay recovery, ordinary inference needs no refresh ownership.
    fn dispatch_eligible(&self, account: &AccountId, generation: refresh::CredentialGeneration) -> bool {
        self.current_generation(account).is_none_or(|current| current == generation)
    }
    /// Memory-only admission immediately before replay dispatch. A previously
    /// recovered grant is not permission after material/policy/lease changes.
    fn replay_eligible(&self, _account: &AccountId, _generation: refresh::CredentialGeneration) -> bool { false }
    /// Try only inside the executing writer job, then recheck the stamp.
    /// Hold across bounded DB mutation only, never queue waits or provider I/O.
    /// A tracked provider returning None is busy: discard or reschedule the effect.
    fn try_lock_generation(&self, _account: &AccountId) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        None
    }
    /// Final inference rejection after recovery is exhausted. Never refreshes.
    /// False means stale/untracked/nonholder and no account effect was applied.
    async fn quarantine(&self, _account: &AccountId, _generation: refresh::CredentialGeneration) -> Result<bool, AuthError> {
        Ok(false)
    }
    /// Rejects only the material actually used, without administrative invalidation.
    /// Static providers cannot recover a rejected credential.
    async fn reject(
        &self,
        account: &AccountId,
        rejected_generation: refresh::CredentialGeneration,
    ) -> Result<RejectedGrant, AuthError> {
        let grant = self.access(account).await?;
        let material_changed = grant.generation != rejected_generation;
        Ok(RejectedGrant { grant, material_changed, replay_eligible: false })
    }
    /// Advances when a credential may have become usable without an account
    /// record change: a replacement, or this machine's sync admission opening.
    /// `None` when credentials never change outside account records.
    fn subscribe_credentials(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        None
    }
}

/// Evaluated at the actual durable mutation, not merely before queueing it.
pub type RejectionCheck = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Canonical material and the lease epoch verified in the same durable read.
/// Never substitute a later live gate epoch after awaiting this observation.
#[derive(Debug, Clone)]
pub struct CanonicalGrant {
    pub tokens: OAuthTokenSet,
    pub epoch: u64,
}

/// Decides which machine refreshes a synced OAuth account (GW-CREDSYNC's
/// lease). A gate that always allows refresh is correct when credentials
/// are not synced.
#[async_trait]
pub trait RefreshGate: Send + Sync {
    /// Whether this machine may use the credential, independently of refresh ownership.
    fn may_access(&self, _account: &AccountId) -> bool {
        true
    }
    /// Whether this machine may refresh `account` now.
    fn may_refresh(&self, account: &AccountId) -> bool;
    /// Called after this machine stored fresh tokens for `account`.
    fn published(&self, account: &AccountId, tokens: &OAuthTokenSet);
    /// Pulls canonical material with its atomically observed lease epoch,
    /// without taking the account mutex. The caller rechecks that exact epoch.
    async fn canonical(&self, _account: &AccountId) -> Result<Option<CanonicalGrant>, AuthError> {
        Ok(None)
    }
    /// Fencing generation captured before dispatching refresh HTTP.
    fn generation(&self, _account: &AccountId) -> u64 {
        0
    }
    /// Demand-driven refresh for a machine without the lease: asks the lease
    /// holder to renew `account` because this machine is about to use a
    /// token inside the native lazy threshold, or inference rejected it
    /// (`rejected`). `true` means newer canonical material may now be
    /// available; the caller re-pulls it. Bounded; failures are `false`.
    async fn request_refresh(&self, _account: &AccountId, _rejected: bool) -> Result<bool, AuthError> {
        Ok(false)
    }
    /// Checks ownership again after HTTP and the durable vault write.
    fn current(&self, account: &AccountId, generation: u64) -> bool {
        self.generation(account) == generation && self.may_refresh(account)
    }
    /// Durably publishes refreshed credentials before the flight completes.
    async fn stored(
        &self,
        account: &AccountId,
        tokens: &OAuthTokenSet,
        generation: u64,
        valid: RejectionCheck,
    ) -> Result<(), AuthError> {
        if !valid() || !self.current(account, generation) {
            return Err(AuthError::AwaitingRefresh(account.clone()));
        }
        self.published(account, tokens);
        Ok(())
    }
    /// Propagates confirmed token-family expiry, not transient transport errors.
    async fn rejected(&self, account: &AccountId, generation: u64, valid: RejectionCheck) -> Result<(), AuthError> {
        if !valid() || !self.current(account, generation) {
            return Err(AuthError::AwaitingRefresh(account.clone()));
        }
        Ok(())
    }
    /// A user-approved sign-in/key replacement, distinct from token rotation.
    async fn saved(
        &self,
        _account: &AccountId,
        _material: &SecretMaterial,
    ) -> Result<(), AuthError> {
        Ok(())
    }
    /// Durably withdraws credential replicas before local scope/removal changes.
    /// `retain_local` keeps only the machine making this user-approved change.
    async fn withdraw(&self, _account: &AccountId, _retain_local: bool) -> Result<(), AuthError> {
        Ok(())
    }
}
