//! Private owner-side forge sign-in broker. No event bus or durable receipts.
//!
//! The authenticated RPC connection owns the non-cloneable session guard.
//! Request handlers observe it without extending authority. Provider secrets stay
//! here; challenges and terminal results return only to that same connection.
//! The native client binds its callback before begin and browser launch, then
//! forwards once through its pinned connection without reconnect or replay.

use std::{collections::HashMap, fmt, sync::{Arc, Weak}, time::Duration};

use noli_forge::{ForgeError, transport::NativeTransport};
use noli_ui_api::{ForgeAccountId, ForgeCredentialScope, ForgeOriginId};
use parking_lot::Mutex;
use tokio::{sync::watch, time::Instant};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::{
    forge_accounts::{ForgeAccounts, ForgeCredentialTarget},
    forge_auth::AcquiredForgeCredential,
    forge_github_auth::{GithubAuthorizationError, GithubDeviceAuthorization, GithubDevicePoll},
    forge_gitlab_auth::{CallbackLocation, GitlabCallback, GitlabLogin, GitlabRegistration},
};

type Result<T, E = ForgeLoginFailure> = std::result::Result<T, E>;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ForgeLoginLimits {
    pub(crate) max_pending: usize,
    pub(crate) lifetime: Duration,
}
impl Default for ForgeLoginLimits {
    fn default() -> Self { Self { max_pending: 32, lifetime: Duration::from_secs(900) } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForgeLoginFailure {
    UnauthorizedController,
    Disconnected,
    Cancelled,
    Expired,
    OriginOrAccountChanged,
    NotFound,
    Capacity,
    InvalidConfiguration,
    InvalidCallback,
    Denied,
    Unsupported,
    Provider,
    Account,
    UnknownOutcome,
}

/// Registration comes from explicit per-deployment server configuration, not
/// an inference identity or a model-supplied application/endpoint override.
pub(crate) enum ForgeLoginRegistration {
    Github { public_client_id: Zeroizing<String> },
    Gitlab(GitlabRegistration),
}
impl fmt::Debug for ForgeLoginRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeLoginRegistration([redacted])") }
}

pub(crate) struct ForgeLoginRequest {
    pub(crate) origin: noli_ui_api::ForgeOrigin,
    pub(crate) scope: ForgeCredentialScope,
    pub(crate) reconnect: Option<ForgeAccountId>,
    pub(crate) registration: ForgeLoginRegistration,
}
impl ForgeLoginRequest {
    pub(crate) fn new(origin: noli_ui_api::ForgeOrigin, registration: ForgeLoginRegistration) -> Self {
        Self { origin, scope: ForgeCredentialScope::Fleet, reconnect: None, registration }
    }
}
impl fmt::Debug for ForgeLoginRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeLoginRequest([redacted])") }
}

/// An identifier is only a lookup key. Knowing it never grants controller access.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ForgeLoginId(uuid::Uuid);
impl ForgeLoginId {
    pub(crate) fn as_uuid(&self) -> uuid::Uuid { self.0 }
    pub(crate) fn from_uuid(value: uuid::Uuid) -> Self { Self(value) }
}
impl fmt::Debug for ForgeLoginId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeLoginId([redacted])") }
}

struct ControllerIdentity {
    broker: Weak<ForgeLoginBroker>,
    lifetime: CancellationToken,
}

/// Only the real authenticated connection owns this guard. Cloning a handler
/// context does not keep the session alive after this guard is dropped.
pub(crate) struct ForgeLoginSession(Arc<ControllerIdentity>);
impl Drop for ForgeLoginSession { fn drop(&mut self) { self.0.lifetime.cancel(); } }
impl fmt::Debug for ForgeLoginSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeLoginSession([redacted])") }
}
impl ForgeLoginSession {
    pub(crate) fn controller(&self) -> ForgeLoginController { ForgeLoginController(self.0.clone()) }
}
#[derive(Clone)]
pub(crate) struct ForgeLoginController(Arc<ControllerIdentity>);
impl fmt::Debug for ForgeLoginController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeLoginController([redacted])") }
}
impl ForgeLoginController {
    /// Observation only. A retained handler or private selection never keeps the
    /// actual connection owner's non-cloneable guard alive.
    pub(crate) fn is_current(&self) -> bool {
        self.0.broker.upgrade().is_some_and(|broker| broker.controller_current(self).is_ok())
    }
}

pub(crate) enum ForgeLoginChallengeKind {
    GithubDevice { verification_uri: Zeroizing<String>, user_code: Zeroizing<String> },
    GitlabPkce { authorization_url: Zeroizing<String>, redirect_uri: Zeroizing<String> },
}
pub(crate) struct ForgeLoginChallenge {
    pub(crate) origin: ForgeOriginId,
    pub(crate) scope: ForgeCredentialScope,
    pub(crate) expires_ms: i64,
    pub(crate) kind: ForgeLoginChallengeKind,
}
impl fmt::Debug for ForgeLoginChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeLoginChallenge([redacted])") }
}
impl fmt::Debug for ForgeLoginChallengeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeLoginChallengeKind([redacted])") }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ForgeLoginPhase {
    Starting,
    AwaitingApproval { retry_after: Option<Duration>, slow_down: bool },
    Installing,
    Succeeded { account: ForgeAccountId },
    Failed(ForgeLoginFailure),
}
impl ForgeLoginPhase {
    fn terminal(&self) -> bool { matches!(self, Self::Succeeded { .. } | Self::Failed(_)) }
}
#[derive(Clone)]
pub(crate) struct ForgeLoginUpdate {
    pub(crate) sequence: u64,
    pub(crate) phase: ForgeLoginPhase,
    pub(crate) challenge: Option<Arc<ForgeLoginChallenge>>,
}
impl fmt::Debug for ForgeLoginUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForgeLoginUpdate").field("phase", &self.phase).finish_non_exhaustive()
    }
}

// Instance-scoped test delivery barrier around the real account result. It
// cannot alter production installation, transport or account lifecycle code.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct InstallationDeliveryBarrier {
    pub(crate) reached: tokio::sync::Notify,
    pub(crate) release: tokio::sync::Notify,
    pub(crate) cancellation_observed: tokio::sync::Notify,
    pub(crate) receipt: Mutex<Option<Result<ForgeAccountId>>>,
}

struct PendingLogin {
    id: ForgeLoginId,
    controller: Arc<ControllerIdentity>,
    target: ForgeCredentialTarget,
    scope: ForgeCredentialScope,
    deadline: Instant,
    expires_ms: i64,
    cancel: CancellationToken,
    callback: Mutex<Option<GitlabCallback>>,
    updates: watch::Sender<ForgeLoginUpdate>,
    delivered: tokio::sync::Notify,
    #[cfg(test)]
    installation_delivery: Option<Arc<InstallationDeliveryBarrier>>,
}
impl PendingLogin {
    fn publish(&self, phase: ForgeLoginPhase, challenge: Option<Arc<ForgeLoginChallenge>>) {
        self.updates.send_modify(|update| {
            update.sequence += 1;
            update.phase = phase;
            update.challenge = challenge;
        });
    }
    fn stop(&self) { self.cancel.cancel(); self.callback.lock().take(); }
}
impl Drop for PendingLogin { fn drop(&mut self) { self.cancel.cancel(); } }

/// The observer is returned only to its admitted controller. It contains no
/// provider tokens or callback verifier and refuses reads after disconnection.
pub(crate) struct ForgeLoginObserver {
    pending: Arc<PendingLogin>,
    accounts: Arc<ForgeAccounts>,
    updates: watch::Receiver<ForgeLoginUpdate>,
}
impl fmt::Debug for ForgeLoginObserver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeLoginObserver([redacted])") }
}
impl ForgeLoginObserver {
    pub(crate) fn id(&self) -> ForgeLoginId { self.pending.id }
    pub(crate) fn current(&self) -> Result<ForgeLoginUpdate> {
        if self.pending.controller.lifetime.is_cancelled() { return Err(ForgeLoginFailure::Disconnected); }
        let update = self.updates.borrow().clone();
        if !update.phase.terminal() && !matches!(update.phase, ForgeLoginPhase::Installing) {
            if self.pending.cancel.is_cancelled() { return Err(ForgeLoginFailure::Cancelled); }
            if Instant::now() >= self.pending.deadline { return Err(ForgeLoginFailure::Expired); }
            self.accounts.ensure_acquisition_current(&self.pending.target)
                .map_err(|_| ForgeLoginFailure::OriginOrAccountChanged)?;
        }
        if update.phase.terminal() { self.pending.delivered.notify_one(); }
        Ok(update)
    }
    pub(crate) async fn changed(&mut self) -> Result<ForgeLoginUpdate> {
        let update = self.current()?;
        if update.phase.terminal() { return Ok(update); }
        tokio::select! {
            biased;
            _ = self.pending.controller.lifetime.cancelled() => return Err(ForgeLoginFailure::Disconnected),
            changed = self.updates.changed() => changed.map_err(|_| ForgeLoginFailure::NotFound)?,
        }
        self.current()
    }

    fn snapshot(&self, update: ForgeLoginUpdate) -> noli_ui_api::ForgeLoginSnapshot {
        use noli_ui_api::{ForgeLoginChallenge as Challenge, ForgeLoginPrivate as Private, ForgeLoginState as State};
        let state = match update.phase {
            ForgeLoginPhase::Starting => State::Starting,
            ForgeLoginPhase::AwaitingApproval { retry_after, slow_down } => State::AwaitingApproval {
                retry_after_ms: retry_after.map(|duration| duration.as_millis() as u64), slow_down,
            },
            ForgeLoginPhase::Installing => State::Installing,
            ForgeLoginPhase::Succeeded { account } => State::Succeeded { account },
            ForgeLoginPhase::Failed(reason) => State::Failed { reason: reason.into() },
        };
        let challenge = update.challenge.as_ref().map(|challenge| match &challenge.kind {
            ForgeLoginChallengeKind::GithubDevice { verification_uri, user_code } => Challenge::Github {
                verification_uri: Private(verification_uri.to_string()), user_code: Private(user_code.to_string()),
            },
            ForgeLoginChallengeKind::GitlabPkce { authorization_url, redirect_uri } => Challenge::Gitlab {
                authorization_url: Private(authorization_url.to_string()), redirect_uri: Private(redirect_uri.to_string()),
            },
        });
        noli_ui_api::ForgeLoginSnapshot { id: self.id().as_uuid().to_string(), sequence: update.sequence,
            origin: self.pending.target.origin().id.clone(), scope: self.pending.scope,
            expires_ms: update.challenge.as_ref().map_or(self.pending.expires_ms, |challenge| challenge.expires_ms), state, challenge }
    }
}

pub(crate) struct ForgeLoginBroker {
    accounts: Arc<ForgeAccounts>,
    transport: NativeTransport,
    limits: ForgeLoginLimits,
    pending: Mutex<HashMap<ForgeLoginId, Arc<PendingLogin>>>,
    runtime: std::sync::OnceLock<Weak<crate::runtime::Runtime>>,
    #[cfg(test)]
    pub(crate) installation_delivery: Mutex<Option<Arc<InstallationDeliveryBarrier>>>,
}
impl fmt::Debug for ForgeLoginBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeLoginBroker([redacted])") }
}
impl Drop for ForgeLoginBroker {
    fn drop(&mut self) { for pending in self.pending.get_mut().values() { pending.stop(); } }
}

impl ForgeLoginBroker {
    /// `transport` must be the runtime's existing shared transport, also used by
    /// `accounts`, rather than a separately constructed HTTP client or scheduler.
    pub(crate) fn new(accounts: Arc<ForgeAccounts>, transport: NativeTransport, limits: ForgeLoginLimits) -> Result<Arc<Self>> {
        if limits.max_pending == 0 || limits.max_pending > 128 || limits.lifetime.is_zero()
            || limits.lifetime > Duration::from_secs(900)
        { return Err(ForgeLoginFailure::InvalidConfiguration); }
        Ok(Arc::new(Self { accounts, transport, limits, pending: Mutex::default(), runtime: std::sync::OnceLock::new(),
            #[cfg(test)] installation_delivery: Mutex::default(),
        }))
    }

    pub(crate) fn attach_runtime(&self, runtime: Weak<crate::runtime::Runtime>) {
        let _ = self.runtime.set(runtime);
    }

    /// Admission receives actual connection authority, never a caller-supplied
    /// controller identifier. The guard also covers connection-task abortion.
    pub(crate) fn open_session(self: &Arc<Self>, connection_lifetime: &CancellationToken) -> Result<ForgeLoginSession> {
        if connection_lifetime.is_cancelled() { return Err(ForgeLoginFailure::Disconnected); }
        Ok(ForgeLoginSession(Arc::new(ControllerIdentity {
            broker: Arc::downgrade(self), lifetime: connection_lifetime.child_token(),
        })))
    }

    pub(crate) fn controller_current(self: &Arc<Self>, controller: &ForgeLoginController) -> Result<()> {
        if controller.0.lifetime.is_cancelled() { return Err(ForgeLoginFailure::Disconnected); }
        if !controller.0.broker.upgrade().is_some_and(|broker| Arc::ptr_eq(self, &broker)) {
            return Err(ForgeLoginFailure::UnauthorizedController);
        }
        Ok(())
    }

    /// Admission is synchronous. The actual provider begin/poll/install work is
    /// server-owned and survives an individual request or observer being dropped.
    pub(crate) fn begin(self: &Arc<Self>, controller: &ForgeLoginController, request: ForgeLoginRequest) -> Result<ForgeLoginObserver> {
        self.controller_current(controller)?;
        let target = self.accounts.prepare_acquired(&request.origin.id, request.scope, request.reconnect.as_ref())
            .map_err(account_error)?;
        if target.origin() != &request.origin { return Err(ForgeLoginFailure::OriginOrAccountChanged); }
        let deadline = Instant::now() + self.limits.lifetime;
        let expires_ms = crate::reactor::now_ms().checked_add(self.limits.lifetime.as_millis() as i64)
            .ok_or(ForgeLoginFailure::InvalidConfiguration)?;
        let (updates, receiver) = watch::channel(ForgeLoginUpdate { sequence: 0, phase: ForgeLoginPhase::Starting, challenge: None });
        let pending = Arc::new(PendingLogin {
            id: ForgeLoginId(uuid::Uuid::new_v4()), controller: controller.0.clone(), target,
            scope: request.scope, deadline, expires_ms, cancel: controller.0.lifetime.child_token(),
            callback: Mutex::new(None), updates, delivered: tokio::sync::Notify::new(),
            #[cfg(test)] installation_delivery: self.installation_delivery.lock().take(),
        });
        {
            let mut entries = self.pending.lock();
            self.controller_current(controller)?;
            if entries.len() >= self.limits.max_pending { return Err(ForgeLoginFailure::Capacity); }
            self.accounts.ensure_acquisition_current(&pending.target).map_err(account_error)?;
            entries.insert(pending.id, pending.clone());
        }
        let broker = Arc::downgrade(self);
        let accounts = self.accounts.clone(); let transport = self.transport.clone();
        let worker = pending.clone();
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = worker.controller.lifetime.cancelled() => Err(ForgeLoginFailure::Disconnected),
                _ = worker.target.cancelled() => Err(ForgeLoginFailure::OriginOrAccountChanged),
                _ = worker.cancel.cancelled() => Err(ForgeLoginFailure::Cancelled),
                _ = tokio::time::sleep_until(worker.deadline) => Err(ForgeLoginFailure::Expired),
                result = acquire(&accounts, &transport, &worker, request.registration) => result,
            };
            let result = match result {
                // Once transferred, installation owns its linearized result.
                // Cancellation must join that same operation, never drop it.
                Ok(credential) => install(&accounts, &worker, credential).await,
                Err(error) => Err(error),
            };
            if let Some(runtime) = broker.upgrade().and_then(|broker| broker.runtime.get().and_then(Weak::upgrade)) {
                // Only public account metadata is projected. Failure here must
                // not turn an already committed credential into a replayable grant.
                if runtime.publish_forge_accounts().is_err() {
                    tracing::warn!("Could not refresh public forge account metadata after sign-in");
                }
                if result.is_ok() { runtime.schedule_forge_auto_connect(); }
            }
            let phase = match result {
                Ok(account) => ForgeLoginPhase::Succeeded { account },
                Err(error) => {
                    worker.stop();
                    ForgeLoginPhase::Failed(error)
                }
            };
            // Release callback material immediately. Keep only this bounded,
            // targeted terminal result across the gap between observe RPCs.
            worker.publish(phase, None);
            worker.stop();
            tokio::select! {
                _ = worker.controller.lifetime.cancelled() => {},
                _ = worker.delivered.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(30)) => {},
            }
            if let Some(broker) = broker.upgrade() { broker.pending.lock().remove(&worker.id); }
        });
        Ok(ForgeLoginObserver { pending, accounts: self.accounts.clone(), updates: receiver })
    }

    fn owned_pending(self: &Arc<Self>, controller: &ForgeLoginController, id: ForgeLoginId) -> Result<Arc<PendingLogin>> {
        self.controller_current(controller)?;
        let pending = self.pending.lock().get(&id).cloned().ok_or(ForgeLoginFailure::NotFound)?;
        if !Arc::ptr_eq(&pending.controller, &controller.0) { return Err(ForgeLoginFailure::NotFound); }
        Ok(pending)
    }

    pub(crate) fn observe(self: &Arc<Self>, controller: &ForgeLoginController, id: ForgeLoginId) -> Result<ForgeLoginObserver> {
        let pending = self.owned_pending(controller, id)?;
        let observer = ForgeLoginObserver { updates: pending.updates.subscribe(), pending, accounts: self.accounts.clone() };
        observer.current()?;
        Ok(observer)
    }

    pub(crate) fn cancel(self: &Arc<Self>, controller: &ForgeLoginController, id: ForgeLoginId) -> Result<()> {
        self.owned_pending(controller, id)?.stop();
        Ok(())
    }

    /// Raw query is consumed only by the original private PKCE state machine.
    /// The ephemeral RPC envelope is never receipted or echoed. A copied login
    /// identifier from another connection grants no access.
    pub(crate) fn gitlab_callback(self: &Arc<Self>, controller: &ForgeLoginController, id: ForgeLoginId,
        redirect_uri: &str, raw_query: Zeroizing<String>) -> Result<()>
    {
        let pending = self.owned_pending(controller, id)?;
        if pending.cancel.is_cancelled() { return Err(ForgeLoginFailure::Cancelled); }
        if Instant::now() >= pending.deadline { return Err(ForgeLoginFailure::Expired); }
        self.accounts.ensure_acquisition_current(&pending.target).map_err(|_| ForgeLoginFailure::OriginOrAccountChanged)?;
        let callback = pending.callback.lock().clone().ok_or(ForgeLoginFailure::InvalidCallback)?;
        callback.submit(redirect_uri, raw_query).map_err(|_| ForgeLoginFailure::InvalidCallback)?;
        pending.callback.lock().take();
        Ok(())
    }
}

async fn acquire(accounts: &Arc<ForgeAccounts>, transport: &NativeTransport, pending: &PendingLogin,
    registration: ForgeLoginRegistration) -> Result<AcquiredForgeCredential>
{
    accounts.ensure_acquisition_current(&pending.target).map_err(account_error)?;
    let credential = match registration {
        ForgeLoginRegistration::Github { mut public_client_id } => {
            let mut login = GithubDeviceAuthorization::begin(transport, pending.target.origin().clone(), pending.target.trust(),
                std::mem::take(&mut *public_client_id), &pending.cancel).await.map_err(github_error)?;
            accounts.ensure_acquisition_current(&pending.target).map_err(account_error)?;
            let device = login.challenge().map_err(github_error)?;
            let challenge = Arc::new(ForgeLoginChallenge {
                origin: pending.target.origin().id.clone(), scope: pending.scope,
                expires_ms: pending.expires_ms.min(device.expires_ms),
                kind: ForgeLoginChallengeKind::GithubDevice {
                    verification_uri: Zeroizing::new(device.verification_uri.clone()), user_code: Zeroizing::new(device.user_code.clone()),
                },
            });
            loop {
                accounts.ensure_acquisition_current(&pending.target).map_err(account_error)?;
                match login.poll().await.map_err(github_error)? {
                    GithubDevicePoll::Authorized(credential) => break credential,
                    GithubDevicePoll::Pending { retry_after } => {
                        pending.publish(ForgeLoginPhase::AwaitingApproval { retry_after: Some(retry_after), slow_down: false }, Some(challenge.clone()));
                        tokio::time::sleep(retry_after).await;
                    }
                    GithubDevicePoll::SlowDown { retry_after } => {
                        pending.publish(ForgeLoginPhase::AwaitingApproval { retry_after: Some(retry_after), slow_down: true }, Some(challenge.clone()));
                        tokio::time::sleep(retry_after).await;
                    }
                }
            }
        }
        ForgeLoginRegistration::Gitlab(registration) => {
            let redirect_uri = registration.redirect_uri.clone();
            let login = GitlabLogin::start(transport, pending.target.origin().clone(), pending.target.trust(), registration,
                CallbackLocation::ControllingDevice, pending.deadline.saturating_duration_since(Instant::now()), &pending.cancel)
                .await.map_err(provider_error)?;
            accounts.ensure_acquisition_current(&pending.target).map_err(account_error)?;
            let challenge = Arc::new(ForgeLoginChallenge {
                origin: pending.target.origin().id.clone(), scope: pending.scope, expires_ms: pending.expires_ms,
                kind: ForgeLoginChallengeKind::GitlabPkce { authorization_url: Zeroizing::new(login.authorization_url().to_owned()), redirect_uri },
            });
            *pending.callback.lock() = Some(login.callback());
            pending.publish(ForgeLoginPhase::AwaitingApproval { retry_after: None, slow_down: false }, Some(challenge));
            login.wait().await.map_err(provider_error)?
        }
    };
    Ok(credential)
}

async fn install(accounts: &Arc<ForgeAccounts>, pending: &PendingLogin, credential: AcquiredForgeCredential) -> Result<ForgeAccountId> {
    if pending.cancel.is_cancelled() { return Err(ForgeLoginFailure::Cancelled); }
    if Instant::now() >= pending.deadline { return Err(ForgeLoginFailure::Expired); }
    accounts.ensure_acquisition_current(&pending.target).map_err(account_error)?;
    pending.callback.lock().take();
    pending.publish(ForgeLoginPhase::Installing, None);
    let installation = async {
        let result = accounts.connect_acquired(pending.target.clone(), credential, &pending.cancel).await
            .map(|account| account.id).map_err(account_error);
        #[cfg(test)]
        if let Some(barrier) = &pending.installation_delivery {
            *barrier.receipt.lock() = Some(result.clone());
            barrier.reached.notify_one();
            barrier.release.notified().await;
        }
        result
    };
    tokio::pin!(installation);
    // The account service detaches its lifecycle owner. Dropping this waiter
    // would abandon a possibly committed result. Signal cancellation, then join
    // the very same future through rollback or success. Its final owner fence,
    // not the timing of this observer, decides whether installation succeeded.
    tokio::select! {
        biased;
        _ = pending.controller.lifetime.cancelled() => {},
        _ = pending.cancel.cancelled() => {},
        _ = tokio::time::sleep_until(pending.deadline) => {},
        result = &mut installation => return result,
    }
    pending.cancel.cancel();
    #[cfg(test)]
    if let Some(barrier) = &pending.installation_delivery { barrier.cancellation_observed.notify_one(); }
    installation.await
}

fn github_error(error: GithubAuthorizationError) -> ForgeLoginFailure {
    match error {
        GithubAuthorizationError::Cancelled => ForgeLoginFailure::Cancelled,
        GithubAuthorizationError::Expired => ForgeLoginFailure::Expired,
        GithubAuthorizationError::Denied => ForgeLoginFailure::Denied,
        GithubAuthorizationError::Unsupported | GithubAuthorizationError::DeviceFlowDisabled => ForgeLoginFailure::Unsupported,
        GithubAuthorizationError::InvalidRegistration => ForgeLoginFailure::InvalidConfiguration,
        GithubAuthorizationError::UnknownOutcome => ForgeLoginFailure::UnknownOutcome,
        _ => ForgeLoginFailure::Provider,
    }
}
fn provider_error(error: ForgeError) -> ForgeLoginFailure {
    match error {
        ForgeError::UnknownOutcome(_) => ForgeLoginFailure::UnknownOutcome,
        ForgeError::Cancelled(_) => ForgeLoginFailure::Cancelled,
        ForgeError::PermissionDenied(_) => ForgeLoginFailure::Denied,
        ForgeError::Input(_) => ForgeLoginFailure::InvalidConfiguration,
        ForgeError::Unsupported(_) => ForgeLoginFailure::Unsupported,
        _ => ForgeLoginFailure::Provider,
    }
}
fn account_error(error: ForgeError) -> ForgeLoginFailure {
    match error {
        ForgeError::UnknownOutcome(_) => ForgeLoginFailure::UnknownOutcome,
        ForgeError::Cancelled(_) => ForgeLoginFailure::Cancelled,
        ForgeError::Conflict(_) | ForgeError::Auth(_) => ForgeLoginFailure::OriginOrAccountChanged,
        ForgeError::Input(_) => ForgeLoginFailure::InvalidConfiguration,
        _ => ForgeLoginFailure::Account,
    }
}

impl From<ForgeLoginFailure> for noli_ui_api::ForgeLoginFailureReason {
    fn from(value: ForgeLoginFailure) -> Self {
        match value {
            ForgeLoginFailure::UnauthorizedController => Self::UnauthorizedController,
            ForgeLoginFailure::Disconnected => Self::Disconnected,
            ForgeLoginFailure::Cancelled => Self::Cancelled,
            ForgeLoginFailure::Expired => Self::Expired,
            ForgeLoginFailure::OriginOrAccountChanged => Self::OriginOrAccountChanged,
            ForgeLoginFailure::NotFound => Self::NotFound,
            ForgeLoginFailure::Capacity => Self::Capacity,
            ForgeLoginFailure::InvalidConfiguration => Self::InvalidConfiguration,
            ForgeLoginFailure::InvalidCallback => Self::InvalidCallback,
            ForgeLoginFailure::Denied => Self::Denied,
            ForgeLoginFailure::Unsupported => Self::Unsupported,
            ForgeLoginFailure::Provider => Self::Provider,
            ForgeLoginFailure::Account => Self::Account,
            ForgeLoginFailure::UnknownOutcome => Self::UnknownOutcome,
        }
    }
}

fn login_failure(reason: ForgeLoginFailure) -> crate::runtime::Failure {
    use noli_ui_api::ErrorClass;
    let (class, code, message) = match reason {
        ForgeLoginFailure::UnauthorizedController => (ErrorClass::Auth, "forge.login.controller_required", "Sign-in requires its authenticated controlling connection."),
        ForgeLoginFailure::Disconnected => (ErrorClass::Unavailable, "forge.login.disconnected", "The controlling connection ended; reload accounts before starting again."),
        ForgeLoginFailure::Cancelled => (ErrorClass::Input, "forge.login.cancelled", "Sign-in was cancelled."),
        ForgeLoginFailure::Expired => (ErrorClass::Input, "forge.login.expired", "Sign-in expired. Start a new sign-in."),
        ForgeLoginFailure::OriginOrAccountChanged => (ErrorClass::Conflict, "forge.login.changed", "The selected origin or account changed. Start a new sign-in."),
        ForgeLoginFailure::NotFound => (ErrorClass::Auth, "forge.login.not_found", "This connection does not own an active sign-in with that identifier."),
        ForgeLoginFailure::Capacity => (ErrorClass::Unavailable, "forge.login.capacity", "Too many sign-ins are pending. Cancel an existing sign-in."),
        ForgeLoginFailure::InvalidConfiguration => (ErrorClass::Input, "forge.login.configuration", "Configure this deployment's dedicated public application or use a token."),
        ForgeLoginFailure::InvalidCallback => (ErrorClass::Input, "forge.login.callback", "The callback does not match this pending sign-in."),
        ForgeLoginFailure::Denied => (ErrorClass::Auth, "forge.login.denied", "Authorization was denied."),
        ForgeLoginFailure::Unsupported => (ErrorClass::Unavailable, "forge.login.unsupported", "This deployment does not support the configured authorization flow. Use a token."),
        ForgeLoginFailure::Provider => (ErrorClass::Transport, "forge.login.provider", "The provider authorization could not be completed."),
        ForgeLoginFailure::Account => (ErrorClass::Storage, "forge.login.account", "The authorized account could not be installed."),
        ForgeLoginFailure::UnknownOutcome => (ErrorClass::Unavailable, "forge.login.unknown_outcome", "Authorization has an unknown outcome. Reload accounts; do not replay the grant."),
    };
    crate::runtime::Failure::other(class, code, message)
}

impl crate::runtime::Runtime {
    pub(crate) async fn forge_login_request(&self, caller: &crate::rpc::Caller, request: noli_ui_api::ForgeLoginRequest) -> crate::runtime::Result<noli_ui_api::ForgeLoginResponse> {
        use noli_ui_api::{ForgeLoginRequest as Request, ForgeLoginResponse as Response, ForgePublicRegistration};
        caller.connection_lifetime().ok_or_else(|| login_failure(ForgeLoginFailure::Disconnected))?;
        let controller = caller.forge_controller.as_ref().ok_or_else(|| login_failure(ForgeLoginFailure::UnauthorizedController))?;
        self.forge_logins.controller_current(controller).map_err(login_failure)?;
        let login_id = |id: &str| uuid::Uuid::parse_str(id).map(ForgeLoginId::from_uuid)
            .map_err(|_| login_failure(ForgeLoginFailure::NotFound));
        match request {
            Request::Configuration { origin } => {
                let origin = self.require_forge_origin(&origin)?;
                let configuration = self.native_settings.forge_login_configuration(&origin).await
                    .map_err(|_| login_failure(ForgeLoginFailure::InvalidConfiguration))?;
                self.forge_logins.controller_current(controller).map_err(login_failure)?;
                Ok(Response::Configuration(configuration))
            },
            Request::Begin { request, configuration_revision } => {
                let origin = self.require_forge_origin(&request.origin)?;
                let configuration = self.native_settings.forge_login_configuration(&origin).await
                    .map_err(|_| login_failure(ForgeLoginFailure::InvalidConfiguration))?;
                if configuration.revision != configuration_revision { return Err(login_failure(ForgeLoginFailure::InvalidConfiguration)); }
                let registration = match (origin.provider, configuration.registration) {
                    (noli_ui_api::ForgeKind::Github, Some(ForgePublicRegistration::Github { client_id })) =>
                        ForgeLoginRegistration::Github { public_client_id: Zeroizing::new(client_id) },
                    (noli_ui_api::ForgeKind::Gitlab, Some(ForgePublicRegistration::Gitlab { client_id, redirect_uri })) =>
                        ForgeLoginRegistration::Gitlab(GitlabRegistration { origin: origin.id.clone(), public_client_id: Zeroizing::new(client_id),
                            redirect_uri: Zeroizing::new(redirect_uri), scopes: vec!["api".into()] }),
                    _ => return Err(login_failure(ForgeLoginFailure::InvalidConfiguration)),
                };
                let observer = self.forge_logins.begin(controller, ForgeLoginRequest { origin, scope: request.scope,
                    reconnect: request.reconnect, registration }).map_err(login_failure)?;
                Ok(Response::Snapshot(observer.snapshot(observer.current().map_err(login_failure)?)))
            },
            Request::Observe { id, after } => {
                let mut observer = self.forge_logins.observe(controller, login_id(&id)?).map_err(login_failure)?;
                let mut update = observer.current().map_err(login_failure)?;
                if after > update.sequence { return Err(login_failure(ForgeLoginFailure::InvalidCallback)); }
                if update.sequence == after && !update.phase.terminal() {
                    update = observer.changed().await.map_err(login_failure)?;
                }
                Ok(Response::Snapshot(observer.snapshot(update)))
            },
            Request::Callback { id, redirect_uri, raw_query } => {
                let redirect_uri = Zeroizing::new(redirect_uri.0);
                self.forge_logins.gitlab_callback(controller, login_id(&id)?, &redirect_uri, Zeroizing::new(raw_query.0)).map_err(login_failure)?;
                Ok(Response::Callback)
            },
            Request::Cancel { id } => {
                self.forge_logins.cancel(controller, login_id(&id)?).map_err(login_failure)?;
                Ok(Response::Cancel)
            },
        }
    }
}

#[cfg(test)]
#[path = "forge_login_tests.rs"]
mod tests;
