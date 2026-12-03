//! Authentication ownership, account projections and UI login progress.
use crate::runtime::{Failure, Result};
use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
use noli_gateway::auth::keycheck::{DetectionSource, KeyChecker, KeyOutcome, KeyReport, Refusal};
use noli_gateway::auth::lifecycle::{AccountError, AccountManager, AccountSettings, now_ms};
use noli_gateway::auth::native::{NativeCredentialClient, NativeLoginContext, OAuthError};
use noli_gateway::auth::refresh::{AlwaysRefreshGate, CredentialGeneration, RefreshAccessProvider};
use noli_gateway::auth::{CredentialVault, SecretMaterial};
use noli_gateway::ids::{AccountId, LoginId, MachineId};
use noli_gateway::provider::{AccountCtx, Channel, ProviderAdapter, ProviderFamily};
use noli_ui_api::gateway as ui;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

type Publish = dyn Fn(ui::GatewayItem) + Send + Sync;
type Forget = dyn Fn(&str) + Send + Sync;

/// Runtime-owned credential entry and token access, independent of the UI.
pub struct AuthService {
    pub accounts: Arc<AccountManager>,
    pub keys: KeyChecker,
    client: Arc<dyn NativeCredentialClient>,
    pub(super) native: Arc<noli_gateway::provider::native_cli::NativeClientHost>,
    active: Mutex<HashMap<String, ActiveLogin>>,
    adapters: Mutex<HashMap<ProviderFamily, Arc<dyn ProviderAdapter>>>,
    publish: Arc<Publish>,
    forget: Arc<Forget>,
    cancel: CancellationToken,
    #[cfg(test)]
    pub(super) list_runs: std::sync::atomic::AtomicUsize,
    /// Simulated slow listing, after views are built.
    #[cfg(test)]
    pub(super) list_delay: Mutex<Duration>,
}
impl std::fmt::Debug for AuthService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthService").finish_non_exhaustive()
    }
}

struct ActiveLogin {
    cancel: CancellationToken,
    input: tokio::sync::mpsc::Sender<zeroize::Zeroizing<String>>,
    accepts_input: bool,
}

/// Dropped/aborted startup never leaves an admission slot or Starting snapshot.
/// Ownership moves into the detached approval task once a challenge is returned.
struct LoginSlot {
    auth: Arc<AuthService>,
    id: String,
    terminal: bool,
}
impl LoginSlot {
    fn complete(mut self) {
        self.terminal = true;
    }
}
impl Drop for LoginSlot {
    fn drop(&mut self) {
        if let Some(attempt) = self.auth.active.lock().remove(&self.id) {
            attempt.cancel.cancel();
        }
        if self.terminal {
            self.auth.retain_login(self.id.clone());
        } else {
            (self.auth.forget)(&self.id);
        }
    }
}
impl AuthService {
    pub fn new(
        accounts: Arc<noli_gateway::ledger::store::GatewayStore>,
        vault: Arc<dyn CredentialVault>,
        settings: Arc<dyn AccountSettings>,
        origin: MachineId,
        publish: Arc<Publish>,
        forget: Arc<Forget>,
        cancel: CancellationToken,
        anthropic_transport: noli_gateway::provider::anthropic::transport::ClientOptions,
        native: Arc<noli_gateway::provider::native_cli::NativeClientHost>,
    ) -> Result<Self> {
        let client: Arc<dyn NativeCredentialClient> = native.clone();
        let replay_store = accounts.clone();
        // This constructor belongs to synchronous, exclusive gateway startup
        // (already off async workers), before AuthService/router publication.
        // Warm nonsecret CAS revisions once; routing never reads the vault.
        for record in accounts.list() {
            // Warmup is optional evidence, not admission. An unreadable entry
            // stays uncached and fails that account's normal vault access; it
            // must not disable unrelated accounts or the sign-in service.
            let _ = vault.load_generation_blocking(&record.secret);
        }
        let access = Arc::new(RefreshAccessProvider::new(
            accounts.clone(),
            vault.clone(),
            client.clone(),
            Arc::new(AlwaysRefreshGate),
        ));
        access.set_settings(settings.clone());
        let observer: Arc<dyn noli_gateway::auth::refresh::CredentialObserver> = native.clone();
        access.observe_credentials(Arc::downgrade(&observer));
        let service = Self {
            accounts: Arc::new(AccountManager {
                accounts,
                vault,
                settings,
                access,
                origin,
            }),
            keys: KeyChecker::new().map_err(|_| unavailable())?
                .with_anthropic_transport(anthropic_transport.clone()),
            client,
            native: native.clone(),
            active: Mutex::new(HashMap::new()),
            adapters: Mutex::new(HashMap::new()),
            publish,
            forget,
            cancel,
            #[cfg(test)]
            list_runs: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            list_delay: Mutex::new(Duration::ZERO),
        };
        service.register_adapter(Arc::new(noli_gateway::provider::native_cli::NativeAdapter::new(
            Arc::new(noli_gateway::provider::openai::OpenAiAdapter::new()
                .map_err(|_| unavailable())?.with_replay_store(replay_store.clone())),
            native.clone(),
        )));
        // Metered API traffic and official subscription processes share routing,
        // never authentication or provider transport.
        let anthropic = noli_gateway::provider::anthropic::AnthropicAdapter::with_transport_options(
            reqwest::Url::parse("https://api.anthropic.com/").map_err(|_| unavailable())?,
            anthropic_transport,
        ).map_err(|_| unavailable())?
            .with_replay_store(replay_store.clone());
        service.register_adapter(Arc::new(noli_gateway::provider::native_cli::NativeAdapter::new(
            Arc::new(anthropic), native,
        )));
        service.register_adapter(Arc::new(
            noli_gateway::provider::xai::XaiAdapter::new().map_err(|_| unavailable())?
                .with_replay_store(replay_store.clone()),
        ));
        service.register_adapter(Arc::new(
            noli_gateway::provider::kimi::KimiAdapter::new().map_err(|_| unavailable())?
                .with_replay_store(replay_store.clone()),
        ));
        service.register_adapter(Arc::new(
            noli_gateway::provider::opencode::OpenCodeAdapter::new()
                .map_err(|_| unavailable())?
                .with_replay_store(replay_store.clone()),
        ));
        service.register_adapter(Arc::new(
            noli_gateway::provider::openai_compat::OpenAiCompatibleAdapter::new()
                .map_err(|_| unavailable())?
                .with_replay_store(replay_store.clone()),
        ));
        Ok(service)
    }
    /// Provider stories register the same adapters used by inference/catalog.
    pub fn register_adapter(&self, adapter: Arc<dyn ProviderAdapter>) {
        self.adapters.lock().insert(adapter.family(), adapter);
    }
    pub(crate) fn register_catalog_adapters(
        &self,
        catalog: &noli_gateway::catalog::CatalogStore,
    ) -> Result<()> {
        for adapter in self.adapters.lock().values() {
            catalog
                .register(adapter.clone())
                .map_err(|_| unavailable())?;
        }
        Ok(())
    }
    pub fn start(self: &Arc<Self>) {
        let access = self.accounts.access.clone();
        let cancel = self.cancel.child_token();
        tokio::spawn(async move {
            access.run(cancel).await;
        });
    }
    pub async fn list(&self) -> Result<Vec<ui::AccountView>> {
        self.list_at(now_ms()).await
    }
    /// Views evaluated as of `observed_at`: freshness, resets and forecasts
    /// all use that one instant, so a caller can schedule from it.
    pub(super) async fn list_at(&self, observed_at: i64) -> Result<Vec<ui::AccountView>> {
        #[cfg(test)]
        self.list_runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(test)]
        let delay = *self.list_delay.lock();
        let accounts = self.accounts.clone();
        tokio::task::spawn_blocking(move || {
            let views = accounts
                .accounts
                .list()
                .iter()
                .map(|row| view(&accounts, row, observed_at))
                .collect::<Result<Vec<_>>>();
            #[cfg(test)]
            std::thread::sleep(delay);
            views
        })
        .await
        .map_err(|_| unavailable())?
    }
    pub async fn account_view(&self, row: AccountRecord) -> Result<ui::AccountView> {
        let accounts = self.accounts.clone();
        tokio::task::spawn_blocking(move || view(&accounts, &row, now_ms()))
            .await
            .map_err(|_| unavailable())?
    }
    pub async fn publish_accounts(&self) -> Result<()> {
        (self.publish)(ui::GatewayItem::Accounts(self.list().await?));
        Ok(())
    }
    pub fn providers() -> Vec<ui::LoginOption> {
        vec![
            ui::LoginOption { provider: ui::LoginProvider::Claude, label: "Claude Code".into(), method: ui::LoginMethod::Browser },
            ui::LoginOption { provider: ui::LoginProvider::Codex, label: "Codex".into(), method: ui::LoginMethod::Browser },
        ]
    }
    pub async fn login(
        self: &Arc<Self>,
        provider: ui::LoginProvider,
        reconnect: Option<String>,
        sync: ui::SyncChoice,
    ) -> Result<ui::LoginView> {
        if self.cancel.is_cancelled() {
            return Err(unavailable());
        }
        let (family, label) = match provider {
            ui::LoginProvider::Claude => (ProviderFamily::Anthropic, "Claude Code"),
            ui::LoginProvider::Codex => (ProviderFamily::OpenAi, "Codex"),
            _ => return Err(Failure::input("gateway.login_unsupported", "This subscription sign-in is no longer supported.")),
        };
        let reconnect = reconnect.map(AccountId::new);
        let sync = scope(sync);
        if let Some(id) = &reconnect
            && self
                .accounts
                .accounts
                .get(id)
                .is_none_or(|r| r.family != family || r.channel != Channel::Subscription)
        {
            return Err(account_failure(AccountError::NotFound));
        }
        let id = LoginId::generate().to_string();
        let cancel = self.cancel.child_token();
        let (input, input_rx) = tokio::sync::mpsc::channel(1);
        {
            let mut active = self.active.lock();
            if active.len() >= noli_gateway::provider::native_cli::MAX_NATIVE_LOGINS {
                return Err(Failure::conflict(
                    "gateway.login_busy",
                    "Finish an existing sign-in before starting another.",
                ));
            }
            active.insert(id.clone(), ActiveLogin { cancel: cancel.clone(), input, accepts_input: false });
        }
        let slot = LoginSlot {
            auth: self.clone(),
            id: id.clone(),
            terminal: false,
        };
        let now = now_ms();
        let mut login = ui::LoginView {
            login_id: id.clone(),
            provider_label: label.into(),
            phase: ui::LoginPhase::Starting,
            started_ms: now,
            updated_ms: now,
        };
        (self.publish)(ui::GatewayItem::Login(login.clone()));
        // Publish acceptance before starting a process or waiting for its browser
        // challenge. Progress is delivered on the existing server-owned stream.
        let response = login.clone();
        let auth = self.clone();
        tokio::spawn(async move {
            let progress_login = Arc::new(Mutex::new(login.clone()));
            let progress_state = progress_login.clone();
            let progress_auth = auth.clone();
            let progress_cancel = cancel.clone();
            let progress_id = id.clone();
            let progress = Arc::new(move |event: noli_gateway::auth::native::LoginProgress| {
                if progress_cancel.is_cancelled() { return; }
                if let Some(attempt) = progress_auth.active.lock().get_mut(&progress_id) {
                    attempt.accepts_input = event.accepts_input;
                } else { return; }
                let update = {
                    let mut state = progress_state.lock();
                    state.phase = ui::LoginPhase::OpenBrowser { url: event.url, code: event.code, accepts_input: event.accepts_input };
                    state.updated_ms = now_ms();
                    state.clone()
                };
                (progress_auth.publish)(ui::GatewayItem::Login(update));
            });
            let profile = reconnect.clone().unwrap_or_else(AccountId::generate);
            let result = async {
                let proxy = if reconnect.is_some() {
                    let settings = auth.accounts.settings.clone();
                    let account = profile.clone();
                    tokio::task::spawn_blocking(move || settings.rule(&account).map(|rule| rule.proxy))
                        .await.map_err(|_| OAuthError::Provider)?.map_err(|_| OAuthError::Provider)?
                } else { None };
                auth.client.login(family, &profile, NativeLoginContext { proxy, input: input_rx }, progress, &cancel).await
            }.await;
            match result {
                Ok(tokens) if !cancel.is_cancelled() => {
                    auth.set_phase(&mut login, ui::LoginPhase::Finishing);
                    let account_label = tokens.extra.get("email")
                        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
                        .cloned().unwrap_or_else(|| label.into());
                    let saved = auth.accounts.save_login(family, Channel::Subscription, account_label,
                        sync, SecretMaterial::OAuth(tokens), reconnect, &cancel).await;
                    let phase = match saved {
                        Ok(Some((record, generation))) => match auth.finish_login(record, generation, &cancel).await {
                            Ok((account, warning)) if !cancel.is_cancelled() => ui::LoginPhase::Done { models: account.models, account, warning },
                            Ok(_) => failed_phase(OAuthError::Cancelled),
                            Err(error) => failed_phase(error),
                        },
                        Ok(None) => failed_phase(OAuthError::Cancelled),
                        Err(_) => failed_phase(if cancel.is_cancelled() { OAuthError::Cancelled } else { OAuthError::Provider }),
                    };
                    auth.set_phase(&mut login, phase);
                    let _ = auth.publish_accounts().await;
                }
                Ok(_) => auth.set_phase(&mut login, failed_phase(OAuthError::Cancelled)),
                Err(error) => auth.set_phase(&mut login, failed_phase(error)),
            }
            slot.complete();
        });
        Ok(response)
    }
    async fn finish_login(
        &self,
        record: AccountRecord,
        mut generation: CredentialGeneration,
        cancel: &CancellationToken,
    ) -> std::result::Result<(ui::AccountView, Option<String>), OAuthError> {
        // Saving credentials is the sign-in boundary. Access initialization and
        // discovery may fail afterwards without undoing that durable success.
        let discovery = async {
            let adapter = self.adapters.lock().get(&record.family).cloned()
                .ok_or(OAuthError::Unsupported)?;
            let access = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(OAuthError::Cancelled),
                access = self.accounts.access.access_from_generation(&record.id, generation) => access,
            }.map_err(setup_auth_error)?;
            let Some(access) = access else { return Err(OAuthError::Cancelled); };
            // Only this saved generation's flight may advance the stamp.
            // A concurrent replacement remains fenced at final publication.
            generation = access.generation;
            let settings = self.accounts.settings.clone();
            let account = record.id.clone();
            let proxy = tokio::task::spawn_blocking(move || settings.rule(&account).map(|rule| rule.proxy))
                .await.map_err(|_| OAuthError::Provider)?.map_err(|_| OAuthError::Provider)?;
            let ctx = AccountCtx {
                record: record.clone(),
                access,
                proxy,
                headers: Default::default(),
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(OAuthError::Cancelled),
                discovered = adapter.discover(&ctx, cancel) => discovered.map_err(setup_discovery_error),
            }
        }.await;
        let (models, mut warning) = match discovery {
            Ok(models) => (Some(models), None),
            Err(OAuthError::Cancelled) => return Err(OAuthError::Cancelled),
            Err(error) => (None, Some(format!("Sign-in saved. Model discovery is unavailable: {error}"))),
        };
        let guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(OAuthError::Cancelled),
            guard = self.accounts.access.lock_account(&record.id) => guard,
        };
        let accounts = self.accounts.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            // Own the lock until the database write finishes, even if this
            // waiter goes away. Reconnects and synced replacement use this lock.
            let _guard = guard;
            if cancel.is_cancelled() || accounts.access.generation(&record.id) != generation {
                return Err(OAuthError::Cancelled);
            }
            let current = accounts
                .accounts
                .get(&record.id)
                .ok_or(OAuthError::Cancelled)?;
            if let Some(models) = models
                && accounts.settings.put_models(&record.id, models).is_err()
            {
                warning = Some("Sign-in saved. The discovered model catalog could not be saved.".into());
            }
            view(&accounts, &current, now_ms()).map(|account| (account, warning)).map_err(|_| OAuthError::Provider)
        })
        .await
        .map_err(|_| OAuthError::Provider)?
    }
    fn set_phase(&self, login: &mut ui::LoginView, phase: ui::LoginPhase) {
        login.phase = phase;
        login.updated_ms = now_ms();
        (self.publish)(ui::GatewayItem::Login(login.clone()));
    }
    fn retain_login(&self, id: String) {
        let forget = self.forget.clone();
        let cancel = self.cancel.clone();
        tokio::spawn(async move {
            tokio::select! { _ = cancel.cancelled() => {}, _ = tokio::time::sleep(Duration::from_secs(300)) => {} }
            forget(&id);
        });
    }
    pub fn cancel_login(&self, id: &str) {
        if let Some(attempt) = self.active.lock().get(id) {
            attempt.cancel.cancel();
        }
    }
    pub fn login_input(&self, id: &str, code: &str) -> Result<()> {
        if code.is_empty() || code.len() > 4096 || code.chars().any(char::is_control) {
            return Err(Failure::input("gateway.login_input", "Enter the authorization code shown by the official client."));
        }
        let mut active = self.active.lock();
        let attempt = active.get_mut(id).filter(|attempt| attempt.accepts_input && !attempt.cancel.is_cancelled())
            .ok_or_else(|| Failure::conflict("gateway.login_input_unavailable", "This sign-in is not waiting for an authorization code."))?;
        attempt.input.try_send(zeroize::Zeroizing::new(code.to_owned()))
            .map_err(|_| Failure::conflict("gateway.login_input_busy", "The native sign-in cannot accept another code."))?;
        attempt.accepts_input = false;
        Ok(())
    }
    pub fn cancellation(&self) -> CancellationToken {
        self.cancel.child_token()
    }
}

pub(super) fn unavailable() -> Failure {
    Failure::unavailable("gateway.unavailable")
}
pub(super) fn account_failure(error: AccountError) -> Failure {
    match error {
        AccountError::Storage => Failure::other(
            noli_ui_api::ErrorClass::Storage,
            "gateway.account_storage",
            error.to_string(),
        ),
        _ => Failure::input("gateway.account", error.to_string()),
    }
}
pub(super) fn family(provider: ui::ProviderKind) -> ProviderFamily {
    match provider {
        ui::ProviderKind::Anthropic => ProviderFamily::Anthropic,
        ui::ProviderKind::OpenAi => ProviderFamily::OpenAi,
        ui::ProviderKind::Gemini => ProviderFamily::Gemini,
        ui::ProviderKind::Xai => ProviderFamily::Xai,
        ui::ProviderKind::Kimi => ProviderFamily::Kimi,
        ui::ProviderKind::Meta => ProviderFamily::Meta,
        ui::ProviderKind::Devin => ProviderFamily::Devin,
        ui::ProviderKind::OpenCode => ProviderFamily::OpenCode,
        ui::ProviderKind::OpenCodeGo => ProviderFamily::OpenCodeGo,
        ui::ProviderKind::Cursor => ProviderFamily::Cursor,
        ui::ProviderKind::OpenAiCompatible => ProviderFamily::OpenAiCompatible,
    }
}
pub(super) fn kind(family: ProviderFamily) -> ui::ProviderKind {
    match family {
        ProviderFamily::Anthropic => ui::ProviderKind::Anthropic,
        ProviderFamily::OpenAi => ui::ProviderKind::OpenAi,
        ProviderFamily::Gemini => ui::ProviderKind::Gemini,
        ProviderFamily::Xai => ui::ProviderKind::Xai,
        ProviderFamily::Kimi => ui::ProviderKind::Kimi,
        ProviderFamily::Meta => ui::ProviderKind::Meta,
        ProviderFamily::Devin => ui::ProviderKind::Devin,
        ProviderFamily::OpenCode => ui::ProviderKind::OpenCode,
        ProviderFamily::OpenCodeGo => ui::ProviderKind::OpenCodeGo,
        ProviderFamily::Cursor => ui::ProviderKind::Cursor,
        ProviderFamily::OpenAiCompatible => ui::ProviderKind::OpenAiCompatible,
    }
}
pub(super) fn label(family: ProviderFamily) -> &'static str {
    match family {
        ProviderFamily::Anthropic => "Anthropic",
        ProviderFamily::OpenAi => "OpenAI",
        ProviderFamily::Gemini => "Google Gemini",
        ProviderFamily::Xai => "xAI",
        ProviderFamily::Kimi => "Kimi",
        ProviderFamily::Meta => "Meta",
        ProviderFamily::Devin => "Devin",
        ProviderFamily::OpenCode => "OpenCode Zen",
        ProviderFamily::OpenCodeGo => "OpenCode Go",
        ProviderFamily::Cursor => "Cursor",
        ProviderFamily::OpenAiCompatible => "OpenAI-compatible",
    }
}
pub(super) fn scope(scope: ui::SyncChoice) -> SecretSyncScope {
    match scope {
        ui::SyncChoice::Fleet => SecretSyncScope::Fleet,
        ui::SyncChoice::ThisMachine => SecretSyncScope::ThisMachine,
    }
}
fn view(manager: &AccountManager, row: &AccountRecord, observed_at: i64) -> Result<ui::AccountView> {
    let rule = manager.settings.rule(&row.id).map_err(|_| unavailable())?;
    let status = if !rule.enabled {
        ui::AccountStatus::Disabled
    } else {
        match &row.state {
            AccountState::Ready => ui::AccountStatus::Ready,
            AccountState::Disabled => ui::AccountStatus::Disabled,
            AccountState::NeedsSignIn { .. } => ui::AccountStatus::NeedsSignIn {
                message: "Your sign-in has expired; please sign in again.".into(),
            },
            AccountState::Error { code } if code == "credential_replacement_required" => {
                ui::AccountStatus::Problem {
                    message: format!(
                        "A removed machine had this credential. Revoke it at {} and sign in again or replace the API key.",
                        label(row.family)
                    ),
                }
            }
            AccountState::Error { .. } => ui::AccountStatus::Problem {
                message: "This account needs attention.".into(),
            },
        }
    };
    Ok(ui::AccountView {
        id: row.id.to_string(),
        provider: kind(row.family),
        provider_label: label(row.family).into(),
        label: row.label.clone(),
        kind: match row.channel {
            Channel::ApiKey { .. } => ui::AccountKind::ApiKey,
            Channel::Vertex { .. } => ui::AccountKind::ServiceAccount,
            Channel::Custom { .. } => ui::AccountKind::Custom,
            _ => ui::AccountKind::Subscription,
        },
        plan: row.plan.clone(),
        status,
        quota: manager
            .settings
            .quota(&row.id, observed_at)
            .map_err(|_| unavailable())?
            .into_iter()
            .map(super::rpc_usage::quota_view)
            .collect(),
        credits: manager
            .settings
            .credits(&row.id, observed_at)
            .map_err(|_| unavailable())?
            .into_iter()
            .map(super::rpc_usage::credit_view)
            .collect(),
        rate_limit: manager
            .settings
            .rate_limit(&row.id, observed_at)
            .map_err(|_| unavailable())?
            .map(super::rpc_usage::rate_limit_view),
        synced: match row.sync {
            SecretSyncScope::Fleet => ui::AccountSync::Everywhere,
            SecretSyncScope::ThisMachine => ui::AccountSync::ThisMachineOnly,
        },
        enabled: rule.enabled && !matches!(row.state, AccountState::Disabled),
        order: rule.order,
        weight: rule.weight,
        models: manager
            .settings
            .model_count(&row.id)
            .map_err(|_| unavailable())?,
    })
}
pub(super) fn key_view(report: &KeyReport) -> ui::KeyCheck {
    let provider = report.provider.map(kind);
    ui::KeyCheck {
        provider,
        provider_label: report.provider.map(|p| label(p).into()),
        detected: match report.detected {
            DetectionSource::FromKey => ui::KeyDetection::FromKey,
            DetectionSource::Checked => ui::KeyDetection::Checked,
            DetectionSource::AsGiven => ui::KeyDetection::AsGiven,
        },
        result: match &report.result {
            KeyOutcome::Works(models) => ui::KeyResult::Works {
                models: models.len() as u32,
                examples: models
                    .iter()
                    .take(3)
                    .map(|m| m.display_name.clone().unwrap_or_else(|| m.id.clone()))
                    .collect(),
                suggested_label: key_label(report),
            },
            KeyOutcome::Rejected => ui::KeyResult::Rejected {
                message: "The key was not accepted; check the key and provider.".into(),
            },
            KeyOutcome::Refused(refusal) => ui::KeyResult::Rejected {
                message: refusal_message(*refusal).into(),
            },
            KeyOutcome::NeedsKey => ui::KeyResult::Rejected {
                message: "This endpoint needs a key. Paste its API key to connect.".into(),
            },
            KeyOutcome::CouldNotReach | KeyOutcome::Cancelled => ui::KeyResult::CouldNotReach {
                message: "The provider could not be reached; please try again.".into(),
            },
            KeyOutcome::NeedsProvider => ui::KeyResult::NeedsProvider {
                choices: ProviderFamily::ALL.into_iter().map(kind).collect(),
            },
            KeyOutcome::UseSignIn => ui::KeyResult::UseSignIn {
                provider: provider.unwrap_or(ui::ProviderKind::Anthropic),
            },
        },
    }
}

/// Fixed guidance for Anthropic's classified refusals; provider text never escapes.
pub(super) fn refusal_message(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::Authentication => "Anthropic did not accept this key. Check that it is a current Claude Console API key.",
        Refusal::Permission => "This key's role can't make Claude API requests in this workspace. Ask an organization admin, or use a key from a workspace where you can use the API.",
        Refusal::WorkspaceRequired => "This key is scoped to your organization, so it needs a workspace. Enter a workspace ID (wrkspc_…) from Console → Workspaces, or use a key scoped to one workspace.",
        Refusal::WorkspaceInvalid => "That isn't a valid workspace ID. Copy the ID (wrkspc_…) from Console → Workspaces.",
        Refusal::WorkspaceUnavailable => "This key can't use that workspace. Check the workspace ID and that the key's owner can access the workspace.",
        Refusal::Billing => "Anthropic reports no available credit or a reached spend limit for this organization. Check Console → Billing.",
    }
}

pub(super) fn key_label(report: &KeyReport) -> String {
    if report.provider == Some(ProviderFamily::OpenAiCompatible)
        && let Some(url) = &report.base_url
    {
        return match url.port() {
            Some(11434) => "Ollama".into(),
            Some(1234) => "LM Studio".into(),
            port => {
                let host = url.host_str().unwrap_or("Custom endpoint");
                port.map_or_else(|| host.into(), |port| format!("{host}:{port}"))
            }
        };
    }
    report.provider.map_or("API key", label).into()
}
// Setup failures use the existing closed, credential-free sign-in errors.
// Never expose adapter details or vault/refresh diagnostics in login progress.
fn setup_auth_error(error: noli_gateway::auth::AuthError) -> OAuthError {
    use noli_gateway::auth::AuthError;
    match error {
        AuthError::UnknownAccount(_) => OAuthError::Cancelled,
        AuthError::MissingCredential(_) | AuthError::NeedsSignIn(_) => OAuthError::Rejected,
        AuthError::TokenEndpoint(error) => match error.category {
            noli_gateway::auth::TokenErrorCategory::Unsupported => OAuthError::Unsupported,
            noli_gateway::auth::TokenErrorCategory::Cancelled => OAuthError::Cancelled,
            _ => OAuthError::Endpoint(error),
        },
        _ => OAuthError::Provider,
    }
}
fn setup_discovery_error(error: noli_gateway::provider::ProviderError) -> OAuthError {
    use noli_gateway::canonical::ErrorClass;
    use noli_gateway::provider::ProviderError;
    match error {
        ProviderError::Unsupported(_) => OAuthError::Unsupported,
        ProviderError::Cancelled => OAuthError::Cancelled,
        ProviderError::Timeout { .. } => OAuthError::TimedOut,
        ProviderError::Transport(_) => OAuthError::Offline,
        ProviderError::Auth(error) => setup_auth_error(error),
        ProviderError::Upstream { class: ErrorClass::AuthExpired | ErrorClass::AuthRevoked, .. } => OAuthError::Rejected,
        _ => OAuthError::Provider,
    }
}

fn failed_phase(error: OAuthError) -> ui::LoginPhase {
    let reason = match error {
        OAuthError::Cancelled => ui::LoginFailure::Cancelled,
        OAuthError::TimedOut => ui::LoginFailure::TimedOut,
        OAuthError::Declined => ui::LoginFailure::Declined,
        OAuthError::Offline => ui::LoginFailure::Offline,
        OAuthError::Unsupported => ui::LoginFailure::NotAvailable,
        OAuthError::Endpoint(error) => match error.category {
            noli_gateway::auth::TokenErrorCategory::Declined => ui::LoginFailure::Declined,
            noli_gateway::auth::TokenErrorCategory::Expired => ui::LoginFailure::TimedOut,
            noli_gateway::auth::TokenErrorCategory::Transport => ui::LoginFailure::Offline,
            _ => ui::LoginFailure::ProviderError,
        },
        _ => ui::LoginFailure::ProviderError,
    };
    ui::LoginPhase::Failed {
        reason,
        message: error.to_string(),
    }
}

#[cfg(test)]
#[path = "auth_tests.rs"]
pub(super) mod tests;

#[cfg(test)]
#[path = "native_setup_tests.rs"]
mod native_setup_tests;
