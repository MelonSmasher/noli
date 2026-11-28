//! Synthetic credential boundary for Gateway lifecycle tests, not an official-client emulator.
#![allow(dead_code)]
use std::{collections::HashMap, sync::Arc, time::Duration};
use async_trait::async_trait;
use noli_gateway::{accounts::AccountRecord, auth::{GrantedScopes, OAuthTokenSet, lifecycle::now_ms, native::{NativeCredentialClient, OAuthError, LoginProgress, PublishLogin}}, ids::AccountId, provider::ProviderFamily};
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub login_calls: usize,
    pub refresh_calls: usize,
    pub refreshes: usize,
    pub reuse_detections: usize,
}
#[derive(Default)]
struct State {
    next: usize,
    // Each synthetic family has a single current rotating credential. Reuse
    // rejects the entire family so recovery must use a genuinely new login.
    refresh: HashMap<String, (usize, bool)>,
    current: HashMap<usize, String>,
    stats: Stats,
    login_error: Option<OAuthError>,
    refresh_error: Option<OAuthError>,
    unchanged_refresh: bool,
    refresh_output: Option<OAuthTokenSet>,
}
#[derive(Clone)]
pub struct MockNative {
    state: Arc<Mutex<State>>,
    pub login_entered: Arc<tokio::sync::Notify>,
    pub refresh_entered: Arc<tokio::sync::Notify>,
    pub login_release: Arc<tokio::sync::Semaphore>,
    pub refresh_release: Arc<tokio::sync::Semaphore>,
    hold_login: Arc<std::sync::atomic::AtomicBool>,
    hold_refresh: Arc<std::sync::atomic::AtomicBool>,
    refresh_delay: Duration,
}
impl Default for MockNative {
    fn default() -> Self {
        Self { state: Arc::default(), login_entered: Arc::default(), refresh_entered: Arc::default(),
            login_release: Arc::new(tokio::sync::Semaphore::new(0)), refresh_release: Arc::new(tokio::sync::Semaphore::new(0)),
            hold_login: Arc::default(), hold_refresh: Arc::default(), refresh_delay: Duration::ZERO }
    }
}
impl MockNative {
    pub async fn start() -> Self { Self::default() }
    pub fn delayed(delay: Duration) -> Self { Self { refresh_delay: delay, ..Self::default() } }
    pub fn stats(&self) -> Stats { self.state.lock().stats }
    pub fn block_login(&self) { self.hold_login.store(true, std::sync::atomic::Ordering::SeqCst); }
    pub fn block_refresh(&self) { self.hold_refresh.store(true, std::sync::atomic::Ordering::SeqCst); }
    pub fn fail_login(&self, error: OAuthError) { self.state.lock().login_error = Some(error); }
    pub fn fail_refresh(&self, error: OAuthError) { self.state.lock().refresh_error = Some(error); }
    pub fn unchanged_refresh(&self) { self.state.lock().unchanged_refresh = true; }
    pub fn refresh_output(&self, tokens: OAuthTokenSet) { self.state.lock().refresh_output = Some(tokens); }
    pub fn revoke_all(&self) { for (_, revoked) in self.state.lock().refresh.values_mut() { *revoked = true; } }
    pub fn tokens(&self, family: ProviderFamily) -> OAuthTokenSet {
        let mut state = self.state.lock();
        state.next += 1;
        let id = state.next;
        let refresh = format!("synthetic-refresh-{id}");
        state.refresh.insert(refresh.clone(), (id, false));
        state.current.insert(id, refresh.clone());
        OAuthTokenSet {
            access: format!("synthetic-access-{id}").into(), refresh: Some(refresh.into()),
            expires_ms: now_ms() + 3_600_000, id_token: None,
            scopes: if family == ProviderFamily::Anthropic { GrantedScopes::Known(["user:inference".into()].into_iter().collect()) } else { GrantedScopes::Unknown },
            extra: [("email".into(), "synthetic@example.invalid".into()), ("account_id".into(), format!("synthetic-account-{id}"))].into_iter().collect(),
        }
    }
}
pub fn client(mock: &MockNative) -> Arc<MockNative> { Arc::new(mock.clone()) }
#[async_trait]
impl NativeCredentialClient for MockNative {
    async fn login(&self, family: ProviderFamily, _: &AccountId, _: noli_gateway::auth::native::NativeLoginContext, progress: PublishLogin, cancel: &CancellationToken) -> Result<OAuthTokenSet, OAuthError> {
        self.state.lock().stats.login_calls += 1;
        self.login_entered.notify_one();
        if self.hold_login.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::select! {
                _ = cancel.cancelled() => return Err(OAuthError::Cancelled),
                permit = self.login_release.acquire() => { permit.map_err(|_| OAuthError::Provider)?.forget(); }
            }
        }
        if cancel.is_cancelled() { return Err(OAuthError::Cancelled); }
        progress(LoginProgress { url: "https://example.invalid/native-login".into(), code: Some("SYNTHETIC".into()), accepts_input: false });
        if let Some(error) = self.state.lock().login_error { return Err(error); }
        Ok(self.tokens(family))
    }
    async fn refresh(&self, account: &AccountRecord, tokens: &OAuthTokenSet, _: bool, context: noli_gateway::auth::native::NativeRefreshContext, cancel: &CancellationToken) -> Result<OAuthTokenSet, OAuthError> {
        self.state.lock().stats.refresh_calls += 1;
        self.refresh_entered.notify_one();
        if self.hold_refresh.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::select! {
                _ = cancel.cancelled() => return Err(OAuthError::Cancelled),
                permit = self.refresh_release.acquire() => { permit.map_err(|_| OAuthError::Provider)?.forget(); }
            }
        }
        tokio::select! { _ = cancel.cancelled() => return Err(OAuthError::Cancelled), _ = tokio::time::sleep(self.refresh_delay) => {} }
        // Simulates the native side-effect boundary, not just the later vault
        // publication: lost lease/policy authority must not rotate credentials.
        if !(context.valid)() { return Err(OAuthError::Cancelled); }
        {
            let mut state = self.state.lock();
            if let Some(error) = state.refresh_error { return Err(error); }
            if let Some(output) = &state.refresh_output { return Ok(output.clone()); }
            if state.unchanged_refresh { return Ok(tokens.clone()); }
            let refresh = tokens.refresh.as_deref().ok_or(OAuthError::Rejected)?;
            let Some(&(family, revoked)) = state.refresh.get(refresh) else { return Err(OAuthError::Rejected); };
            if revoked { return Err(OAuthError::Rejected); }
            if state.current.get(&family).is_some_and(|current| current != refresh) {
                state.stats.reuse_detections += 1;
                for (id, revoked) in state.refresh.values_mut() { if *id == family { *revoked = true; } }
                return Err(OAuthError::Rejected);
            }
            state.next += 1;
            let next = state.next;
            let refresh = format!("synthetic-refresh-{next}");
            state.refresh.insert(refresh.clone(), (family, false));
            state.current.insert(family, refresh.clone());
            let mut rotated = tokens.clone();
            rotated.access = format!("synthetic-access-{next}").into();
            rotated.refresh = Some(refresh.into());
            rotated.expires_ms = now_ms() + 3_600_000;
            rotated.extra.insert("issued_ms".into(), now_ms().to_string());
            state.stats.refreshes += 1;
            let _ = account;
            Ok(rotated)
        }
    }
}
