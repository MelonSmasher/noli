//! Server-local desired state and recoverable materialization into OMP's native persistent
//! configuration. Writes use the exact official registry/native locks; editor revisions also
//! bind to filesystem generations without retaining credentials or credential-derived digests.
use crate::native_schema::{
    NATIVE_SETTINGS_DRIVER, NativeDefinition, NativeSettingsTarget, applicability, category,
    common, contains_sensitive, portable_value, sensitive_key,
};
use crate::native_sync::{DesiredValue, NativeSyncEnvelope, NativeSyncIdentity, NativeSyncState};
use noli_platform::fs::Stamp;
use noli_ui_api::{
    NativeSetting, NativeSettingCandidate, NativeSettingChange, NativeSettingScope,
    NativeSettingsSnapshot, NativeSyncStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub type Result<T, E = String> = std::result::Result<T, E>;
#[path = "skill_operations.rs"]
pub(crate) mod skill_operations;

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct ProfileState {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    skill_operations: BTreeMap<String, skill_operations::SkillOperation>,
    machine: BTreeMap<String, DesiredValue>,
    /// Last native value accepted/written for each managed path, never credentials.
    materialized: BTreeMap<String, Option<Value>>,
    pending: BTreeSet<String>,
    errors: BTreeMap<String, String>,
    fingerprint: String,
    #[serde(default)]
    runtime_version: Option<String>,
    #[serde(default)]
    schema_fingerprint: String,
    /// Opaque filesystem identity, never a digest of native configuration contents.
    #[serde(default)]
    native_generation: Option<NativeGeneration>,
    /// Accepted saves awaiting background validation; they become machine
    /// desired state or a signed Global operation only once the SDK accepts them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    staged: BTreeMap<String, StagedChange>,
    /// Accepted saves the installed validator rejected, with the submitted value so
    /// the editor can recover it. Reported per key without blocking new sessions;
    /// cleared by the next accepted save of that key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    rejected: BTreeMap<String, RejectedChange>,
    /// Local OMP answers stay local and remain visible in General > Privacy.
    #[serde(default)]
    adopted_consent: bool,
    /// Explicit saves remain blocking through validation and materialization retries.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    explicit_pending: BTreeSet<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RejectedChange {
    error: String,
    change: StagedChange,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct StagedChange {
    global: bool,
    desired: DesiredValue,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Acceptance {
    Apply { global: bool },
    Resolve,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct State {
    format: u32,
    revision: String,
    profiles: BTreeMap<String, ProfileState>,
    pub(crate) sync: NativeSyncState,
    #[serde(default)]
    pub(crate) preferences: crate::noli_preferences::PreferencesState,
    /// Pairing-derived Gateway membership; does not authorize native settings/content.
    /// Its journal carries only fleet machine-icon preferences, which ride pairing.
    #[serde(default)]
    gateway_sync: Option<NativeSyncState>,
    /// Host decisions admitting incoming controllers to the Gateway replica.
    gateway_replicas: BTreeMap<String, ReplicaApproval>,
    #[serde(skip)]
    active_environment: Option<String>,
    #[serde(skip)]
    pub(crate) epoch: u64,
    #[serde(skip)]
    active_epoch: u64,
    /// Only replica approvals invalidate Mesh observations, not native sync traffic.
    #[serde(skip)]
    pairing_epoch: u64,
}

pub struct NativeSettingsStore {
    path: PathBuf,
    pub(crate) state: std::sync::Arc<tokio::sync::Mutex<State>>,
    /// Serialize native side effects, not status, membership or desired-state reads/writes.
    native_gate: tokio::sync::Mutex<()>,
    pub(crate) skill_executor: std::sync::atomic::AtomicBool,
    pub(crate) content: crate::native_content::NativeContentStore,
    metadata: std::sync::Mutex<BTreeMap<String, CachedMetadata>>,
    /// Per-profile background retry state; see `RefreshMode::Background`.
    retry: parking_lot::Mutex<BTreeMap<String, RetryBackoff>>,
    replication_revision: tokio::sync::watch::Sender<u64>,
    preference_updates: tokio::sync::watch::Sender<u64>,
    gateway: std::sync::Arc<GatewayFence>,
    /// Serializes every mutation of `state`, in memory or on disk: one writer
    /// at a time. A writer takes it before `state` and holds it for its whole
    /// state operation; readers take only `state`. `revoke` releases `state`
    /// while it persists, so `status()` never waits for its fsync.
    pub(crate) writer: std::sync::Arc<tokio::sync::Mutex<()>>,
    #[cfg(test)]
    pub(crate) persist_fault: std::sync::atomic::AtomicU8,
    /// Blocks the next state persistence until signalled, its sender dropped
    /// (a failed test) or 30 s pass, wherever it runs.
    #[cfg(test)]
    pub(crate) persist_hold: parking_lot::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// Counts persist holds that have started waiting.
    #[cfg(test)]
    pub(crate) holds_reached: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Pauses the next preference projection right after its Core settings read.
    #[cfg(test)]
    pub(crate) projection_hold: parking_lot::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
}

/// Test probe: per state file, the threads that read it back after a failed persist.
#[cfg(test)]
static RECOVERY_THREADS: parking_lot::Mutex<Vec<(PathBuf, std::thread::ThreadId)>> =
    parking_lot::Mutex::new(Vec::new());
/// Test probe: for state files a test registered, every state written, in order.
#[cfg(test)]
static PERSISTED: std::sync::LazyLock<parking_lot::Mutex<BTreeMap<PathBuf, Vec<State>>>> =
    std::sync::LazyLock::new(Default::default);

impl std::fmt::Debug for NativeSettingsStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeSettingsStore")
            .finish_non_exhaustive()
    }
}

/// Authorization-only Gateway membership: identity, group and grant bindings.
/// It never carries journal operations, receipts or delivery status.
#[derive(Clone)]
pub(crate) struct GatewayMembership {
    pub(crate) instance_id: String,
    pub(crate) group_id: Option<String>,
    pub(crate) grants: BTreeMap<String, GatewayGrant>,
    signer: std::result::Result<ed25519_dalek::SigningKey, String>,
}

#[derive(Clone, PartialEq)]
pub(crate) struct GatewayGrant {
    pub(crate) transport_id: String,
    pub(crate) identity: NativeSyncIdentity,
    pub(crate) group_id: String,
    pub(crate) revoked: bool,
}

impl GatewayMembership {
    fn of(sync: &NativeSyncState) -> Self {
        Self {
            instance_id: sync.instance_id.clone(),
            group_id: sync.group_id.clone(),
            grants: sync
                .grants
                .iter()
                .map(|(transport, grant)| {
                    (
                        transport.clone(),
                        GatewayGrant {
                            transport_id: grant.transport_id.clone(),
                            identity: grant.identity.clone(),
                            group_id: grant.group_id.clone(),
                            revoked: grant.revoked,
                        },
                    )
                })
                .collect(),
            signer: sync.signer(),
        }
    }
    /// Compares authorization fields in place, without allocating. The signing
    /// seed is fixed for an instance identity, which is compared.
    fn matches(&self, sync: &NativeSyncState) -> bool {
        self.instance_id == sync.instance_id
            && self.group_id == sync.group_id
            && self.grants.len() == sync.grants.len()
            && self
                .grants
                .iter()
                .zip(&sync.grants)
                .all(|((transport, mine), (other, grant))| {
                    transport == other
                        && mine.transport_id == grant.transport_id
                        && mine.identity == grant.identity
                        && mine.group_id == grant.group_id
                        && mine.revoked == grant.revoked
                })
    }
    pub(crate) fn signer(&self) -> std::result::Result<ed25519_dalek::SigningKey, String> {
        self.signer.clone()
    }
    /// Same rule as [`NativeSyncState::check_peer`].
    pub(crate) fn check_peer(&self, peer: &str) -> std::result::Result<&GatewayGrant, String> {
        self.grants
            .get(peer)
            .filter(|grant| !grant.revoked && self.group_id.as_ref() == Some(&grant.group_id))
            .ok_or_else(|| "This peer is not authorized for settings synchronization.".into())
    }
}

/// The host's decision that one incoming Mesh controller grant may join the
/// Gateway replica, which carries fleet credentials, policy, usage and
/// telemetry. Outgoing servers need none: this host chose to pair with them.
/// Only the host's own choice for an existing grant can create a decision.
/// Revoked and re-paired controllers need a new decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReplicaApproval {
    /// The Mesh grant generation this decision covers.
    pub(crate) generation: String,
}

/// One incoming controller grant as the Mesh helper reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MeshGrant {
    pub(crate) generation: String,
}

/// Whether a decision covers this exact controller grant.
pub(crate) fn approval_admits(approval: &ReplicaApproval, grant: &MeshGrant) -> bool {
    !grant.generation.is_empty() && approval.generation == grant.generation
}

/// The peers that may replicate with this host: every outgoing server, plus
/// each incoming controller whose current grant the host's decision covers.
/// Never consults anything the peer sent.
pub(crate) fn replica_peers(
    approvals: &BTreeMap<String, ReplicaApproval>,
    servers: &BTreeSet<String>,
    controllers: &BTreeMap<String, MeshGrant>,
) -> BTreeSet<String> {
    let mut replicas = servers.clone();
    for (id, grant) in controllers {
        if approvals
            .get(id)
            .is_some_and(|approval| approval_admits(approval, grant))
        {
            replicas.insert(id.clone());
        }
    }
    replicas
}

/// Whether a decision is kept: it covers the controller's current grant.
/// Without a grant (unpaired) or with a different one (re-paired), it is dropped.
fn approval_live(approval: &ReplicaApproval, grant: Option<&MeshGrant>) -> bool {
    grant.is_some_and(|grant| approval_admits(approval, grant))
}

/// Whether [`settle_approvals`] would change anything; allocation-free.
fn approvals_stale(
    approvals: &BTreeMap<String, ReplicaApproval>,
    controllers: &BTreeMap<String, MeshGrant>,
) -> bool {
    approvals
        .iter()
        .any(|(id, approval)| !approval_live(approval, controllers.get(id)))
}

/// Drops decisions for revoked or re-paired controllers.
fn settle_approvals(
    approvals: &mut BTreeMap<String, ReplicaApproval>,
    controllers: &BTreeMap<String, MeshGrant>,
) {
    approvals.retain(|id, approval| approval_live(approval, controllers.get(id)));
}

/// Orders Gateway membership changes against Gateway writer jobs without the
/// settings lock (PERFORMANCE.md §3).
///
/// Each membership change publishes a new generation. A job registers under
/// the generation it read, for its own duration only. A membership change
/// releases the settings lock first, then waits until the generations before
/// it have no registered jobs; jobs of the new generation never delay it.
struct GatewayFence {
    current: parking_lot::Mutex<FenceState>,
    drained: tokio::sync::watch::Sender<u64>,
    #[cfg(test)]
    builds: std::sync::atomic::AtomicUsize,
}

struct FenceState {
    generation: u64,
    membership: std::sync::Arc<GatewayMembership>,
    active: BTreeMap<u64, usize>,
}

impl GatewayFence {
    fn new(state: &State) -> Self {
        Self {
            current: parking_lot::Mutex::new(FenceState {
                generation: 0,
                membership: std::sync::Arc::new(GatewayMembership::of(gateway_membership(state))),
                active: BTreeMap::new(),
            }),
            drained: tokio::sync::watch::channel(0).0,
            #[cfg(test)]
            builds: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    /// Called with the settings guard after every publication; rebuilds only
    /// when an authorization field changed. Never waits.
    fn observe(&self, state: &State) {
        let sync = gateway_membership(state);
        let mut current = self.current.lock();
        if current.membership.matches(sync) {
            return;
        }
        #[cfg(test)]
        self.builds
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        current.membership = std::sync::Arc::new(GatewayMembership::of(sync));
        current.generation += 1;
    }
    fn register(&self) -> (u64, std::sync::Arc<GatewayMembership>) {
        let mut current = self.current.lock();
        let generation = current.generation;
        *current.active.entry(generation).or_default() += 1;
        (generation, current.membership.clone())
    }
    fn release(&self, generation: u64) {
        let mut current = self.current.lock();
        if let std::collections::btree_map::Entry::Occupied(mut entry) =
            current.active.entry(generation)
        {
            *entry.get_mut() -= 1;
            if *entry.get() == 0 {
                entry.remove();
                drop(current);
                self.drained
                    .send_modify(|count| *count = count.wrapping_add(1));
            }
        }
    }
    /// Waits until no job registered before generation `target` remains. Jobs
    /// of `target` or later (including later publications') never delay it.
    async fn settled(&self, target: u64) {
        let mut drained = self.drained.subscribe();
        loop {
            {
                let current = self.current.lock();
                if current.active.range(..target).next().is_none() {
                    return;
                }
            }
            if drained.changed().await.is_err() {
                return;
            }
        }
    }
}

fn gateway_membership(state: &State) -> &NativeSyncState {
    state.gateway_sync.as_ref().unwrap_or(&state.sync)
}

impl State {
    /// Fleet machine icons replicate between paired machines, not through the
    /// opt-in settings-sync group. `None` until this machine has a Gateway group.
    pub(crate) fn machine_icon_journal(&self) -> Option<&NativeSyncState> {
        self.gateway_sync
            .as_ref()
            .filter(|journal| journal.group_id.is_some())
    }
    pub(crate) fn machine_icon_journal_mut(&mut self) -> Option<&mut NativeSyncState> {
        self.gateway_sync
            .as_mut()
            .filter(|journal| journal.group_id.is_some())
    }
}

/// Per-peer delivery of fleet machine icons over Gateway pairing.
pub(crate) fn machine_icon_sync_status(state: &State) -> NativeSyncStatus {
    state
        .machine_icon_journal()
        .map(NativeSyncState::status)
        .unwrap_or_default()
}

struct FenceTicket<'a>(&'a GatewayFence, u64);
impl Drop for FenceTicket<'_> {
    fn drop(&mut self) {
        self.0.release(self.1);
    }
}

/// Selection identity deliberately excludes the launcher and its activation lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeTargetIdentity {
    profile: String,
    runtime_version: Option<String>,
    agent_dir: PathBuf,
    cwd: PathBuf,
    sdk_root: PathBuf,
    locks: BTreeMap<String, String>,
}
impl NativeTargetIdentity {
    pub(crate) fn of(target: &NativeSettingsTarget) -> Self {
        Self {
            profile: target.profile_id.clone(),
            runtime_version: target.runtime_version.clone(),
            agent_dir: target.agent_dir.clone(),
            cwd: target.cwd.clone(),
            sdk_root: target.sdk_root.clone(),
            locks: target.locks.clone(),
        }
    }
}
struct CachedMetadata {
    identity: NativeTargetIdentity,
    definitions: Vec<NativeDefinition>,
    generation: NativeGeneration,
    secondary_generation: BTreeMap<PathBuf, Option<NativeFileGeneration>>,
    read_at: tokio::time::Instant,
}
/// A failed or still-incompatible background refresh is retried only after this
/// deadline, unless desired state, the native files or the runtime selection
/// changed first.
struct RetryBackoff {
    revision: String,
    runtime: String,
    generation: NativeGeneration,
    secondary_generation: BTreeMap<PathBuf, Option<NativeFileGeneration>>,
    failures: u32,
    next: tokio::time::Instant,
}
const RETRY_BASE: std::time::Duration = std::time::Duration::from_secs(10);
const RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(3600);
fn retry_delay(failures: u32) -> std::time::Duration {
    RETRY_BASE
        .saturating_mul(1 << failures.saturating_sub(1).min(9))
        .min(RETRY_MAX)
}
/// Who asked for a refresh. Interactive callers (settings reads, launches, saves)
/// rediscover after a minute and retry pending keys at once. The periodic loop and
/// mesh receipts run SDK work only when native files or desired state changed, or
/// when a failed retry's backoff expired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefreshMode {
    Forced,
    Interactive,
    Background,
}
pub(crate) enum SettingsRefresh {
    Cached(NativeSettingsSnapshot),
    /// Background refresh found nothing to do; no snapshot was rendered.
    Unchanged,
    Discover(RefreshTicket),
}
pub(crate) struct RefreshTicket {
    identity: NativeTargetIdentity,
    revision: String,
    epoch: u64,
    active_environment: Option<String>,
    active_epoch: u64,
    generation: NativeGeneration,
    secondary_generation: BTreeMap<PathBuf, Option<NativeFileGeneration>>,
    attempt: RefreshAttempt,
}
/// The pending intents a refresh attempt set out to apply. A terminal failure is
/// recorded only against keys whose intent is still the one attempted.
#[derive(Clone)]
pub(crate) struct RefreshAttempt {
    profile: String,
    intents: BTreeMap<String, String>,
}
impl RefreshTicket {
    pub(crate) fn attempt(&self) -> RefreshAttempt {
        self.attempt.clone()
    }
}
/// Identity of what a pending key is meant to become: its staged save, machine
/// override and Global candidate heads.
fn intent(state: &State, profile: &str, key: &str) -> String {
    let p = state.profiles.get(profile);
    let heads: Vec<_> = global_candidates(state, profile, key)
        .into_iter()
        .map(|op| &op.id)
        .collect();
    serde_json::to_string(&(
        p.and_then(|p| p.staged.get(key)),
        p.and_then(|p| p.machine.get(key)),
        heads,
    ))
    .unwrap_or_default()
}
fn attempt(state: &State, profile: &str) -> RefreshAttempt {
    let intents = state
        .profiles
        .get(profile)
        .map(|p| {
            p.pending
                .iter()
                .map(|key| (key.clone(), intent(state, profile, key)))
                .collect()
        })
        .unwrap_or_default();
    RefreshAttempt {
        profile: profile.into(),
        intents,
    }
}
/// Errors that mean the attempt raced a newer change; the newer change's own
/// refresh retries, so these are not recorded against any key.
fn stale_attempt(error: &str) -> bool {
    error.contains("refresh before saving") || error.contains("refresh again")
}
const ATTEMPT_FAILED: &str =
    "Native settings could not be applied; desired state is retained for retry.";
const DRIFT_ERROR: &str =
    "Native file drift detected; refresh and explicitly save to adopt or replace it.";
const CONSENT_KEY: &str = "dev.autoqaConsent";
pub(crate) struct SettingsObservation {
    ticket: RefreshTicket,
    definitions: Vec<NativeDefinition>,
    generation: NativeGeneration,
    secondary_generation: BTreeMap<PathBuf, Option<NativeFileGeneration>>,
}

fn sanitized_definitions(defs: &[NativeDefinition]) -> Vec<NativeDefinition> {
    defs.iter()
        .filter(|def| def.key != "skills.customDirectories")
        .map(|def| {
            let mut safe = def.clone();
            if secret(def) {
                safe.credential = true;
                safe.default = None;
                safe.effective = None;
                safe.saved = None;
                safe.choices.clear();
            } else {
                safe.choices.retain(|value| !contains_sensitive(value));
                if safe.default.as_ref().is_some_and(contains_sensitive) {
                    safe.default = None;
                }
            }
            safe
        })
        .collect()
}
fn revision() -> String {
    uuid::Uuid::now_v7().to_string()
}
pub(crate) fn sync_status(state: &State) -> NativeSyncStatus {
    let mut status = state.sync.status();
    status.pending_profiles = state
        .profiles
        .iter()
        .filter(|(_, p)| !p.pending.is_empty() || !p.errors.is_empty())
        .map(|(id, _)| id.clone())
        .collect();
    status.pending_keys = state
        .profiles
        .iter()
        .flat_map(|(profile, p)| p.pending.iter().map(move |key| format!("{profile}:{key}")))
        .collect();
    status.application_errors = state
        .profiles
        .iter()
        .flat_map(|(profile, p)| {
            p.errors
                .iter()
                .chain(
                    p.rejected
                        .iter()
                        .map(|(key, rejected)| (key, &rejected.error)),
                )
                .map(move |(key, error)| (format!("{profile}:{key}"), error.clone()))
        })
        .collect();
    for (profile, p) in &state.profiles {
        if p.fingerprint.is_empty() && !p.pending.is_empty() {
            status.application_errors.entry(profile.clone()).or_insert_with(||"The retained native state has not been provisioned on this machine; no other environment was modified.".into());
        }
    }
    status
}
fn snapshot_changed(before: &State, after: &State, profile: &str) -> bool {
    before.profiles.get(profile) != after.profiles.get(profile)
}
fn lock_reason<'a>(target: &'a NativeSettingsTarget, key: &str) -> Option<&'a str> {
    lock_reason_for(&target.locks, key)
}
fn lock_reason_for<'a>(locks: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    if key == "skills.customDirectories" || key == "skills" {
        return Some("Managed by Noli Skills");
    }
    if (key == "modelRoles" || key.starts_with("modelRoles.")) && key != "modelRoles.web"
        || key == "retry"
        || key.starts_with("retry.")
        || matches!(
            key,
            "defaultThinkingLevel"
                | "enabledModels"
                | "enabledProviders"
                | "disabledProviders"
                | "prewalk.enabled"
        )
    {
        return Some("Managed by Noli routing");
    }
    if [
        "setupVersion",
        "startup.setupWizard",
        "startup.checkUpdate",
        "update.channel",
        "browser.screenshotDir",
    ]
    .iter()
    .any(|locked| key == *locked || locked.starts_with(&format!("{key}.")))
    {
        return Some("Noli owns runtime preparation, stable updates and private artifact storage.");
    }
    locks
        .iter()
        .find(|(k, _)| {
            key == k.as_str()
                || key.starts_with(&format!("{k}."))
                || k.starts_with(&format!("{key}."))
        })
        .map(|(_, v)| v.as_str())
}
fn disables_managed_bridge(key: &str, value: Option<&Value>) -> bool {
    if key != "disabledExtensions" {
        return false;
    }
    value.and_then(Value::as_array).is_some_and(|items| {
        items.iter().filter_map(Value::as_str).any(|id| {
            matches!(
                id,
                "plugin:omp-noli" | "extension-module:omp-noli" | "extension-module:src"
            ) || id.split(['/', '\\', ':']).any(|part| part == "omp-noli")
        })
    })
}
fn secret(def: &NativeDefinition) -> bool {
    def.credential
        || sensitive_key(&def.key)
        || def.effective.as_ref().is_some_and(contains_sensitive)
        || def.saved.as_ref().is_some_and(contains_sensitive)
        || def.default.as_ref().is_some_and(contains_sensitive)
        || def.choices.iter().any(contains_sensitive)
}
fn requested(change: &NativeSettingChange) -> (&str, DesiredValue) {
    match change {
        NativeSettingChange::Set { key, value } => (key, DesiredValue::Set(value.clone())),
        NativeSettingChange::Default { key } => (key, DesiredValue::Default),
        NativeSettingChange::Inherit { key } => (key, DesiredValue::Inherit),
    }
}
fn change_json(key: &str, desired: &DesiredValue) -> Value {
    match desired {
        DesiredValue::Set(value) => json!({"key":key,"mode":"set","value":value}),
        DesiredValue::Default => json!({"key":key,"mode":"default"}),
        DesiredValue::Inherit => json!({"key":key,"mode":"inherit"}),
    }
}
fn desired_value(desired: &DesiredValue, def: &NativeDefinition) -> Option<Value> {
    match desired {
        DesiredValue::Set(v) => Some(v.clone()),
        DesiredValue::Default => def.default.clone(),
        DesiredValue::Inherit => None,
    }
}
fn merge_native(base: &Value, overlay: &Value) -> Value {
    match (base, overlay) {
        (Value::Object(a), Value::Object(b)) => {
            let mut result = a.clone();
            for (key, value) in b {
                let merged = result
                    .get(key)
                    .map_or_else(|| value.clone(), |base| merge_native(base, value));
                result.insert(key.clone(), merged);
            }
            Value::Object(result)
        }
        _ => overlay.clone(),
    }
}
/// Reserved logical sync scope; cannot collide with a native storage identifier.
pub(crate) const ACTIVE_SYNC_SCOPE: &str = "noli.active";
pub(crate) fn sync_scope<'a>(state: &'a State, profile: &'a str) -> &'a str {
    if state.active_environment.as_deref() == Some(profile) {
        ACTIVE_SYNC_SCOPE
    } else {
        profile
    }
}
fn global<'a>(state: &'a State, profile: &str, key: &str) -> Option<&'a DesiredValue> {
    state
        .sync
        .effective(sync_scope(state, profile), key)
        .or_else(|| state.sync.effective(profile, key))
}
fn global_keys(state: &State, profile: &str) -> BTreeSet<String> {
    let mut keys = state.sync.keys(sync_scope(state, profile));
    keys.extend(state.sync.keys(profile));
    keys
}
fn global_candidates<'a>(
    state: &'a State,
    profile: &str,
    key: &str,
) -> Vec<&'a crate::native_sync::NativeSyncOperation> {
    let values = state.sync.candidates(sync_scope(state, profile), key);
    if values.is_empty() {
        state.sync.candidates(profile, key)
    } else {
        values
    }
}
fn effective_desired(
    state: &State,
    profile: &str,
    key: &str,
    def: &NativeDefinition,
) -> DesiredValue {
    let global = global(state, profile, key);
    let machine = state.profiles.get(profile).and_then(|p| p.machine.get(key));
    match (global, machine) {
        (Some(base), Some(DesiredValue::Set(overlay))) => desired_value(base, def).map_or_else(
            || DesiredValue::Set(overlay.clone()),
            |base| DesiredValue::Set(merge_native(&base, overlay)),
        ),
        (_, Some(value)) => value.clone(),
        (Some(value), None) => value.clone(),
        _ => DesiredValue::Inherit,
    }
}
fn adopt_local(profile: &mut ProfileState, defs: &[NativeDefinition]) {
    for def in defs {
        if !secret(def) && !profile.materialized.contains_key(&def.key) {
            if let Some(value) = &def.saved {
                profile
                    .machine
                    .entry(def.key.clone())
                    .or_insert_with(|| DesiredValue::Set(value.clone()));
            }
            profile
                .materialized
                .insert(def.key.clone(), def.saved.clone());
        }
    }
}
fn drift_authority(key: &str, value: &Value) -> bool {
    key.split('.').any(|part| {
        [
            "approv",
            "permission",
            "trust",
            "sandbox",
            "authority",
            "allow",
            "deny",
            "denied",
            "blocklist",
        ]
        .iter()
        .any(|word| {
            part.as_bytes()
                .windows(word.len())
                .any(|part| part.eq_ignore_ascii_case(word.as_bytes()))
        })
    }) || matches!(
        key,
        "disabledExtensions" | "enabledExtensions" | "disabledTools" | "enabledTools" | "tools"
    ) || key.starts_with("tools.") && matches!(key.rsplit('.').next(), Some("enabled" | "disabled"))
        || matches!(
            key.split('.').next().unwrap_or(key),
            "model"
                | "modelRoles"
                | "modelPresets"
                | "modelProviderOrder"
                | "modelRoleStorage"
                | "modelTags"
                | "cycleOrder"
                | "providers"
        )
        || match value {
            Value::Object(values) => values
                .iter()
                .any(|(key, value)| drift_authority(key, value)),
            Value::Array(values) => values.iter().any(|value| drift_authority("item", value)),
            _ => false,
        }
}
/// Only observed drift is exempt from launch blocking, never an unfinished save.
/// Reuse the native safety classifiers and conservatively retain authority/routing gates.
fn benign_drift<'a>(
    locks: &BTreeMap<String, String>,
    def: &'a NativeDefinition,
    desired: [Option<&'a DesiredValue>; 2],
) -> bool {
    let key = &def.key;
    if key == CONSENT_KEY {
        return false;
    } // Valid native answers are adopted, not exempted.
    let desired = desired
        .into_iter()
        .flatten()
        .filter_map(|desired| match desired {
            DesiredValue::Set(value) => Some(value),
            DesiredValue::Default => def.default.as_ref(),
            DesiredValue::Inherit => None,
        });
    !secret(def)
        && lock_reason_for(locks, key).is_none()
        && !drift_authority(key, &Value::Null)
        && [def.saved.as_ref(), def.effective.as_ref()]
            .into_iter()
            .flatten()
            .chain(desired)
            .all(|value| {
                portable_value(key, value)
                    && !crate::native_schema::executable_setting(key, value)
                    && !drift_authority(key, value)
            })
}
fn observe_local(
    target: &NativeSettingsTarget,
    profile: &mut ProfileState,
    defs: &[NativeDefinition],
) {
    // An explicit accepted save has priority over a native answer, including after restart.
    if let Some(def) = defs
        .iter()
        .find(|def| def.key == CONSENT_KEY && !secret(def))
        && lock_reason(target, CONSENT_KEY).is_none()
        && let Some(value) = def
            .saved
            .as_ref()
            .or_else(|| {
                def.default
                    .as_ref()
                    .filter(|value| value.as_str() == Some("unset"))
            })
            .filter(|value| {
                value
                    .as_str()
                    .is_some_and(|value| matches!(value, "unset" | "granted" | "denied"))
            })
        && profile
            .materialized
            .get(CONSENT_KEY)
            .is_some_and(|previous| previous != &def.saved)
        && !profile.staged.contains_key(CONSENT_KEY)
        && !profile.explicit_pending.contains(CONSENT_KEY)
        && profile
            .errors
            .get(CONSENT_KEY)
            .is_none_or(|error| error == DRIFT_ERROR)
    {
        profile.machine.insert(
            CONSENT_KEY.into(),
            if def.saved.is_none() {
                DesiredValue::Default
            } else {
                DesiredValue::Set(value.clone())
            },
        );
        profile
            .materialized
            .insert(CONSENT_KEY.into(), def.saved.clone());
        profile.pending.remove(CONSENT_KEY);
        profile.errors.remove(CONSENT_KEY);
        profile.adopted_consent = true;
    }
}
fn fingerprint(defs: &[NativeDefinition]) -> Result<String> {
    let metadata = sanitized_definitions(defs);
    let bytes = serde_json::to_vec(&metadata)
        .map_err(|_| "Cannot fingerprint native settings.".to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct NativeFileGeneration {
    device: u64,
    inode: u64,
    size: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
    changed_seconds: i64,
    changed_nanoseconds: i64,
}
impl From<Stamp> for NativeFileGeneration {
    fn from(stamp: Stamp) -> Self {
        Self {
            device: stamp.id.device,
            inode: stamp.id.inode,
            size: stamp.size,
            modified_seconds: stamp.modified.0,
            modified_nanoseconds: stamp.modified.1,
            changed_seconds: stamp.changed.0,
            changed_nanoseconds: stamp.changed.1,
        }
    }
}
type NativeGeneration = [Option<NativeFileGeneration>; 2];
fn native_generation(agent_dir: &Path) -> Result<NativeGeneration> {
    let mut generation = [None, None];
    for (index, name) in ["config.yml", "config.yaml"].iter().enumerate() {
        let path = agent_dir.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.is_file() || meta.file_type().is_symlink() {
                    return Err("Managed native configuration must be a regular owned file, not an external link.".into());
                }
                let stamp = Stamp::with_metadata(&path, &meta, false)
                    .map_err(|_| "Cannot inspect private native configuration.".to_string())?;
                generation[index] = Some(stamp.into());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Cannot inspect private native configuration.".into()),
        }
    }
    Ok(generation)
}

/// Known official SDK settings providers are polled with the normal ten-second refresh.
/// No configuration contents or credential-derived digests enter this metadata index.
fn secondary_generation(
    target: &NativeSettingsTarget,
) -> Result<BTreeMap<PathBuf, Option<NativeFileGeneration>>> {
    let mut paths = BTreeSet::from([
        target.agent_dir.join("settings.json"),
        target.agent_dir.join("noli-empty.yml"),
    ]);
    for name in [
        ".omp/config.yml",
        ".omp/config.yaml",
        ".omp/settings.json",
        ".claude/settings.json",
        ".codex/config.toml",
        ".cursor/settings.json",
        ".gemini/settings.json",
        "opencode.json",
        "opencode.jsonc",
        ".opencode/opencode.json",
        ".opencode/opencode.jsonc",
    ] {
        paths.insert(target.cwd.join(name));
    }
    let mut generation = BTreeMap::new();
    for path in paths {
        // Project discovery supports symlinks; stat tracks their resolved file identity.
        // Managed primary native files retain the stricter no-symlink check above.
        let metadata = match Stamp::of_path(&path, true) {
            Ok(stamp) => Some(stamp.into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err("Cannot inspect native settings source metadata.".into()),
        };
        generation.insert(path, metadata);
    }
    Ok(generation)
}
fn check_observed(
    profile: Option<&ProfileState>,
    defs: &[NativeDefinition],
    generation: &NativeGeneration,
) -> Result<()> {
    let observed_fingerprint = fingerprint(defs)?;
    if profile.is_some_and(|p| {
        p.native_generation.as_ref() != Some(generation)
            || (!p.fingerprint.is_empty() && p.fingerprint != observed_fingerprint)
    }) {
        return Err("Native configuration changed outside Noli; refresh before saving.".into());
    }
    Ok(())
}
fn confidential_operation(key: &str, desired: &DesiredValue, def: &NativeDefinition) -> Value {
    let mut operation = change_json(key, desired);
    operation["check"] = Value::Bool(true);
    if let Some(previous) = &def.saved {
        operation["previous"] = previous.clone();
    }
    operation
}
fn persist(path: &Path, state: &State) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && (!meta.is_file()
            || !noli_platform::fs::is_private_with_metadata(path, &meta).unwrap_or(false))
    {
        return Err("Private native settings state was replaced by an unsafe file.".into());
    }
    let bytes = serde_json::to_vec(state)
        .map_err(|_| "Cannot encode private native settings state.".to_string())?;
    crate::paths::write_atomic(path, &bytes, 0o600)
        .map_err(|_| "Cannot persist private native settings state.".to_string())?;
    noli_platform::fs::sync_dir(path.parent().ok_or("Missing settings directory.")?).map_err(|_| {
        "Settings were replaced but directory durability could not be confirmed.".to_string()
    })
}

/// Executes a thin host driver through the managed SDK launcher, retaining its activation lease.
/// Input is stdin (not argv/environment), output is bounded and errors never echo native values.
pub async fn run_native(
    target: &NativeSettingsTarget,
    action: &str,
    changes: Vec<Value>,
) -> Result<Value> {
    run_native_with_config_files(target, action, changes, &[]).await
}
pub(crate) async fn run_native_with_config_files(
    target: &NativeSettingsTarget,
    action: &str,
    changes: Vec<Value>,
    config_files: &[String],
) -> Result<Value> {
    run_native_input(target, action, changes, config_files, false).await
}
/// Validation verdict for one accepted save, distinguishing a deterministic value
/// rejection by the installed validator from a failure to run it.
enum Verdict {
    Accepted(DesiredValue),
    Rejected,
    Unavailable,
}
/// Per-change validation that reports rejected values instead of failing the
/// whole run. Any launch, transport, exit, timeout or malformed-response failure
/// is `Unavailable`, never a rejection.
async fn check_native(target: &NativeSettingsTarget, key: &str, desired: &DesiredValue) -> Verdict {
    let Ok(result) = run_native_input(
        target,
        "validate",
        vec![change_json(key, desired)],
        &[],
        true,
    )
    .await
    else {
        return Verdict::Unavailable;
    };
    let Some(entry) = result
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["key"] == key))
    else {
        return Verdict::Unavailable;
    };
    if entry["rejected"] == true {
        return Verdict::Rejected;
    }
    match desired {
        DesiredValue::Set(_) => entry
            .get("value")
            .cloned()
            .map_or(Verdict::Unavailable, |value| {
                Verdict::Accepted(DesiredValue::Set(value))
            }),
        other => Verdict::Accepted(other.clone()),
    }
}
async fn run_native_input(
    target: &NativeSettingsTarget,
    action: &str,
    changes: Vec<Value>,
    config_files: &[String],
    verdicts: bool,
) -> Result<Value> {
    let agent = std::fs::canonicalize(&target.agent_dir)
        .map_err(|_| "Private native profile directory is unavailable.".to_string())?;
    if std::fs::symlink_metadata(&target.agent_dir)
        .map_err(|_| "Cannot inspect private native profile.".to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("Managed native profile cannot be an external symbolic link.".into());
    }
    for name in ["config.yml", "config.yaml"] {
        let path = agent.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.is_file() || meta.file_type().is_symlink() {
                    return Err("Managed native configuration must be a regular owned file, not an external link.".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Cannot inspect private native configuration.".into()),
        }
    }
    let input = json!({"action":action,"verdicts":verdicts,"changes":changes,"configFiles":config_files,"sdkRoot":target.sdk_root,"agentDir":target.agent_dir,"cwd":target.cwd});
    let mut child = target
        .launcher
        .launch(noli_adapter_omp::LaunchCommand {
            binary: None,
            args: vec![
                "--no-env-file".into(),
                "--eval".into(),
                NATIVE_SETTINGS_DRIVER.into(),
            ],
            working_dir: target.cwd.clone(),
            env: vec![],
            env_remove: vec![],
        })
        .await
        .map_err(|_| "Cannot start the managed native settings host.".to_string())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or("Native settings stdin unavailable.")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("Native settings stdout unavailable.")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("Native settings stderr unavailable.")?;
    let bytes = serde_json::to_vec(&input)
        .map_err(|_| "Cannot encode native settings request.".to_string())?;
    let result=tokio::time::timeout(std::time::Duration::from_secs(45),async {
        let writer=async move {stdin.write_all(&bytes).await?;stdin.shutdown().await?;drop(stdin);Ok::<_,std::io::Error>(())};
        let reader=async {let mut bytes=Vec::new();stdout.take(16*1024*1024+1).read_to_end(&mut bytes).await?;Ok::<_,std::io::Error>(bytes)};
        let errors=async {let mut discard=Vec::new();stderr.take(1024*1024+1).read_to_end(&mut discard).await?;Ok::<_,std::io::Error>(())};
        let (_,out,_)=tokio::try_join!(writer,reader,errors).map_err(|_|"Native settings host communication failed.".to_string())?;
        let status=child.wait().await.map_err(|_|"Native settings host exited unexpectedly.".to_string())?;
        if !status.success() || out.len()>16*1024*1024 {return Err("Native validation or persistence failed; no submitted values are included in diagnostics.".into());}
        serde_json::from_slice(&out).map_err(|_|"The installed native settings metadata contract is unsupported.".into())
    }).await;
    match result {
        Ok(v) => v,
        Err(_) => {
            let _ = child.kill().await;
            Err("Native settings operation timed out.".into())
        }
    }
}
async fn discover(target: &NativeSettingsTarget) -> Result<Vec<NativeDefinition>> {
    serde_json::from_value(run_native(target, "read", vec![]).await?)
        .map_err(|_| "The installed native settings metadata contract is unsupported.".into())
}
/// Metadata must bracket discovery so a replacement during the SDK read is never
/// accepted as the generation of an older set of loaded values.
async fn discover_observed(
    target: &NativeSettingsTarget,
) -> Result<(Vec<NativeDefinition>, NativeGeneration)> {
    let before = native_generation(&target.agent_dir)?;
    let defs = discover(target).await?;
    let after = native_generation(&target.agent_dir)?;
    if before != after {
        return Err("Native configuration changed while reading; refresh before saving.".into());
    }
    Ok((defs, after))
}

impl NativeSettingsStore {
    /// Startup still owns the store exclusively; never block a reactor for identity setup.
    pub(crate) fn startup_identity(&mut self) -> Result<NativeSyncIdentity> {
        std::sync::Arc::get_mut(&mut self.state)
            .ok_or("Native settings are shared during startup.")?
            .get_mut()
            .sync
            .identity()
    }
    /// UI snapshots include delivery status; these notifications never trigger exchange.
    pub(crate) fn preference_updates(&self) -> tokio::sync::watch::Receiver<u64> {
        self.preference_updates.subscribe()
    }
    /// Change-driven retained exchanges subscribe once; idle reads are O(1).
    pub(crate) fn replication_revision(&self) -> tokio::sync::watch::Receiver<u64> {
        self.replication_revision.subscribe()
    }
    pub(crate) fn replication_sender(&self) -> tokio::sync::watch::Sender<u64> {
        self.replication_revision.clone()
    }
    /// Content commits call this only after a changed durable publication.
    #[cfg(test)]
    pub(crate) fn notify_replication_changed(&self) {
        self.replication_revision
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }
    /// Runs `op` registered under the current Gateway membership generation (see
    /// [`GatewayFence`]). Never takes the settings lock and never blocks on a
    /// membership change; a change made meanwhile returns only after `op` ends.
    /// Keep `op` bounded and never publish native settings from inside it.
    pub(crate) fn with_gateway_membership<R>(&self, op: impl FnOnce(&GatewayMembership) -> R) -> R {
        let (generation, membership) = self.gateway.register();
        let _ticket = FenceTicket(&self.gateway, generation);
        op(&membership)
    }
    /// The current Gateway membership for reads that commit nothing.
    pub(crate) fn gateway_membership(&self) -> std::sync::Arc<GatewayMembership> {
        self.gateway.current.lock().membership.clone()
    }
    /// The generation published so far. Read it while still holding the
    /// settings guard that published a change, then pass it to
    /// [`Self::gateway_settled`] after releasing the guard.
    fn gateway_generation(&self) -> u64 {
        self.gateway.current.lock().generation
    }
    /// Waits, without the settings lock, for Gateway jobs registered under any
    /// membership generation before `target`.
    async fn gateway_settled(&self, target: u64) {
        self.gateway.settled(target).await;
    }
    #[cfg(test)]
    pub(crate) fn gateway_membership_builds(&self) -> usize {
        self.gateway
            .builds
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Never blocks: reads the published membership snapshot.
    pub(crate) fn gateway_paired(&self) -> bool {
        self.gateway_membership().group_id.is_some()
    }
    /// Keep revoked transport-to-author bindings for lease failure observations.
    pub(crate) async fn gateway_peer_identity(&self, transport: &str) -> Option<(String, bool)> {
        let state = self.state.clone().lock_owned().await;
        let grant = state
            .gateway_sync
            .as_ref()
            .unwrap_or(&state.sync)
            .grants
            .get(transport)?;
        Some((grant.identity.instance_id.clone(), grant.revoked))
    }
    pub(crate) async fn set_active_environment(&self, profile: &str) {
        let _writer = self.writer().await;
        let mut state = self.state.clone().lock_owned().await;
        if state.active_environment.as_deref() != Some(profile) {
            state.active_environment = Some(profile.into());
            state.active_epoch = state.active_epoch.wrapping_add(1);
            state.epoch = state.epoch.wrapping_add(1);
            let keys = state.sync.keys(ACTIVE_SYNC_SCOPE);
            if !keys.is_empty() {
                state
                    .profiles
                    .entry(profile.into())
                    .or_default()
                    .pending
                    .extend(keys);
            }
        }
    }
    pub fn open(data_dir: &Path, instance_id: String) -> Result<Self> {
        let dir = data_dir.join("native-settings");
        if let Ok(meta) = std::fs::symlink_metadata(&dir)
            && (meta.file_type().is_symlink() || !meta.is_dir())
        {
            return Err("Native settings state directory cannot be a symbolic link.".into());
        }
        crate::paths::create_private_dir(&dir)
            .map_err(|_| "Cannot create private native settings directory.".to_string())?;
        let path = dir.join("state.json");
        let mut state = match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.is_file()
                    || !noli_platform::fs::is_private_with_metadata(&path, &meta).unwrap_or(false)
                {
                    return Err("Native settings state must be a private regular file.".into());
                }
                let bytes = noli_platform::fs::read(&path)
                    .map_err(|_| "Cannot read native settings state.".to_string())?;
                let state: State = serde_json::from_slice(&bytes).map_err(|_| {
                    "Native settings state is corrupt; it was not replaced.".to_string()
                })?;
                if state.format != 1 || state.sync.instance_id != instance_id {
                    return Err("Native settings state format or server identity mismatch.".into());
                }
                state
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let state = State {
                    format: 1,
                    revision: revision(),
                    profiles: BTreeMap::new(),
                    sync: NativeSyncState::new(instance_id)?,
                    preferences: Default::default(),
                    gateway_sync: None,
                    gateway_replicas: BTreeMap::new(),
                    active_environment: None,
                    epoch: 0,
                    active_epoch: 0,
                    pairing_epoch: 0,
                };
                persist(&path, &state)?;
                state
            }
            Err(_) => return Err("Cannot inspect private native settings state.".into()),
        };
        if skill_operations::recover(&mut state) {
            persist(&path, &state)?;
        }
        let content =
            crate::native_content::NativeContentStore::open(&dir, &state.sync.instance_id)?;
        let gateway = std::sync::Arc::new(GatewayFence::new(&state));
        Ok(Self {
            path,
            state: std::sync::Arc::new(tokio::sync::Mutex::new(state)),
            native_gate: tokio::sync::Mutex::new(()),
            skill_executor: std::sync::atomic::AtomicBool::new(false),
            content,
            metadata: std::sync::Mutex::new(BTreeMap::new()),
            retry: parking_lot::Mutex::new(BTreeMap::new()),
            replication_revision: tokio::sync::watch::channel(0).0,
            preference_updates: tokio::sync::watch::channel(0).0,
            gateway,
            writer: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(test)]
            persist_fault: std::sync::atomic::AtomicU8::new(0),
            #[cfg(test)]
            persist_hold: parking_lot::Mutex::new(None),
            #[cfg(test)]
            holds_reached: std::sync::Arc::default(),
            #[cfg(test)]
            projection_hold: parking_lot::Mutex::new(None),
        })
    }
    /// Takes the writer mutex; see the field. Never take it while holding `state`.
    pub(crate) async fn writer(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.writer.clone().lock_owned().await
    }
    fn unchanged_publication(guard: &State, next: &State) -> bool {
        guard.format == next.format
            && guard.revision == next.revision
            && guard.profiles == next.profiles
            && guard.sync == next.sync
            && guard.gateway_sync == next.gateway_sync
            && guard.gateway_replicas == next.gateway_replicas
            && guard.preferences == next.preferences
    }
    /// Persists and adopts `next` under the caller's `state` guard. Callers hold
    /// the writer mutex (or own the store exclusively during startup).
    pub(crate) fn publish(&self, guard: &mut State, next: State) -> Result<()> {
        if Self::unchanged_publication(guard, &next) {
            return Ok(());
        }
        self.hold_persist();
        let result = Self::publish_to(
            &self.path,
            guard,
            next,
            self.take_persist_fault(),
            &self.replication_revision,
            &self.preference_updates,
        );
        self.gateway.observe(guard);
        result
    }
    /// Test hook: returns a closure that blocks the calling thread until released.
    fn persist_hold(&self) -> impl FnOnce() + Send + 'static {
        #[cfg(test)]
        {
            let (hold, reached) = (self.persist_hold.lock().take(), self.holds_reached.clone());
            move || {
                if let Some(hold) = hold {
                    reached.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = hold.recv_timeout(std::time::Duration::from_secs(30));
                }
            }
        }
        #[cfg(not(test))]
        {
            || {}
        }
    }
    fn hold_persist(&self) {
        (self.persist_hold())();
    }
    /// Pending keys that have not yet been attempted (no application error).
    #[cfg(test)]
    pub(crate) async fn current_revision(&self) -> String {
        self.state.lock().await.revision.clone()
    }
    #[cfg(test)]
    pub(crate) async fn unsettled(&self, profile: &str) -> bool {
        self.state
            .lock()
            .await
            .profiles
            .get(profile)
            .is_some_and(|p| p.pending.iter().any(|key| !p.errors.contains_key(key)))
    }
    fn take_persist_fault(&self) -> u8 {
        #[cfg(test)]
        {
            self.persist_fault
                .swap(0, std::sync::atomic::Ordering::SeqCst)
        }
        #[cfg(not(test))]
        {
            0
        }
    }
    /// The blocking task owns the guard through durable publication, even if its caller
    /// is cancelled. No reactor performs serialization, atomic replacement or fsync.
    /// Callers hold the writer mutex.
    pub(crate) async fn publish_async(
        &self,
        mut guard: tokio::sync::OwnedMutexGuard<State>,
        next: State,
    ) -> Result<tokio::sync::OwnedMutexGuard<State>> {
        if Self::unchanged_publication(&guard, &next) {
            return Ok(guard);
        }
        let path = self.path.clone();
        let replication = self.replication_revision.clone();
        let preferences = self.preference_updates.clone();
        let fault = self.take_persist_fault();
        let gateway = self.gateway.clone();
        let hold = self.persist_hold();
        tokio::task::spawn_blocking(move || {
            hold();
            let result =
                Self::publish_to(&path, &mut guard, next, fault, &replication, &preferences);
            gateway.observe(&guard);
            result?;
            Ok(guard)
        })
        .await
        .map_err(|_| "Native settings persistence worker stopped.".to_string())?
    }
    /// Blocking: persists `next`, then adopts the outcome into `guard`.
    fn publish_to(
        path: &Path,
        guard: &mut State,
        mut next: State,
        fault: u8,
        replication: &tokio::sync::watch::Sender<u64>,
        preferences: &tokio::sync::watch::Sender<u64>,
    ) -> Result<()> {
        next.epoch = guard.epoch.wrapping_add(1);
        let result = Self::persist_checked(path, &next, fault);
        let recovered = if result.is_err() {
            Self::read_committed(path)
        } else {
            None
        };
        Self::adopt(guard, next, result, recovered, replication, preferences)
    }
    /// Blocking: one write of `next`, with the test fault injected.
    fn persist_checked(path: &Path, next: &State, fault: u8) -> Result<()> {
        if fault == 1 {
            return Err("Cannot persist private native settings state.".into());
        }
        let result = persist(path, next);
        #[cfg(test)]
        {
            if result.is_ok()
                && let Some(written) = PERSISTED.lock().get_mut(path)
            {
                written.push(next.clone());
            }
        }
        if result.is_ok() && fault == 2 {
            Err("Settings were replaced but directory durability could not be confirmed.".into())
        } else {
            result
        }
    }
    /// Blocking: what a failed persist left on disk, if it can be read.
    fn read_committed(path: &Path) -> Option<State> {
        #[cfg(test)]
        RECOVERY_THREADS
            .lock()
            .push((path.to_owned(), std::thread::current().id()));
        noli_platform::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<State>(&bytes).ok())
    }
    /// Adopts the outcome of persisting `next` into memory and announces it.
    /// `recovered` is the committed file after a failure, read beforehand off
    /// the async workers. Never does I/O, so it is safe under a brief `state` hold.
    fn adopt(
        guard: &mut State,
        next: State,
        result: Result<()>,
        recovered: Option<State>,
        replication: &tokio::sync::watch::Sender<u64>,
        preferences: &tokio::sync::watch::Sender<u64>,
    ) -> Result<()> {
        let before_replication = (
            guard.sync.replication_revision,
            guard
                .gateway_sync
                .as_ref()
                .map(|sync| sync.replication_revision),
        );
        let mut preferences_changed = result.is_ok();
        // A post-rename fsync failure must not make memory claim a rollback that did not happen.
        if result.is_ok() {
            *guard = next;
        } else if let Some(mut committed) = recovered {
            preferences_changed =
                committed.preferences != guard.preferences || committed.sync != guard.sync;
            committed.active_environment = guard.active_environment.clone();
            committed.active_epoch = guard.active_epoch;
            committed.epoch = next.epoch;
            committed.pairing_epoch = next.pairing_epoch;
            *guard = committed;
        }
        let after_replication = (
            guard.sync.replication_revision,
            guard
                .gateway_sync
                .as_ref()
                .map(|sync| sync.replication_revision),
        );
        if before_replication != after_replication {
            replication.send_modify(|revision| *revision = revision.wrapping_add(1));
        }
        if preferences_changed || before_replication != after_replication {
            preferences.send_modify(|revision| *revision = revision.wrapping_add(1));
        }
        result
    }
    pub(crate) async fn gateway_membership_status(&self) -> NativeSyncStatus {
        let state = self.state.clone().lock_owned().await;
        state.gateway_sync.as_ref().unwrap_or(&state.sync).status()
    }
    /// Human labels use Gateway's author identity, independently of native sync.
    /// Revoked names remain useful for historical usage and confer no authority.
    pub(crate) async fn gateway_machine_names(&self) -> BTreeMap<String, String> {
        let state = self.state.clone().lock_owned().await;
        state
            .gateway_sync
            .as_ref()
            .unwrap_or(&state.sync)
            .grants
            .values()
            .filter(|grant| !grant.name.trim().is_empty())
            .map(|grant| (grant.identity.instance_id.clone(), grant.name.clone()))
            .collect()
    }
    /// Capture before reading Mesh status; ordinary native sync publications
    /// do not invalidate a pairing observation or interrupt retained sessions.
    pub(crate) async fn gateway_pairing_epoch(&self) -> u64 {
        self.state.lock().await.pairing_epoch
    }
    /// Applies current Mesh pairing (outgoing servers; incoming controller id →
    /// grant generation) to the host's replica decisions and Gateway grants.
    /// Returns the peers that may replicate; every other grant is revoked here.
    pub(crate) async fn gateway_reconcile_pairs(
        &self,
        servers: &BTreeSet<String>,
        controllers: &BTreeMap<String, MeshGrant>,
        epoch: u64,
    ) -> Result<BTreeSet<String>> {
        // The common read-only reconciliation never queues behind native
        // settings durability. A mutation rechecks under the writer below.
        {
            let guard = self.state.lock().await;
            if guard.pairing_epoch != epoch {
                return Err(
                    "Pairing decisions changed while reading Mesh status; refresh and retry."
                        .into(),
                );
            }
            let approvals = &guard.gateway_replicas;
            let replicas = replica_peers(approvals, servers, controllers);
            if guard.gateway_sync.is_some()
                && !approvals_stale(approvals, controllers)
                && !gateway_membership(&guard)
                    .grants
                    .values()
                    .any(|grant| !grant.revoked && !replicas.contains(&grant.transport_id))
            {
                return Ok(replicas);
            }
        }
        let writer = self.writer().await;
        let guard = self.state.clone().lock_owned().await;
        if guard.pairing_epoch != epoch {
            return Err(
                "Pairing decisions changed while reading Mesh status; refresh and retry.".into(),
            );
        }
        let approvals = &guard.gateway_replicas;
        let replicas = replica_peers(approvals, servers, controllers);
        let stale = approvals_stale(approvals, controllers);
        if guard.gateway_sync.is_some()
            && !stale
            && !gateway_membership(&guard)
                .grants
                .values()
                .any(|grant| !grant.revoked && !replicas.contains(&grant.transport_id))
        {
            return Ok(replicas);
        }
        let mut next = guard.clone();
        settle_approvals(&mut next.gateway_replicas, controllers);
        if stale {
            next.pairing_epoch = next.pairing_epoch.wrapping_add(1);
        }
        let membership = next.gateway_sync.get_or_insert_with(|| {
            let mut membership = next.sync.clone();
            membership.operations.clear();
            membership.applied.clear();
            membership
        });
        let mut changed = false;
        for grant in membership.grants.values_mut() {
            if !replicas.contains(&grant.transport_id) && !grant.revoked {
                grant.revoked = true;
                grant.status = "revoked".into();
                grant.acknowledged.clear();
                changed = true;
            }
        }
        if changed {
            membership.replication_changed();
        }
        let guard = self.publish_async(guard, next).await?;
        let target = self.gateway_generation();
        drop(guard);
        drop(writer);
        // Unpaired or ineligible grants: in-flight jobs authorized by them finish first.
        self.gateway_settled(target).await;
        Ok(replicas)
    }
    /// The host's current replica decisions, for status views only.
    pub(crate) async fn gateway_replica_approvals(&self) -> BTreeMap<String, ReplicaApproval> {
        self.state.lock().await.gateway_replicas.clone()
    }
    /// Records the host's own decision for one existing incoming controller
    /// grant: `Some(generation)` admits exactly that grant, `None` withdraws
    /// any decision. Callers reconcile afterwards, which revokes a withdrawn
    /// peer's grant.
    pub(crate) async fn gateway_replica_decide(
        &self,
        controller: &str,
        generation: Option<String>,
    ) -> Result<()> {
        let _writer = self.writer().await;
        let guard = self.state.clone().lock_owned().await;
        let mut next = guard.clone();
        let approvals = &mut next.gateway_replicas;
        match generation {
            Some(generation) if !generation.is_empty() => {
                approvals.insert(controller.into(), ReplicaApproval { generation });
            }
            Some(_) => {
                return Err(
                    "This controller's pairing has no generation; update the Noli mesh helper."
                        .into(),
                );
            }
            None => {
                approvals.remove(controller);
            }
        }
        next.pairing_epoch = next.pairing_epoch.wrapping_add(1);
        drop(self.publish_async(guard, next).await?);
        Ok(())
    }
    /// Called only after checking current Mesh pairing and obtaining the public
    /// identity over that authenticated transport. Native authorization is untouched.
    /// `controller` is the grant generation when the peer is only an incoming
    /// controller; the host's decision for it is rechecked under the same lock
    /// that records the grant, so a concurrent withdrawal cannot be undone.
    pub(crate) async fn gateway_admit_pair(
        &self,
        transport: String,
        identity: NativeSyncIdentity,
        group: String,
        name: String,
        controller: Option<&str>,
    ) -> Result<bool> {
        let writer = self.writer().await;
        let guard = self.state.clone().lock_owned().await;
        if let Some(generation) = controller
            && !guard
                .gateway_replicas
                .get(&transport)
                .is_some_and(|approval| {
                    !approval.generation.is_empty() && approval.generation == generation
                })
        {
            return Err("The host has not allowed this controller to replicate.".into());
        }
        let mut next = guard.clone();
        let membership = next.gateway_sync.get_or_insert_with(|| {
            let mut membership = next.sync.clone();
            membership.operations.clear();
            membership.applied.clear();
            membership
        });
        if membership
            .check_peer(&transport)
            .is_ok_and(|grant| grant.identity == identity && grant.group_id == group)
        {
            return Ok(false);
        }
        membership.authorize(transport, identity, group, name, true)?;
        let guard = self.publish_async(guard, next).await?;
        let target = self.gateway_generation();
        drop(guard);
        drop(writer);
        self.gateway_settled(target).await;
        Ok(true)
    }
    pub(crate) async fn gateway_group(&self) -> Option<String> {
        let state = self.state.clone().lock_owned().await;
        state
            .gateway_sync
            .as_ref()
            .unwrap_or(&state.sync)
            .group_id
            .clone()
    }
    pub async fn identity(&self) -> Result<NativeSyncIdentity> {
        self.state.clone().lock_owned().await.sync.identity()
    }
    pub async fn status(&self) -> NativeSyncStatus {
        let state = self.state.clone().lock_owned().await;
        sync_status(&state)
    }
    /// Named launch blockers, distinct from diagnostic pending_profiles. No SDK or I/O.
    pub(crate) async fn session_blockers(&self, profile: &str) -> Vec<String> {
        let state = self.state.lock().await;
        let Some(p) = state.profiles.get(profile) else {
            return Vec::new();
        };
        if p.pending.is_empty() && p.errors.is_empty() {
            return Vec::new();
        }
        let metadata = self.metadata.lock().ok();
        let cached = metadata.as_ref().and_then(|metadata| metadata.get(profile));
        p.pending
            .iter()
            .chain(p.errors.keys().filter(|key| !p.pending.contains(*key)))
            .filter(|key| {
                !(p.errors.get(*key).is_some_and(|error| error == DRIFT_ERROR)
                    && !p.staged.contains_key(*key)
                    && !p.explicit_pending.contains(*key)
                    && cached.is_some_and(|entry| {
                        entry
                            .definitions
                            .iter()
                            .find(|def| &def.key == *key)
                            .is_some_and(|def| {
                                benign_drift(
                                    &entry.identity.locks,
                                    def,
                                    [p.machine.get(*key), global(&state, profile, key)],
                                )
                            })
                    }))
            })
            .cloned()
            .collect()
    }
    pub async fn authorize(
        &self,
        transport_id: String,
        identity: NativeSyncIdentity,
        group_id: String,
        name: String,
        confirmed: bool,
    ) -> Result<NativeSyncStatus> {
        let writer = self.writer().await;
        let mut guard = self.state.clone().lock_owned().await;
        let mut next = guard.clone();
        next.sync
            .authorize(transport_id, identity, group_id, name, confirmed)?;
        next.revision = revision();
        guard = self.publish_async(guard, next).await?;
        let target = self.gateway_generation();
        let status = sync_status(&guard);
        drop(guard);
        drop(writer);
        self.gateway_settled(target).await;
        Ok(status)
    }
    /// Returns after Gateway jobs authorized by the revoked grant have finished;
    /// that wait holds neither the settings lock nor the writer mutex.
    ///
    /// Holding the writer mutex, it locks `state` only to snapshot and to
    /// commit (PERFORMANCE.md section 3), and writes and fsyncs the file in
    /// between, so `status()` and other readers don't wait for the disk. No
    /// other writer can change `state` meanwhile, so the commit needs no check.
    /// The work runs in its own task: a cancelled caller cannot leave a
    /// persisted but uncommitted revoke behind.
    pub async fn revoke(&self, peer: &str) -> Result<NativeSyncStatus> {
        let (state, path) = (self.state.clone(), self.path.clone());
        let (replication, preferences, gateway) = (
            self.replication_revision.clone(),
            self.preference_updates.clone(),
            self.gateway.clone(),
        );
        let writer = self.writer.clone();
        let (fault, hold) = (self.take_persist_fault(), self.persist_hold());
        let peer = peer.to_owned();
        let work = async move {
            let _writer = writer.lock_owned().await;
            let next = {
                let guard = state.lock().await;
                let mut next = guard.clone();
                next.sync.revoke(&peer)?;
                next.revision = revision();
                if Self::unchanged_publication(&guard, &next) {
                    return Ok((sync_status(&guard), gateway.current.lock().generation));
                }
                next.epoch = guard.epoch.wrapping_add(1);
                next
            };
            let (next, result, recovered) = tokio::task::spawn_blocking(move || {
                hold();
                let result = Self::persist_checked(&path, &next, fault);
                let recovered = if result.is_err() {
                    Self::read_committed(&path)
                } else {
                    None
                };
                (next, result, recovered)
            })
            .await
            .map_err(|_| "Native settings persistence worker stopped.".to_string())?;
            let mut guard = state.lock().await;
            let adopted = Self::adopt(
                &mut guard,
                next,
                result,
                recovered,
                &replication,
                &preferences,
            );
            gateway.observe(&guard);
            // The generation this commit published, captured with it.
            let target = gateway.current.lock().generation;
            adopted.map(|()| (sync_status(&guard), target))
        };
        let (status, target) = tokio::spawn(work)
            .await
            .map_err(|_| "Native settings revoke stopped.".to_string())??;
        self.gateway_settled(target).await;
        Ok(status)
    }
    pub async fn encode_for(&self, peer: &str) -> Result<NativeSyncEnvelope> {
        self.state.clone().lock_owned().await.sync.encode_for(peer)
    }
    /// Never filter signed journal operations: later contexts may name icon edits.
    /// Check and encode under one lock so a concurrent edit cannot cross the gate.
    pub(crate) async fn encode_for_capabilities(
        &self,
        peer: &str,
        machine_icons: bool,
    ) -> Result<Option<NativeSyncEnvelope>> {
        let state = self.state.clone().lock_owned().await;
        state.sync.check_peer(peer)?;
        if !machine_icons && state.sync.requires_machine_icons() {
            return Ok(None);
        }
        state.sync.encode_for(peer).map(Some)
    }
    /// Preflight inbound exchanges before accepting settings or authored content.
    pub(crate) async fn peer_capabilities_supported(
        &self,
        peer: &str,
        machine_icons: bool,
    ) -> Result<bool> {
        let state = self.state.clone().lock_owned().await;
        state.sync.check_peer(peer)?;
        Ok(machine_icons || !state.sync.requires_machine_icons())
    }
    pub async fn merge_from(
        &self,
        authenticated_peer: &str,
        envelope: NativeSyncEnvelope,
    ) -> Result<BTreeSet<String>> {
        let _writer = self.writer().await;
        let mut guard = self.state.clone().lock_owned().await;
        // Verify against the live journal first; a duplicate delivery neither clones
        // the state nor rewrites the file.
        let delta = guard.sync.prepare_merge(authenticated_peer, envelope)?;
        if !guard.sync.merge_is_durable(authenticated_peer, &delta) {
            if guard.sync.delivered(authenticated_peer) {
                self.delivery_changed();
            }
            return Ok(BTreeSet::new());
        }
        let mut next = guard.clone();
        let profiles = next.sync.apply_merge(authenticated_peer, delta)?;
        for profile in &profiles {
            if profile == crate::noli_preferences::PROFILE {
                crate::noli_preferences::received(&mut next);
                continue;
            }
            let keys = next.sync.keys(profile);
            let target = if profile == ACTIVE_SYNC_SCOPE {
                next.active_environment.as_deref().unwrap_or(profile)
            } else {
                profile
            }
            .to_owned();
            next.profiles
                .entry(target)
                .or_default()
                .pending
                .extend(keys);
        }
        // Verified duplicate delivery may update peer acknowledgements/status, but it does
        // not change desired settings or invalidate an editor's loaded revision.
        if !profiles.is_empty() {
            next.revision = revision();
        }
        guard = self.publish_async(guard, next).await?;
        drop(guard);
        Ok(profiles)
    }
    /// Delivery status is a diagnostic: it changes memory and wakes UI snapshots
    /// but is persisted only with the next durable publication.
    fn delivery_changed(&self) {
        self.preference_updates
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }
    pub async fn mark_offline(&self, peer: &str) -> Result<()> {
        let _writer = self.writer().await;
        if self.state.lock().await.sync.mark_offline(
            peer,
            Some("The authorized peer is unreachable; changes remain queued.".into()),
        ) {
            self.delivery_changed();
        }
        Ok(())
    }
    pub async fn mark_error(&self, peer: &str, _message: &str) -> Result<()> {
        let _writer = self.writer().await;
        if self.state.lock().await.sync.mark_error(peer) {
            self.delivery_changed();
        }
        Ok(())
    }
    pub(crate) async fn mark_unsupported(&self, peer: &str) -> Result<()> {
        let _writer = self.writer().await;
        if self.state.lock().await.sync.mark_unsupported(peer) {
            self.delivery_changed();
        }
        Ok(())
    }
    /// This journal's revision when the paired peer may exchange fleet machine icons.
    pub(crate) async fn machine_icons_revision(&self, peer: &str) -> Option<u64> {
        self.state
            .lock()
            .await
            .machine_icon_journal()
            .filter(|journal| journal.check_peer(peer).is_ok())
            .map(|journal| journal.replication_revision)
    }
    pub(crate) async fn machine_icons_encode_for(&self, peer: &str) -> Result<NativeSyncEnvelope> {
        let state = self.state.lock().await;
        state
            .machine_icon_journal()
            .ok_or("This machine is not paired.")?
            .encode_for(peer)
    }
    /// Receipt is application: icons have no native materialization step.
    pub(crate) async fn machine_icons_merge(
        &self,
        peer: &str,
        envelope: NativeSyncEnvelope,
    ) -> Result<()> {
        let _writer = self.writer().await;
        let mut guard = self.state.clone().lock_owned().await;
        let journal = guard
            .machine_icon_journal_mut()
            .ok_or("This machine is not paired.")?;
        let delta = journal.prepare_merge(peer, envelope)?;
        if !delta.only(|op| {
            op.profile_id == crate::noli_preferences::PROFILE
                && crate::noli_preferences::is_machine_icon_key(&op.key)
        }) {
            return Err("Paired machines exchange only machine icons.".into());
        }
        if !journal.merge_is_durable(peer, &delta) {
            if journal.delivered(peer) {
                self.delivery_changed();
            }
            return Ok(());
        }
        let mut next = guard.clone();
        let journal = next
            .machine_icon_journal_mut()
            .ok_or("This machine is not paired.")?;
        let added = !journal.apply_merge(peer, delta)?.is_empty();
        journal.acknowledge_all();
        if added {
            crate::noli_preferences::received(&mut next);
        }
        drop(self.publish_async(guard, next).await?);
        Ok(())
    }
    /// Delivery status is diagnostic, like [`Self::mark_error`].
    pub(crate) async fn machine_icons_delivery(
        &self,
        peer: &str,
        status: &str,
        error: Option<String>,
    ) {
        let _writer = self.writer().await;
        let changed = self
            .state
            .lock()
            .await
            .machine_icon_journal_mut()
            .is_some_and(|journal| journal.set_delivery(peer, status, error));
        if changed {
            self.delivery_changed();
        }
    }
    async fn unchanged(&self, base: &State) -> Result<tokio::sync::OwnedMutexGuard<State>> {
        let guard = self.state.clone().lock_owned().await;
        if guard.revision != base.revision || guard.epoch != base.epoch {
            return Err("Settings changed; refresh before saving.".into());
        }
        Ok(guard)
    }
    pub async fn resolve(
        &self,
        target: &NativeSettingsTarget,
        change: NativeSettingChange,
    ) -> Result<NativeSettingsSnapshot> {
        self.resolve_validated(target, change).await?;
        self.reconcile(target).await
    }
    /// Records a resolution without SDK work when the last observation of this
    /// target is current; validation and materialization run afterwards.
    pub(crate) async fn resolve_accepted(
        &self,
        target: &NativeSettingsTarget,
        change: NativeSettingChange,
    ) -> Result<NativeSettingsSnapshot> {
        let (key, desired) = requested(&change);
        if let Some(reason) = lock_reason(target, key) {
            return Err(reason.into());
        }
        if let Some(snapshot) = self
            .accept_staged(
                target,
                &[(key.to_owned(), desired)],
                Acceptance::Resolve,
                None,
            )
            .await?
        {
            return Ok(snapshot);
        }
        self.resolve_validated(target, change).await
    }
    /// Validates and durably records a resolution before replying.
    async fn resolve_validated(
        &self,
        target: &NativeSettingsTarget,
        change: NativeSettingChange,
    ) -> Result<NativeSettingsSnapshot> {
        let native = self.native_gate.lock().await;
        let base = self.state.lock().await.clone();
        let (key, requested) = requested(&change);
        if let Some(reason) = lock_reason(target, key) {
            return Err(reason.into());
        }
        let secondary = secondary_generation(target)?;
        let (defs, generation) = discover_observed(target).await?;
        let def = defs
            .iter()
            .find(|d| d.key == key)
            .ok_or("This setting is unsupported on this machine.")?;
        if secret(def) || lock_reason(target, key).is_some() {
            return Err("This setting cannot be globally resolved.".into());
        }
        let normalized = run_native(target, "validate", vec![change_json(key, &requested)]).await?;
        let desired = match requested {
            DesiredValue::Set(_) => DesiredValue::Set(
                normalized
                    .as_array()
                    .and_then(|v| v.first())
                    .and_then(|v| v.get("value"))
                    .cloned()
                    .ok_or("Invalid normalized resolution.".to_string())?,
            ),
            v => v,
        };
        let _writer = self.writer().await;
        let mut guard = self.unchanged(&base).await?;
        if native_generation(&target.agent_dir)? != generation
            || secondary_generation(target)? != secondary
        {
            return Err("Native configuration changed outside Noli; refresh before saving.".into());
        }
        let mut next = guard.clone();
        let scope = sync_scope(&next, &target.profile_id).to_owned();
        next.sync.append(&scope, key, desired)?;
        let p = next.profiles.entry(target.profile_id.clone()).or_default();
        p.materialized.insert(key.into(), def.saved.clone());
        p.pending.insert(key.into());
        p.errors.remove(key);
        p.rejected.remove(key);
        p.staged.remove(key);
        p.explicit_pending.insert(key.into());
        if key == CONSENT_KEY {
            p.adopted_consent = false;
        }
        next.revision = revision();
        guard = self.publish_async(guard, next).await?;
        drop(native);
        Ok(render(target, &defs, &guard))
    }
    pub async fn snapshot(&self, target: &NativeSettingsTarget) -> Result<NativeSettingsSnapshot> {
        let SettingsRefresh::Discover(ticket) = self.prepare_refresh(target, true).await? else {
            return Err("Native discovery was not prepared.".into());
        };
        let observation = self.discover_refresh(target, ticket).await?;
        let _writer = self.writer().await;
        let mut guard = self.state.clone().lock_owned().await;
        self.validate_observation(target, &guard, &observation)?;
        let mut next = guard.clone();
        let profile = next.profiles.entry(target.profile_id.clone()).or_default();
        adopt_local(profile, &observation.definitions);
        observe_local(target, profile, &observation.definitions);
        profile.fingerprint = fingerprint(&observation.definitions)?;
        profile.native_generation = Some(observation.generation.clone());
        if snapshot_changed(&guard, &next, &target.profile_id) {
            next.revision = revision();
        }
        guard = self.publish_async(guard, next).await?;
        self.cache_metadata(
            target,
            &observation.definitions,
            observation.generation,
            observation.secondary_generation,
        )?;
        Ok(render(target, &observation.definitions, &guard))
    }
    pub async fn apply(
        &self,
        target: &NativeSettingsTarget,
        scope: NativeSettingScope,
        changes: Vec<NativeSettingChange>,
        expected: &str,
    ) -> Result<NativeSettingsSnapshot> {
        if changes.is_empty() {
            return self.snapshot(target).await;
        }
        self.apply_validated(target, scope, changes, expected)
            .await?;
        self.reconcile(target).await
    }
    /// Durably accepts ordinary saves without SDK work, using the sanitized
    /// definitions of the last discovery of this exact target and native files.
    /// The SDK validates and materializes them afterwards; a rejection is reported
    /// on the key. Credential saves, and saves without a current observation, use
    /// the synchronous validated path, which keeps credentials out of retained state
    /// and rejects mixed credential/ordinary requests before any persistence.
    pub(crate) async fn apply_accepted(
        &self,
        target: &NativeSettingsTarget,
        scope: NativeSettingScope,
        changes: Vec<NativeSettingChange>,
        expected: &str,
    ) -> Result<NativeSettingsSnapshot> {
        if changes.is_empty() {
            return self.snapshot(target).await;
        }
        for change in &changes {
            if let Some(reason) = lock_reason(target, requested(change).0) {
                return Err(reason.into());
            }
        }
        let staged: Vec<_> = changes
            .iter()
            .map(|change| {
                let (key, desired) = requested(change);
                (key.to_owned(), desired)
            })
            .collect();
        if let Some(snapshot) = self
            .accept_staged(
                target,
                &staged,
                Acceptance::Apply {
                    global: scope == NativeSettingScope::Global,
                },
                Some(expected),
            )
            .await?
        {
            return Ok(snapshot);
        }
        self.apply_validated(target, scope, changes, expected).await
    }
    /// Returns None (nothing recorded) when the cached observation is missing or no
    /// longer matches the native files, or when a change is confidential.
    async fn accept_staged(
        &self,
        target: &NativeSettingsTarget,
        changes: &[(String, DesiredValue)],
        acceptance: Acceptance,
        expected: Option<&str>,
    ) -> Result<Option<NativeSettingsSnapshot>> {
        // Never waits for native_gate: background materialization holds it across SDK children.
        let _writer = self.writer().await;
        let guard = self.state.clone().lock_owned().await;
        if expected.is_some_and(|expected| guard.revision != expected) {
            return Err("Settings changed; refresh before saving.".into());
        }
        let generation = native_generation(&target.agent_dir)?;
        let secondary = secondary_generation(target)?;
        let defs = {
            let metadata = self
                .metadata
                .lock()
                .map_err(|_| "Native metadata cache is unavailable.")?;
            match metadata.get(&target.profile_id).filter(|entry| {
                entry.identity == NativeTargetIdentity::of(target)
                    && entry.generation == generation
                    && entry.secondary_generation == secondary
            }) {
                Some(entry) => entry.definitions.clone(),
                None => return Ok(None),
            }
        };
        if guard.profiles.get(&target.profile_id).is_none_or(|p| {
            p.native_generation.as_ref() != Some(&generation)
                || p.fingerprint != fingerprint(&defs).unwrap_or_default()
        }) {
            return Ok(None);
        }
        let global = matches!(
            acceptance,
            Acceptance::Resolve | Acceptance::Apply { global: true }
        );
        let mut seen = BTreeSet::new();
        for (key, desired) in changes {
            if !seen.insert(key.as_str()) {
                return Err("A setting appears more than once in this request.".into());
            }
            let def = defs.iter().find(|d| &d.key == key);
            if acceptance == Acceptance::Resolve {
                let def = def.ok_or("This setting is unsupported on this machine.")?;
                if secret(def) {
                    return Err("This setting cannot be globally resolved.".into());
                }
                // The submitted value itself must be shareable before it is retained.
                if !portable_value(key, &Value::Null)
                    || matches!(desired,DesiredValue::Set(v) if contains_sensitive(v) || !portable_value(key,v))
                {
                    return Err(
                        "Sensitive, executable or machine-local settings cannot synchronize."
                            .into(),
                    );
                }
                continue;
            }
            let def = def.ok_or("This setting is unsupported by the installed runtime.")?;
            if disables_managed_bridge(key, desired_value(desired, def).as_ref()) {
                return Err("Noli's managed bridge cannot be disabled.".into());
            }
            if secret(def) || matches!(desired,DesiredValue::Set(v) if contains_sensitive(v)) {
                return Ok(None);
            }
            if global
                && (!portable_value(key, &Value::Null)
                    || matches!(desired,DesiredValue::Set(v) if !portable_value(key,v)))
            {
                return Err(
                    "Sensitive, executable or machine-local settings cannot synchronize.".into(),
                );
            }
        }
        if global && guard.sync.group_id.is_none() {
            return Err("Authorize a settings-sync group before editing Global settings.".into());
        }
        let mut next = guard.clone();
        let p = next.profiles.entry(target.profile_id.clone()).or_default();
        adopt_local(p, &defs);
        for (key, desired) in changes {
            // Explicit save adopts the observed generation; background retry never does.
            p.materialized.insert(
                key.clone(),
                defs.iter()
                    .find(|d| &d.key == key)
                    .and_then(|d| d.saved.clone()),
            );
            if key == CONSENT_KEY {
                p.adopted_consent = false;
            }
            p.explicit_pending.insert(key.clone());
            p.staged.insert(
                key.clone(),
                StagedChange {
                    global,
                    desired: desired.clone(),
                },
            );
            p.pending.insert(key.clone());
            p.errors.remove(key);
            p.rejected.remove(key);
        }
        next.revision = revision();
        let guard = self.publish_async(guard, next).await?;
        Ok(Some(render(target, &defs, &guard)))
    }
    /// Validates and durably records desired state before replying (credentials are
    /// written here, once, because they are never retained).
    async fn apply_validated(
        &self,
        target: &NativeSettingsTarget,
        scope: NativeSettingScope,
        changes: Vec<NativeSettingChange>,
        expected: &str,
    ) -> Result<NativeSettingsSnapshot> {
        if changes.is_empty() {
            return self.snapshot(target).await;
        }
        for change in &changes {
            if let Some(reason) = lock_reason(target, requested(change).0) {
                return Err(reason.into());
            }
        }
        let native = self.native_gate.lock().await;
        let base = self.state.lock().await.clone();
        if base.revision != expected {
            return Err("Settings changed; refresh before saving.".into());
        }
        let secondary = secondary_generation(target)?;
        let (defs, generation) = discover_observed(target).await?;
        if secondary_generation(target)? != secondary {
            return Err(
                "Native configuration changed while reading; refresh before saving.".into(),
            );
        }
        check_observed(base.profiles.get(&target.profile_id), &defs, &generation)?;
        let mut seen = BTreeSet::new();
        let mut mutations = Vec::new();
        let mut confidential = Vec::new();
        for change in &changes {
            let (key, desired) = requested(change);
            if !seen.insert(key.to_owned()) {
                return Err("A setting appears more than once in this request.".into());
            }
            let def = defs
                .iter()
                .find(|d| d.key == key)
                .ok_or("This setting is unsupported by the installed runtime.")?;
            if let Some(reason) = lock_reason(target, key) {
                return Err(reason.into());
            }
            if disables_managed_bridge(key, desired_value(&desired, def).as_ref()) {
                return Err("Noli's managed bridge cannot be disabled.".into());
            }
            let is_secret =
                secret(def) || matches!(&desired,DesiredValue::Set(v) if contains_sensitive(v));
            if scope == NativeSettingScope::Global
                && (is_secret
                    || !portable_value(key, &Value::Null)
                    || matches!(&desired,DesiredValue::Set(v) if !portable_value(key,v)))
            {
                return Err(
                    "Sensitive, executable or machine-local settings cannot synchronize.".into(),
                );
            }
            let operation = change_json(key, &desired);
            if is_secret {
                confidential.push(confidential_operation(key, &desired, def));
            } else {
                mutations.push((key.to_owned(), desired, operation));
            }
        }
        let normalized = run_native(
            target,
            "validate",
            mutations
                .iter()
                .map(|m| m.2.clone())
                .chain(confidential.iter().cloned())
                .collect(),
        )
        .await?;
        let normalized = normalized
            .as_array()
            .ok_or("Invalid native validation result.")?;
        if !confidential.is_empty() && !mutations.is_empty() {
            return Err("Save credentials separately from ordinary settings so partial persistence is never ambiguous.".into());
        }
        let mut next = base.clone();
        adopt_local(
            next.profiles.entry(target.profile_id.clone()).or_default(),
            &defs,
        );
        for (key, desired, _) in mutations {
            let desired = match desired {
                DesiredValue::Set(_) => DesiredValue::Set(
                    normalized
                        .iter()
                        .find(|v| v["key"] == key)
                        .and_then(|v| v.get("value"))
                        .cloned()
                        .ok_or("Native normalization omitted a value.")?,
                ),
                v => v,
            };
            if scope == NativeSettingScope::Global {
                let scope = sync_scope(&next, &target.profile_id).to_owned();
                next.sync.append(&scope, &key, desired)?;
            } else {
                let p = next.profiles.entry(target.profile_id.clone()).or_default();
                if desired == DesiredValue::Inherit {
                    p.machine.remove(&key);
                } else {
                    p.machine.insert(key.clone(), desired);
                }
            }
            // Explicit save adopts the observed generation; background retry never does.
            let observed = defs
                .iter()
                .find(|d| d.key == key)
                .and_then(|d| d.saved.clone());
            let p = next.profiles.entry(target.profile_id.clone()).or_default();
            p.materialized.insert(key.clone(), observed);
            if key == CONSENT_KEY {
                p.adopted_consent = false;
            }
            p.explicit_pending.insert(key.clone());
            p.pending.insert(key.clone());
            p.errors.remove(&key);
            p.rejected.remove(&key);
            p.staged.remove(&key);
        }
        // Credentials never enter desired-state or the causal journal, and mixed
        // requests were rejected before either kind of persistence could begin.
        let writer = self.writer().await;
        let guard = self.unchanged(&base).await?;
        if native_generation(&target.agent_dir)? != generation
            || secondary_generation(target)? != secondary
        {
            return Err("Native configuration changed outside Noli; refresh before saving.".into());
        }
        let guard = if !confidential.is_empty() {
            drop(guard);
            // The SDK child runs without the writer mutex; this branch publishes nothing.
            drop(writer);
            run_native(target, "write", confidential).await?;
            // Never replay a credential write on an optimistic conflict.
            self.unchanged(&base).await?
        } else {
            next.revision = revision();
            self.publish_async(guard, next).await?
        };
        drop(native);
        Ok(render(target, &defs, &guard))
    }
    pub(crate) async fn cached_snapshot(
        &self,
        target: &NativeSettingsTarget,
    ) -> Result<Option<NativeSettingsSnapshot>> {
        let state = self.state.clone().lock_owned().await;
        let metadata = self
            .metadata
            .lock()
            .map_err(|_| "Native metadata cache is unavailable.")?;
        Ok(metadata
            .get(&target.profile_id)
            .filter(|entry| entry.identity == NativeTargetIdentity::of(target))
            .map(|entry| render(target, &entry.definitions, &state)))
    }
    pub(crate) async fn prepare_refresh(
        &self,
        target: &NativeSettingsTarget,
        force: bool,
    ) -> Result<SettingsRefresh> {
        self.prepare_refresh_mode(
            target,
            if force {
                RefreshMode::Forced
            } else {
                RefreshMode::Interactive
            },
            false,
            "",
        )
        .await
    }
    /// `force` requests discovery because the caller's selection identity changed.
    /// A background refresh honors a failure backoff only while desired state,
    /// native files and the `runtime` selection key are those that failed.
    pub(crate) async fn prepare_refresh_mode(
        &self,
        target: &NativeSettingsTarget,
        mode: RefreshMode,
        force: bool,
        runtime: &str,
    ) -> Result<SettingsRefresh> {
        let state = self.state.clone().lock_owned().await;
        let generation = native_generation(&target.agent_dir)?;
        let secondary_generation = secondary_generation(target)?;
        let identity = NativeTargetIdentity::of(target);
        if mode == RefreshMode::Background {
            let deferred = self
                .retry
                .lock()
                .get(&target.profile_id)
                .is_some_and(|retry| {
                    retry.revision == state.revision
                        && retry.runtime == runtime
                        && retry.generation == generation
                        && retry.secondary_generation == secondary_generation
                        && tokio::time::Instant::now() < retry.next
                });
            if deferred {
                return Ok(SettingsRefresh::Unchanged);
            }
        }
        let ticket = |state: &State, generation, secondary_generation| {
            SettingsRefresh::Discover(RefreshTicket {
                identity: NativeTargetIdentity::of(target),
                revision: state.revision.clone(),
                epoch: state.epoch,
                active_environment: state.active_environment.clone(),
                active_epoch: state.active_epoch,
                generation,
                secondary_generation,
                attempt: attempt(state, &target.profile_id),
            })
        };
        if force || mode == RefreshMode::Forced {
            return Ok(ticket(&state, generation, secondary_generation));
        }
        let profile = state.profiles.get(&target.profile_id);
        let metadata = self
            .metadata
            .lock()
            .map_err(|_| "Native metadata cache is unavailable.")?;
        let current = profile.is_some_and(|p| {
            p.pending.is_empty()
                && !p.schema_fingerprint.is_empty()
                && p.runtime_version == target.runtime_version
        });
        // Background refresh trusts filesystem generations; interactive reads also
        // rediscover a minute-old observation.
        let fresh = |entry: &&CachedMetadata| {
            mode == RefreshMode::Background
                || entry.read_at.elapsed() < std::time::Duration::from_secs(60)
        };
        if current
            && let Some(entry) = metadata
                .get(&target.profile_id)
                .filter(|entry| {
                    entry.identity == identity
                        && entry.generation == generation
                        && entry.secondary_generation == secondary_generation
                })
                .filter(fresh)
        {
            return Ok(if mode == RefreshMode::Background {
                SettingsRefresh::Unchanged
            } else {
                SettingsRefresh::Cached(render(target, &entry.definitions, &state))
            });
        }
        Ok(ticket(&state, generation, secondary_generation))
    }
    /// Records the outcome of a refresh for background retry scheduling. A failure,
    /// or pending keys that all still carry application errors, backs off
    /// exponentially (10 s doubling to one hour) for the current revision, runtime
    /// selection and files.
    pub(crate) async fn record_refresh(
        &self,
        target: &NativeSettingsTarget,
        failed: bool,
        runtime: &str,
    ) {
        let state = self.state.lock().await;
        let stuck = failed
            || state.profiles.get(&target.profile_id).is_some_and(|p| {
                !p.pending.is_empty() && p.pending.iter().all(|key| p.errors.contains_key(key))
            });
        let mut retry = self.retry.lock();
        if !stuck {
            retry.remove(&target.profile_id);
            return;
        }
        let (Ok(generation), Ok(secondary_generation)) = (
            native_generation(&target.agent_dir),
            secondary_generation(target),
        ) else {
            retry.remove(&target.profile_id);
            return;
        };
        let failures = retry
            .get(&target.profile_id)
            .filter(|previous| {
                previous.revision == state.revision
                    && previous.runtime == runtime
                    && previous.generation == generation
                    && previous.secondary_generation == secondary_generation
            })
            .map_or(1, |previous| previous.failures.saturating_add(1));
        retry.insert(
            target.profile_id.clone(),
            RetryBackoff {
                revision: state.revision.clone(),
                runtime: runtime.into(),
                generation,
                secondary_generation,
                failures,
                next: tokio::time::Instant::now() + retry_delay(failures),
            },
        );
    }
    /// Records a terminal attempt failure (discovery, malformed response, failed
    /// readback) on each key whose pending intent is still the one attempted, so an
    /// accepted save never stays silently pending. Races with newer changes are left
    /// to the newer change's refresh. Publication notifies preference subscribers.
    pub(crate) async fn record_failure(&self, attempt: &RefreshAttempt, error: &str) -> Result<()> {
        if stale_attempt(error) || attempt.intents.is_empty() {
            return Ok(());
        }
        let _writer = self.writer().await;
        let guard = self.state.clone().lock_owned().await;
        let current: Vec<_> = attempt
            .intents
            .iter()
            .filter(|(key, fingerprint)| {
                guard
                    .profiles
                    .get(&attempt.profile)
                    .is_some_and(|p| p.pending.contains(*key) && !p.errors.contains_key(*key))
                    && intent(&guard, &attempt.profile, key) == **fingerprint
            })
            .map(|(key, _)| key.clone())
            .collect();
        if current.is_empty() {
            return Ok(());
        }
        let mut next = guard.clone();
        let p = next
            .profiles
            .get_mut(&attempt.profile)
            .ok_or("Profile missing.")?;
        for key in current {
            p.errors.insert(key, ATTEMPT_FAILED.into());
        }
        next.revision = revision();
        self.publish_async(guard, next).await.map(drop)
    }
    pub(crate) async fn discover_refresh(
        &self,
        target: &NativeSettingsTarget,
        ticket: RefreshTicket,
    ) -> Result<SettingsObservation> {
        if ticket.identity != NativeTargetIdentity::of(target)
            || native_generation(&target.agent_dir)? != ticket.generation
            || secondary_generation(target)? != ticket.secondary_generation
        {
            return Err("Native selection changed; refresh before saving.".into());
        }
        let (definitions, generation) = discover_observed(target).await?;
        let secondary_generation = secondary_generation(target)?;
        if generation != ticket.generation || secondary_generation != ticket.secondary_generation {
            return Err(
                "Native configuration changed while reading; refresh before saving.".into(),
            );
        }
        Ok(SettingsObservation {
            ticket,
            definitions,
            generation,
            secondary_generation,
        })
    }
    fn validate_observation(
        &self,
        target: &NativeSettingsTarget,
        state: &State,
        observation: &SettingsObservation,
    ) -> Result<()> {
        let ticket = &observation.ticket;
        if ticket.identity != NativeTargetIdentity::of(target)
            || state.revision != ticket.revision
            || state.epoch != ticket.epoch
            || state.active_epoch != ticket.active_epoch
            || state.active_environment != ticket.active_environment
        {
            return Err(
                "Settings or active native selection changed; refresh before saving.".into(),
            );
        }
        if native_generation(&target.agent_dir)? != observation.generation
            || secondary_generation(target)? != observation.secondary_generation
        {
            return Err("Native configuration changed outside Noli; refresh before saving.".into());
        }
        Ok(())
    }
    fn cache_metadata(
        &self,
        target: &NativeSettingsTarget,
        defs: &[NativeDefinition],
        generation: NativeGeneration,
        secondary_generation: BTreeMap<PathBuf, Option<NativeFileGeneration>>,
    ) -> Result<()> {
        self.metadata
            .lock()
            .map_err(|_| "Native metadata cache is unavailable.")?
            .insert(
                target.profile_id.clone(),
                CachedMetadata {
                    identity: NativeTargetIdentity::of(target),
                    definitions: sanitized_definitions(defs),
                    generation,
                    secondary_generation,
                    read_at: tokio::time::Instant::now(),
                },
            );
        Ok(())
    }
    /// Retry pending desired writes after restart/mesh merge; direct file drift is reported, not
    /// overwritten or promoted to Global. Call periodically and before new native session launch.
    pub async fn reconcile(&self, target: &NativeSettingsTarget) -> Result<NativeSettingsSnapshot> {
        match self.prepare_refresh(target, false).await? {
            SettingsRefresh::Cached(snapshot) => Ok(snapshot),
            SettingsRefresh::Unchanged => Err("Native discovery was not prepared.".into()),
            SettingsRefresh::Discover(ticket) => {
                let observation = self.discover_refresh(target, ticket).await?;
                self.commit_refresh(target, observation).await
            }
        }
    }
    pub(crate) async fn commit_refresh(
        &self,
        target: &NativeSettingsTarget,
        observation: SettingsObservation,
    ) -> Result<NativeSettingsSnapshot> {
        let _native = self.native_gate.lock().await;
        let writer = self.writer().await;
        let mut guard = self.state.clone().lock_owned().await;
        self.validate_observation(target, &guard, &observation)?;
        let mut generation = observation.generation;
        let secondary = observation.secondary_generation;
        let mut defs = observation.definitions;
        let mut next = guard.clone();
        let known_global = global_keys(&next, &target.profile_id);
        adopt_local(
            next.profiles.entry(target.profile_id.clone()).or_default(),
            &defs,
        );
        observe_local(
            target,
            next.profiles
                .get_mut(&target.profile_id)
                .ok_or("Profile missing.")?,
            &defs,
        );
        let schema_bytes = serde_json::to_vec(
            &defs
                .iter()
                .filter(|d| !secret(d))
                .map(|d| (&d.key, &d.value_type, &d.choices, &d.default))
                .collect::<Vec<_>>(),
        )
        .map_err(|_| "Cannot fingerprint installed native schema.".to_string())?;
        let schema_fingerprint = format!("{:x}", Sha256::digest(schema_bytes));
        let profile = next
            .profiles
            .get_mut(&target.profile_id)
            .ok_or("Profile missing.")?;
        profile
            .explicit_pending
            .extend(profile.staged.keys().cloned());
        if profile.runtime_version != target.runtime_version
            || profile.schema_fingerprint != schema_fingerprint
        {
            profile.pending.extend(
                profile
                    .machine
                    .keys()
                    .filter(|key| lock_reason(target, key).is_none())
                    .cloned(),
            );
            profile.pending.extend(known_global.iter().cloned());
            profile.runtime_version = target.runtime_version.clone();
            profile.schema_fingerprint = schema_fingerprint;
        }
        // Capture adoption before a native write: a crash must not reinterpret our own
        // just-written global baseline as a newly imported machine override on restart.
        if snapshot_changed(&guard, &next, &target.profile_id) {
            next.revision = revision();
        }
        guard = self.publish_async(guard, next).await?;
        next = guard.clone();
        let base = guard.clone();
        drop(guard);
        // Native validation and writes below run without the writer mutex.
        drop(writer);
        // Accepted saves are validated here, after their reply. A deterministic
        // rejection keeps the previous desired state effective and retains the
        // submitted value for the editor. A failure to run the validator keeps the
        // save staged and pending with an application error, retried under backoff.
        let mut validated = BTreeMap::new();
        let mut unvalidated = BTreeSet::new();
        let staged: Vec<_> = next.profiles[&target.profile_id]
            .staged
            .iter()
            .map(|(key, change)| (key.clone(), change.clone()))
            .collect();
        for (key, change) in staged {
            let verdict = match defs.iter().find(|d| d.key == key) {
                None => Err("This setting is unsupported by the installed runtime."),
                Some(def) if secret(def) || lock_reason(target, &key).is_some() => {
                    Err("This setting is sensitive or locked on this machine.")
                }
                Some(def)
                    if disables_managed_bridge(
                        &key,
                        desired_value(&change.desired, def).as_ref(),
                    ) =>
                {
                    Err("Noli's managed bridge cannot be disabled.")
                }
                Some(_) => match check_native(target, &key, &change.desired).await {
                    Verdict::Accepted(desired) => Ok(desired),
                    Verdict::Rejected => Err(
                        "The installed native validator rejected this value; the previous setting remains in effect.",
                    ),
                    Verdict::Unavailable => {
                        let p = next
                            .profiles
                            .get_mut(&target.profile_id)
                            .ok_or("Profile missing.")?;
                        p.errors.insert(key.clone(),"The native validator could not run; the accepted value is retained and will be retried.".into());
                        unvalidated.insert(key);
                        continue;
                    }
                },
            };
            drop(self.unchanged(&base).await?);
            let verdict = match verdict {
                Ok(desired) if change.global => {
                    let scope = sync_scope(&next, &target.profile_id).to_owned();
                    next.sync.append(&scope,&key,desired.clone()).map(|_|desired).map_err(|_|"Global settings synchronization is not authorized on this machine.")
                }
                Ok(desired) => {
                    let p = next
                        .profiles
                        .get_mut(&target.profile_id)
                        .ok_or("Profile missing.")?;
                    if desired == DesiredValue::Inherit {
                        p.machine.remove(&key);
                    } else {
                        p.machine.insert(key.clone(), desired.clone());
                    }
                    Ok(desired)
                }
                Err(error) => Err(error),
            };
            let p = next
                .profiles
                .get_mut(&target.profile_id)
                .ok_or("Profile missing.")?;
            p.staged.remove(&key);
            p.errors.remove(&key);
            match verdict {
                Ok(desired) => {
                    validated.insert(key, desired);
                }
                Err(error) => {
                    p.explicit_pending.remove(&key);
                    p.rejected.insert(
                        key,
                        RejectedChange {
                            error: error.into(),
                            change,
                        },
                    );
                }
            }
        }
        let pending: Vec<_> = next.profiles[&target.profile_id]
            .pending
            .iter()
            .filter(|key| !unvalidated.contains(*key))
            .cloned()
            .collect();
        for key in pending {
            let Some(def) = defs.iter().find(|d| d.key == key).cloned() else {
                next.profiles
                    .get_mut(&target.profile_id)
                    .ok_or("Profile missing.")?
                    .errors
                    .insert(
                        key,
                        "This installed runtime does not support the received key.".into(),
                    );
                continue;
            };
            if secret(&def) || lock_reason(target, &key).is_some() {
                next.profiles
                    .get_mut(&target.profile_id)
                    .ok_or("Profile missing.")?
                    .errors
                    .insert(
                        key,
                        "The received setting is sensitive or locked on this machine.".into(),
                    );
                continue;
            }
            let p = &next.profiles[&target.profile_id];
            let desired = effective_desired(&next, &target.profile_id, &key, &def);
            let value = desired_value(&desired, &def);
            if disables_managed_bridge(&key, value.as_ref()) {
                next.profiles
                    .get_mut(&target.profile_id)
                    .ok_or("Profile missing.")?
                    .errors
                    .insert(key, "Noli's managed bridge cannot be disabled.".into());
                continue;
            }
            // Observed drift cannot be overwritten; don't spawn a validator for a write
            // we will not attempt. Explicit failures retain their application diagnostic.
            let default_elided = matches!(desired, DesiredValue::Default)
                && def.saved.is_none()
                && def.effective == def.default;
            if def.saved != value
                && !default_elided
                && p.materialized
                    .get(&key)
                    .is_some_and(|previous| previous != &def.saved)
            {
                let p = next
                    .profiles
                    .get_mut(&target.profile_id)
                    .ok_or("Profile missing.")?;
                if p.explicit_pending.contains(&key) {
                    p.errors.entry(key).or_insert_with(|| DRIFT_ERROR.into());
                } else {
                    p.errors.insert(key, DRIFT_ERROR.into());
                }
                continue;
            }
            if validated.get(&key) != Some(&desired)
                && run_native(target, "validate", vec![change_json(&key, &desired)])
                    .await
                    .is_err()
            {
                next.profiles
                    .get_mut(&target.profile_id)
                    .ok_or("Profile missing.")?
                    .errors
                    .insert(
                        key,
                        "The installed native validator rejected the retained desired value."
                            .into(),
                    );
                continue;
            }
            // A concurrent desired-state/membership/selection change leaves pending
            // work intact for the existing refresh retry, never acknowledges stale work.
            drop(self.unchanged(&base).await?);
            // Crash after native write but before materialization acknowledgement is idempotent.
            if def.saved != value && !default_elided {
                let mut op = change_json(&key, &desired);
                op["check"] = Value::Bool(true);
                if let Some(v) = &def.saved {
                    op["previous"] = v.clone();
                }
                // Revalidate immediately before each native write, including after validator I/O.
                if native_generation(&target.agent_dir)? != generation
                    || secondary_generation(target)? != secondary
                {
                    return Err(
                        "Native configuration changed outside Noli; refresh before saving.".into(),
                    );
                }
                match run_native(target, "write", vec![op]).await {
                    Ok(result) => {
                        let written: Vec<NativeDefinition> = serde_json::from_value(result)
                            .map_err(|_| "Invalid native materialization response.".to_string())?;
                        // Writes return authoritative definitions but no filesystem generation.
                        // Bracket a read only on this real mutation path before stamping metadata
                        // or acknowledging pending; an intervening replacement cannot look fresh.
                        let (observed, observed_generation) = discover_observed(target).await?;
                        if fingerprint(&written)? != fingerprint(&observed)?
                            || secondary_generation(target)? != secondary
                        {
                            return Err("Native configuration changed after materializing; refresh before saving.".into());
                        }
                        defs = written;
                        generation = observed_generation;
                    }
                    Err(_) => {
                        next.profiles.get_mut(&target.profile_id).ok_or("Profile missing.")?.errors.insert(key,"Native validation or write failed; desired state is retained for retry.".into());
                        continue;
                    }
                }
            }
            let saved = defs
                .iter()
                .find(|d| d.key == key)
                .and_then(|d| d.saved.clone());
            let p = next
                .profiles
                .get_mut(&target.profile_id)
                .ok_or("Profile missing.")?;
            p.materialized.insert(key.clone(), saved);
            p.pending.remove(&key);
            p.errors.remove(&key);
            p.explicit_pending.remove(&key);
        }
        // Only acknowledge unshadowed, successfully materialized operations; machine overrides
        // remain locally effective and are explicitly reported instead of pretending application.
        // Recomputed: accepted Global saves may have appended operations above.
        for key in global_keys(&next, &target.profile_id) {
            let p = &next.profiles[&target.profile_id];
            if !p.pending.contains(&key)
                && !p.errors.contains_key(&key)
                && !p.machine.contains_key(&key)
            {
                let ids: Vec<_> = global_candidates(&next, &target.profile_id, &key)
                    .into_iter()
                    .map(|op| op.id.clone())
                    .collect();
                for id in ids {
                    next.sync.acknowledge(id, true);
                }
            } else {
                let ids: Vec<_> = global_candidates(&next, &target.profile_id, &key)
                    .into_iter()
                    .map(|op| op.id.clone())
                    .collect();
                for id in ids {
                    next.sync.acknowledge(id, false);
                }
            }
        }
        let updated_fingerprint = fingerprint(&defs)?;
        let profile = next
            .profiles
            .get_mut(&target.profile_id)
            .ok_or("Profile missing.")?;
        profile.fingerprint = updated_fingerprint;
        profile.native_generation = Some(generation.clone());
        let _writer = self.writer().await;
        let mut guard = self.unchanged(&base).await?;
        if native_generation(&target.agent_dir)? != generation
            || secondary_generation(target)? != secondary
        {
            return Err(
                "Native configuration changed while materializing; refresh before saving.".into(),
            );
        }
        if snapshot_changed(&guard, &next, &target.profile_id) {
            next.revision = revision();
        }
        guard = self.publish_async(guard, next).await?;
        self.cache_metadata(target, &defs, generation, secondary)?;
        Ok(render(target, &defs, &guard))
    }
}

fn candidates(
    state: &State,
    profile: &str,
    key: &str,
    def: Option<&NativeDefinition>,
) -> Vec<NativeSettingCandidate> {
    global_candidates(state, profile, key)
        .iter()
        .map(|op| NativeSettingCandidate {
            author: op.id.author.clone(),
            sequence: op.id.sequence,
            value: if def.is_some_and(secret) {
                None
            } else {
                match (&op.desired, def) {
                    (DesiredValue::Set(v), _) => Some(v.clone()),
                    (DesiredValue::Default, Some(d)) => d.default.clone(),
                    _ => None,
                }
            },
            mode: match &op.desired {
                DesiredValue::Set(_) => "set",
                DesiredValue::Default => "default",
                DesiredValue::Inherit => "inherit",
            }
            .into(),
        })
        .collect()
}
fn render(
    target: &NativeSettingsTarget,
    defs: &[NativeDefinition],
    state: &State,
) -> NativeSettingsSnapshot {
    let p = state.profiles.get(&target.profile_id);
    let mut settings: Vec<_> = defs
        .iter()
        .filter(|def| def.key != "skills.customDirectories")
        .map(|def| {
            let sensitive = secret(def);
            // An accepted save shows its submitted value (pending) until validated; a
            // rejected one keeps showing it (with its error) so the input is recoverable.
            let staged = p.and_then(|p| {
                p.staged
                    .get(&def.key)
                    .or_else(|| p.rejected.get(&def.key).map(|rejected| &rejected.change))
            });
            let global_desired = match staged {
                Some(change) if change.global => Some(&change.desired),
                _ => global(state, &target.profile_id, &def.key),
            };
            let machine = match staged {
                Some(change) if !change.global => {
                    (change.desired != DesiredValue::Inherit).then_some(&change.desired)
                }
                _ => p.and_then(|p| p.machine.get(&def.key)),
            };
            let global = global_desired.and_then(|v| desired_value(v, def));
            let drift = p
                .and_then(|p| p.materialized.get(&def.key))
                .is_some_and(|v| v != &def.saved);
            let pending = p.is_some_and(|p| p.pending.contains(&def.key));
            let error = p
                .and_then(|p| {
                    p.errors
                        .get(&def.key)
                        .or_else(|| p.rejected.get(&def.key).map(|rejected| &rejected.error))
                })
                .cloned();
            let conflict = global_candidates(state, &target.profile_id, &def.key).len() > 1;
            let source = if !matches!(def.provenance.as_str(), "global" | "default") {
                def.provenance.clone()
            } else if machine.is_some() {
                "machine".into()
            } else if global_desired.is_some_and(|desired| *desired != DesiredValue::Inherit) {
                "global".into()
            } else {
                def.provenance.clone()
            };
            let description = short_description(&def.description, &def.key);
            NativeSetting {
                key: def.key.clone(),
                label: if def.label.is_empty() {
                    human_label(&def.key)
                } else {
                    def.label.clone()
                },
                description,
                category: category(&def.key).into(),
                common: common(&def.key),
                value_type: def.value_type.clone(),
                choices: if sensitive {
                    vec![]
                } else {
                    def.choices.clone()
                },
                value: if sensitive {
                    None
                } else {
                    def.effective.clone()
                },
                saved: if sensitive { None } else { def.saved.clone() },
                global: if sensitive { None } else { global },
                default: if sensitive { None } else { def.default.clone() },
                machine: if sensitive {
                    None
                } else {
                    machine.and_then(|m| desired_value(m, def))
                },
                machine_override: !sensitive && machine.is_some(),
                global_override: !sensitive
                    && global_desired.is_some_and(|desired| *desired != DesiredValue::Inherit),
                candidates: candidates(state, &target.profile_id, &def.key, Some(def)),
                provisional_author: global_candidates(state, &target.profile_id, &def.key)
                    .last()
                    .map(|op| op.id.author.clone()),
                source,
                sensitive,
                requires_trust: crate::native_schema::executable_setting(
                    &def.key,
                    def.effective.as_ref().unwrap_or(&Value::Null),
                ),
                portable: !sensitive
                    && portable_value(&def.key, def.effective.as_ref().unwrap_or(&Value::Null)),
                locked: lock_reason(target, &def.key).map(str::to_owned),
                applicability: applicability(&def.key),
                status: if drift && error.as_deref() == Some(DRIFT_ERROR) {
                    "drift"
                } else if error.is_some() {
                    "incompatible"
                } else if drift {
                    "drift"
                } else if pending {
                    "pending"
                } else if def.key == CONSENT_KEY && p.is_some_and(|p| p.adopted_consent) {
                    "adopted"
                } else if conflict {
                    "conflict"
                } else {
                    "applied"
                }
                .into(),
                error,
            }
        })
        .collect();
    for key in global_keys(state, &target.profile_id) {
        if key != "skills.customDirectories" && !defs.iter().any(|d| d.key == key) {
            settings.push(NativeSetting {
                key: key.clone(),
                label: human_label(&key),
                description: "This runtime does not expose this received setting.".into(),
                category: category(&key).into(),
                common: false,
                value_type: "unsupported".into(),
                choices: vec![],
                value: None,
                saved: None,
                global: None,
                default: None,
                machine: None,
                machine_override: false,
                global_override: global(state, &target.profile_id, &key)
                    .is_some_and(|desired| *desired != DesiredValue::Inherit),
                candidates: candidates(state, &target.profile_id, &key, None),
                provisional_author: global_candidates(state, &target.profile_id, &key)
                    .last()
                    .map(|op| op.id.author.clone()),
                source: "global".into(),
                sensitive: false,
                requires_trust: false,
                portable: true,
                locked: None,
                applicability: "Requires an upstream runtime that supports this key.".into(),
                status: "incompatible".into(),
                error: Some("Desired state is retained; no native file was modified.".into()),
            });
        }
    }
    NativeSettingsSnapshot {
        profile: target.profile_id.clone(),
        runtime_version: target.runtime_version.clone(),
        revision: state.revision.clone(),
        settings,
        sync: sync_status(state),
    }
}

fn human_label(key: &str) -> String {
    let mut output = String::new();
    let mut prev_lower = false;
    for c in key.chars() {
        if c == '.' || c == '_' {
            output.push(' ');
            prev_lower = false;
        } else {
            if c.is_uppercase() && prev_lower {
                output.push(' ');
            }
            output.push(c);
            prev_lower = c.is_lowercase();
        }
    }
    if let Some(first) = output.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    output
}
fn short_description(description: &str, key: &str) -> String {
    if !description.trim().is_empty() {
        let line = description.lines().next().unwrap_or(description).trim();
        let sentence = line
            .split(". ")
            .next()
            .unwrap_or(line)
            .trim_end_matches('.');
        return format!("{sentence}.");
    }
    if key.starts_with("thinkingBudgets.") {
        return format!(
            "Limits reasoning tokens at the {} thinking level when the provider supports budgets.",
            key.trim_start_matches("thinkingBudgets.")
        );
    }
    // Exact semantics for config-file-only model settings, established in native model-settings.
    match key {
        "modelRoles" => "Assigns models and fallbacks to native model roles.",
        "modelPresets" => "Defines reusable model configurations for native model selection.",
        "modelTags" => "Groups native model choices under searchable tags.",
        "enabledModels" => "Limits which models appear in native model selection.",
        "enabledProviders" => "Allows the listed providers in native provider discovery.",
        "disabledProviders" => "Disables the listed providers in native provider discovery.",
        "modelProviderOrder" => "Orders providers when resolving native model choices.",
        "cycleOrder" => "Sets the native model cycling order.",
        "auth.broker.url" => "Connects this machine to the configured native credential broker.",
        "auth.broker.token" => "Authenticates this machine to its native credential broker.",
        "auth.accountPolicies" => {
            "Sets native credential-account routing and availability policies."
        }
        "providers.anthropic.slowMode" => {
            "Allows Anthropic's low-priority lane when subscription limits are reached."
        }
        "retry.enabled" => "Retries eligible failed model requests using native retry policy.",
        "retry.baseDelayMs" => {
            "Sets the initial delay between native retry attempts in milliseconds."
        }
        "compaction.reserveTokens" => {
            "Reserves context tokens for the next response and compaction work."
        }
        "compaction.keepRecentTokens" => {
            "Keeps this many recent conversation tokens when compacting context."
        }
        "compaction.autoContinue" => {
            "Continues the native turn after automatic context compaction."
        }
        "compaction.remoteEndpoint" => "Uses this machine's configured remote compaction service.",
        "compaction.v2RetainedMessageBudget" => {
            "Limits the message token budget retained by native v2 compaction."
        }
        "branchSummary.reserveTokens" => "Reserves tokens when generating native branch summaries.",
        "task.disabledAgents" => {
            "Prevents the task tool from starting the listed native agent types."
        }
        "task.agentModelOverrides" => "Assigns model choices to individual native agent types.",
        "task.agentServiceTierOverrides" => {
            "Sets provider service tiers for individual native agent types."
        }
        "task.agentCompactionThresholdOverrides" => {
            "Sets automatic compaction thresholds for individual native agent types."
        }
        "task.agentPrewalk" => {
            "Configures prewalk model handoffs for individual native agent types."
        }
        "task.agentAdvisor" => "Configures advisor choices for individual native agent types.",
        "memories.enabled" => {
            "Enables the legacy local-memory mode rather than choosing a modern memory backend."
        }
        "memories.maxRolloutsPerStartup" => {
            "Limits conversation rollouts processed for local memory at startup."
        }
        "memories.maxRolloutAgeDays" => {
            "Excludes older conversation rollouts from local-memory processing."
        }
        "memories.minRolloutIdleHours" => {
            "Waits this many idle hours before processing a rollout for memory."
        }
        "memories.threadScanLimit" => {
            "Limits how many native threads local-memory discovery scans."
        }
        "memories.maxRawMemoriesForGlobal" => {
            "Limits raw memories included in global-memory consolidation."
        }
        "memories.stage1Concurrency" => {
            "Limits concurrent first-stage local-memory extraction jobs."
        }
        "memories.stage1LeaseSeconds" => {
            "Sets the first-stage memory extraction lease duration in seconds."
        }
        "memories.stage1RetryDelaySeconds" => {
            "Delays failed first-stage memory extraction retries in seconds."
        }
        "memories.phase2LeaseSeconds" => "Sets the memory consolidation lease duration in seconds.",
        "memories.phase2RetryDelaySeconds" => {
            "Delays failed memory consolidation retries in seconds."
        }
        "memories.phase2HeartbeatSeconds" => {
            "Sets how often memory consolidation renews its lease."
        }
        "memories.rolloutPayloadPercent" => {
            "Limits the rollout share of the memory extraction payload."
        }
        "memories.phase1InputTokenLimit" => {
            "Limits input tokens used by first-stage memory extraction."
        }
        "memories.fallbackTokenLimit" => {
            "Sets the fallback token limit for native memory processing."
        }
        "memories.summaryInjectionTokenLimit" => {
            "Limits local-memory summary tokens added to conversation context."
        }
        "sharpshooter.intervalMinutes" => {
            "Sets the interval between Sharpshooter memory extraction runs."
        }
        "sharpshooter.injectionTokenLimit" => {
            "Limits Sharpshooter memory tokens added to conversation context."
        }
        "autolearn.minToolCalls" => {
            "Requires this many tool calls before automatic learning capture."
        }
        "mnemopi.retainEveryNTurns" | "hindsight.retainEveryNTurns" => {
            "Stores conversation memory after this many completed turns."
        }
        "mnemopi.recallLimit" => "Limits the number of local memories returned by recall.",
        "mnemopi.recallContextTurns" | "hindsight.recallContextTurns" => {
            "Uses this many recent turns to build the memory recall query."
        }
        "mnemopi.recallMaxQueryChars" | "hindsight.recallMaxQueryChars" => {
            "Limits the text length of automatically generated memory recall queries."
        }
        "mnemopi.injectionTokenLimit" => {
            "Limits local-memory tokens injected into conversation context."
        }
        "mnemopi.debug" | "hindsight.debug" => {
            "Enables native diagnostic logging for this memory backend."
        }
        "hindsight.bankIdPrefix" => {
            "Adds a prefix when deriving native Hindsight memory bank identifiers."
        }
        "hindsight.bankMission" => "Sets the mission supplied to the Hindsight memory bank.",
        "hindsight.retainMission" => "Sets the mission used when retaining Hindsight memories.",
        "hindsight.retainOverlapTurns" => {
            "Includes overlapping conversation turns between memory retention chunks."
        }
        "hindsight.retainContext" => "Labels the context attached to retained Hindsight memories.",
        "hindsight.recallBudget" => "Selects the Hindsight recall processing budget.",
        "hindsight.recallMaxTokens" => "Limits tokens returned by Hindsight memory recall.",
        "hindsight.recallTypes" => "Selects which native Hindsight memory types recall searches.",
        "hindsight.requestTimeoutMs" => {
            "Limits general Hindsight requests to this duration in milliseconds."
        }
        "hindsight.reflectTimeoutMs" => {
            "Limits Hindsight reflection requests to this duration in milliseconds."
        }
        "hindsight.recallTimeoutMs" => {
            "Limits Hindsight recall requests to this duration in milliseconds."
        }
        "hindsight.retainTimeoutMs" => {
            "Limits Hindsight retention requests to this duration in milliseconds."
        }
        "hindsight.mentalModelMaxRenderChars" => {
            "Limits curated Hindsight mental-model text added at startup."
        }
        "async.maxJobs" => "Limits simultaneous native background jobs.",
        "shellPath" => "Selects this machine's executable for native shell commands.",
        "bashInterceptor.patterns" => {
            "Defines shell-command patterns redirected to dedicated native tools."
        }
        "shellMinimizer.settingsPath" => {
            "Loads shell-output compression rules from this machine's file."
        }
        "shellMinimizer.only" => "Restricts shell-output compression to the listed filters.",
        "shellMinimizer.except" => "Excludes the listed filters from shell-output compression.",
        "shellMinimizer.maxCaptureBytes" => {
            "Limits captured shell output before native compression."
        }
        "shellMinimizer.legacyFilters" => "Selects legacy native shell-output filtering behavior.",
        "bash.autoBackground.thresholdMs" => {
            "Backgrounds eligible shell commands after this many milliseconds."
        }
        "eval.autoBackground.thresholdMs" => {
            "Backgrounds eligible eval cells after this many milliseconds."
        }
        "edit.modelVariants" => {
            "Selects native editing formats by case-insensitive model-name match."
        }
        "searxng.token" => "Authenticates this machine's SearXNG web-search requests.",
        "searxng.basicUsername" => "Sets this machine's HTTP Basic username for SearXNG.",
        "searxng.basicPassword" => "Sets this machine's HTTP Basic password for SearXNG.",
        "searxng.categories" => "Selects categories requested from SearXNG search.",
        "searxng.engines" => "Selects engines requested from SearXNG search.",
        "searxng.language" => "Selects the language requested from SearXNG search.",
        "searxng.safesearch" => "Sets the SearXNG safe-search filtering level.",
        "images.urls.options" => "Configures native image publication backend options.",
        "images.urls.credentials" => {
            "Authenticates this machine's native image publication backend."
        }
        "stt.language" => "Selects the language used by native speech transcription.",
        "extensions" => "Loads explicitly configured native extension modules or packages.",
        "disabledExtensions" => "Disables the listed discovered native extension identifiers.",
        "skills.enabled" => "Enables native skill discovery and loading.",
        "skills.enableCodexUser" => {
            "Includes skills discovered in this machine's Codex user configuration."
        }
        "skills.enableClaudeUser" => {
            "Includes skills discovered in this machine's Claude user configuration."
        }
        "skills.enableClaudeProject" => {
            "Includes skills discovered in the project's Claude configuration."
        }
        "skills.enablePiUser" => "Includes skills discovered in native user configuration.",
        "skills.enablePiProject" => "Includes skills discovered in native project configuration.",
        "skills.enableAgentsUser" => {
            "Includes skills discovered in user-level agent configuration."
        }
        "skills.enableAgentsProject" => {
            "Includes skills discovered in project-level agent configuration."
        }
        "skills.customDirectories" => {
            "Discovers additional skills in this machine's configured directories."
        }
        "skills.ignoredSkills" => "Excludes the listed skills from native discovery.",
        "skills.includeSkills" => "Restricts native skill discovery to the listed skills.",
        "commit.mapReduceEnabled" => {
            "Summarizes large diffs in batches before generating commit messages."
        }
        "commit.mapReduceThreshold" => {
            "Sets when native commit generation switches to batched diff summaries."
        }
        "commit.mapBatchTokenBudget" => "Limits tokens in each native commit-summary batch.",
        "commit.cacheEnabled" => "Reuses cached native commit-generation results.",
        "commit.cacheTtlDays" => {
            "Expires native commit-generation cache entries after this many days."
        }
        "commit.changelogMaxDiffChars" => "Limits diff text used for native changelog generation.",
        "gc.blobs" => "Includes unreferenced native blobs in garbage collection.",
        "gc.archive" => "Includes cold native sessions in archive maintenance.",
        "gc.wal" => "Includes native database write-ahead logs in garbage collection.",
        "gc.coldArchiveAfterDays" => "Archives eligible native sessions after this many idle days.",
        "gc.retainNewestGlobal" => "Keeps this many newest native sessions across all directories.",
        "gc.retainNewestPerCwd" => "Keeps this many newest native sessions per working directory.",
        "gc.stale" => {
            "Allows native cleanup of stale user-visible reports and collaboration replicas."
        }
        "gc.staleRetainNewest" => "Keeps this many newest stale native artifacts during cleanup.",
        "gc.staleRetainDays" => "Keeps stale native artifacts for this many days.",
        "setupVersion" => "Records the native setup migration version owned by Noli.",
        "dev.autoqaPush.token" => "Authenticates native diagnostic reports sent from this machine.",
        "dev.autoqaConsent" => "Controls consent for sending native tool diagnostic reports.",
        "statusLine.leftSegments" => {
            "Orders the segments on the native terminal status line's left side."
        }
        "statusLine.rightSegments" => {
            "Orders the segments on the native terminal status line's right side."
        }
        "statusLine.segmentOptions" => {
            "Configures individual native terminal status-line segments."
        }
        "tui.maxInlineImageColumns" => "Limits inline native terminal image width in columns.",
        "tui.maxInlineImageRows" => "Limits inline native terminal image height in rows.",
        "tui.maxInlineImages" => {
            "Limits live inline native terminal images before older images become text."
        }
        _ => "Configures this native OMP setting; upstream provides no explanation.",
    }
    .into()
}
#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    #[test]
    fn managed_provider_admission_settings_are_locked() {
        let target = NativeSettingsTarget {
            profile_id: "noli-test".into(),
            runtime_version: None,
            agent_dir: PathBuf::new(),
            cwd: PathBuf::new(),
            sdk_root: PathBuf::new(),
            launcher: std::sync::Arc::new(noli_adapter_omp::LocalLauncher::default()),
            locks: BTreeMap::new(),
        };
        for key in ["enabledModels", "enabledProviders", "disabledProviders"] {
            assert_eq!(lock_reason(&target, key), Some("Managed by Noli routing"));
        }
        assert_eq!(
            lock_reason(&target, "skills.customDirectories"),
            Some("Managed by Noli Skills")
        );
        assert_eq!(
            lock_reason(&target, "skills"),
            Some("Managed by Noli Skills")
        );
        assert_eq!(lock_reason(&target, "providers.fetch"), None);
    }

    #[test]
    fn bridge_disable_guard_preserves_other_extension_controls() {
        assert!(!disables_managed_bridge(
            "disabledExtensions",
            Some(&json!([
                "skill:custom",
                "extension-module:custom",
                "plugin:custom"
            ]))
        ));
        for id in [
            "plugin:omp-noli",
            "extension-module:omp-noli",
            "extension-module:src",
            "/private/plugins/omp-noli/src/index.ts",
        ] {
            assert!(disables_managed_bridge(
                "disabledExtensions",
                Some(&json!([id]))
            ));
        }
        assert!(!disables_managed_bridge("disabledExtensions", None));
        assert!(!disables_managed_bridge(
            "extensions",
            Some(&json!(["omp-noli"]))
        ));
    }

    fn credential_definition(saved: Option<Value>) -> NativeDefinition {
        NativeDefinition {
            key: "auth.broker.token".into(),
            label: "Broker token".into(),
            description: String::new(),
            value_type: "string".into(),
            choices: vec![],
            default: None,
            effective: saved.clone(),
            saved,
            provenance: "global".into(),
            credential: true,
            protocol_default: vec![],
        }
    }

    #[test]
    fn managed_skills_directories_are_not_exposed_in_settings() {
        let mut managed = credential_definition(Some(json!(["/private/bundled-generation"])));
        managed.key = "skills.customDirectories".into();
        managed.credential = false;
        let mut ordinary = managed.clone();
        ordinary.key = "skills.enableSkillCommands".into();
        ordinary.saved = Some(json!(true));
        ordinary.effective = Some(json!(true));
        let definitions = [managed, ordinary];
        assert_eq!(sanitized_definitions(&definitions).len(), 1);
        let target = NativeSettingsTarget {
            profile_id: "noli-test".into(),
            runtime_version: None,
            agent_dir: PathBuf::new(),
            cwd: PathBuf::new(),
            sdk_root: PathBuf::new(),
            launcher: std::sync::Arc::new(noli_adapter_omp::LocalLauncher::default()),
            locks: BTreeMap::new(),
        };
        let state = State {
            format: 1,
            revision: revision(),
            profiles: BTreeMap::new(),
            sync: NativeSyncState::new("skills-metadata-test".into()).expect("sync identity"),
            preferences: Default::default(),
            gateway_sync: None,
            gateway_replicas: BTreeMap::new(),
            active_environment: None,
            epoch: 0,
            active_epoch: 0,
            pairing_epoch: 0,
        };
        let snapshot = render(&target, &definitions, &state);
        assert_eq!(snapshot.settings.len(), 1);
        assert_eq!(snapshot.settings[0].key, "skills.enableSkillCommands");
        assert!(
            !serde_json::to_string(&snapshot)
                .expect("settings serialization")
                .contains("bundled-generation")
        );
    }

    #[test]
    fn secret_only_external_replace_rejects_loaded_generation_without_secret_digest() {
        let dir = tempfile::tempdir().expect("private agent directory");
        let path = dir.path().join("config.yml");
        // Synthetic fixture values, not real credentials. Equal lengths ensure inode/
        // timestamps, rather than value length or secret hashing, detect replacement.
        std::fs::write(
            &path,
            "auth:\n  broker:\n    token: fixture-old\nunrelated: preserved\n",
        )
        .expect("initial native configuration");
        let old = credential_definition(Some(json!("fixture-old")));
        let loaded_generation = native_generation(dir.path()).expect("loaded generation");
        let profile = ProfileState {
            fingerprint: fingerprint(&[old]).expect("redacted fingerprint"),
            native_generation: Some(loaded_generation.clone()),
            ..Default::default()
        };
        let replacement = dir.path().join("replacement.yml");
        std::fs::write(
            &replacement,
            "auth:\n  broker:\n    token: fixture-new\nunrelated: preserved\n",
        )
        .expect("replacement native configuration");
        std::fs::rename(replacement, &path).expect("external atomic replacement");
        let changed = credential_definition(Some(json!("fixture-new")));
        let observed_generation = native_generation(dir.path()).expect("observed generation");
        assert_ne!(loaded_generation, observed_generation);
        assert_eq!(
            profile.fingerprint,
            fingerprint(std::slice::from_ref(&changed)).expect("redacted fingerprint")
        );
        assert_eq!(
            check_observed(
                Some(&profile),
                std::slice::from_ref(&changed),
                &observed_generation
            )
            .expect_err("stale secret edit rejected"),
            "Native configuration changed outside Noli; refresh before saving."
        );
        let refreshed = ProfileState {
            native_generation: Some(observed_generation.clone()),
            ..profile.clone()
        };
        assert!(
            check_observed(
                Some(&refreshed),
                std::slice::from_ref(&changed),
                &observed_generation
            )
            .is_ok()
        );

        let store = NativeSettingsStore::open(&dir.path().join("state"), "credential-test".into())
            .expect("private state");
        let mut state = State {
            format: 1,
            revision: revision(),
            profiles: BTreeMap::from([("profile".into(), refreshed)]),
            sync: NativeSyncState::new("credential-test".into()).expect("sync identity"),
            preferences: Default::default(),
            gateway_sync: None,
            gateway_replicas: BTreeMap::new(),
            active_environment: None,
            epoch: 0,
            active_epoch: 0,
            pairing_epoch: 0,
        };
        adopt_local(
            state.profiles.get_mut("profile").expect("profile"),
            &[changed],
        );
        persist(&store.path, &state).expect("persist only safe state");
        let persisted = std::fs::read_to_string(&store.path).expect("private state bytes");
        for value in ["fixture-old", "fixture-new"] {
            assert!(!persisted.contains(value));
            assert!(!persisted.contains(&format!("{:x}", Sha256::digest(value.as_bytes()))));
        }
        assert!(state.profiles["profile"].machine.is_empty());
        assert!(state.profiles["profile"].materialized.is_empty());
        assert!(state.sync.operations.is_empty());
        assert!(
            std::fs::read_to_string(path)
                .expect("native configuration")
                .contains("unrelated: preserved")
        );
    }

    #[test]
    fn confidential_set_default_and_inherit_always_compare_observed_native_value() {
        let def = credential_definition(Some(json!("fixture-observed")));
        for desired in [
            DesiredValue::Set(json!("fixture-submitted")),
            DesiredValue::Default,
            DesiredValue::Inherit,
        ] {
            let operation = confidential_operation(&def.key, &desired, &def);
            assert_eq!(operation["check"], json!(true));
            assert_eq!(operation["previous"], json!("fixture-observed"));
            assert_eq!(operation["mode"], change_json(&def.key, &desired)["mode"]);
        }
        let absent = credential_definition(None);
        let operation = confidential_operation(&absent.key, &DesiredValue::Inherit, &absent);
        assert_eq!(operation["check"], json!(true));
        assert!(operation.get("previous").is_none());
    }

    #[tokio::test]
    async fn duplicate_verified_delivery_preserves_loaded_settings_revision() {
        let dir = tempfile::tempdir().expect("temporary private state");
        let store = NativeSettingsStore::open(dir.path(), "local-a".into()).expect("open settings");
        let mut peer = NativeSyncState::new("local-b".into()).expect("peer state");
        peer.authorize(
            "mesh-a".into(),
            store.identity().await.expect("local identity"),
            "group".into(),
            "A".into(),
            true,
        )
        .expect("authorize local");
        store
            .authorize(
                "mesh-b".into(),
                peer.identity().expect("peer identity"),
                "group".into(),
                "B".into(),
                true,
            )
            .await
            .expect("authorize peer");

        let loaded = store.state.lock().await.revision.clone();
        assert!(
            store
                .merge_from("mesh-b", peer.encode_for("mesh-a").expect("empty snapshot"))
                .await
                .expect("verified empty delivery")
                .is_empty()
        );
        assert_eq!(store.state.lock().await.revision, loaded);

        let operation = peer
            .append(
                "logical-profile",
                "retry.enabled",
                DesiredValue::Set(json!(true)),
            )
            .expect("signed operation");
        let delivery = peer.encode_for("mesh-a").expect("signed snapshot");
        assert_eq!(
            store
                .merge_from("mesh-b", delivery.clone())
                .await
                .expect("fresh delivery"),
            BTreeSet::from(["logical-profile".into()])
        );
        let first_delivery_revision = store.state.lock().await.revision.clone();
        assert_ne!(first_delivery_revision, loaded);
        let loaded = first_delivery_revision;
        assert!(
            store
                .merge_from("mesh-b", delivery)
                .await
                .expect("verified duplicate")
                .is_empty()
        );
        assert_eq!(store.state.lock().await.revision, loaded);

        store
            .mark_offline("mesh-b")
            .await
            .expect("offline delivery status");
        peer.applied.insert(operation.clone());
        assert!(
            store
                .merge_from(
                    "mesh-b",
                    peer.encode_for("mesh-a").expect("acknowledged snapshot")
                )
                .await
                .expect("verified acknowledgement")
                .is_empty()
        );
        {
            let state = store.state.lock().await;
            assert_eq!(state.revision, loaded);
            assert!(
                state.sync.grants["mesh-b"]
                    .acknowledged
                    .contains(&operation)
            );
            assert_eq!(state.sync.grants["mesh-b"].status, "applied");
        }
        drop(store);
        let store = NativeSettingsStore::open(dir.path(), "local-a".into())
            .expect("reload acknowledged state");
        let mut forged = peer.encode_for("mesh-a").expect("snapshot to tamper");
        forged.operations[0].desired = DesiredValue::Set(json!(false));
        assert!(store.merge_from("mesh-b", forged).await.is_err());
        assert_eq!(store.state.lock().await.revision, loaded);

        peer.append(
            "logical-profile",
            "retry.enabled",
            DesiredValue::Set(json!(false)),
        )
        .expect("changed desired operation");
        assert_eq!(
            store
                .merge_from(
                    "mesh-b",
                    peer.encode_for("mesh-a").expect("changed snapshot")
                )
                .await
                .expect("changed desired delivery"),
            BTreeSet::from(["logical-profile".into()])
        );
        assert_ne!(store.state.lock().await.revision, loaded);
    }

    #[tokio::test]
    async fn single_environment_sync_distinct_native_ids_share_new_portable_scope_and_keep_legacy_signed_state()
     {
        let a_dir = tempfile::tempdir().expect("A");
        let b_dir = tempfile::tempdir().expect("B");
        let a = NativeSettingsStore::open(a_dir.path(), "active-a".into()).expect("A store");
        let b = NativeSettingsStore::open(b_dir.path(), "active-b".into()).expect("B store");
        a.set_active_environment("import-machine-a").await;
        b.set_active_environment("import-machine-b").await;
        a.authorize(
            "mesh-b".into(),
            b.identity().await.expect("B identity"),
            "group".into(),
            "B".into(),
            true,
        )
        .await
        .expect("A grant");
        b.authorize(
            "mesh-a".into(),
            a.identity().await.expect("A identity"),
            "group".into(),
            "A".into(),
            true,
        )
        .await
        .expect("B grant");
        let legacy;
        {
            let mut state = a.state.lock().await;
            legacy = state
                .sync
                .append(
                    "historical",
                    "retry.enabled",
                    DesiredValue::Set(json!(false)),
                )
                .expect("legacy operation");
            let scope = sync_scope(&state, "import-machine-a").to_owned();
            state
                .sync
                .append(&scope, "retry.enabled", DesiredValue::Set(json!(true)))
                .expect("active portable operation");
        }
        b.merge_from(
            "mesh-a",
            a.encode_for("mesh-b").await.expect("signed delivery"),
        )
        .await
        .expect("verified merge");
        let state = b.state.lock().await;
        assert_eq!(
            global(&state, "import-machine-b", "retry.enabled"),
            Some(&DesiredValue::Set(json!(true)))
        );
        assert_eq!(
            global(&state, "historical", "retry.enabled"),
            Some(&DesiredValue::Set(json!(false)))
        );
        assert!(
            state.profiles["import-machine-b"]
                .pending
                .contains("retry.enabled")
        );
        assert!(
            state.profiles["historical"]
                .pending
                .contains("retry.enabled")
        );
        assert!(
            state
                .sync
                .operations
                .values()
                .any(|operation| operation.id == legacy && operation.profile_id == "historical")
        );
        assert!(
            state
                .sync
                .operations
                .values()
                .any(|operation| operation.profile_id == ACTIVE_SYNC_SCOPE)
        );
        assert_eq!(sync_scope(&state, "historical"), "historical");
        drop(state);
        let content = "Shared inert instructions.";
        let revision = format!("{:x}", Sha256::digest(content.as_bytes()));
        a.content_publish(
            "import-machine-a",
            noli_ui_api::NativeResourceKind::Agents,
            "agent/AGENTS.md",
            content.into(),
            &revision,
        )
        .await
        .expect("publish active authored content");
        b.merge_content_from(
            "mesh-a",
            a.encode_content_for("mesh-b")
                .await
                .expect("signed content delivery"),
        )
        .await
        .expect("merge authored content");
        let status = b
            .content_status("import-machine-b")
            .await
            .expect("active content status");
        assert_eq!(status["profile"], "import-machine-b");
        assert_eq!(status["items"][0]["candidates"][0]["content"], content);
        assert_eq!(status["items"][0]["status"], "pending");
        assert_eq!(
            b.content_status("historical")
                .await
                .expect("historical content status")["items"],
            json!([])
        );
    }

    #[tokio::test]
    #[ignore = "requires NOLI_NATIVE_TEST_OMP and NOLI_NATIVE_TEST_SDK exact official release fixtures"]
    async fn single_environment_real_native_sync_materializes_distinct_active_ids() {
        use std::sync::Arc;
        let binary = PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_OMP").expect("official OMP"));
        let package =
            PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_SDK").expect("official SDK"));
        let a_dir = tempfile::tempdir().expect("A");
        let b_dir = tempfile::tempdir().expect("B");
        let target = |root: &Path, id: &str| {
            let paths = crate::managed_omp::ManagedRuntime::paths_at(root, id);
            crate::paths::create_private_dir(&paths.agent_dir).expect("agent");
            crate::paths::write_atomic(&paths.agent_dir.join("noli-empty.yml"), b"{}\n", 0o600)
                .expect("overlay");
            let launcher = Arc::new(noli_adapter_omp::ProfileLauncher {
                launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
                binary: binary.clone(),
                sdk_root: package.clone(),
                root: root.into(),
                profile: crate::managed_omp::ManagedRuntime::native_profile(id),
                config_files: Vec::new(),
                tool_path: None,
                sdk: true,
            });
            NativeSettingsTarget {
                profile_id: id.into(),
                runtime_version: None,
                agent_dir: paths.agent_dir,
                cwd: paths.config_root,
                sdk_root: package.clone(),
                launcher,
                locks: BTreeMap::new(),
            }
        };
        let a_target = target(a_dir.path(), "import-machine-a");
        let b_target = target(b_dir.path(), "import-machine-b");
        let a = NativeSettingsStore::open(a_dir.path(), "native-a".into()).expect("A");
        let b = NativeSettingsStore::open(b_dir.path(), "native-b".into()).expect("B");
        a.set_active_environment(&a_target.profile_id).await;
        b.set_active_environment(&b_target.profile_id).await;
        a.authorize(
            "mesh-b".into(),
            b.identity().await.expect("identity"),
            "group".into(),
            "B".into(),
            true,
        )
        .await
        .expect("grant");
        b.authorize(
            "mesh-a".into(),
            a.identity().await.expect("identity"),
            "group".into(),
            "A".into(),
            true,
        )
        .await
        .expect("grant");
        let snapshot = a.snapshot(&a_target).await.expect("snapshot");
        a.apply(
            &a_target,
            NativeSettingScope::Global,
            vec![NativeSettingChange::Set {
                key: "compaction.reserveTokens".into(),
                value: json!(7),
            }],
            &snapshot.revision,
        )
        .await
        .expect("native A write");
        b.merge_from("mesh-a", a.encode_for("mesh-b").await.expect("delivery"))
            .await
            .expect("merge");
        let snapshot = b
            .reconcile(&b_target)
            .await
            .expect("native B materialization");
        assert_eq!(
            snapshot
                .settings
                .iter()
                .find(|setting| setting.key == "compaction.reserveTokens")
                .expect("setting")
                .saved,
            Some(json!(7))
        );
        assert!(
            std::fs::read_to_string(a_target.agent_dir.join("config.yml"))
                .expect("A native file")
                .contains("7")
        );
        assert!(
            std::fs::read_to_string(b_target.agent_dir.join("config.yml"))
                .expect("B native file")
                .contains("7")
        );
    }

    /// A store with peers `mesh-b` and `mesh-c` authorized, recording every
    /// state it writes from here on.
    async fn revoke_fixture(dir: &Path) -> std::sync::Arc<NativeSettingsStore> {
        let store = std::sync::Arc::new(
            NativeSettingsStore::open(dir, "local-a".into()).expect("open settings"),
        );
        for (transport, instance, name) in [("mesh-b", "local-b", "B"), ("mesh-c", "local-c", "C")]
        {
            let peer = NativeSyncState::new(instance.into()).expect("peer state");
            store
                .authorize(
                    transport.into(),
                    peer.identity().expect("peer identity"),
                    "group".into(),
                    name.into(),
                    true,
                )
                .await
                .expect("authorize peer");
        }
        PERSISTED.lock().insert(store.path.clone(), Vec::new());
        store
    }

    fn written(store: &NativeSettingsStore) -> Vec<State> {
        PERSISTED
            .lock()
            .get(&store.path)
            .cloned()
            .unwrap_or_default()
    }

    /// Waits until the persist hold of `store` has started waiting.
    async fn hold_reached(store: &NativeSettingsStore) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while store
                .holds_reached
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the revoke reached its persist");
    }

    fn revoked(state: &State, peer: &str) -> bool {
        state
            .sync
            .grants
            .get(peer)
            .is_some_and(|grant| grant.revoked)
    }

    fn hold_persist(store: &NativeSettingsStore) -> std::sync::mpsc::Sender<()> {
        let (release, hold) = std::sync::mpsc::channel();
        *store.persist_hold.lock() = Some(hold);
        release
    }

    /// #281: revoke writes and fsyncs `state.json` without the settings lock,
    /// so `status()` answers while that persist is held. The hold stands in
    /// for a slow fsync and lasts until released (30 s at most); the 10 s
    /// bound is a hang guard, not a latency budget.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_settings_lock_revoke_persist_leaves_status_available() {
        let dir = tempfile::tempdir().expect("temporary private state");
        let store = revoke_fixture(dir.path()).await;
        let release = hold_persist(&store);
        let revoking = tokio::spawn({
            let store = store.clone();
            async move { store.revoke("mesh-b").await }
        });
        hold_reached(&store).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), store.status())
            .await
            .expect("status must not wait for the revoke's persist");
        assert!(
            !revoked(&*store.state.lock().await, "mesh-b"),
            "memory commits only after the file is durable"
        );
        release.send(()).expect("release persist");
        tokio::time::timeout(std::time::Duration::from_secs(10), revoking)
            .await
            .expect("revoke finishes")
            .expect("task")
            .expect("revoke");
        assert!(revoked(&*store.state.lock().await, "mesh-b"));
        drop(store);
        let reopened =
            NativeSettingsStore::open(dir.path(), "local-a".into()).expect("reopen settings");
        assert!(
            revoked(&*reopened.state.lock().await, "mesh-b"),
            "the revoke is durable"
        );
    }

    /// Review of #281, P1: a second revoke called while the first is still
    /// persisting snapshots only after the first commits (writers serialize),
    /// so no write ever drops the first, acknowledged revoke.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_settings_lock_second_revoke_during_a_persist_never_drops_the_first() {
        let dir = tempfile::tempdir().expect("temporary private state");
        let store = revoke_fixture(dir.path()).await;
        let release = hold_persist(&store);
        let first = tokio::spawn({
            let store = store.clone();
            async move { store.revoke("mesh-b").await }
        });
        hold_reached(&store).await;
        let mut second = tokio::spawn({
            let store = store.clone();
            async move { store.revoke("mesh-c").await }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), &mut second)
                .await
                .is_err(),
            "the second revoke waits for the first writer"
        );
        release.send(()).expect("release persist");
        tokio::time::timeout(std::time::Duration::from_secs(10), first)
            .await
            .expect("first revoke finishes")
            .expect("task")
            .expect("first revoke");
        tokio::time::timeout(std::time::Duration::from_secs(10), second)
            .await
            .expect("second revoke finishes")
            .expect("task")
            .expect("second revoke");
        let written = written(&store);
        assert_eq!(written.len(), 2, "one write per revoke, no repair writes");
        assert!(revoked(&written[0], "mesh-b") && !revoked(&written[0], "mesh-c"));
        assert!(
            revoked(&written[1], "mesh-b") && revoked(&written[1], "mesh-c"),
            "the second write keeps the first revoke"
        );
        assert!(
            revoked(&*store.state.lock().await, "mesh-b")
                && revoked(&*store.state.lock().await, "mesh-c")
        );
        drop(store);
        let reopened =
            NativeSettingsStore::open(dir.path(), "local-a".into()).expect("reopen settings");
        assert!(
            revoked(&*reopened.state.lock().await, "mesh-b")
                && revoked(&*reopened.state.lock().await, "mesh-c")
        );
    }

    /// Another writer called during the revoke's persist waits for it (writers
    /// serialize), then writes on top of it: memory and the file keep both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_settings_lock_concurrent_authorize_writes_after_the_revoke() {
        let dir = tempfile::tempdir().expect("temporary private state");
        let store = revoke_fixture(dir.path()).await;
        let release = hold_persist(&store);
        let revoking = tokio::spawn({
            let store = store.clone();
            async move { store.revoke("mesh-b").await }
        });
        hold_reached(&store).await;
        let other = NativeSyncState::new("local-d".into()).expect("other state");
        let mut authorizing = tokio::spawn({
            let store = store.clone();
            async move {
                store
                    .authorize(
                        "mesh-d".into(),
                        other.identity().expect("other identity"),
                        "group".into(),
                        "D".into(),
                        true,
                    )
                    .await
            }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), &mut authorizing)
                .await
                .is_err(),
            "the writer waits for the revoke"
        );
        release.send(()).expect("release persist");
        tokio::time::timeout(std::time::Duration::from_secs(10), revoking)
            .await
            .expect("revoke finishes")
            .expect("task")
            .expect("revoke");
        tokio::time::timeout(std::time::Duration::from_secs(10), authorizing)
            .await
            .expect("authorize finishes")
            .expect("task")
            .expect("authorize");
        let check = |state: &State| {
            (
                revoked(state, "mesh-b"),
                state
                    .sync
                    .grants
                    .get("mesh-d")
                    .is_some_and(|grant| !grant.revoked),
            )
        };
        let written = written(&store);
        assert_eq!(
            written.iter().map(check).collect::<Vec<_>>(),
            vec![(true, false), (true, true)]
        );
        assert_eq!(
            check(&*store.state.lock().await),
            (true, true),
            "memory holds both changes"
        );
        drop(store);
        let reopened =
            NativeSettingsStore::open(dir.path(), "local-a".into()).expect("reopen settings");
        assert_eq!(
            check(&*reopened.state.lock().await),
            (true, true),
            "the file holds both changes"
        );
    }

    /// After a failed persist, the file is read back on the blocking pool and
    /// adopted: a write that landed (fault 2, rename done) is kept in memory,
    /// one that never happened (fault 1) leaves memory unchanged. On this
    /// current-thread runtime the test thread is the only async worker.
    #[tokio::test]
    async fn native_settings_lock_revoke_recovers_a_failed_persist_off_the_worker() {
        for (fault, landed) in [(2, true), (1, false)] {
            let dir = tempfile::tempdir().expect("temporary private state");
            let store = revoke_fixture(dir.path()).await;
            store
                .persist_fault
                .store(fault, std::sync::atomic::Ordering::SeqCst);
            assert!(
                store.revoke("mesh-b").await.is_err(),
                "fault {fault} reports the failed persist"
            );
            let readers: Vec<_> = RECOVERY_THREADS
                .lock()
                .iter()
                .filter(|(path, _)| *path == store.path)
                .map(|(_, thread)| *thread)
                .collect();
            assert_eq!(readers.len(), 1, "fault {fault}: one read-back");
            assert_ne!(
                readers[0],
                std::thread::current().id(),
                "fault {fault}: the read-back ran on the async worker"
            );
            assert_eq!(
                revoked(&*store.state.lock().await, "mesh-b"),
                landed,
                "fault {fault}: memory follows the file"
            );
            drop(store);
            let reopened =
                NativeSettingsStore::open(dir.path(), "local-a".into()).expect("reopen settings");
            assert_eq!(revoked(&*reopened.state.lock().await, "mesh-b"), landed);
        }
    }

    /// Review of #281, P2: revoke drains the Gateway generation its own commit
    /// published. Jobs registered before it hold it; a job registered after it,
    /// or a later membership change, does not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_settings_lock_revoke_drains_its_own_gateway_generation() {
        let dir = tempfile::tempdir().expect("temporary private state");
        let store = revoke_fixture(dir.path()).await;
        let generation = || store.gateway.current.lock().generation;
        let wait_generation = |target: u64| async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while generation() < target {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("membership change published");
        };
        let (before, _) = store.gateway.register();
        let mut revoking = tokio::spawn({
            let store = store.clone();
            async move { store.revoke("mesh-b").await }
        });
        wait_generation(before + 1).await;
        let (after, _) = store.gateway.register();
        assert_eq!(after, before + 1);
        // A later membership change, committed while the revoke drains.
        let other = NativeSyncState::new("local-d".into()).expect("other state");
        let authorizing = tokio::spawn({
            let store = store.clone();
            async move {
                store
                    .authorize(
                        "mesh-d".into(),
                        other.identity().expect("other identity"),
                        "group".into(),
                        "D".into(),
                        true,
                    )
                    .await
            }
        });
        wait_generation(before + 2).await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), &mut revoking)
                .await
                .is_err(),
            "the revoke waits for the job authorized before it"
        );
        store.gateway.release(before);
        tokio::time::timeout(std::time::Duration::from_secs(10), revoking)
            .await
            .expect("the revoke never waits for jobs of its own or later generations")
            .expect("task")
            .expect("revoke");
        store.gateway.release(after);
        tokio::time::timeout(std::time::Duration::from_secs(10), authorizing)
            .await
            .expect("authorize finishes")
            .expect("task")
            .expect("authorize");
    }
}

#[cfg(test)]
#[path = "native_settings_refresh_tests.rs"]
mod refresh_tests;

#[cfg(test)]
#[path = "preferences_tests.rs"]
mod preferences_tests;
