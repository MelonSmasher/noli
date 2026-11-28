//! Host bridge: native membership guards, encrypted outbox and fenced SecretStore.
use super::{replica::ReplicaService, vault::SecretStoreVault};
use crate::runtime::{Failure, Result};
use crate::forge_accounts::{ForgeAccounts, ForgeSecret, ForgeSecretSync, ForgeSyncPayload};
use noli_ui_api::{ForgeAccountId, ForgeAccountState, ForgeCredentialScope, NativeForgeAccount};
use zeroize::Zeroizing;
use async_trait::async_trait;
use noli_gateway::accounts::{AccountRecord, AccountState, SecretSyncScope};
use noli_gateway::auth::lifecycle::{AccountManager, now_ms};
use noli_gateway::auth::{AuthError, CredentialVault, OAuthTokenSet, RefreshGate, SecretMaterial};
use noli_gateway::ids::AccountId;
use noli_gateway::replica::{Authority, Domain, Operation, ReplicaError, domains, journal};
use noli_gateway::secrets_sync::{
    self as sync, SecretOp,
    lease::{Lease, LeaseBook},
    seal::{self, MachineKey, SecretEnvelope, Version},
};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

#[derive(Default)]
struct State {
    leases: LeaseBook,
    recipients: BTreeMap<String, [u8; 32]>,
    admission: InferenceAdmission,
    revocations: BTreeSet<AccountId>,
    rejected: BTreeSet<AccountId>,
    seen: BTreeMap<AccountId, (Version, String)>,
    withdrawn: BTreeMap<AccountId, sync::Withdrawal>,
    // Per-account writer order survives fence clearing on reauthorization, so
    // delayed receipt continuations cannot revoke a newer credential generation.
    withdrawal_revisions: BTreeMap<AccountId, u64>,
    // In-memory change detection only; hashes never enter the database/journal.
    material: BTreeMap<AccountId, [u8; 32]>,
    // A restart deliberately retries revoked rows; within a run, completed work is idle.
    cleaned_forge: BTreeSet<ForgeAccountId>,
    // Token expiry per durable refresh lease, from the last pass and takeover
    // checks (i64::MAX when the account has no takeover-eligible token). Idle
    // ticks probe these in memory and sleep until a takeover can be due.
    lease_expiry: BTreeMap<String, i64>,
    // Fleet forge credential renewal, learned from each pass's payload read: when
    // this machine renews a grant whose refresh lease it holds, or asks the holder
    // to renew one it does not. Idle ticks probe it in memory and wake only when a
    // renewal, a request or its retry is due.
    forge_renewal: BTreeMap<ForgeAccountId, ForgeRenewal>,
    // Lease epochs this machine handed to a peer that can reach the forge. Loaded
    // from the durable record by each pass; it never renews such an epoch again.
    released: BTreeMap<AccountId, sync::LeaseRelease>,
}

/// Cached membership, not reachability. A remote credential remains shared only
/// while this machine and another recipient of its generation are authorized.
#[derive(Default, PartialEq, Eq)]
struct InferenceAdmission {
    revision: u64,
    local: bool,
    shared: BTreeSet<AccountId>,
}
impl InferenceAdmission {
    fn new(recipients: &BTreeMap<String, [u8; 32]>, local: &str) -> Self {
        Self { revision: 0, local: recipients.contains_key(local), shared: BTreeSet::new() }
    }
    fn observe(&mut self, head: &SecretEnvelope, recipients: &BTreeMap<String, [u8; 32]>, local: &str) {
        if self.local && head.recipients.iter().any(|recipient| recipient.instance_id == local)
            && head.recipients.iter().any(|recipient| recipient.instance_id != local && recipients.contains_key(&recipient.instance_id))
        {
            self.shared.insert(AccountId::new(&head.account_id));
        }
    }
    fn allows(&self, record: &AccountRecord, local: &str) -> bool {
        self.local && (record.origin.as_str() == local || self.shared.contains(&record.id))
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ForgeRenewal {
    /// When to act: the renewal point when this machine holds the lease, a grace
    /// period later when it asks the holder.
    renew_at: i64,
    /// No attempt before this; set when one starts, cleared by a new credential.
    retry_ms: i64,
    attempts: u32,
    /// Another machine holds the lease: ask it to renew or hand the right over.
    ask: bool,
}
impl ForgeRenewal {
    fn due_ms(&self) -> i64 { self.renew_at.max(self.retry_ms) }
}
/// How the holder of a fleet forge refresh lease answers a peer asking it to
/// renew: it renews itself while it can reach the forge, otherwise it releases the
/// renewal right to the asking machine, which claims the next lease epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ForgeRenewalDecision {
    /// The holder is renewing; the replacement arrives through credential sync.
    Renewing,
    /// The holder cannot reach the forge and will never renew this epoch: the
    /// asking machine claims the next epoch and renews.
    Released,
    /// The asked epoch is no longer this machine's lease.
    Stale,
}
/// A machine without the lease asks its holder this long after the credential's
/// renewal point passed without a replacement (clock skew stays inside it).
const RENEWAL_REQUEST_GRACE_MS: i64 = 5 * 60 * 1000;
/// A release the receiving machine never claimed lapses after the lease TTL.
const RELEASE_TTL_MS: i64 = sync::lease::TTL_MS;
pub(super) struct SecretSync {
    replica: Weak<ReplicaService>,
    accounts: Weak<AccountManager>,
    // Withdrawal admission only. Recipient readiness belongs to the current
    // writer job's group, never to this group-independent flag.
    active: AtomicBool,
    // Work a failed pass or hook left for the next maintenance tick.
    pub(super) retry: AtomicBool,
    startup_fences_loaded: AtomicBool,
    forge: OnceLock<Weak<ForgeAccounts>>,
    vault: Arc<SecretStoreVault>,
    key: OnceLock<Arc<MachineKey>>,
    local: String,
    state: Mutex<State>,
    admission_revision: AtomicU64,
    // Serialize snapshot publication with synchronous, in-memory cancellation.
    // A newer authorization cannot open before an older hard-stop is delivered.
    admission_publication: Mutex<()>,
    turn: tokio::sync::Mutex<()>,
    started: tokio::time::Instant,
    #[cfg(test)]
    key_publication_hold: Mutex<Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>>,
    #[cfg(test)]
    withdrawal_publication_hold: Mutex<Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>>,
    #[cfg(test)]
    admission_published: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    #[cfg(test)]
    forge_renewal_paused: AtomicBool,
}
impl std::fmt::Debug for SecretSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretSync").finish_non_exhaustive()
    }
}
fn unavailable() -> Failure {
    Failure::unavailable("gateway.credential_sync_unavailable")
}
fn auth_error(_: Failure) -> AuthError {
    AuthError::Refresh("Credential synchronization is unavailable.".into())
}
fn storage(_: impl std::fmt::Display) -> ReplicaError {
    ReplicaError::Invalid
}
fn native_id(id: &AccountId) -> Option<ForgeAccountId> {
    id.as_str().strip_prefix("forge:").filter(|id| !id.is_empty()).map(|id| ForgeAccountId(id.into()))
}

fn verify(
    db: &Connection,
    membership: &Authority,
    op: &Operation,
) -> noli_gateway::replica::Result<()> {
    if op.group != membership.group || op.domain != Domain::Secrets {
        return Err(ReplicaError::Unauthorized);
    }
    let key = if op.id.author == membership.local_author {
        membership.local_key
    } else {
        let member = membership.author(&op.id.author)?;
        domains::require_grant(db, &member.transport, Domain::Secrets)?;
        // Receipt is not continuing authority to unseal. A live fleet-signed
        // revocation veto excludes the author even if this node's native/domain
        // grant remains live (for example, when a third member revoked it).
        if sync::revocations(db, membership, false)?
            .iter()
            .any(|(author, _)| author == &op.id.author)
        {
            return Err(ReplicaError::Unauthorized);
        }
        member.key
    };
    op.verify(&key)
}
fn append(
    db: &mut Connection,
    membership: &Authority,
    signer: &ed25519_dalek::SigningKey,
    value: SecretOp,
) -> noli_gateway::replica::Result<()> {
    let op = journal::append(
        db,
        membership,
        signer,
        Domain::Secrets,
        value.key(),
        serde_json::to_value(value)?,
        now_ms(),
    )?;
    journal::apply_with(db, membership, &op.id, sync::apply)?;
    Ok(())
}
/// Publish the local key and resolve authorized recipients under the same
/// membership fence as the envelope write. A prior maintenance pass may have
/// initialized another group. Repeated calls do not append unchanged keys.
fn ready_recipients(
    db: &mut Connection,
    membership: &Authority,
    signer: &ed25519_dalek::SigningKey,
    public: [u8; 32],
) -> noli_gateway::replica::Result<BTreeMap<String, [u8; 32]>> {
    let published: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM secret_sync_keys WHERE group_id=?1 AND author=?2 AND public_key=?3)",
        params![membership.group, membership.local_author, public.as_slice()],
        |row| row.get(0),
    )?;
    // A journal taking its own history back from the fleet signs nothing yet
    // (`journal::signing_paused`). Its key is published, or found in that
    // history, on a later pass; this one still applies and admits.
    if !published && !noli_gateway::replica::journal::signing_paused(db, membership)? {
        append(db, membership, signer, SecretOp::Key {
            instance_id: membership.local_author.clone(),
            public_key: public,
        })?;
    }
    // Eligibility can change even when the published key has not.
    sync::recipients(db, membership)
}
fn fingerprint(record: &AccountRecord, material: &SecretMaterial) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut field = |bytes: &[u8]| {
        hash.update(bytes.len().to_le_bytes());
        hash.update(bytes);
    };
    match material {
        SecretMaterial::NoKey => field(b"no_key"),
        SecretMaterial::ApiKey(value) => {
            field(b"key");
            field(value.as_bytes());
        }
        SecretMaterial::ServiceAccount(value) => {
            field(b"service");
            field(value.as_bytes());
        }
        SecretMaterial::OAuth(tokens) => {
            field(b"oauth");
            field(tokens.access.as_bytes());
            field(tokens.refresh.as_ref().map_or(&[], |s| s.as_bytes()));
            field(&tokens.expires_ms.to_le_bytes());
            field(tokens.id_token.as_ref().map_or(&[], |s| s.as_bytes()));
            for (key, value) in &tokens.extra {
                field(key.as_bytes());
                field(value.as_bytes());
            }
        }
    }
    // Serialize metadata directly into the digest without a plaintext buffer.
    struct MetadataHash<'a>(&'a mut Sha256);
    impl std::io::Write for MetadataHash<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(MetadataHash(&mut hash), record).map_err(|_| unavailable())?;
    Ok(hash.finalize().into())
}
impl SecretSync {
    pub(super) fn new(
        replica: Weak<ReplicaService>,
        accounts: Arc<AccountManager>,
        vault: Arc<SecretStoreVault>,
    ) -> Self {
        let private = accounts.accounts.list().into_iter()
            .filter(|record| record.sync == SecretSyncScope::ThisMachine)
            .map(|record| record.id.to_string())
            .collect();
        let (withdrawn, startup_fences_loaded) = match replica.upgrade()
            .map(|replica| replica.startup_secret_withdrawals(private))
        {
            Some(Ok(withdrawals)) => (
                withdrawals.into_iter()
                    .map(|withdrawal| (AccountId::new(&withdrawal.account_id), withdrawal))
                    .collect(),
                true,
            ),
            _ => (BTreeMap::new(), false),
        };
        Self {
            replica,
            accounts: Arc::downgrade(&accounts),
            vault,
            key: OnceLock::new(),
            local: accounts.origin.to_string(),
            state: Mutex::new(State { withdrawn, ..State::default() }),
            admission_revision: AtomicU64::new(0),
            admission_publication: Mutex::new(()),
            turn: tokio::sync::Mutex::new(()),
            active: AtomicBool::new(false),
            retry: AtomicBool::new(true),
            startup_fences_loaded: AtomicBool::new(startup_fences_loaded),
            forge: OnceLock::new(),
            started: tokio::time::Instant::now(),
            #[cfg(test)]
            key_publication_hold: Mutex::new(None),
            #[cfg(test)]
            withdrawal_publication_hold: Mutex::new(None),
            #[cfg(test)]
            admission_published: Mutex::new(None),
            #[cfg(test)]
            forge_renewal_paused: AtomicBool::new(false),
        }
    }
    pub(super) fn attach_forge(self: &Arc<Self>, forge: &Arc<ForgeAccounts>) -> Result<()> {
        self.forge.set(Arc::downgrade(forge)).map_err(|_| unavailable())?;
        self.active.store(false, Ordering::Release);
        self.startup_fences_loaded.store(false, Ordering::Release);
        forge.attach_sync(self.clone()).map_err(|_| unavailable())?;
        let mut private: BTreeSet<_> = self.accounts()?.accounts.list().into_iter()
            .filter(|account| account.sync == SecretSyncScope::ThisMachine).map(|account| account.id.to_string()).collect();
        private.extend(forge.sync_accounts().map_err(|_| unavailable())?.into_iter()
            .filter(|account| account.scope == ForgeCredentialScope::ThisMachine).map(|account| seal::forge_account_id(&account.id.0)));
        let withdrawals = self.replica()?.startup_secret_withdrawals(private).map_err(|_| unavailable())?;
        self.state.lock().withdrawn.extend(withdrawals.into_iter().map(|withdrawal| (AccountId::new(&withdrawal.account_id), withdrawal)));
        self.startup_fences_loaded.store(true, Ordering::Release);
        Ok(())
    }
    fn forge(&self) -> Result<Arc<ForgeAccounts>> {
        self.forge.get().and_then(Weak::upgrade).ok_or_else(unavailable)
    }
    fn replica(&self) -> Result<Arc<ReplicaService>> {
        self.replica.upgrade().ok_or_else(unavailable)
    }
    fn accounts(&self) -> Result<Arc<AccountManager>> {
        self.accounts.upgrade().ok_or_else(unavailable)
    }
    async fn initialize(&self) -> Result<Arc<MachineKey>> {
        if let Some(key) = self.key.get() {
            return Ok(key.clone());
        }
        let vault = self.vault.clone();
        let key = Arc::new(
            tokio::task::spawn_blocking(move || vault.machine_key())
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?,
        );
        let _ = self.key.set(key.clone());
        Ok(self.key.get().cloned().unwrap_or(key))
    }
    #[cfg(test)]
    pub(super) async fn hold_maintenance_for_test(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.turn.lock().await
    }
    #[cfg(test)]
    pub(super) fn pause_after_key_publication_for_test(&self) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        let (published, waiting) = tokio::sync::oneshot::channel();
        let (resume, hold) = tokio::sync::oneshot::channel();
        *self.key_publication_hold.lock() = Some((published, hold));
        (waiting, resume)
    }
    #[cfg(test)]
    pub(super) fn pause_after_withdrawal_snapshot_for_test(&self) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        let (published, waiting) = tokio::sync::oneshot::channel();
        let (resume, hold) = tokio::sync::oneshot::channel();
        *self.withdrawal_publication_hold.lock() = Some((published, hold));
        (waiting, resume)
    }
    #[cfg(test)]
    pub(super) fn admission_publication_for_test(&self) -> tokio::sync::oneshot::Receiver<()> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        *self.admission_published.lock() = Some(sender);
        receiver
    }
    #[cfg(test)]
    pub(super) async fn publish_for_test(&self, record: AccountRecord, material: SecretMaterial) -> Result<()> {
        self.publish(record, material, None, None).await
    }
    #[cfg(test)]
    pub(super) async fn takeover_for_test(&self, account: &AccountId, expires_ms: i64) -> Result<()> {
        self.takeover(account, expires_ms).await
    }
    /// While set, maintenance neither renews nor asks the lease holder: only
    /// requests do, for tests of request-time renewal. Schedules are kept.
    #[cfg(test)]
    pub(super) fn set_forge_renewal_paused_for_test(&self, paused: bool) {
        self.forge_renewal_paused.store(paused, Ordering::Release);
    }
    fn forge_renewal_paused(&self) -> bool {
        #[cfg(test)]
        return self.forge_renewal_paused.load(Ordering::Acquire);
        #[cfg(not(test))]
        false
    }
    /// A remote refresh lease whose holder has been unreachable past the lease
    /// TTL, with the given token expiry.
    #[cfg(test)]
    pub(super) fn lapsed_remote_lease_for_test(&self, account: &str, holder: &str, expires_ms: i64) {
        let mut state = self.state.lock();
        assert!(state.leases.observe(Lease { account_id: account.into(), holder: holder.into(), epoch: 1, granted_ms: now_ms(), ttl_ms: sync::lease::TTL_MS }).is_ok());
        state.leases.unreachable(holder, self.elapsed_ms() - sync::lease::TTL_MS - 1);
        state.lease_expiry.insert(account.into(), expires_ms);
    }
    /// Whether an idle maintenance tick has work (Rule 6): a retry left by a
    /// failed pass or hook, admission not yet open, a pending revocation, a
    /// refresh lease whose holder has been unreachable long enough to take over,
    /// a fleet forge credential whose renewal (or request to its holder) is due,
    /// or a lease release that lapsed unclaimed: the only time-based secret work.
    /// Every other input (replication, membership, local saves, refreshes and
    /// withdrawals) runs a pass through its own change signal. In-memory only:
    /// no vault, writer or reader I/O.
    pub(super) fn idle_due(&self) -> bool {
        if self.retry.load(Ordering::Acquire) || !self.active.load(Ordering::Acquire) {
            return true;
        }
        let state = self.state.lock();
        if !state.revocations.is_empty() {
            return true;
        }
        let (now, elapsed) = (now_ms(), self.elapsed_ms());
        state.forge_renewal.values().any(|renewal| now >= renewal.due_ms())
            || state.released.values().any(|release| now.saturating_sub(release.released_ms) > RELEASE_TTL_MS)
            || state.lease_expiry.iter().any(|(account, expires_ms)| {
                state.leases.takeover(account, &self.local, *expires_ms, now, elapsed).is_some()
            })
    }
    /// Records a failed entry point so the next idle tick retries its work.
    fn retry_on_error<T, E>(&self, result: std::result::Result<T, E>) -> std::result::Result<T, E> {
        if result.is_err() {
            self.retry.store(true, Ordering::Release);
        }
        result
    }
    pub(super) async fn tick(&self) -> Result<()> {
        let _turn = self.turn.lock().await;
        // Failures during this pass, including concurrent hooks, re-arm it.
        self.retry.store(false, Ordering::Release);
        let result = self.pass().await;
        self.retry_on_error(result)
    }
    async fn pass(&self) -> Result<()> {
        let cleanup = self.cleanup_revoked_forge().await;
        let key = self.initialize().await?;
        let public = key.public();
        let owner = self.replica()?.secrets.get().cloned().ok_or_else(unavailable)?;
        let (recipients, leases, pending, revocations, notices, withdrawals, rejected, releases, admission, deferred) = self
            .replica()?
            .transaction(move |db, membership, signer| {
                sync::apply_pending(db, membership)?;
                let deferred = noli_gateway::replica::journal::signing_paused(db, membership)?;
                let recipients = ready_recipients(db, membership, signer, public)?;
                let mut query =
                    db.prepare("SELECT account_id FROM secret_sync_heads WHERE group_id=?1")?;
                let pending = query
                    .query_map([&membership.group], |row| row.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let mut revocations = BTreeSet::new();
                let mut rejected = BTreeSet::new();
                let mut admission = InferenceAdmission::new(&recipients, &membership.local_author);
                for account in &pending {
                    let Some(head) = sync::head(db, &membership.group, account)? else { continue; };
                    if !account.starts_with("forge:") { admission.observe(&head, &recipients, &membership.local_author); }
                    if (head.author == membership.local_author || account.starts_with("forge:"))
                        && head.recipients.iter().any(|recipient| !recipients.contains_key(&recipient.instance_id)) {
                        revocations.insert(AccountId::new(account));
                    }
                    if account.starts_with("forge:") && failed_status(db, membership, &head)? { rejected.insert(AccountId::new(account)); }
                }
                let leases = sync::leases(db, &membership.group)?;
                // A release stands while this machine still holds that epoch and the
                // receiver may still claim the next one. A newer lease ends it, and
                // so does a receiver that never claimed within the lease TTL.
                let mut releases = BTreeMap::new();
                let now = now_ms();
                for release in sync::lease_releases(db, &membership.group)? {
                    let held = leases.iter().any(|lease| lease.account_id == release.account_id
                        && lease.holder == membership.local_author && lease.epoch == release.epoch);
                    if held && now.saturating_sub(release.released_ms) <= RELEASE_TTL_MS {
                        releases.insert(AccountId::new(&release.account_id), release);
                    } else {
                        sync::clear_lease_release(db, &membership.group, &release.account_id)?;
                    }
                }
                admission.revision = owner.admission_revision.fetch_add(1, Ordering::Relaxed) + 1;
                Ok((
                    recipients,
                    leases,
                    pending,
                    revocations,
                    sync::revocations(db, membership, true)?,
                    sync::withdrawals(db, &membership.group)?,
                    rejected,
                    releases,
                    admission,
                    deferred,
                ))
            })
            .await?;
        if deferred {
            // Signing waits for this journal's own history: retry on an idle tick.
            self.retry.store(true, Ordering::Release);
        }
        #[cfg(test)]
        {
            let hold = self.key_publication_hold.lock().take();
            if let Some((published, resume)) = hold {
                let _ = published.send(());
                resume.await.map_err(|_| unavailable())?;
            }
        }
        self.observe_forge_fences(rejected, revocations.iter().filter(|id| native_id(id).is_some()).cloned().collect());
        self.observe_withdrawals(&withdrawals).await?;
        self.observe_inference_admission(admission);
        #[cfg(test)]
        if let Some(published) = self.admission_published.lock().take() { let _ = published.send(()); }
        let (revoked, changed) = {
            let mut state = self.state.lock();
            // Takeover checks below record each eligible token's real expiry.
            state.lease_expiry = leases.iter().map(|lease| (lease.account_id.clone(), i64::MAX)).collect();
            for lease in leases {
                if lease.holder != self.local && !recipients.contains_key(&lease.holder) {
                    state.leases.unreachable(&lease.holder, self.elapsed_ms());
                }
                state.leases.observe(lease).map_err(|_| unavailable())?;
            }
            state.revocations.extend(revocations);
            state.released = releases;
            let revoked = state
                .recipients
                .keys()
                .any(|id| !recipients.contains_key(id));
            let changed = state.recipients != recipients;
            state.recipients = recipients;
            (revoked, changed)
        };
        let accounts = self.accounts()?;
        // Admission is ready only after durable withdrawal fences are restored.
        // Failed recovery must never expose credentials left in the vault by a
        // crash between authenticated receipt and asynchronous cleanup.
        if !self.active.swap(true, Ordering::AcqRel) {
            // Fleet credentials refused before admission (for example, startup
            // model discovery) are usable now; consumers retry without polling.
            accounts.access.credentials_changed();
        }
        for withdrawal in withdrawals.into_iter().filter(|w| !w.installed) {
            let id = AccountId::new(&withdrawal.account_id);
            let id_forge = native_id(&id);
            let _account = if let Some(id) = &id_forge { self.forge()?.sync_lock(id).await } else { accounts.access.lock_account(&id).await };
            if self.install_withdrawal(withdrawal).await.is_err() {
                self.retry.store(true, Ordering::Release);
                tracing::warn!(
                    "Credential withdrawal cleanup failed; retrying on the next sync tick"
                );
            }
        }
        for id in pending {
            let id = AccountId::new(id);
            let guard = if let Some(native) = native_id(&id) { self.forge()?.sync_lock(&native).await } else { accounts.access.lock_account(&id).await };
            let owner = self
                .replica()?
                .secrets
                .get()
                .cloned()
                .ok_or_else(unavailable)?;
            let key = key.clone();
            let result = tokio::spawn(async move {
                let _guard = guard;
                owner.install(&id, key).await
            })
            .await;
            if !matches!(result, Ok(Ok(()))) {
                self.retry.store(true, Ordering::Release);
                tracing::warn!(
                    "Credential envelope installation failed; retrying on the next sync tick"
                );
            }
        }
        for record in accounts
            .accounts
            .list()
            .into_iter()
            .filter(|row| row.sync == SecretSyncScope::Fleet)
        {
            // A retained vault entry or lease cannot restore lost membership.
            if !RefreshGate::may_access(self, &record.id) { continue; }
            let needs_revoke = revoked
                || !notices.is_empty()
                || self.state.lock().revocations.contains(&record.id);
            if needs_revoke && !self.may_refresh(&record.id) {
                let _account = accounts.access.lock_account(&record.id).await;
                if let Some(SecretMaterial::OAuth(tokens)) = self
                    .vault
                    .get(&record.secret)
                    .await
                    .map_err(|_| unavailable())?
                {
                    self.takeover(&record.id, tokens.expires_ms).await?;
                }
            }
            if needs_revoke {
                match accounts.access.revoked_peer(&record.id).await {
                    Ok(()) => {
                        self.state.lock().revocations.remove(&record.id);
                    }
                    Err(noli_gateway::auth::AuthError::AwaitingRefresh(_)) => {
                        let mut state = self.state.lock();
                        if state
                            .leases
                            .get(record.id.as_str())
                            .is_some_and(|lease| !state.recipients.contains_key(&lease.holder))
                        {
                            state.revocations.insert(record.id.clone());
                        }
                    }
                    Err(_) => {
                        self.state.lock().revocations.insert(record.id.clone());
                        continue;
                    }
                }
            }
            let _account = accounts.access.lock_account(&record.id).await;
            let Some(record) = accounts.accounts.get(&record.id) else {
                continue;
            };
            if matches!(record.state, AccountState::NeedsSignIn { .. }) {
                continue;
            }
            let Some(material) = self
                .vault
                .get(&record.secret)
                .await
                .map_err(|_| unavailable())?
            else {
                continue;
            };
            if record.sync == SecretSyncScope::Fleet
                && self
                    .state
                    .lock()
                    .withdrawn
                    .get(&record.id)
                    .is_some_and(|withdrawal| {
                        withdrawal.retain_local && withdrawal.operation.author == self.local
                    })
            {
                // The explicit Fleet row may have committed just before a crash
                // or publication failure. Resume its new-epoch publication.
                self.save_replacement(&record.id, &material)
                    .await
                    .map_err(|_| unavailable())?;
                continue;
            }
            if let SecretMaterial::OAuth(tokens) = &material {
                self.takeover(&record.id, tokens.expires_ms).await?;
            }
            if !self.may_refresh(&record.id) {
                continue;
            }
            let hash = fingerprint(&record, &material)?;
            if changed || self.state.lock().material.get(&record.id) != Some(&hash) {
                self.publish(record, material, None, None).await?;
            }
        }
        self.tick_forge(changed).await?;
        if self.state.lock().revocations.is_empty() && !notices.is_empty() {
            self.replica()?.transaction(move |db, membership, _| {
                for (_, id) in notices {
                    db.execute("UPDATE secret_sync_grants SET handled=1 WHERE group_id=?1 AND author=?2 AND seq=?3", params![membership.group, id.author, sync::sql_number(id.seq)?])?;
                }
                Ok(())
            }).await?;
        }
        cleanup
    }
    async fn observe_withdrawals(&self, withdrawals: &[sync::Withdrawal]) -> Result<()> {
        let ids: Vec<_> = withdrawals.iter().map(|w| w.account_id.clone()).collect();
        let mut private: BTreeSet<_> = self.accounts()?.accounts.list().into_iter()
            .filter(|row| row.sync == SecretSyncScope::ThisMachine).map(|row| row.id.to_string()).collect();
        if let Ok(forge) = self.forge() {
            private.extend(forge.sync_accounts().map_err(|_| unavailable())?.into_iter()
                .filter(|row| row.scope == ForgeCredentialScope::ThisMachine).map(|row| seal::forge_account_id(&row.id.0)));
        }
        let owner = self.replica()?.secrets.get().cloned().ok_or_else(unavailable)?;
        let (revision, current) = self
            .replica()?
            .transaction(move |db, membership, _| {
                let current = ids.into_iter()
                    .map(|id| {
                        let withdrawal = sync::withdrawal(db, &membership.group, &id)?;
                        let mut active = sync::head(db, &membership.group, &id)?.is_none();
                        if private.contains(&id) && let Some(withdrawal) = withdrawal.as_ref()
                            && withdrawal.operation.author != membership.local_author {
                            let generation = sync::withdrawn_generation(db, withdrawal)?;
                            active &= db.query_row("SELECT EXISTS(SELECT 1 FROM secret_sync_installed WHERE group_id=?1 AND account_id=?2 AND author=?3 AND seq=?4)", params![membership.group, id, generation.author, sync::sql_number(generation.seq)?], |row| row.get::<_, bool>(0))?;
                        }
                        Ok((withdrawal, active))
                    })
                    .collect::<noli_gateway::replica::Result<Vec<_>>>()?;
                Ok((owner.admission_revision.fetch_add(1, Ordering::Relaxed) + 1, current))
            })
            .await?;
        #[cfg(test)]
        {
            let hold = self.withdrawal_publication_hold.lock().take();
            if let Some((snapshotted, resume)) = hold {
                let _ = snapshotted.send(());
                resume.await.map_err(|_| unavailable())?;
            }
        }
        self.publish_withdrawals(revision, current);
        Ok(())
    }

    fn publish_withdrawals(&self, revision: u64, current: impl IntoIterator<Item = (Option<sync::Withdrawal>, bool)>) {
        let _publication = self.admission_publication.lock();
        let changed = {
            let mut state = self.state.lock();
            let mut changed = Vec::new();
            for (withdrawal, active) in current {
                let Some(withdrawal) = withdrawal else { continue; };
                let id = AccountId::new(&withdrawal.account_id);
                if state.withdrawal_revisions.get(&id).is_some_and(|old| *old >= revision) { continue; }
                state.withdrawal_revisions.insert(id.clone(), revision);
                if active {
                    if state.withdrawn.get(&id).is_none_or(|old| {
                        old.operation == withdrawal.operation
                            || (old.retain_local && (!withdrawal.retain_local || sync::newer(
                                withdrawal.version, &withdrawal.operation.author, old.version, &old.operation.author)))
                    }) {
                        // Retries may update installation bookkeeping, not
                        // repeat hard cancellation. The retaining local author
                        // keeps inference authority even while cleanup waits.
                        if state.withdrawn.get(&id).is_none_or(|old| old.operation != withdrawal.operation)
                            && (native_id(&id).is_some() || !withdrawal.retain_local || withdrawal.operation.author != self.local)
                        {
                            changed.push(id.clone());
                        }
                        state.withdrawn.insert(id, withdrawal);
                    }
                } else if state.withdrawn.get(&id).is_some_and(|old| old.operation == withdrawal.operation) {
                    state.withdrawn.remove(&id);
                }
            }
            changed
        };
        // Publish denial before synchronous observers reenter may_access.
        // Acquire no account lock and release State before bounded hard stops;
        // keep only publication ordered, never vault/row cleanup.
        for id in changed {
            if let Some(native) = native_id(&id) {
                if let Ok(forge) = self.forge() { forge.account_changed(&native); }
            } else if let Some(accounts) = self.accounts.upgrade() {
                accounts.access.removed(&id);
            }
        }
    }

    // The caller holds the account lock. Ack follows both vault and row effects;
    // startup replays unfinished effects, including a crash at the issuing node.
    async fn install_withdrawal(&self, withdrawal: sync::Withdrawal) -> Result<()> {
        let checked = withdrawal.clone();
        let apply = self
            .replica()?
            .transaction(move |db, membership, _| {
                let op =
                    journal::operation(db, &checked.operation)?.ok_or(ReplicaError::Invalid)?;
                // The durable applied receipt records authorization at admission.
                // Revocation afterward must not prevent safe-direction deletion.
                let admitted: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM replica_applied WHERE domain=?1 AND author=?2 AND seq=?3)", params![Domain::Secrets.as_str(), op.id.author, sync::sql_number(op.id.seq)?], |row| row.get(0))?;
                if !admitted { return Ok(false); }
                let current = sync::withdrawal(db, &membership.group, &checked.account_id)?;
                Ok(
                    current.is_some_and(|w| w.operation == checked.operation && !w.installed)
                        && sync::head(db, &membership.group, &checked.account_id)?.is_none(),
                )
            })
            .await?;
        if !apply {
            return Ok(());
        }
        if let Some(id) = native_id(&AccountId::new(&withdrawal.account_id)) {
            return self.install_forge_withdrawal(&id, withdrawal).await;
        }
        let accounts = self.accounts()?;
        let id = AccountId::new(&withdrawal.account_id);
        if withdrawal.operation.author != self.local
            && accounts
                .accounts
                .get(&id)
                .is_some_and(|row| row.sync == SecretSyncScope::ThisMachine)
        {
            let checked = withdrawal.clone();
            let installed_generation = self.replica()?.transaction(move |db, membership, _| {
                let generation = sync::withdrawn_generation(db, &checked)?;
                let installed: Option<(String, u64)> = db.query_row("SELECT author,seq FROM secret_sync_installed WHERE group_id=?1 AND account_id=?2", params![membership.group, checked.account_id], |row| Ok((row.get(0)?, sync::row_number(row, 1)?))).optional()?;
                Ok(installed.is_some_and(|(author, seq)| generation.author == author && generation.seq == seq))
            }).await?;
            if !installed_generation {
                self.acknowledge_withdrawal(withdrawal).await?;
                return Ok(());
            }
        }
        if withdrawal.retain_local && withdrawal.operation.author == self.local {
            if let Some(mut record) = accounts.accounts.get(&id) {
                record.sync = SecretSyncScope::ThisMachine;
                let store = accounts.accounts.clone();
                tokio::task::spawn_blocking(move || store.upsert(record))
                    .await
                    .map_err(|_| unavailable())?
                    .map_err(|_| unavailable())?;
            }
        } else {
            self.vault
                .delete(&noli_gateway::auth::SecretRef::for_account(&id))
                .await
                .map_err(|_| unavailable())?;
            let store = accounts.accounts.clone();
            let removed = id.clone();
            tokio::task::spawn_blocking(move || store.remove(&removed))
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?;
            // Removal stops control-plane work; the row cascade already ran.
            accounts.access.removed(&id);
        }
        accounts.access.replaced(&id);
        {
            let mut state = self.state.lock();
            state.seen.remove(&id);
            state.material.remove(&id);
            state.revocations.remove(&id);
        }
        self.acknowledge_withdrawal(withdrawal).await
    }

    async fn acknowledge_withdrawal(&self, withdrawal: sync::Withdrawal) -> Result<()> {
        self.replica()?.transaction(move |db, membership, _| {
            db.execute("UPDATE secret_sync_withdrawals SET installed=1 WHERE group_id=?1 AND account_id=?2 AND author=?3 AND seq=?4", params![membership.group, withdrawal.account_id, withdrawal.operation.author, sync::sql_number(withdrawal.operation.seq)?])?;
            Ok(())
        }).await
    }
    async fn install(&self, id: &AccountId, key: Arc<MachineKey>) -> Result<()> {
        if let Some(native) = native_id(id) { return self.install_forge(&native, key).await; }
        let accounts = self.accounts()?;
        enum Installation {
            Unchanged,
            Denied,
            Installed(AccountRecord, SecretEnvelope, [u8; 32], noli_gateway::replica::OpId, Option<String>),
        }
        let record = accounts.accounts.get(id);
        if record.as_ref().is_some_and(|record| record.sync == SecretSyncScope::ThisMachine) { return Ok(()); }
        let seen = self.state.lock().seen.get(id).cloned();
        let account = id.to_string();
        let vault = self.vault.clone();
        let installed = self
            .replica()?
            .transaction(move |db, membership, _| {
                let Some(envelope) = sync::head(db, &membership.group, &account)? else {
                    return Ok(Installation::Unchanged);
                };
                let recipients = sync::recipients(db, membership)?;
                let mut admission = InferenceAdmission::new(&recipients, &membership.local_author);
                admission.observe(&envelope, &recipients, &membership.local_author);
                if !admission.local || record.as_ref().is_some_and(|record| !admission.allows(record, &membership.local_author)) {
                    return Ok(Installation::Denied);
                }
                let installed: bool = db.query_row(
                    "SELECT installed FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2",
                    params![membership.group, account],
                    |row| row.get(0),
                )?;
                if record.is_some() && (installed
                    || seen.as_ref().is_some_and(|(version, author)| {
                        *version == envelope.version && *author == envelope.author
                    }))
                {
                    return Ok(Installation::Unchanged);
                }
                let op = head_operation(db, membership, &account)?;
                if matches!(verify(db, membership, &op), Err(ReplicaError::Unauthorized)) {
                    // Refuse this pending generation without deleting an older
                    // installation whose recipient continuity was just checked.
                    return Ok(if record.is_some() { Installation::Unchanged } else { Installation::Denied });
                }
                verify(db, membership, &op)?;
                if sync::leases(db, &membership.group)?.iter().any(|lease| {
                    lease.account_id == account
                        && (lease.epoch != envelope.version.epoch
                            || lease.holder != envelope.author)
                }) {
                    return Ok(Installation::Unchanged);
                }
                if !envelope
                    .recipients
                    .iter()
                    .any(|r| r.instance_id == membership.local_author)
                {
                    return Ok(if record.is_some() { Installation::Unchanged } else { Installation::Denied });
                }
                let seal::OpenedSecret::Inference { account: record, material } =
                    seal::unseal::<ForgeSyncPayload>(&membership.group, &membership.local_author, &key, &envelope).map_err(storage)?
                    else { return Err(ReplicaError::Invalid); };
                if !admission.allows(&record, &membership.local_author) { return Ok(Installation::Denied); }
                let hash = fingerprint(&record, &material).map_err(|_| ReplicaError::Invalid)?;
                vault
                    .put_synced(&record.secret, &material)
                    .map_err(storage)?;
                let email = match &material {
                    SecretMaterial::OAuth(tokens) => tokens.extra.get("email").cloned(),
                    _ => None,
                };
                Ok(Installation::Installed(record, envelope, hash, op.id, email))
            })
            .await?;
        if matches!(&installed, Installation::Denied) {
            // The vault write precedes the account row on first installation.
            // Cleanup therefore also handles a crash with no projection row.
            // The caller's account lock excludes replacement during cleanup.
            let account = id.to_string();
            self.replica()?.transaction(move |db, membership, _| {
                db.execute("UPDATE secret_sync_heads SET installed=0 WHERE group_id=?1 AND account_id=?2 AND installed=1", params![membership.group, account])?;
                Ok(())
            }).await?;
            let secret = noli_gateway::auth::SecretRef::for_account(id);
            if self.vault.get(&secret).await.map_err(|_| unavailable())?.is_some() {
                self.vault.delete(&secret).await.map_err(|_| unavailable())?;
            }
            if let Some(mut record) = accounts.accounts.get(id)
                && record.state != (AccountState::Error { code: "credential_replacement_required".into() })
            {
                // Revoke access and plaintext immediately, but keep the user's
                // account identity and routing settings for explicit reconnect.
                record.state = AccountState::Error { code: "credential_replacement_required".into() };
                record.updated_ms = now_ms();
                let store = accounts.accounts.clone();
                tokio::task::spawn_blocking(move || store.upsert(record)).await.map_err(|_| unavailable())?.map_err(|_| unavailable())?;
            }
            accounts.access.removed(id);
            let mut state = self.state.lock();
            state.seen.remove(id);
            state.material.remove(id);
            state.revocations.remove(id);
            return Ok(());
        }
        if let Installation::Installed(mut record, envelope, hash, generation, email) = installed {
            let id = record.id.clone();
            record.state = self.status(&envelope).await?.unwrap_or(record.state);
            let store = accounts.accounts.clone();
            tokio::task::spawn_blocking(move || store.upsert_with_identity(record, email))
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?;
            let acknowledged = envelope.clone();
            self.replica()?.transaction(move |db, membership, _| {
                db.execute("UPDATE secret_sync_heads SET installed=1 WHERE group_id=?1 AND account_id=?2 AND envelope_json=?3", params![membership.group, acknowledged.account_id, serde_json::to_string(&acknowledged)?])?;
                sync::mark_installed(db, &membership.group, &acknowledged.account_id, &generation)?;
                Ok(())
            }).await?;
            accounts.access.replaced(&id);
            let mut state = self.state.lock();
            state
                .seen
                .insert(id.clone(), (envelope.version, envelope.author));
            state.material.insert(id, hash);
        }
        if let Some(mut record) = accounts.accounts.get(id) {
            let account = id.to_string();
            let envelope = self
                .replica()?
                .transaction(move |db, membership, _| sync::head(db, &membership.group, &account))
                .await?;
            if let Some(envelope) = envelope
                && let Some(status) = self.status(&envelope).await?
                && record.state != status
            {
                record.state = status;
                let store = accounts.accounts.clone();
                tokio::task::spawn_blocking(move || store.upsert(record))
                    .await
                    .map_err(|_| unavailable())?
                    .map_err(|_| unavailable())?;
            }
        }
        Ok(())
    }
    async fn status(&self, envelope: &SecretEnvelope) -> Result<Option<AccountState>> {
        let envelope = envelope.clone();
        self.replica()?
            .transaction(move |db, membership, _| {
                Ok(
                    failed_status(db, membership, &envelope)?.then(|| AccountState::NeedsSignIn {
                        reason: "Your sign-in has expired; please sign in again.".into(),
                    }),
                )
            })
            .await
    }
    async fn publish(
        &self,
        record: AccountRecord,
        material: SecretMaterial,
        generation: Option<u64>,
        valid: Option<noli_gateway::auth::RejectionCheck>,
    ) -> Result<()> {
        if record.sync == SecretSyncScope::ThisMachine {
            return Ok(());
        }
        let hash = fingerprint(&record, &material)?;
        let id = record.id.clone();
        let lease = self.state.lock().leases.get(id.as_str()).cloned();
        let public = self.initialize().await?.public();
        let owner = self.replica()?.secrets.get().cloned().ok_or_else(unavailable)?;
        let (lease, envelope, revision) = self
            .replica()?
            .transaction(move |db, membership, signer| {
                if valid.as_ref().is_some_and(|valid| !valid()) { return Err(ReplicaError::Unauthorized); }
                sync::apply_pending(db, membership)?;
                let recipients = ready_recipients(db, membership, signer, public)?;
                let old = sync::head(db, &membership.group, record.id.as_str())?;
                let mut admission = InferenceAdmission::new(&recipients, &membership.local_author);
                if let Some(head) = &old { admission.observe(head, &recipients, &membership.local_author); }
                let withdrawal = sync::withdrawal(db, &membership.group, record.id.as_str())?;
                // A local retain-private withdrawal removes the shared head.
                // Its signed explicit reenable restores publication authority,
                // but never bypasses current membership or a permanent tombstone.
                let reenabled_local = old.is_none() && withdrawal.as_ref().is_some_and(|withdrawal|
                    withdrawal.retain_local && withdrawal.operation.author == membership.local_author)
                    && sync::reenabled(db, &membership.group, withdrawal.as_ref().ok_or(ReplicaError::Invalid)?)?.is_some();
                if !admission.local || (!admission.allows(&record, &membership.local_author) && !reenabled_local) {
                    return Err(ReplicaError::Unauthorized);
                }
                let lease = sync::leases(db, &membership.group)?
                    .into_iter()
                    .find(|l| l.account_id == record.id.as_str())
                    .or(lease)
                    .unwrap_or_else(|| {
                        Lease::initial(record.id.to_string(), record.origin.to_string(), now_ms())
                    });
                if lease.holder != membership.local_author
                    || generation.is_some_and(|epoch| epoch != lease.epoch)
                {
                    return Err(ReplicaError::Unauthorized);
                }
                append(db, membership, signer, SecretOp::Lease(lease.clone()))?;
                if withdrawal.is_some_and(|w| !w.retain_local || lease.epoch <= w.version.epoch)
                {
                    return Err(ReplicaError::Unauthorized);
                }
                let sequence = old.map_or(1, |old| old.version.sequence.saturating_add(1));
                let envelope = seal::seal(
                    &membership.group,
                    &membership.local_author,
                    Version {
                        epoch: lease.epoch,
                        sequence,
                    },
                    seal::SecretPayload::<ForgeSyncPayload>::Inference { account: &record, material: &material },
                    &recipients,
                )
                .map_err(storage)?;
                append(db, membership, signer, SecretOp::Envelope(envelope.clone()))?;
                db.execute(
                    "UPDATE secret_sync_heads SET installed=1 WHERE group_id=?1 AND account_id=?2",
                    params![membership.group, record.id.as_str()],
                )?;
                let generation = sync::head_id(db, &membership.group, record.id.as_str())?
                    .ok_or(ReplicaError::Invalid)?;
                sync::mark_installed(db, &membership.group, record.id.as_str(), &generation)?;
                Ok((lease, envelope, owner.admission_revision.fetch_add(1, Ordering::Relaxed) + 1))
            })
            .await?;
        {
            let _publication = self.admission_publication.lock();
            let mut state = self.state.lock();
            state.leases.observe(lease).map_err(|_| unavailable())?;
            if state.withdrawal_revisions.get(&id).is_none_or(|old| *old < revision) {
                state.withdrawal_revisions.insert(id.clone(), revision);
                state.withdrawn.remove(&id);
            }
            state.seen.insert(id.clone(), (envelope.version, envelope.author));
            state.material.insert(id, hash);
        }
        self.replica()?.wake();
        Ok(())
    }
    async fn takeover(&self, account: &AccountId, expires_ms: i64) -> Result<()> {
        let takeover = {
            let mut state = self.state.lock();
            state.lease_expiry.insert(account.to_string(), expires_ms);
            state.leases.takeover(
                account.as_str(),
                &self.local,
                expires_ms,
                now_ms(),
                self.elapsed_ms(),
            )
        };
        if let Some(lease) = takeover {
            let proposed = lease.clone();
            let records = self.accounts()?.accounts.clone();
            self.replica()?
                .transaction(move |db, membership, signer| {
                    sync::apply_pending(db, membership)?;
                    if !proposed.account_id.starts_with("forge:") {
                        let record = records.get(&AccountId::new(&proposed.account_id)).ok_or(ReplicaError::Unauthorized)?;
                        let recipients = sync::recipients(db, membership)?;
                        let head = sync::head(db, &membership.group, &proposed.account_id)?;
                        let mut admission = InferenceAdmission::new(&recipients, &membership.local_author);
                        if let Some(head) = &head { admission.observe(head, &recipients, &membership.local_author); }
                        if !admission.allows(&record, &membership.local_author) { return Err(ReplicaError::Unauthorized); }
                    }
                    append(db, membership, signer, SecretOp::Lease(proposed))
                })
                .await?;
            self.state
                .lock()
                .leases
                .observe(lease)
                .map_err(|_| unavailable())?;
            self.replica()?.wake();
        }
        Ok(())
    }
    pub(super) async fn reachability(&self, peer: &str, reachable: bool) {
        if let Ok(replica) = self.replica()
            && let Some((author, revoked)) = replica.peer_identity(peer).await
        {
            let mut state = self.state.lock();
            if reachable && !revoked {
                state.leases.reachable(&author);
            } else {
                state.leases.unreachable(&author, self.elapsed_ms());
            }
        }
    }
    fn elapsed_ms(&self) -> i64 {
        i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX)
    }
    /// Lease-holder side of a follower's `credential_refresh`: `true` when
    /// the shared single flight finished (its rotation, if any, is published).
    pub(super) async fn refresh_for_peer(&self, account: &AccountId, rejected: bool) -> bool {
        let Some(accounts) = self.accounts.upgrade() else { return false };
        accounts.access.refresh_for_peer(account, rejected).await.is_ok()
    }
}
fn head_operation(
    db: &Connection,
    membership: &Authority,
    account: &str,
) -> noli_gateway::replica::Result<Operation> {
    let (author, seq) = db.query_row(
        "SELECT author,seq FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2",
        params![membership.group, account],
        |row| Ok((row.get(0)?, sync::row_number(row, 1)?)),
    )?;
    journal::operation(db, &noli_gateway::replica::OpId { author, seq })?
        .ok_or(ReplicaError::Invalid)
}
#[async_trait]
impl RefreshGate for SecretSync {
    async fn withdraw(
        &self,
        account: &AccountId,
        retain_local: bool,
    ) -> std::result::Result<(), AuthError> {
        // Any failure leaves the withdrawal/cleanup to the next idle tick.
        let result = async {
            let withdrawal = self.withdraw_record(account, retain_local).await.map_err(auth_error)?;
            let Some((withdrawal, revision)) = withdrawal else {
                return Ok(());
            };
            if retain_local && !withdrawal.retain_local {
                return Err(AuthError::UnknownAccount(account.clone()));
            }
            self.publish_withdrawals(revision, [(Some(withdrawal.clone()), true)]);
            self.install_withdrawal(withdrawal).await.map_err(auth_error)?;
            self.replica().map_err(auth_error)?.wake();
            Ok(())
        }.await;
        self.retry_on_error(result)
    }
    async fn saved(
        &self,
        account: &AccountId,
        material: &SecretMaterial,
    ) -> std::result::Result<(), AuthError> {
        self.retry_on_error(self.save_replacement(account, material).await)
    }
    fn may_access(&self, account: &AccountId) -> bool {
        // A restored Fleet row may retain material whose withdrawal cleanup was
        // interrupted. Until recovery succeeds, only machine-local credentials
        // (including an unpaired local Fleet account) can bypass the startup fence.
        let Some(accounts) = self.accounts.upgrade() else {
            return false;
        };
        let Some(record) = accounts.accounts.get(account) else {
            return false;
        };
        // An unreadable durable fence set cannot distinguish never-shared
        // private rows from formerly shared rows awaiting permanent deletion.
        if !self.startup_fences_loaded.load(Ordering::Acquire) && !self.active.load(Ordering::Acquire) {
            return false;
        }
        if record.sync == SecretSyncScope::Fleet
            && !self.active.load(Ordering::Acquire)
            && (record.origin.as_str() != self.local
                || self
                    .replica
                    .upgrade()
                    .is_none_or(|replica| replica.paired()))
        {
            return false;
        }
        let state = self.state.lock();
        if let Some(withdrawal) = state.withdrawn.get(account) {
            // A retaining author's generation is now private even if its row
            // projection still waits to commit the scope change.
            return withdrawal.retain_local && withdrawal.operation.author == self.local;
        }
        if record.sync == SecretSyncScope::Fleet && self.active.load(Ordering::Acquire)
            && !state.admission.allows(&record, &self.local)
        {
            return false;
        }
        true
    }
    fn may_refresh(&self, account: &AccountId) -> bool {
        let Some(accounts) = self.accounts.upgrade() else {
            return false;
        };
        let Some(record) = accounts.accounts.get(account) else {
            return false;
        };
        if !RefreshGate::may_access(self, account) {
            return false;
        }
        if record.sync == SecretSyncScope::ThisMachine {
            return true;
        }
        if !self.active.load(Ordering::Acquire)
            && self
                .replica
                .upgrade()
                .is_none_or(|replica| replica.paired())
        {
            return false;
        }
        self.state
            .lock()
            .leases
            .get(account.as_str())
            .map_or(record.origin.as_str() == self.local, |lease| {
                lease.holder == self.local
            })
    }
    fn published(&self, _: &AccountId, _: &OAuthTokenSet) {}
    async fn request_refresh(&self, account: &AccountId, rejected: bool) -> std::result::Result<bool, AuthError> {
        let Some(accounts) = self.accounts.upgrade() else { return Ok(false) };
        if accounts.accounts.get(account).is_none_or(|record| record.sync != SecretSyncScope::Fleet)
            || !self.active.load(Ordering::Acquire)
        {
            return Ok(false);
        }
        let holder = self.state.lock().leases.get(account.as_str()).map(|lease| lease.holder.clone());
        let Some(holder) = holder.filter(|holder| *holder != self.local) else { return Ok(false) };
        let Ok(replica) = self.replica() else { return Ok(false) };
        // Every failure (old peer, unreachable holder, timeout) leaves the
        // follower's ordinary outcome: its valid token or AwaitingRefresh.
        Ok(replica.credential_refresh(account.clone(), holder, rejected).await.unwrap_or(false))
    }
    fn generation(&self, account: &AccountId) -> u64 {
        let state = self.state.lock();
        state.withdrawn.get(account).map_or_else(
            || {
                state
                    .leases
                    .get(account.as_str())
                    .map_or(1, |lease| lease.epoch)
            },
            |withdrawal| withdrawal.version.epoch,
        )
    }
    async fn canonical(
        &self,
        account: &AccountId,
    ) -> std::result::Result<Option<noli_gateway::auth::CanonicalGrant>, AuthError> {
        if self
            .accounts()
            .map_err(auth_error)?
            .accounts
            .get(account)
            .is_some_and(|r| r.sync == SecretSyncScope::ThisMachine)
        {
            return Ok(None);
        }
        if !self.active.load(Ordering::Acquire) {
            return Ok(None);
        }
        let replica = self.replica().map_err(auth_error)?;
        replica.wake();
        replica.pull_secrets().await.map_err(auth_error)?;
        let key = self.initialize().await.map_err(auth_error)?;
        let account = account.to_string();
        let (tokens, leases) = replica
            .transaction(move |db, membership, _| {
                sync::apply_pending(db, membership)?;
                let tokens = if let Some(envelope) = sync::head(db, &membership.group, &account)? {
                    let op = head_operation(db, membership, &account)?;
                    if matches!(verify(db, membership, &op), Err(ReplicaError::Unauthorized)) {
                        return Ok((None, sync::leases(db, &membership.group)?));
                    }
                    verify(db, membership, &op)?;
                    if sync::leases(db, &membership.group)?.iter().any(|lease| {
                        lease.account_id == account
                            && (lease.epoch != envelope.version.epoch
                                || lease.holder != envelope.author)
                    }) {
                        return Ok((None, sync::leases(db, &membership.group)?));
                    }
                    if failed_status(db, membership, &envelope)? {
                        return Ok((None, sync::leases(db, &membership.group)?));
                    }
                    let seal::OpenedSecret::Inference { material, .. } =
                        seal::unseal::<ForgeSyncPayload>(&membership.group, &membership.local_author, &key, &envelope).map_err(storage)?
                        else { return Err(ReplicaError::Invalid); };
                    match material {
                        SecretMaterial::OAuth(tokens) => Some(noli_gateway::auth::CanonicalGrant { tokens, epoch: envelope.version.epoch }),
                        _ => None,
                    }
                } else {
                    None
                };
                Ok((tokens, sync::leases(db, &membership.group)?))
            })
            .await
            .map_err(auth_error)?;
        for lease in leases {
            self.state
                .lock()
                .leases
                .observe(lease)
                .map_err(|_| AuthError::Refresh("Invalid refresh lease.".into()))?;
        }
        self.observe_leases().await.map_err(auth_error)?;
        Ok(tokens)
    }
    async fn stored(
        &self,
        account: &AccountId,
        tokens: &OAuthTokenSet,
        generation: u64,
        valid: noli_gateway::auth::RejectionCheck,
    ) -> std::result::Result<(), AuthError> {
        if !valid() || !RefreshGate::current(self, account, generation) {
            return Err(AuthError::AwaitingRefresh(account.clone()));
        }
        if !self.active.load(Ordering::Acquire) {
            return Ok(());
        }
        let accounts = self.accounts().map_err(auth_error)?;
        let record = accounts
            .accounts
            .get(account)
            .ok_or_else(|| AuthError::UnknownAccount(account.clone()))?;
        let published = self.publish(
            record,
            SecretMaterial::OAuth(tokens.clone()),
            Some(generation),
            Some(valid),
        )
        .await;
        self.retry_on_error(published).map_err(auth_error)
    }
    async fn rejected(&self, account: &AccountId, generation: u64, valid: noli_gateway::auth::RejectionCheck) -> std::result::Result<(), AuthError> {
        if !valid() || !RefreshGate::current(self, account, generation) {
            return Err(AuthError::AwaitingRefresh(account.clone()));
        }
        if !self.active.load(Ordering::Acquire) {
            return Ok(());
        }
        if self
            .accounts()
            .map_err(auth_error)?
            .accounts
            .get(account)
            .is_some_and(|r| r.sync == SecretSyncScope::ThisMachine)
        {
            return Ok(());
        }
        let published = self.publish_rejection(account, generation, Some(valid)).await;
        self.retry_on_error(published).map_err(auth_error)
    }
}

fn failed_status(
    db: &Connection,
    membership: &Authority,
    envelope: &SecretEnvelope,
) -> noli_gateway::replica::Result<bool> {
    use rusqlite::OptionalExtension;
    let status: Option<(u64, String, u64, String, u64)> = db.query_row("SELECT epoch,holder,sequence,op_author,op_seq FROM secret_sync_status WHERE group_id=?1 AND account_id=?2", params![membership.group, envelope.account_id], |row| Ok((sync::row_number(row, 0)?, row.get(1)?, sync::row_number(row, 2)?, row.get(3)?, sync::row_number(row, 4)?))).optional()?;
    let Some((epoch, holder, sequence, author, seq)) = status else {
        return Ok(false);
    };
    let op = journal::operation(db, &noli_gateway::replica::OpId { author, seq })?
        .ok_or(ReplicaError::Invalid)?;
    if matches!(verify(db, membership, &op), Err(ReplicaError::Unauthorized)) {
        return Ok(false);
    }
    verify(db, membership, &op)?;
    Ok(sync::newer(
        Version { epoch, sequence },
        &holder,
        envelope.version,
        &envelope.author,
    ))
}

impl SecretSync {
    /// Receipt updates ownership without waiting for an in-flight account lock.
    /// Thus a response to an old epoch cannot overwrite/publish a new epoch.
    pub(super) async fn observe_leases(&self) -> Result<()> {
        let owner = self.replica()?.secrets.get().cloned().ok_or_else(unavailable)?;
        let (leases, withdrawals, (rejected, revoked, admission)) = self
            .replica()?
            .transaction(move |db, membership, _| {
                sync::apply_pending(db, membership)?;
                let (rejected, revoked, mut admission) = native_fences(db, membership)?;
                admission.revision = owner.admission_revision.fetch_add(1, Ordering::Relaxed) + 1;
                Ok((
                    sync::leases(db, &membership.group)?,
                    sync::withdrawals(db, &membership.group)?,
                    (rejected, revoked, admission),
                ))
            })
            .await?;
        self.observe_forge_fences(rejected, revoked);
        self.observe_withdrawals(&withdrawals).await?;
        self.observe_inference_admission(admission);
        for lease in leases {
            self.state
                .lock()
                .leases
                .observe(lease)
                .map_err(|_| unavailable())?;
        }
        Ok(())
    }
}

impl SecretSync {
    async fn save_replacement(
        &self,
        account: &AccountId,
        material: &SecretMaterial,
    ) -> std::result::Result<(), AuthError> {
        if !self.active.load(Ordering::Acquire) {
            return Ok(());
        }
        let accounts = self.accounts().map_err(auth_error)?;
        let record = accounts
            .accounts
            .get(account)
            .ok_or_else(|| AuthError::UnknownAccount(account.clone()))?;
        if record.sync == SecretSyncScope::ThisMachine {
            return Ok(());
        }
        let id = account.to_string();
        let owner = self.replica().map_err(auth_error)?.secrets.get().cloned().ok_or_else(|| auth_error(unavailable()))?;
        let (lease, revision) = self
            .replica()
            .map_err(auth_error)?
            .transaction(move |db, membership, signer| {
                sync::apply_pending(db, membership)?;
                let previous = sync::leases(db, &membership.group)?
                    .into_iter()
                    .find(|lease| lease.account_id == id);
                let barrier = sync::withdrawal(db, &membership.group, &id)?;
                if let Some(barrier) = barrier.as_ref() {
                    if !barrier.retain_local {
                        return Err(ReplicaError::Unauthorized);
                    }
                    if sync::reenabled(db, &membership.group, barrier)?.is_none() {
                        if barrier.operation.author != membership.local_author {
                            return Err(ReplicaError::Unauthorized);
                        }
                        append(
                            db,
                            membership,
                            signer,
                            SecretOp::Reenable {
                                account_id: id.clone(),
                                withdrawal: barrier.operation.clone(),
                            },
                        )?;
                    }
                }
                let epoch = previous
                    .as_ref()
                    .map(|lease| lease.epoch)
                    .into_iter()
                    .chain(barrier.iter().map(|w| w.version.epoch))
                    .max()
                    .unwrap_or(0)
                    .checked_add(1)
                    .ok_or(ReplicaError::Invalid)?;
                let lease = Lease {
                    account_id: id,
                    holder: membership.local_author.clone(),
                    epoch,
                    granted_ms: now_ms(),
                    ttl_ms: sync::lease::TTL_MS,
                };
                append(db, membership, signer, SecretOp::Lease(lease.clone()))?;
                Ok((lease, owner.admission_revision.fetch_add(1, Ordering::Relaxed) + 1))
            })
            .await
            .map_err(auth_error)?;
        {
            let _publication = self.admission_publication.lock();
            let mut state = self.state.lock();
            state.leases.observe(lease).map_err(|_| AuthError::Refresh("Invalid refresh lease.".into()))?;
            if state.withdrawal_revisions.get(account).is_none_or(|old| *old < revision) {
                state.withdrawal_revisions.insert(account.clone(), revision);
                state.withdrawn.remove(account);
            }
        }
        self.publish(record, material.clone(), None, None)
            .await
            .map_err(auth_error)
    }
}

fn forge_sync_error(_: impl std::fmt::Display) -> noli_forge::ForgeError {
    noli_forge::ForgeError::Auth("Secure forge credential synchronization is unavailable.".into())
}

/// Credential renewal could not coordinate through secure sync. Nothing reached
/// the provider and the request may succeed shortly, so it is retryable. The
/// cause is logged (rate-limited) for diagnosis, never returned.
fn renewal_unavailable(site: &'static str, cause: impl std::fmt::Display) -> noli_forge::ForgeError {
    crate::native_control::warn_limited(site, &cause.to_string(), "fleet forge credential renewal could not use secure sync");
    noli_forge::ForgeError::Unavailable("Fleet credential synchronization is temporarily unavailable. Nothing was sent; retry shortly.".into())
}

/// This copy is expiring and another machine holds the refresh lease: that
/// machine is renewing, or could not be asked. It normally renews well before expiry.
fn awaiting_lease_holder(account: &AccountId, holder: Option<&str>) -> noli_forge::ForgeError {
    crate::native_control::warn_limited("forge_renewal.lease", &format!("{account} lease holder {}", holder.unwrap_or("unknown")),
        "fleet forge credential is expiring before its refresh lease holder renewed it");
    noli_forge::ForgeError::Unavailable("This fleet credential is expiring and another paired Noli machine holds its refresh lease; that machine is renewing it or could not be reached. Nothing was sent; retry shortly.".into())
}

fn fleet_access_withdrawn() -> noli_forge::ForgeError {
    noli_forge::ForgeError::Auth("This fleet credential was withdrawn or replaced. Select or reconnect this account.".into())
}

/// Backoff between ahead-of-expiry renewal attempts for one account: 30 s,
/// doubling to a 15-minute cap.
fn renewal_backoff_ms(failures: u32) -> i64 {
    (30_000_i64 << failures.min(5)).min(15 * 60_000)
}

fn forge_fingerprint(payload: &ForgeSyncPayload) -> Result<[u8; 32]> {
    struct HashWriter(Sha256);
    impl std::io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> { self.0.update(bytes); Ok(bytes.len()) }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let mut writer = HashWriter(Sha256::new());
    serde_json::to_writer(&mut writer, payload).map_err(|_| unavailable())?;
    Ok(writer.0.finalize().into())
}

impl SecretSync {
    fn forge_may_refresh(&self, record: &NativeForgeAccount) -> bool {
        let id = AccountId::new(seal::forge_account_id(&record.id.0));
        let state = self.state.lock();
        if state.withdrawn.contains_key(&id) { return false; }
        state.leases.get(id.as_str()).map_or(record.source_machine.as_deref().is_none_or(|source| source == self.local), |lease| lease.holder == self.local
            && !state.released.get(&id).is_some_and(|release| release.epoch >= lease.epoch))
    }

    async fn forge_payload(&self, id: &ForgeAccountId) -> Result<Option<ForgeSyncPayload>> {
        let forge = self.forge()?;
        let id = id.clone();
        let local = self.local.clone();
        tokio::task::spawn_blocking(move || forge.sync_payload(&id, &local)).await.map_err(|_| unavailable())?.map_err(|_| unavailable())
    }

    async fn install_forge(&self, native: &ForgeAccountId, key: Arc<MachineKey>) -> Result<()> {
        let forge = self.forge()?;
        if forge.sync_account(native).map_err(|_| unavailable())?.is_some_and(|record| record.scope == ForgeCredentialScope::ThisMachine || record.state == ForgeAccountState::Revoked) { return Ok(()); }
        let account = seal::forge_account_id(&native.0);
        let seen = self.state.lock().seen.get(&AccountId::new(&account)).cloned();
        let installed = self.replica()?.transaction(move |db, membership, _| {
            let Some(envelope) = sync::head(db, &membership.group, &account)? else { return Ok(None); };
            let op = head_operation(db, membership, &account)?;
            if matches!(verify(db, membership, &op), Err(ReplicaError::Unauthorized)) { return Ok(None); }
            verify(db, membership, &op)?;
            if sync::leases(db, &membership.group)?.iter().any(|lease| lease.account_id == account && (lease.epoch != envelope.version.epoch || lease.holder != envelope.author))
                || !envelope.recipients.iter().any(|recipient| recipient.instance_id == membership.local_author) { return Ok(None); }
            let failed = failed_status(db, membership, &envelope)?;
            let done: bool = db.query_row("SELECT installed FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2", params![membership.group, account], |row| row.get(0))?;
            if done || seen.as_ref().is_some_and(|(version, author)| *version == envelope.version && *author == envelope.author) { return Ok(Some((envelope, None, failed))); }
            let seal::OpenedSecret::Forge { account_id, payload } = seal::unseal::<ForgeSyncPayload>(&membership.group, &membership.local_author, &key, &envelope).map_err(storage)? else { return Err(ReplicaError::Invalid); };
            if account_id != seal::forge_account_id(&payload.account.id.0) { return Err(ReplicaError::Invalid); }
            let hash = forge_fingerprint(&payload).map_err(|_| ReplicaError::Invalid)?;
            if !forge.sync_install(payload, failed).map_err(storage)? { return Ok(None); }
            db.execute("UPDATE secret_sync_heads SET installed=1 WHERE group_id=?1 AND account_id=?2 AND envelope_json=?3", params![membership.group, account, serde_json::to_string(&envelope)?])?;
            sync::mark_installed(db, &membership.group, &account, &op.id)?;
            Ok(Some((envelope, Some(hash), failed)))
        }).await?;
        if let Some((envelope, hash, failed)) = installed {
            if failed { self.forge()?.sync_reject(native, false).await.map_err(|_| unavailable())?; }
            let mut state = self.state.lock();
            let id = AccountId::new(&envelope.account_id);
            if !failed { state.rejected.remove(&id); }
            state.seen.insert(id.clone(), (envelope.version, envelope.author));
            if let Some(hash) = hash { state.material.insert(id, hash); }
        }
        Ok(())
    }

    async fn install_forge_withdrawal(&self, native: &ForgeAccountId, withdrawal: sync::Withdrawal) -> Result<()> {
        let forge = self.forge()?;
        if withdrawal.operation.author != self.local
            && forge.sync_account(native).map_err(|_| unavailable())?.is_some_and(|record| record.scope == ForgeCredentialScope::ThisMachine) {
            let checked = withdrawal.clone();
            let installed = self.replica()?.transaction(move |db, membership, _| {
                let generation = sync::withdrawn_generation(db, &checked)?;
                let installed: Option<(String, u64)> = db.query_row("SELECT author,seq FROM secret_sync_installed WHERE group_id=?1 AND account_id=?2", params![membership.group, checked.account_id], |row| Ok((row.get(0)?, sync::row_number(row, 1)?))).optional()?;
                Ok(installed.is_some_and(|(author, sequence)| generation.author == author && generation.seq == sequence))
            }).await?;
            if !installed { return self.acknowledge_withdrawal(withdrawal).await; }
        }
        let native = native.clone();
        let retain_local = withdrawal.retain_local;
        let issuer = withdrawal.operation.author == self.local;
        tokio::task::spawn_blocking(move || forge.sync_withdraw(&native, retain_local, issuer)).await.map_err(|_| unavailable())?.map_err(|_| unavailable())?;
        let id = AccountId::new(&withdrawal.account_id);
        {
            let mut state = self.state.lock();
            state.seen.remove(&id); state.material.remove(&id); state.revocations.remove(&id);
        }
        self.acknowledge_withdrawal(withdrawal).await
    }

    async fn publish_forge(&self, payload: ForgeSyncPayload, replacement: bool, commit: Option<(u64, Zeroizing<String>, Zeroizing<String>)>) -> Result<bool> {
        if payload.account.scope != ForgeCredentialScope::Fleet || payload.account.state != ForgeAccountState::Ready { return Err(unavailable()); }
        let hash = forge_fingerprint(&payload)?;
        let id = AccountId::new(seal::forge_account_id(&payload.account.id.0));
        let forge = self.forge()?;
        let public = self.initialize().await?.public();
        let owner = self.replica()?.secrets.get().cloned().ok_or_else(unavailable)?;
        let published = self.replica()?.transaction(move |db, membership, signer| {
            sync::apply_pending(db, membership)?;
            let account = seal::forge_account_id(&payload.account.id.0);
            let Some(current) = forge.sync_account(&payload.account.id).map_err(storage)? else { return Ok(None); };
            if current.state != ForgeAccountState::Ready || current.scope != ForgeCredentialScope::Fleet || current.authorization_generation != payload.account.authorization_generation
                || !forge.sync_origin_current(&payload.origin).map_err(storage)? { return Ok(None); }
            let previous = sync::leases(db, &membership.group)?.into_iter().find(|lease| lease.account_id == account);
            let barrier = sync::withdrawal(db, &membership.group, &account)?;
            let mut reenable = None;
            let lease = if replacement {
                if let Some(barrier) = &barrier {
                    if !barrier.retain_local { return Err(ReplicaError::Unauthorized); }
                    if sync::reenabled(db, &membership.group, barrier)?.is_none() {
                        if barrier.operation.author != membership.local_author { return Err(ReplicaError::Unauthorized); }
                        reenable = Some(SecretOp::Reenable { account_id: account.clone(), withdrawal: barrier.operation.clone() });
                    }
                }
                let epoch = previous.as_ref().map(|lease| lease.epoch).into_iter().chain(barrier.iter().map(|barrier| barrier.version.epoch)).max().unwrap_or(0).checked_add(1).ok_or(ReplicaError::Invalid)?;
                Lease { account_id: account.clone(), holder: membership.local_author.clone(), epoch, granted_ms: now_ms(), ttl_ms: sync::lease::TTL_MS }
            } else {
                previous.unwrap_or_else(|| Lease::initial(account.clone(), payload.account.source_machine.clone().unwrap_or_else(|| membership.local_author.clone()), now_ms()))
            };
            if lease.holder != membership.local_author || commit.as_ref().is_some_and(|(epoch, _, _)| *epoch != lease.epoch)
                || barrier.as_ref().is_some_and(|barrier| !barrier.retain_local || lease.epoch <= barrier.version.epoch)
                // A released epoch is fenced in the same writer transaction as its record.
                || sync::lease_releases(db, &membership.group)?.iter().any(|release| release.account_id == account && release.epoch >= lease.epoch) { return Err(ReplicaError::Unauthorized); }
            let sequence = sync::head(db, &membership.group, &account)?.map_or(Ok(1), |old| old.version.sequence.checked_add(1).ok_or(ReplicaError::Invalid))?;
            let envelope = seal::seal(&membership.group, &membership.local_author, Version { epoch: lease.epoch, sequence }, seal::SecretPayload::Forge { account_id: &account, payload: &payload }, &ready_recipients(db, membership, signer, public)?).map_err(storage)?;
            let credential_change = commit.as_ref().map(|(_, expected, replacement)| (expected.as_str(), replacement.as_str()));
            let recorded = forge.sync_publish(&current, &payload, credential_change, || {
                if let Some(reenable) = reenable { append(db, membership, signer, reenable).map_err(forge_sync_error)?; }
                append(db, membership, signer, SecretOp::Lease(lease.clone())).map_err(forge_sync_error)?;
                append(db, membership, signer, SecretOp::Envelope(envelope.clone())).map_err(forge_sync_error)?;
                db.execute("UPDATE secret_sync_heads SET installed=1 WHERE group_id=?1 AND account_id=?2", params![membership.group, account]).map_err(forge_sync_error)?;
                let generation = sync::head_id(db, &membership.group, &account).map_err(forge_sync_error)?.ok_or_else(|| forge_sync_error("missing native publication"))?;
                sync::mark_installed(db, &membership.group, &account, &generation).map_err(forge_sync_error)?;
                Ok(())
            }).map_err(storage)?;
            if recorded.is_none() { return Ok(None); }
            Ok(Some((lease, envelope, owner.admission_revision.fetch_add(1, Ordering::Relaxed) + 1)))
        }).await?;
        let Some((lease, envelope, revision)) = published else { return Ok(false); };
        {
            let _publication = self.admission_publication.lock();
            let mut state = self.state.lock();
            state.leases.observe(lease).map_err(|_| unavailable())?;
            if state.withdrawal_revisions.get(&id).is_none_or(|old| *old < revision) {
                state.withdrawal_revisions.insert(id.clone(), revision);
                state.withdrawn.remove(&id);
            }
            if replacement { state.revocations.remove(&id); }
            state.rejected.remove(&id);
            state.seen.insert(id.clone(), (envelope.version, envelope.author));
            state.material.insert(id, hash);
        }
        self.replica()?.wake();
        Ok(true)
    }

    async fn cleanup_revoked_forge(&self) -> Result<()> {
        let Ok(forge) = self.forge() else { return Ok(()); };
        let mut failure = None;
        for record in forge.sync_accounts().map_err(|_| unavailable())? {
            if record.state != ForgeAccountState::Revoked || self.state.lock().cleaned_forge.contains(&record.id) { continue; }
            let _guard = forge.sync_lock(&record.id).await;
            let Some(current) = forge.sync_account(&record.id).map_err(|_| unavailable())? else { continue; };
            if current.state != ForgeAccountState::Revoked { continue; }
            match forge.cleanup_revoked(&current).await {
                Ok(_) => { self.state.lock().cleaned_forge.insert(current.id); }
                Err(_) => { failure = Some(unavailable()); }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    async fn tick_forge(&self, recipients_changed: bool) -> Result<()> {
        let Ok(forge) = self.forge() else { return Ok(()); };
        let previous = self.state.lock().forge_renewal.clone();
        let mut held = BTreeMap::new();
        let mut due = Vec::new();
        for record in forge.sync_accounts().map_err(|_| unavailable())? {
            if record.scope != ForgeCredentialScope::Fleet { continue; }
            let _guard = forge.sync_lock(&record.id).await;
            let Some(record) = forge.sync_account(&record.id).map_err(|_| unavailable())? else { continue; };
            let id = AccountId::new(seal::forge_account_id(&record.id.0));
            if record.state != ForgeAccountState::Ready || record.scope != ForgeCredentialScope::Fleet {
                self.state.lock().revocations.remove(&id);
                continue;
            }
            let needs_revoke = self.state.lock().revocations.contains(&id);
            if needs_revoke {
                if !self.forge_may_refresh(&record) { self.takeover(&id, now_ms()).await?; }
                if !self.forge_may_refresh(&record) { self.state.lock().revocations.insert(id); continue; }
                // The lifecycle guard fences the native credential; capture its
                // lease before remote revocation so publication cannot adopt a
                // newer epoch after the await. The writer rechecks that lease.
                let epoch = RefreshGate::generation(self, &id);
                forge.sync_reject(&record.id, true).await.map_err(|_| unavailable())?;
                self.publish_rejection(&id, epoch, None).await?;
                self.state.lock().revocations.remove(&id);
                continue;
            }
            let Some(payload) = self.forge_payload(&record.id).await? else { continue; };
            let reenabling = self.state.lock().withdrawn.get(&id).is_some_and(|withdrawal| withdrawal.retain_local && withdrawal.operation.author == self.local);
            // Rotating grants are renewed ahead of expiry; a pending rotation's
            // unknown outcome needs sign-in, not another attempt.
            let renew_at = payload.secret.renew_at()
                .filter(|_| !payload.secret.refresh_pending && payload.secret.grant.is_some() && payload.secret.refresh.is_some());
            let expires_ms = payload.secret.expires_ms;
            let mut ask = false;
            if !reenabling && !self.forge_may_refresh(&record) {
                if let Some(expires) = expires_ms { self.takeover(&id, expires).await?; }
                if !self.forge_may_refresh(&record) {
                    // Another machine holds the lease: ask it once the renewal is
                    // overdue. This machine never asks itself after releasing.
                    if !self.state.lock().leases.get(id.as_str()).is_some_and(|lease| lease.holder != self.local) { continue; }
                    ask = true;
                }
            }
            if !ask && (reenabling || recipients_changed || self.state.lock().material.get(&id) != Some(&forge_fingerprint(&payload)?)) {
                self.publish_forge(payload, reenabling, None).await?;
            }
            if let Some(renew_at) = renew_at {
                let at = if ask {
                    renew_at.saturating_add(RENEWAL_REQUEST_GRACE_MS).min(expires_ms.unwrap_or(i64::MAX).saturating_sub(60_000))
                } else { renew_at };
                // A new credential has a new renewal point and restarts the backoff.
                let mut renewal = previous.get(&record.id).filter(|renewal| renewal.renew_at == at && renewal.ask == ask).copied()
                    .unwrap_or(ForgeRenewal { renew_at: at, retry_ms: 0, attempts: 0, ask });
                let now = now_ms();
                if now >= renewal.due_ms() && !self.forge_renewal_paused() {
                    renewal.retry_ms = now.saturating_add(renewal_backoff_ms(renewal.attempts));
                    renewal.attempts = renewal.attempts.saturating_add(1);
                    due.push((record.clone(), ask));
                }
                held.insert(record.id.clone(), renewal);
            }
        }
        self.state.lock().forge_renewal = held;
        // Renewal and requests wait on peers and the provider: they run outside
        // this pass and its account locks, joining any request-time single flight.
        let this = self.replica().ok().and_then(|replica| replica.secrets.get().cloned());
        for (record, ask) in due {
            let (forge, this) = (forge.clone(), this.clone());
            tokio::spawn(async move {
                let result = async {
                    if ask {
                        let Some(this) = this else { return Ok(()); };
                        // Renew here only after the holder released the right to this machine.
                        if this.negotiate(&record).await?.is_none() { return Ok(()); }
                    }
                    forge.renew_ahead(&record.origin, &record.id).await
                }.await;
                if let Err(error) = result {
                    crate::native_control::warn_limited("forge_renewal.ahead", &error.to_string(),
                        "fleet forge credential renewal ahead of expiry failed; retrying with backoff");
                }
            });
        }
        Ok(())
    }

    /// Asks the lease holder of an overdue or expiring fleet forge credential to
    /// renew it. The holder renews while it can reach the forge; otherwise it
    /// releases the renewal right to this machine, which takes it by claiming the
    /// next lease epoch. `Some(epoch)` when this machine now renews under that
    /// epoch. Only a machine that can reach the forge itself asks.
    pub(super) async fn negotiate(&self, record: &NativeForgeAccount) -> std::result::Result<Option<u64>, noli_forge::ForgeError> {
        let id = AccountId::new(seal::forge_account_id(&record.id.0));
        let Some(lease) = self.state.lock().leases.get(id.as_str()).cloned() else { return Ok(None); };
        if lease.holder == self.local { return Ok(None); }
        let forge = self.forge().map_err(|error| renewal_unavailable("forge_renewal.forge", error))?;
        forge.reachable(&record.origin).await?;
        let replica = self.replica().map_err(|error| renewal_unavailable("forge_renewal.replica", error))?;
        let decision = match replica.forge_renewal(&lease.holder, id.as_str(), lease.epoch).await {
            Ok(decision) => decision,
            // An unreachable or older holder leaves the lease where it is.
            Err(error) => {
                crate::native_control::warn_limited("forge_renewal.request", &error.to_string(), "the fleet forge refresh lease holder could not be asked to renew");
                return Ok(None);
            }
        };
        if decision != Some(ForgeRenewalDecision::Released) { return Ok(None); }
        self.claim_released(&id, &lease).await.map(Some).map_err(|error| renewal_unavailable("forge_renewal.claim", error))
    }

    /// Takes a released renewal right: claims the epoch after the released one,
    /// unless the lease moved meanwhile. Repeating it after success is a no-op.
    async fn claim_released(&self, id: &AccountId, released: &Lease) -> Result<u64> {
        let (account, holder, epoch) = (id.to_string(), released.holder.clone(), released.epoch);
        let lease = self.replica()?.transaction(move |db, membership, signer| {
            let next = epoch.checked_add(1).ok_or(ReplicaError::Invalid)?;
            match sync::leases(db, &membership.group)?.into_iter().find(|lease| lease.account_id == account) {
                Some(lease) if lease.holder == membership.local_author && lease.epoch == next => Ok(lease),
                Some(lease) if lease.holder == holder && lease.epoch == epoch => {
                    let claimed = Lease { account_id: account.clone(), holder: membership.local_author.clone(), epoch: next, granted_ms: now_ms(), ttl_ms: sync::lease::TTL_MS };
                    append(db, membership, signer, SecretOp::Lease(claimed.clone()))?;
                    Ok(claimed)
                }
                _ => Err(ReplicaError::Unauthorized),
            }
        }).await?;
        let epoch = lease.epoch;
        self.state.lock().leases.observe(lease).map_err(|_| unavailable())?;
        self.replica()?.wake();
        Ok(epoch)
    }

    /// Answers a paired machine asking this lease holder to renew a fleet forge
    /// credential. This machine renews while it can reach the forge; otherwise
    /// it durably releases the asked epoch to the first machine that asked, and
    /// never renews that epoch again (`forge_may_refresh`, `publish_forge`).
    pub(super) async fn renewal_request(&self, requester: &str, account_id: &str, epoch: u64) -> Result<ForgeRenewalDecision> {
        let id = AccountId::new(account_id);
        let native = native_id(&id).ok_or_else(|| Failure::input("gateway.forge_renewal_account", "Name a fleet forge account."))?;
        // Only a machine that receives this credential may ask about it.
        if requester == self.local || !self.state.lock().recipients.contains_key(requester) {
            return Err(Failure::other(noli_ui_api::ErrorClass::Auth, "gateway.forge_renewal_denied", "Only a recipient of this fleet credential may ask about its renewal."));
        }
        let forge = self.forge()?;
        let ready = forge.sync_account(&native).map_err(|_| unavailable())?
            .filter(|record| record.scope == ForgeCredentialScope::Fleet && record.state == ForgeAccountState::Ready);
        let Some(record) = ready else { return Ok(ForgeRenewalDecision::Stale); };
        if let Some(decision) = self.renewal_decided(&id, requester, epoch) { return Ok(decision); }
        if forge.renewing(&native) { return Ok(ForgeRenewalDecision::Renewing); }
        if forge.reachable(&record.origin).await.is_ok() {
            let (forge, origin) = (forge.clone(), record.origin.clone());
            tokio::spawn(async move {
                if let Err(error) = forge.renew_ahead(&origin, &native).await {
                    crate::native_control::warn_limited("forge_renewal.requested", &error.to_string(),
                        "fleet forge credential renewal a peer asked for failed");
                }
            });
            return Ok(ForgeRenewalDecision::Renewing);
        }
        // This machine cannot reach the forge: hand the right to the asking one.
        let _guard = forge.sync_lock(&native).await;
        if let Some(decision) = self.renewal_decided(&id, requester, epoch) { return Ok(decision); }
        if forge.renewing(&native) { return Ok(ForgeRenewalDecision::Renewing); }
        let release = sync::LeaseRelease { account_id: id.to_string(), epoch, released_to: requester.into(), released_ms: now_ms() };
        let stored = release.clone();
        let recorded = self.replica()?.transaction(move |db, membership, _| {
            let held = sync::leases(db, &membership.group)?.iter().any(|lease| lease.account_id == stored.account_id
                && lease.holder == membership.local_author && lease.epoch == stored.epoch);
            if held { sync::release_lease(db, &membership.group, &stored)?; }
            Ok(held)
        }).await?;
        if !recorded { return Ok(ForgeRenewalDecision::Stale); }
        self.state.lock().released.insert(id, release);
        Ok(ForgeRenewalDecision::Released)
    }

    /// The answer already fixed by this machine's lease view, if any.
    fn renewal_decided(&self, id: &AccountId, requester: &str, epoch: u64) -> Option<ForgeRenewalDecision> {
        let state = self.state.lock();
        let Some(lease) = state.leases.get(id.as_str()) else { return Some(ForgeRenewalDecision::Stale); };
        if lease.holder != self.local || lease.epoch != epoch { return Some(ForgeRenewalDecision::Stale); }
        state.released.get(id).filter(|release| release.epoch >= epoch).map(|release|
            if release.released_to == requester { ForgeRenewalDecision::Released } else { ForgeRenewalDecision::Renewing })
    }

    async fn publish_rejection(&self, id: &AccountId, epoch: u64, valid: Option<noli_gateway::auth::RejectionCheck>) -> Result<()> {
        let account = id.to_string();
        self.replica()?.transaction(move |db, membership, signer| {
            if valid.as_ref().is_some_and(|valid| !valid()) { return Err(ReplicaError::Unauthorized); }
            sync::apply_pending(db, membership)?;
            if sync::leases(db, &membership.group)?.iter().any(|lease| lease.account_id == account
                && (lease.epoch != epoch || lease.holder != membership.local_author))
                || sync::withdrawal(db, &membership.group, &account)?.is_some_and(|withdrawal| withdrawal.version.epoch >= epoch)
            {
                return Err(ReplicaError::Unauthorized);
            }
            let sequence = sync::head(db, &membership.group, &account)?.map_or(Ok(1), |head| head.version.sequence.checked_add(1).ok_or(ReplicaError::Invalid))?;
            append(db, membership, signer, SecretOp::NeedsSignIn { account_id: account, version: Version { epoch, sequence }, holder: membership.local_author.clone() })
        }).await?;
        self.replica()?.wake();
        Ok(())
    }
}

#[async_trait]
impl ForgeSecretSync for SecretSync {
    async fn saved(&self, account: &NativeForgeAccount, secret: &ForgeSecret, origin: &noli_ui_api::ForgeOrigin) -> std::result::Result<(), noli_forge::ForgeError> {
        if account.scope == ForgeCredentialScope::ThisMachine {
            let id = AccountId::new(seal::forge_account_id(&account.id.0));
            let mut state = self.state.lock();
            state.rejected.remove(&id);
            state.revocations.remove(&id);
            state.material.remove(&id);
            return Ok(());
        }
        if !self.active.load(Ordering::Acquire) { self.replica().map_err(forge_sync_error)?.wake(); return Ok(()); }
        let payload = self.forge().map_err(forge_sync_error)?.sync_payload_with_secret(account.clone(), secret.clone(), &self.local, origin.clone())?;
        if !self.retry_on_error(self.publish_forge(payload, true, None).await).map_err(forge_sync_error)? { return Err(forge_sync_error("stale account")); }
        Ok(())
    }

    async fn withdraw(&self, account: &ForgeAccountId, retain_local: bool) -> std::result::Result<(), noli_forge::ForgeError> {
        let id = AccountId::new(seal::forge_account_id(&account.0));
        // Any failure leaves the withdrawal/cleanup to the next idle tick.
        let result = async {
            let Some((withdrawal, revision)) = self.withdraw_record(&id, retain_local).await.map_err(forge_sync_error)? else { return Ok(()); };
            if retain_local && !withdrawal.retain_local { return Err(forge_sync_error("permanently withdrawn")); }
            self.publish_withdrawals(revision, [(Some(withdrawal), true)]);
            self.replica().map_err(forge_sync_error)?.wake();
            Ok(())
        }.await;
        self.retry_on_error(result)
    }

    fn cleanup_failed(&self, account: &ForgeAccountId) {
        // The next idle tick reruns revoked-account cleanup for this account.
        self.state.lock().cleaned_forge.remove(account);
        self.retry.store(true, Ordering::Release);
    }

    fn may_access(&self, account: &NativeForgeAccount) -> bool {
        if !self.startup_fences_loaded.load(Ordering::Acquire) && !self.active.load(Ordering::Acquire) { return false; }
        if account.scope == ForgeCredentialScope::Fleet && !self.active.load(Ordering::Acquire)
            && (account.source_machine.is_some() || self.replica.upgrade().is_none_or(|replica| replica.paired())) { return false; }
        let id = AccountId::new(seal::forge_account_id(&account.id.0));
        let state = self.state.lock();
        if state.revocations.contains(&id) || state.rejected.contains(&id) { return false; }
        state.withdrawn.get(&id).is_none_or(|withdrawal| withdrawal.retain_local && withdrawal.operation.author == self.local && account.scope == ForgeCredentialScope::ThisMachine)
    }

    async fn before_refresh(&self, account: &NativeForgeAccount, ahead: bool) -> std::result::Result<Option<u64>, noli_forge::ForgeError> {
        let replica = self.replica().map_err(|error| renewal_unavailable("forge_renewal.replica", error))?;
        if !self.active.load(Ordering::Acquire) && !replica.paired() && account.source_machine.is_none() && ForgeSecretSync::may_access(self, account) { return Ok(Some(1)); }
        replica.pull_secrets().await.map_err(|error| renewal_unavailable("forge_renewal.pull", error))?;
        self.observe_leases().await.map_err(|error| renewal_unavailable("forge_renewal.leases", error))?;
        let forge = self.forge().map_err(|error| renewal_unavailable("forge_renewal.forge", error))?;
        let guard = forge.sync_lock(&account.id).await;
        let key = self.initialize().await.map_err(|error| renewal_unavailable("forge_renewal.key", error))?;
        self.install_forge(&account.id, key).await.map_err(|error| renewal_unavailable("forge_renewal.install", error))?;
        let Some(payload) = self.forge_payload(&account.id).await.map_err(|error| renewal_unavailable("forge_renewal.payload", error))? else { return Err(fleet_access_withdrawn()); };
        if payload.secret.refresh_pending { return Err(noli_forge::ForgeError::Auth("A previous fleet token rotation has an unknown outcome. Reconnect this account.".into())); }
        // The installed credential, possibly the lease holder's replacement, may need nothing more.
        let now = now_ms();
        let usable = payload.secret.usable(now);
        if usable && !(ahead && payload.secret.renew_at().is_some_and(|at| now >= at)) { return Ok(None); }
        let id = AccountId::new(seal::forge_account_id(&account.id.0));
        self.takeover(&id, payload.secret.expires_ms.unwrap_or(0)).await.map_err(|error| renewal_unavailable("forge_renewal.takeover", error))?;
        if !ForgeSecretSync::may_access(self, &payload.account) {
            return Err(if self.active.load(Ordering::Acquire) { fleet_access_withdrawn() } else { renewal_unavailable("forge_renewal.admission", "credential sync admission is pending") });
        }
        if !self.forge_may_refresh(&payload.account) {
            // Recipients keep using their copy; only its expiry waits for the holder.
            if usable { return Ok(None); }
            // Expiring under another machine's lease: negotiate which machine
            // renews. Peer and forge round trips never hold the account lock.
            drop(guard);
            if let Some(epoch) = self.negotiate(&payload.account).await? { return Ok(Some(epoch)); }
            let holder = self.state.lock().leases.get(id.as_str()).map(|lease| lease.holder.clone());
            return Err(awaiting_lease_holder(&id, holder.as_deref()));
        }
        Ok(Some(self.state.lock().leases.get(id.as_str()).map_or(1, |lease| lease.epoch)))
    }

    async fn commit_refresh(&self, account: &NativeForgeAccount, origin: &noli_ui_api::ForgeOrigin, epoch: u64, expected: &str, replacement: &str) -> std::result::Result<bool, noli_forge::ForgeError> {
        let forge = self.forge().map_err(|error| renewal_unavailable("forge_renewal.forge", error))?;
        let _guard = forge.sync_lock(&account.id).await;
        if !self.active.load(Ordering::Acquire) && !self.replica().map_err(|error| renewal_unavailable("forge_renewal.replica", error))?.paired() && account.source_machine.is_none() && epoch == 1 && ForgeSecretSync::may_access(self, account) {
            let observed = account.clone(); let origin = origin.clone(); let expected = Zeroizing::new(expected.to_owned()); let replacement = Zeroizing::new(replacement.to_owned());
            return tokio::task::spawn_blocking(move || forge.sync_commit(&observed, &origin, &expected, &replacement)).await.map_err(forge_sync_error)?;
        }
        let payload = forge.sync_payload_with_secret(account.clone(), ForgeSecret::decode(replacement)?, &self.local, origin.clone())?;
        let published = self.publish_forge(payload, false, Some((epoch, Zeroizing::new(expected.to_owned()), Zeroizing::new(replacement.to_owned())))).await;
        self.retry_on_error(published).map_err(|error| renewal_unavailable("forge_renewal.commit", error))
    }

    async fn rejected(&self, account: &NativeForgeAccount) -> std::result::Result<(), noli_forge::ForgeError> {
        if self.active.load(Ordering::Acquire) && self.forge_may_refresh(account) {
            let id = AccountId::new(seal::forge_account_id(&account.id.0));
            let published = self.publish_rejection(&id, RefreshGate::generation(self, &id), None).await;
            self.retry_on_error(published).map_err(forge_sync_error)?;
        }
        Ok(())
    }
}

impl SecretSync {
    async fn withdraw_record(&self, account: &AccountId, retain_local: bool) -> Result<Option<(sync::Withdrawal, u64)>> {
        let id = account.to_string();
        let owner = self.replica()?.secrets.get().cloned().ok_or_else(unavailable)?;
        self.replica()?.transaction(move |db, membership, signer| {
            let snapshot = |withdrawal| Some((withdrawal, owner.admission_revision.fetch_add(1, Ordering::Relaxed) + 1));
            sync::apply_pending(db, membership)?;
            let old = sync::withdrawal(db, &membership.group, &id)?;
            // An authenticated permanent tombstone already fulfills withdrawal,
            // including one issued by another machine. Never mint a replacement.
            if let Some(old) = old.as_ref() && !old.retain_local { return Ok(snapshot(old.clone())); }
            let head = sync::head_id(db, &membership.group, &id)?;
            let generation = if let Some(head) = head { head }
                else if let Some(old) = old.as_ref() {
                    if old.operation.author != membership.local_author { return Err(ReplicaError::Unauthorized); }
                    sync::withdrawn_generation(db, old)?
                } else { return Ok(None); };
            if let Some(old) = old.as_ref() && retain_local && old.operation.author == membership.local_author && sync::head(db, &membership.group, &id)?.is_none() {
                return Ok(snapshot(old.clone()));
            }
            let epoch = sync::leases(db, &membership.group)?.iter().filter(|lease| lease.account_id == id).map(|lease| lease.epoch)
                .chain(old.iter().map(|withdrawal| withdrawal.version.epoch)).max().unwrap_or(0).checked_add(1).ok_or(ReplicaError::Invalid)?;
            append(db, membership, signer, SecretOp::Withdraw { account_id: id.clone(), version: Version { epoch, sequence: 1 }, retain_local, generation: Some(generation) })?;
            Ok(sync::withdrawal(db, &membership.group, &id)?.and_then(snapshot))
        }).await
    }
}

fn native_fences(db: &Connection, membership: &Authority) -> noli_gateway::replica::Result<(BTreeSet<AccountId>, BTreeSet<AccountId>, InferenceAdmission)> {
    let recipients = sync::recipients(db, membership)?;
    let mut rejected = BTreeSet::new();
    let mut revoked = BTreeSet::new();
    let mut admission = InferenceAdmission::new(&recipients, &membership.local_author);
    let mut query = db.prepare("SELECT envelope_json FROM secret_sync_heads WHERE group_id=?1")?;
    for value in query.query_map([&membership.group], |row| row.get::<_, String>(0))? {
        let head: SecretEnvelope = serde_json::from_str(&value?)?;
        if !head.account_id.starts_with("forge:") {
            admission.observe(&head, &recipients, &membership.local_author);
            continue;
        }
        if failed_status(db, membership, &head)? { rejected.insert(AccountId::new(&head.account_id)); }
        if head.recipients.iter().any(|recipient| !recipients.contains_key(&recipient.instance_id)) { revoked.insert(AccountId::new(&head.account_id)); }
    }
    Ok((rejected, revoked, admission))
}

impl SecretSync {
    fn observe_inference_admission(&self, admission: InferenceAdmission) {
        let _publication = self.admission_publication.lock();
        let accounts = self.accounts.upgrade();
        let lost = {
            let mut state = self.state.lock();
            // Both producers sequence snapshots inside the same writer. A slow
            // continuation must neither restore revoked membership nor cancel
            // authority restored by a newer snapshot.
            if admission.revision <= state.admission.revision { return; }
            if state.admission.local == admission.local && state.admission.shared == admission.shared {
                state.admission = admission;
                return;
            }
            let can_revoke = state.admission.local
                && (!admission.local || !state.admission.shared.is_subset(&admission.shared));
            let lost: Vec<_> = if can_revoke {
                accounts.as_ref().map(|accounts| accounts.accounts.list().into_iter()
                    .filter(|record| record.sync == SecretSyncScope::Fleet
                        // Withdrawal already published either the hard stop or
                        // the author's continuing private authority.
                        && !state.withdrawn.contains_key(&record.id)
                        && state.admission.allows(record, &self.local)
                        && !admission.allows(record, &self.local))
                    .map(|record| record.id).collect()).unwrap_or_default()
            } else { Vec::new() };
            state.admission = admission;
            lost
        };
        if let Some(accounts) = accounts {
            // Observers perform bounded cancellation only: no I/O, await or
            // account locks. Release state first so they may read admission,
            // but keep publication ordered until every hard-stop is delivered.
            // Vault/row cleanup may fail or wait; lost authority cannot drain.
            for id in lost { accounts.access.removed(&id); }
            accounts.access.credentials_changed();
        }
    }

    fn observe_forge_fences(&self, rejected: BTreeSet<AccountId>, revoked: BTreeSet<AccountId>) {
        let mut state = self.state.lock();
        if let Ok(forge) = self.forge() {
            for id in rejected.difference(&state.rejected).chain(revoked.difference(&state.revocations)) {
                if let Some(native) = native_id(id) { forge.account_changed(&native); }
            }
        }
        state.rejected.extend(rejected);
        state.revocations.extend(revoked);
    }
}
