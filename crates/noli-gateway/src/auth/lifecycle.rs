//! Account lifecycle with coordinated credential persistence and replication.
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

use super::refresh::{CredentialGeneration, RefreshAccessProvider};
use super::{AccessProvider, CredentialVault, SecretMaterial, SecretRef};
use crate::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
use crate::ids::{AccountId, MachineId};
use crate::policy::AccountRule;
use crate::provider::{Channel, DiscoveredModel, ProviderFamily};
use crate::store::StoreError;

/// Persisted routing settings and catalog projection, shared with #89/#90.
/// Implementations update the existing unified policy, never a second policy.
pub trait AccountSettings: Send + Sync {
    /// Current effective rule (default when no override exists).
    fn rule(&self, account: &AccountId) -> Result<AccountRule, StoreError>;
    /// Persist the rule in the unified policy with concurrency control.
    fn put_rule(&self, account: &AccountId, rule: AccountRule) -> Result<(), StoreError>;
    /// Number of last-good discovered models.
    fn model_count(&self, account: &AccountId) -> Result<u32, StoreError>;
    /// Latest persisted quota observations, including freshness and unknown values.
    fn quota(
        &self,
        account: &AccountId,
        now_ms: i64,
    ) -> Result<Vec<crate::quota::ObservedWindow>, StoreError>;
    /// Latest provider-reported credit balances; omission remains unknown.
    fn credits(
        &self,
        _account: &AccountId,
        _now_ms: i64,
    ) -> Result<Vec<crate::quota::ObservedCredit>, StoreError> {
        Ok(Vec::new())
    }
    /// Claude's latest header-reported unified rate-limit state, if any.
    fn rate_limit(
        &self,
        _account: &AccountId,
        _now_ms: i64,
    ) -> Result<Option<crate::quota::ObservedUnified>, StoreError> {
        Ok(None)
    }
    /// Persist a successful discovery (including a genuinely empty list).
    fn put_models(
        &self,
        account: &AccountId,
        models: Vec<DiscoveredModel>,
    ) -> Result<(), StoreError>;
}

/// Safe lifecycle errors; storage/provider details cannot expose a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AccountError {
    /// Missing or incompatible reconnect target.
    #[error("This account is no longer available.")]
    NotFound,
    /// The supplied account name or rule is invalid.
    #[error("Choose an account name and a positive weight.")]
    Invalid,
    /// Persistence failed; callers may retry.
    #[error("The account could not be saved; please try again.")]
    Storage,
}

/// Metadata changes accepted by accounts.update.
#[derive(Debug, Default)]
pub struct AccountUpdate {
    /// Optional display label.
    pub label: Option<String>,
    /// Machine usage toggle, independent of token health.
    pub enabled: Option<bool>,
    /// Unified account order.
    pub order: Option<u32>,
    /// Unified account weight.
    pub weight: Option<u32>,
    /// Credential replication scope.
    pub sync: Option<SecretSyncScope>,
}

/// Stored accounts and their credentials share refresh's per-account lock.
pub struct AccountManager {
    /// Metadata store.
    pub accounts: Arc<dyn AccountStore>,
    /// Credential vault.
    pub vault: Arc<dyn CredentialVault>,
    /// Unified routing/catalog persistence.
    pub settings: Arc<dyn AccountSettings>,
    /// Token access and renewal.
    pub access: Arc<RefreshAccessProvider>,
    /// Existing native-sync machine identity.
    pub origin: MachineId,
}

impl std::fmt::Debug for AccountManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountManager").finish_non_exhaustive()
    }
}

struct PendingAccount {
    family: ProviderFamily,
    channel: Channel,
    label: String,
    scope: SecretSyncScope,
    material: SecretMaterial,
    reconnect: Option<AccountId>,
}

impl AccountManager {
    /// Changes Vertex's non-secret region without rewriting credential JSON.
    /// The same account lock serializes this with removal, reconnect and access.
    pub async fn set_vertex_location(
        &self,
        id: &AccountId,
        location: crate::provider::VertexLocation,
    ) -> Result<AccountRecord, AccountError> {
        let _guard = self.access.lock_account(id).await;
        let mut record = self.accounts.get(id).ok_or(AccountError::NotFound)?;
        if !matches!(record.channel, Channel::Vertex { .. }) {
            return Err(AccountError::Invalid);
        }
        record.channel = Channel::Vertex { location };
        record.updated_ms = now_ms();
        let store = self.accounts.clone();
        let saved = record.clone();
        tokio::task::spawn_blocking(move || store.upsert(saved))
            .await
            .map_err(|_| AccountError::Storage)?
            .map_err(|_| AccountError::Storage)?;
        self.access.invalidate(id);
        Ok(record)
    }
    /// Adds a validated credential or replaces a reconnect target. The vault is
    /// written before the metadata row, so Ready never points at missing material.
    pub async fn save(
        &self,
        family: ProviderFamily,
        channel: Channel,
        label: String,
        scope: SecretSyncScope,
        material: SecretMaterial,
        reconnect: Option<AccountId>,
    ) -> Result<AccountRecord, AccountError> {
        let id = reconnect.clone().unwrap_or_else(AccountId::generate);
        let _guard = self.access.lock_account(&id).await;
        self.save_locked(
            id,
            PendingAccount {
                family,
                channel,
                label,
                scope,
                material,
                reconnect,
            },
        )
        .await
    }

    /// Saves a subscription login only if cancellation has not won account-lock
    /// admission. Returns its credential generation for fenced discovery.
    /// Once persistence starts it finishes under the lock; `None` means no write.
    /// New accounts use the requested scope; reconnects preserve stored scope.
    pub async fn save_login(
        &self,
        family: ProviderFamily,
        channel: Channel,
        label: String,
        scope: SecretSyncScope,
        material: SecretMaterial,
        reconnect: Option<AccountId>,
        cancel: &CancellationToken,
    ) -> Result<Option<(AccountRecord, CredentialGeneration)>, AccountError> {
        let id = reconnect.clone().unwrap_or_else(AccountId::generate);
        let _guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(None),
            guard = self.access.lock_account(&id) => guard,
        };
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let record = self
            .save_locked(
                id,
                PendingAccount {
                    family,
                    channel,
                    label,
                    scope,
                    material,
                    reconnect,
                },
            )
            .await?;
        let generation = self.access.generation(&record.id);
        Ok(Some((record, generation)))
    }

    async fn save_locked(
        &self,
        id: AccountId,
        pending: PendingAccount,
    ) -> Result<AccountRecord, AccountError> {
        let PendingAccount {
            family,
            channel,
            label,
            scope,
            material,
            reconnect,
        } = pending;
        if !valid_label(&label) {
            return Err(AccountError::Invalid);
        }
        let old = self.accounts.get(&id);
        if reconnect.is_some()
            && old
                .as_ref()
                .is_none_or(|r| r.family != family || r.channel != channel)
        {
            return Err(AccountError::NotFound);
        }
        let now = now_ms();
        let record = AccountRecord {
            id: id.clone(),
            family,
            channel,
            label,
            plan: match &material {
                SecretMaterial::OAuth(tokens) => tokens
                    .extra
                    .get("plan")
                    .filter(|plan| plan.len() <= 128 && !plan.chars().any(char::is_control))
                    .cloned(),
                _ => None,
            }
            .or_else(|| old.as_ref().and_then(|r| r.plan.clone())),
            secret: SecretRef::for_account(&id),
            state: AccountState::Ready,
            origin: old
                .as_ref()
                .map_or_else(|| self.origin.clone(), |r| r.origin.clone()),
            sync: old.as_ref().map_or(scope, |r| r.sync),
            created_ms: old.as_ref().map_or(now, |r| r.created_ms),
            updated_ms: now,
        };
        self.persist(record, material, old.is_none()).await
    }

    async fn persist(
        &self,
        mut record: AccountRecord,
        material: SecretMaterial,
        is_new: bool,
    ) -> Result<AccountRecord, AccountError> {
        if let SecretMaterial::OAuth(tokens) = &material {
            enforce_scope_admission(&mut record, &tokens.scopes);
        }
        validate_material(&record, &material)?;
        let oauth_email = match &material {
            SecretMaterial::OAuth(tokens) => Some(tokens.extra.get("email").cloned()),
            _ => None,
        };
        self.vault
            .put(&record.secret, &material)
            .await
            .map_err(|_| AccountError::Storage)?;
        let store = self.accounts.clone();
        let row = record.clone();
        let result = tokio::task::spawn_blocking(move || match oauth_email {
            Some(email) => store.upsert_with_identity(row, email),
            None => store.upsert(row),
        }).await;
        if !matches!(result, Ok(Ok(()))) {
            // Never discard newly rotated tokens on reconnect. For a new row,
            // cleanup is safe; retries cannot accidentally use an orphan secret.
            if is_new {
                let _ = self.vault.delete(&record.secret).await;
            }
            return Err(AccountError::Storage);
        }
        self.access.replaced_with(&record.id, &material);
        self.access
            .saved(&record.id, &material)
            .await
            .map_err(|_| AccountError::Storage)?;
        Ok(record)
    }


    /// Updates metadata and unified account routing controls. Token health is
    /// never reset merely because the user re-enables the account.
    pub async fn update(
        &self,
        id: &AccountId,
        update: AccountUpdate,
    ) -> Result<AccountRecord, AccountError> {
        let _guard = self.access.lock_account(id).await;
        let mut record = self.accounts.get(id).ok_or(AccountError::NotFound)?;
        let old_scope = record.sync;
        if let Some(label) = update.label {
            if !valid_label(&label) {
                return Err(AccountError::Invalid);
            }
            record.label = label;
        }
        if update.weight == Some(0) {
            return Err(AccountError::Invalid);
        }
        if let Some(scope) = update.sync {
            record.sync = scope;
            if old_scope == SecretSyncScope::Fleet && scope == SecretSyncScope::ThisMachine {
                self.access
                    .withdraw(id, true)
                    .await
                    .map_err(|_| AccountError::Storage)?;
            }
        }
        let settings = self.settings.clone();
        let store = self.accounts.clone();
        let saved = record.clone();
        let account = id.clone();
        let record = tokio::task::spawn_blocking(move || {
            let mut rule = settings.rule(&account)?;
            if let Some(enabled) = update.enabled {
                rule.enabled = enabled;
            }
            if let Some(order) = update.order {
                rule.order = order;
            }
            if let Some(weight) = update.weight {
                rule.weight = weight;
            }
            settings.put_rule(&account, rule)?;
            let mut row = saved;
            row.updated_ms = now_ms();
            store.upsert(row.clone())?;
            Ok::<_, StoreError>(row)
        })
        .await
        .map_err(|_| AccountError::Storage)?
        .map_err(|_| AccountError::Storage)?;
        if old_scope == SecretSyncScope::ThisMachine && record.sync == SecretSyncScope::Fleet {
            let material = self
                .vault
                .get(&record.secret)
                .await
                .map_err(|_| AccountError::Storage)?
                .ok_or(AccountError::Storage)?;
            self.access
                .saved(id, &material)
                .await
                .map_err(|_| AccountError::Storage)?;
        }
        Ok(record)
    }

    /// Local removal disables usage here while keeping synced identity intact;
    /// everywhere removal durably withdraws replicas before erasing the vault.
    pub async fn remove(&self, id: &AccountId, everywhere: bool) -> Result<(), AccountError> {
        let _guard = self.access.lock_account(id).await;
        let Some(record) = self.accounts.get(id) else {
            return Ok(());
        };
        if !everywhere && record.sync == SecretSyncScope::Fleet {
            let settings = self.settings.clone();
            let id = id.clone();
            return tokio::task::spawn_blocking(move || {
                let mut rule = settings.rule(&id)?;
                rule.enabled = false;
                settings.put_rule(&id, rule)
            })
            .await
            .map_err(|_| AccountError::Storage)?
            .map_err(|_| AccountError::Storage);
        }
        if everywhere {
            self.access
                .withdraw(id, false)
                .await
                .map_err(|_| AccountError::Storage)?;
        }
        // First remove the secret. A crash leaves a visible, recoverable missing-
        // credential account, never an untracked credential in the vault.
        self.vault
            .delete(&record.secret)
            .await
            .map_err(|_| AccountError::Storage)?;
        self.access.invalidate(id);
        // The credential is gone: stop control-plane work before the row cascade.
        self.access.removed(id);
        let store = self.accounts.clone();
        let id = id.clone();
        tokio::task::spawn_blocking(move || store.remove(&id))
            .await
            .map_err(|_| AccountError::Storage)?
            .map_err(|_| AccountError::Storage)
    }
}


/// Unknown legacy grants remain usable; explicit absence is a non-serving
/// capability state, not an expired credential or permission to delete tokens.
pub(crate) fn missing_inference_scope(record: &AccountRecord, scopes: &super::GrantedScopes) -> bool {
    record.family == ProviderFamily::Anthropic && matches!(record.channel, Channel::Subscription)
        && scopes.contains("user:inference") == Some(false)
}

pub(crate) fn enforce_scope_admission(record: &mut AccountRecord, scopes: &super::GrantedScopes) -> bool {
    if record.state == AccountState::Ready && missing_inference_scope(record, scopes) {
        record.state = AccountState::Error { code: "oauth_inference_scope_missing".into() };
        return true;
    }
    false
}

/// Shared by local persistence and decrypted fleet-envelope admission.
pub(crate) fn validate_material(
    record: &AccountRecord,
    material: &SecretMaterial,
) -> Result<(), AccountError> {
    let supported = match record.channel {
        Channel::Subscription => super::native::supported(record.family, &record.channel),
        Channel::ApiKey { .. } => matches!(record.family, ProviderFamily::Anthropic | ProviderFamily::OpenAi
            | ProviderFamily::Gemini | ProviderFamily::Xai | ProviderFamily::Kimi | ProviderFamily::OpenCode),
        Channel::Vertex { .. } => record.family == ProviderFamily::Gemini,
        Channel::Custom { .. } => record.family == ProviderFamily::OpenAiCompatible,
        Channel::GeminiCli | Channel::Antigravity => false,
    };
    if !supported { return Err(AccountError::Invalid); }
    if matches!(material, SecretMaterial::NoKey)
        && (record.family != ProviderFamily::OpenAiCompatible
            || !matches!(record.channel, Channel::Custom { .. }))
        || matches!(material, SecretMaterial::ApiKey(key) if key.is_empty())
        || record.state == AccountState::Ready && matches!(material, SecretMaterial::OAuth(tokens) if missing_inference_scope(record, &tokens.scopes))
    {
        return Err(AccountError::Invalid);
    }
    Ok(())
}

fn valid_label(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 256 && !label.chars().any(char::is_control)
}

/// Unix milliseconds used by auth persistence and presentation.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}
