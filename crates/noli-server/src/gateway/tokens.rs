//! Runtime-local caller capabilities. Secrets never enter environment, argv or files.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use noli_gateway::caller::{CallerIdentity, CallerKind, CallerToken, TokenRegistry};
use noli_gateway::ids::TokenId;
use noli_gateway::router::AffinityKey;
use super::request_registry::RequestRegistry;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis().min(i64::MAX as u128) as i64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    #[error("unauthorized")]
    Unauthorized,
    #[error("model is outside caller scope")]
    Model,
    #[error("caller budget exhausted")]
    Budget,
    #[error("caller concurrency limit reached")]
    Busy,
}

/// Authenticated state shared by all requests using this capability.
pub struct Caller {
    pub identity: Arc<CallerIdentity>,
    pub project_id: Option<String>,
    /// Root-session affinity, derived once from authenticated identity, not headers.
    pub(crate) affinity: Option<AffinityKey>,
    claude: Option<Arc<Mutex<RequestRegistry>>>,
    id: TokenId,
    digest: [u8; 32],
    spent: AtomicU64,
    permits: Arc<Semaphore>,
    /// Bounded managed-session backlog; external callers remain fail-fast.
    waiting: Arc<Semaphore>,
    revoked: CancellationToken,
    session: Option<Weak<SessionLifetime>>,
}

impl fmt::Debug for Caller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Caller")
            .field("identity", &self.identity)
            .field("project_id", &self.project_id)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Caller {
    pub fn check(&self, model: Option<&str>) -> Result<(), AdmissionError> {
        if self.revoked.is_cancelled() || self.identity.scope.expires_ms <= now_ms() {
            return Err(AdmissionError::Unauthorized);
        }
        if model.is_some_and(|model| {
            self.identity
                .scope
                .models
                .as_ref()
                .is_some_and(|models| !models.contains(model))
        }) {
            return Err(AdmissionError::Model);
        }
        if self
            .identity
            .scope
            .budget_usd_micros
            .is_some_and(|budget| self.spent.load(Ordering::Acquire) >= budget)
        {
            return Err(AdmissionError::Budget);
        }
        Ok(())
    }

    pub(crate) fn admit(
        &self,
        model: Option<&str>,
    ) -> Result<OwnedSemaphorePermit, AdmissionError> {
        self.check(model)?;
        self.permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| AdmissionError::Busy)
    }

    pub(crate) fn queue_managed(&self) -> Result<OwnedSemaphorePermit, AdmissionError> {
        if !matches!(self.identity.kind, CallerKind::ManagedSession { .. }) {
            return Err(AdmissionError::Busy);
        }
        self.waiting.clone().try_acquire_owned().map_err(|_| AdmissionError::Busy)
    }

    pub(crate) async fn wait_admission(&self, model: Option<&str>) -> Result<OwnedSemaphorePermit, AdmissionError> {
        let permit = self.permits.clone().acquire_owned().await.map_err(|_| AdmissionError::Unauthorized)?;
        // A queued request may have expired, been revoked or exhausted its budget.
        self.check(model)?;
        Ok(permit)
    }

    /// Records real finalized cost from the executor. Saturation is fail-closed;
    /// a charge may cross the cap, but no later request can then be admitted.
    pub fn debit(&self, usd_micros: u64) -> u64 {
        let previous = self
            .spent
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                Some(value.saturating_add(usd_micros))
            })
            .unwrap_or_else(|value| value);
        previous.saturating_add(usd_micros)
    }

    pub(crate) fn cancellation(&self) -> CancellationToken {
        self.revoked.child_token()
    }

    /// Design §3.2 admission within this authenticated root lifetime only.
    /// There is no global reference or conversation lookup. `thinking`
    /// reports enabled/adaptive thinking on this exact dispatch.
    pub(crate) fn admit_claude_request(&self, tag: Option<&super::request_registry::Tag>, header: Option<&str>, thinking: bool) -> Result<super::request_registry::Admission, AdmissionError> {
        self.check(None)?;
        let CallerKind::ManagedSession { native_session_id, .. } = &self.identity.kind else { return Err(AdmissionError::Unauthorized); };
        let registry = self.claude.as_ref().ok_or(AdmissionError::Unauthorized)?;
        let mut registry = registry.lock();
        self.check(None)?;
        registry.admit(native_session_id, tag, header, thinking)
    }

    /// Finishes one admitted managed request; accepted output settles retries.
    pub(crate) fn finish_claude_request(&self, reference: Option<&str>, accepted: bool) {
        if let Some(registry) = &self.claude { registry.lock().finish(reference, accepted); }
    }
    /// Only a live authenticated main request may read its terminal replay marker.
    pub(crate) fn replay_claude_request(&self, tag: Option<&super::request_registry::Tag>, header: Option<&str>, digest: &[u8; 32]) -> Result<Option<noli_gateway::canonical::GatewayError>, AdmissionError> {
        self.check(None)?;
        if !matches!(self.identity.kind, CallerKind::ManagedSession { .. }) { return Err(AdmissionError::Unauthorized); }
        let registry = self.claude.as_ref().ok_or(AdmissionError::Unauthorized)?;
        let mut registry = registry.lock();
        self.check(None)?;
        registry.replay(tag, header, digest)
    }
    pub(crate) fn record_exhausted_claude_request(&self, producer: &str, digest: [u8; 32], error: noli_gateway::canonical::GatewayError) {
        if let Some(registry) = &self.claude { registry.lock().record_exhausted(producer, digest, error); }
    }

}

#[derive(Default)]
struct RegistryState {
    callers: HashMap<[u8; 32], Arc<Caller>>,
    closed: bool,
}


/// Never persisted: constructing a new runtime invalidates every old token.
/// The registry stores SHA-256 digests, not reusable bearer secrets.
pub struct CallerTokens {
    state: Mutex<RegistryState>,
    concurrency: usize,
}

impl fmt::Debug for CallerTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallerTokens")
            .field("concurrency", &self.concurrency)
            .finish_non_exhaustive()
    }
}

impl Default for CallerTokens {
    fn default() -> Self {
        Self::new(4)
    }
}

impl CallerTokens {
    pub fn new(concurrency: usize) -> Self {
        assert!(concurrency > 0, "caller concurrency must be positive");
        Self {
            state: Mutex::new(RegistryState::default()),
            concurrency,
        }
    }


    #[expect(
        clippy::expect_used,
        reason = "unavailable OS entropy must stop capability issuance"
    )]
    fn issue(
        &self,
        identity: CallerIdentity,
        project_id: Option<String>,
        session_registry: Option<Weak<CallerTokens>>,
    ) -> Result<(CallerToken, Option<Arc<SessionLifetime>>), AdmissionError> {
        let mut secret = Zeroizing::new([0u8; 32]);
        getrandom::fill(secret.as_mut()).expect("OS random source unavailable");
        let secret = Zeroizing::new(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret.as_ref()),
        );
        let digest: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
        let token = CallerToken {
            id: TokenId::generate(),
            expires_ms: identity.scope.expires_ms,
            secret,
        };
        let mut state = self.state.lock();
        let now = now_ms();
        if state.closed || identity.scope.expires_ms <= now {
            return Err(AdmissionError::Unauthorized);
        }
        let replace_session = session_registry.is_some();
        let session = session_registry.map(|registry| {
            state
                .callers
                .values()
                .find_map(|caller| {
                    (caller.identity.machine == identity.machine
                        && caller.identity.kind == identity.kind)
                        .then(|| caller.session.as_ref()?.upgrade())
                        .flatten()
                })
                .unwrap_or_else(|| Arc::new(SessionLifetime {
                    registry,
                    claude: Arc::new(Mutex::new(RequestRegistry::default())),
                }))
        });
        state.callers.retain(|_, caller| {
            let replaced = replace_session
                && same_binding(&caller.identity, &identity)
                && caller.identity.kind != identity.kind;
            let retain = !replaced && caller.identity.scope.expires_ms > now;
            if !retain {
                caller.revoked.cancel();
            }
            retain
        });
        let affinity = matches!(identity.kind, CallerKind::ManagedSession { .. })
            .then(|| AffinityKey::for_caller(&identity, "managed-root"));
        let claude = if matches!(identity.kind, CallerKind::ManagedSession { .. }) {
            Some(session.as_ref().map_or_else(|| Arc::new(Mutex::new(RequestRegistry::default())), |session| session.claude.clone()))
        } else { None };
        state.callers.insert(
            digest,
            Arc::new(Caller {
                identity: Arc::new(identity),
                project_id,
                affinity,
                claude,
                id: token.id.clone(),
                digest,
                spent: AtomicU64::new(0),
                permits: Arc::new(Semaphore::new(self.concurrency)),
                waiting: Arc::new(Semaphore::new(32)),
                revoked: CancellationToken::new(),
                session: session.as_ref().map(Arc::downgrade),
            }),
        );
        Ok((token, session))
    }

    /// Starts or renews a managed OMP session. Renewal keeps prior tokens
    /// until expiry; switching sessions or dropping the last guard revokes
    /// every token from that session immediately.
    pub fn start_session(
        self: &Arc<Self>,
        identity: CallerIdentity,
        project_id: Option<String>,
    ) -> Result<SessionCapability, AdmissionError> {
        if !matches!(identity.kind, CallerKind::ManagedSession { .. }) {
            return Err(AdmissionError::Unauthorized);
        }
        let (token, session) = self.issue(identity, project_id, Some(Arc::downgrade(self)))?;
        Ok(SessionCapability {
            token,
            registry: Arc::downgrade(self),
            session,
        })
    }

    pub(crate) fn task(
        self: &Arc<Self>,
        identity: CallerIdentity,
    ) -> Result<SessionCapability, AdmissionError> {
        let (token, _) = self.issue(identity, None, None)?;
        Ok(SessionCapability {
            token,
            registry: Arc::downgrade(self),
            session: None,
        })
    }

    pub fn authenticate(&self, secret: &str) -> Option<Arc<Caller>> {
        // All issued secrets are exactly 43 base64url characters. Bound hashing
        // work for attacker-controlled headers without exposing any secret bit.
        if secret.len() != 43 {
            return None;
        }
        let digest: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
        let state = self.state.lock();
        let caller = state.callers.get(&digest)?;
        if bool::from(caller.digest.ct_eq(&digest))
            && !caller.revoked.is_cancelled()
            && caller.identity.scope.expires_ms > now_ms()
        {
            Some(caller.clone())
        } else {
            None
        }
    }

    /// Executor accounting hook; identity is the exact trusted identity sent to
    /// Executor::run, never one reconstructed from request metadata.
    pub fn caller(&self, identity: &Arc<CallerIdentity>) -> Option<Arc<Caller>> {
        self.state
            .lock()
            .callers
            .values()
            .find(|caller| Arc::ptr_eq(&caller.identity, identity))
            .cloned()
    }



    /// Final runtime shutdown. Outstanding capabilities cannot mint successors.
    pub fn shutdown(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        for caller in state.callers.drain().map(|(_, caller)| caller) {
            caller.revoked.cancel();
        }
    }
}

fn same_binding(left: &CallerIdentity, right: &CallerIdentity) -> bool {
    left.machine == right.machine
        && matches!((&left.kind, &right.kind),
        (CallerKind::ManagedSession { binding_id: left, .. }, CallerKind::ManagedSession { binding_id: right, .. }) if left == right)
}

impl TokenRegistry for CallerTokens {
    #[expect(
        clippy::expect_used,
        reason = "infallible trait requires a live nonexpired identity; bridge uses fallible start_session"
    )]
    fn mint(&self, identity: CallerIdentity) -> CallerToken {
        self.issue(identity, None, None)
            .expect("cannot mint an expired or stopped runtime capability")
            .0
    }

    fn verify(&self, secret: &str) -> Option<Arc<CallerIdentity>> {
        self.authenticate(secret)
            .map(|caller| caller.identity.clone())
    }

    fn revoke(&self, id: &TokenId) {
        self.state.lock().callers.retain(|_, caller| {
            if &caller.id == id {
                caller.revoked.cancel();
                false
            } else {
                true
            }
        });
    }

    fn revoke_where(&self, matches: &dyn Fn(&CallerIdentity) -> bool) {
        self.state.lock().callers.retain(|_, caller| {
            if matches(&caller.identity) {
                caller.revoked.cancel();
                false
            } else {
                true
            }
        });
    }
}

impl Drop for CallerTokens {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// A private in-memory capability. It is deliberately not Clone or serializable.
#[derive(Debug)]
pub struct SessionCapability {
    token: CallerToken,
    registry: Weak<CallerTokens>,
    session: Option<Arc<SessionLifetime>>,
}

#[derive(Debug)]
struct SessionLifetime {
    registry: Weak<CallerTokens>,
    /// Authenticated producer registration and logical request admission.
    claude: Arc<Mutex<RequestRegistry>>,
}

impl Drop for SessionLifetime {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.state.lock().callers.retain(|_, caller| {
                let belongs = caller
                    .session
                    .as_ref()
                    .is_some_and(|session| std::ptr::eq(session.as_ptr(), self));
                if belongs {
                    caller.revoked.cancel();
                }
                !belongs
            });
        }
    }
}

impl SessionCapability {
    pub fn token(&self) -> &CallerToken {
        &self.token
    }

    /// The live root registry and the bound OMP root session, with caller
    /// authentication rechecked; entropy is taken before calling this.
    fn with_registry<T>(&self, work: impl FnOnce(&mut super::request_registry::RequestRegistry, &str) -> Result<T, AdmissionError>) -> Result<T, AdmissionError> {
        let registry = self.registry.upgrade().ok_or(AdmissionError::Unauthorized)?;
        let caller = registry.authenticate(&self.token.secret).ok_or(AdmissionError::Unauthorized)?;
        let CallerKind::ManagedSession { native_session_id, .. } = &caller.identity.kind else { return Err(AdmissionError::Unauthorized); };
        let session = self.session.as_ref().ok_or(AdmissionError::Unauthorized)?;
        let mut requests = session.claude.lock();
        caller.check(None)?;
        work(&mut requests, native_session_id)
    }

    /// Bridge `gateway.request.register {ompSessionId, facts}`.
    pub(crate) fn register_request(&self, omp_session: &str, facts: &serde_json::Value) -> Result<String, AdmissionError> {
        let reference = super::request_registry::fresh_reference()?;
        self.with_registry(|requests, root| requests.register(root, omp_session, facts, reference))
    }

    /// Bridge `producer.session` / `producer.branch` / `producer.compaction`.
    pub(crate) fn producer_event(&self, method: &str, params: &serde_json::Value) -> Result<(), AdmissionError> {
        match method {
            "producer.session" => {
                let entropy = super::request_registry::fresh_agent_entropy()?;
                self.with_registry(|requests, root| requests.producer_session(root, params, entropy))
            }
            "producer.branch" => self.with_registry(|requests, _| requests.producer_branch(params)),
            "producer.compaction" => self.with_registry(|requests, _| requests.producer_compaction(params)),
            _ => Err(AdmissionError::Unauthorized),
        }
    }
}

impl Drop for SessionCapability {
    fn drop(&mut self) {
        if self.session.is_none()
            && let Some(registry) = self.registry.upgrade()
        {
            registry.revoke(&self.token.id);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use noli_gateway::caller::TokenScope;
    use noli_gateway::ids::MachineId;

    fn identity() -> CallerIdentity {
        CallerIdentity {
            machine: MachineId::new("local"),
            kind: CallerKind::ManagedSession {
                thread_id: "thread".into(),
                binding_id: "binding".into(),
                native_session_id: "session".into(),
            },
            scope: TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: now_ms() + 60_000,
            },
        }
    }

    #[test]
    fn affinity_scopes_managed_identity_and_excludes_background_tasks() {
        let registry = CallerTokens::default();
        let root = identity();
        let token = registry.mint(root.clone());
        let expected = registry
            .authenticate(&token.secret)
            .unwrap()
            .affinity
            .clone()
            .unwrap();
        let renewed = registry.mint(root.clone());
        assert_eq!(
            registry
                .authenticate(&renewed.secret)
                .unwrap()
                .affinity
                .as_ref(),
            Some(&expected)
        );
        for field in ["machine", "thread", "binding", "session"] {
            let mut changed = root.clone();
            if field == "machine" {
                changed.machine = MachineId::new("other");
            }
            if let CallerKind::ManagedSession {
                thread_id,
                binding_id,
                native_session_id,
            } = &mut changed.kind
            {
                match field {
                    "thread" => *thread_id = "other".into(),
                    "binding" => *binding_id = "other".into(),
                    "session" => *native_session_id = "other".into(),
                    _ => {}
                }
            }
            let token = registry.mint(changed);
            assert_ne!(
                registry
                    .authenticate(&token.secret)
                    .unwrap()
                    .affinity
                    .as_ref(),
                Some(&expected),
                "{field}"
            );
        }
        let mut background = root;
        background.kind = CallerKind::Background {
            component: noli_gateway::caller::Component::ThreadTitle,
            task_id: "task".into(),
        };
        let token = registry.mint(background);
        assert!(
            registry
                .authenticate(&token.secret)
                .unwrap()
                .affinity
                .is_none()
        );
    }

    #[test]
    fn session_end_rebind_restart_and_runtime_shutdown_revoke_capabilities() {
        let registry = Arc::new(CallerTokens::default());

        let first = registry.start_session(identity(), None).unwrap();
        assert_eq!(first.token().secret.len(), 43);
        let caller = registry.authenticate(&first.token().secret).unwrap();
        let mut replacement = identity();
        if let CallerKind::ManagedSession {
            native_session_id, ..
        } = &mut replacement.kind
        {
            *native_session_id = "replacement".into();
        }
        let second = registry.start_session(replacement, None).unwrap();
        assert!(registry.verify(&first.token().secret).is_none());
        assert!(caller.cancellation().is_cancelled());
        drop(first);
        assert!(registry.verify(&second.token().secret).is_some());
        let second_secret = second.token().secret.clone();
        drop(second);
        assert!(registry.verify(&second_secret).is_none());
        let third = registry.start_session(identity(), None).unwrap();
        assert!(
            CallerTokens::default()
                .verify(&third.token().secret)
                .is_none()
        );
        assert!(!format!("{third:?}").contains(third.token().secret.as_str()));
        registry.shutdown();
        assert!(registry.verify(&third.token().secret).is_none());
        assert!(registry.start_session(identity(), None).is_err());
    }
    #[tokio::test]
    async fn renewal_keeps_old_token_until_expiry_but_session_switch_revokes_all() {
        let registry = Arc::new(CallerTokens::default());

        let mut initial = identity();
        initial.scope.expires_ms = now_ms() + 100;
        let first = registry.start_session(initial, None).unwrap();
        let old = first.token().secret.clone();
        let renewed = registry.start_session(identity(), None).unwrap();
        assert!(registry.verify(&old).is_some());
        drop(first);
        assert!(registry.verify(&old).is_some());
        tokio::time::sleep(std::time::Duration::from_millis(110)).await;
        assert!(registry.verify(&old).is_none());
        assert!(registry.verify(&renewed.token().secret).is_some());
        let mut switched = identity();
        if let CallerKind::ManagedSession {
            native_session_id, ..
        } = &mut switched.kind
        {
            *native_session_id = "switched".into();
        }
        let switched = registry.start_session(switched, None).unwrap();
        assert!(registry.verify(&renewed.token().secret).is_none());
        drop(renewed);
        assert!(registry.verify(&switched.token().secret).is_some());
    }


    #[test]
    fn revocation_predicate_and_expiry_are_fail_closed() {
        let registry = CallerTokens::new(1);
        let token = registry.mint(identity());
        registry.revoke_where(&|caller| caller.machine.as_str() == "other");
        assert!(registry.verify(&token.secret).is_some());
        registry.revoke_where(&|caller| caller.machine.as_str() == "local");
        assert!(registry.verify(&token.secret).is_none());
        let mut expired = identity();
        expired.scope.expires_ms = now_ms();
        assert!(registry.issue(expired, None, None).is_err());
        assert!(registry.verify(&"x".repeat(1_000)).is_none());
    }

    #[test]
    fn caller_model_budget_and_concurrency_admission_share_state() {
        let registry = CallerTokens::new(1);
        let mut identity = identity();
        identity.scope.models = Some(["allowed".into()].into_iter().collect());
        identity.scope.budget_usd_micros = Some(10);
        let token = registry.mint(identity);
        let caller = registry.authenticate(&token.secret).unwrap();
        assert_eq!(caller.check(Some("forbidden")), Err(AdmissionError::Model));
        let permit = caller.admit(Some("allowed")).unwrap();
        assert!(matches!(
            caller.admit(Some("allowed")),
            Err(AdmissionError::Busy)
        ));
        drop(permit);
        assert!(caller.admit(Some("allowed")).is_ok());
        assert_eq!(caller.debit(9), 9);
        assert!(caller.check(Some("allowed")).is_ok());
        assert_eq!(caller.debit(1), 10);
        assert_eq!(caller.check(Some("allowed")), Err(AdmissionError::Budget));
        assert_eq!(caller.debit(u64::MAX), u64::MAX);
    }

    #[test]
    fn request_references_share_renewed_root_lifetime_not_other_callers_or_adoptions() {
        use super::super::request_registry::{Tag, tests::{facts, announce}};
        let tag = |reference: &str| Tag { session: "session".into(), reference: Some(reference.into()), warm: false };
        let registry = Arc::new(CallerTokens::default());

        let lease = registry.start_session(identity(), None).unwrap();
        lease.producer_event("producer.session", &announce("session", None)).unwrap();
        let old_caller = registry.authenticate(&lease.token().secret).unwrap();
        let first = lease.register_request("session", &facts("session")).unwrap();
        let second = lease.register_request("session", &facts("session")).unwrap();
        let mut other = identity();
        if let CallerKind::ManagedSession { thread_id, binding_id, .. } = &mut other.kind {
            *thread_id = "other-thread".into(); *binding_id = "other-binding".into();
        }
        let foreign = registry.start_session(other, None).unwrap();
        let foreign_caller = registry.authenticate(&foreign.token().secret).unwrap();
        assert!(foreign_caller.admit_claude_request(Some(&tag(&first)), Some("session"), false).is_err());
        let renewed = registry.start_session(identity(), None).unwrap();
        drop(lease);
        let caller = registry.authenticate(&renewed.token().secret).unwrap();
        assert!(caller.admit_claude_request(Some(&tag(&first)), Some("session"), false).is_ok());
        let mut adoption = identity();
        if let CallerKind::ManagedSession { native_session_id, .. } = &mut adoption.kind { *native_session_id = "adopted".into(); }
        let adopted = registry.start_session(adoption, None).unwrap();
        assert!(renewed.register_request("session", &facts("session")).is_err());
        assert!(old_caller.admit_claude_request(Some(&tag(&second)), Some("session"), false).is_err());
        assert!(registry.authenticate(&adopted.token().secret).unwrap()
            .admit_claude_request(Some(&tag(&second)), Some("session"), false).is_err());
        adopted.producer_event("producer.session", &announce("adopted", None)).unwrap();
        let reference = adopted.register_request("adopted", &facts("adopted")).unwrap();
        let caller = registry.authenticate(&adopted.token().secret).unwrap();
        drop(adopted);
        assert!(caller.cancellation().is_cancelled());
        let adopted_tag = Tag { session: "adopted".into(), reference: Some(reference), warm: false };
        assert!(caller.admit_claude_request(Some(&adopted_tag), Some("adopted"), false).is_err());
    }

    #[test]
    fn stopped_or_expired_lease_cannot_register_even_with_retained_facts() {
        use super::super::request_registry::tests::{facts, announce};
        let registry = Arc::new(CallerTokens::default());

        let lease = registry.start_session(identity(), None).unwrap();
        registry.revoke(&lease.token().id);
        assert!(lease.producer_event("producer.session", &announce("session", None)).is_err());
        assert!(lease.register_request("session", &facts("session")).is_err());
        let lease = registry.start_session(identity(), None).unwrap();
        registry.shutdown();
        assert!(lease.register_request("session", &facts("session")).is_err());
    }

}
