//! Read-only provider telemetry: discover, agree a bounded lease, then fetch.
//!
//! Every reachable credential-authorized participant acknowledges before I/O.
//! Missing participants are excluded only after 120s continuously unreachable;
//! reservations also last 120s. A partition therefore permits one owner per
//! connected component, not global exactly-once. Availability is intentional:
//! an isolated credential holder eventually probes, never forwards inference.
//! Persisted reservations/cooldowns survive restart; old rows receive a 120s
//! monotonic startup fence. Host-only accounts never enter the mesh codec.
//! Their provider results are fenced by the local credential generation.
//!
//! Protocol 1 supports, for fleet-shared native accounts:
//! `Passive` (this machine's latest
//! header-derived observation, coalesced to one per account per
//! [`SHARE_INTERVAL`], applied by peers through the same quota reader with its
//! original `observed_ms`), `Recheck`/`Release` (a fleet-wide lease allowing
//! one real request to a usage-limited account per [`RECHECK_MS`]) and
//! `Expedite` ("check now": the next elected usage read may run as soon as
//! the 60 s completion spacing allows).
use super::{auth::AuthService, replica::ReplicaService};
use crate::runtime::{Failure, Result};
use futures::future::join_all;
use noli_gateway::{
    accounts::{AccountRecord, AccountStore, SecretSyncScope},
    auth::{AccessProvider, refresh::CredentialGeneration},
    ids::AccountId,
    ledger::store::GatewayStore,
    provider::ProviderFamily,
    quota::{QuotaObservation, QuotaSource, probe::{ProbeSnapshot, ProbeWorker}},
    router::PolicyRouter,
    secrets_sync::seal::Version,
};
use noli_ui_api::GatewaySyncPayload;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet}, sync::{Arc, OnceLock, Weak}, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub(super) const LEASE_MS: i64 = 120_000;
const INTERVAL_MS: i64 = 60_000;
const FRESH_MS: i64 = 900_000;
const MAX_PAYLOAD: usize = 64 * 1024;
const SHARE: u32 = 1;
/// Per account: the latest passive reading at most once per interval.
pub(super) const SHARE_INTERVAL: Duration = Duration::from_secs(5);
/// At most one real request to a usage-limited account per interval, fleet-wide.
pub(super) const RECHECK_MS: i64 = 30 * 60_000;
/// Concurrent recheck requests: a lease younger than this yields to a
/// smaller owner (the probe election's tie-break), so one wins, never none.
const RECHECK_RACE_MS: i64 = 15_000;
/// A peer that rejected Inspect is asked again after this long.
const UNSUPPORTED_RETRY: Duration = Duration::from_secs(600);
/// A machine that does not read usage asks peers again this long after a
/// round while no peer reads usage; catch-up delivers new results sooner.
const FOLLOW_IDLE: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Generation {
    pub author: String,
    pub version: Version,
}
#[derive(Debug, Clone)]
pub(super) struct Context {
    pub group: String,
    pub local: String,
    pub generation: Option<Generation>,
    /// Native transport -> credential author, including only live authorization.
    pub peers: BTreeMap<String, String>,
    pub keys: BTreeMap<String, ed25519_dalek::VerifyingKey>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Completed {
    generation: Option<Generation>,
    owner: String,
    token: String,
    completed_ms: i64,
    next_probe_ms: i64,
    snapshot: Option<ProbeSnapshot>,
    signature: String,
}
impl Completed {
    #[cfg(test)]
    fn has_recovery(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.recovery.is_some())
    }
    fn signable(&self, context: &Context, account: &AccountId) -> Result<Vec<u8>> {
        serde_json::to_vec(&(
            1_u32,
            &context.group,
            account.as_str(),
            &self.generation,
            &self.owner,
            &self.token,
            self.completed_ms,
            self.next_probe_ms,
            &self.snapshot,
        ))
        .map_err(|_| invalid())
    }
    fn verify(&self, context: &Context, account: &AccountId) -> Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let bytes = STANDARD.decode(&self.signature).map_err(|_| invalid())?;
        let signature = ed25519_dalek::Signature::from_slice(&bytes).map_err(|_| invalid())?;
        context.keys.get(&self.owner).ok_or_else(invalid)?
            .verify_strict(&self.signable(context, account)?, &signature).map_err(|_| invalid())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Inspect {},
    /// Data inspection is separate from the capability-only Inspect.
    InspectRecovery {},
    Reserve {
        owner: String,
        token: String,
        participants: BTreeSet<String>,
    },
    Complete {
        value: Completed,
    },
    /// The sender's own header-derived observation.
    Passive {
        observation: QuotaObservation,
    },
    /// Lease the account's next usage-limit recheck until `until_ms`.
    Recheck {
        owner: String,
        token: String,
        until_ms: i64,
        force: bool,
    },
    /// Return an unconfirmed recheck lease.
    Release {
        owner: String,
        token: String,
    },
    /// Allow the next elected usage read as soon as spacing permits.
    Expedite {},
}
impl Action {
    fn shared(&self) -> bool {
        matches!(self, Self::Passive { .. } | Self::Recheck { .. } | Self::Release { .. } | Self::Expedite {})
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    account_telemetry: u32,
    account_id: String,
    generation: Option<Generation>,
    action: Action,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    account_telemetry: u32,
    author: String,
    eligible: bool,
    acknowledged: bool,
    reserved_until_ms: i64,
    next_probe_ms: i64,
    result: Option<Completed>,
}
#[derive(Default)]
struct State {
    missing: BTreeMap<String, Instant>,
    leases: BTreeMap<String, (String, Instant)>,
    applied: BTreeMap<String, String>,
    cooldowns: BTreeMap<String, (String, Instant)>,
    /// Track rows created this process so only restored rows are quarantined.
    current: BTreeSet<(String, String)>,
    /// A newly joined electorate must inspect once even during a cooldown.
    inspected: BTreeMap<String, (Option<Generation>, BTreeMap<String, String>)>,
    deadlines: BTreeMap<String, (String, (u64, u64), Instant)>,
    /// Peer transport -> (capability binding, speaks native protocol, when asked).
    shares: BTreeMap<String, (String, bool, Instant)>,
    /// This-machine accounts' local recheck spacing.
    local_rechecks: BTreeMap<String, Instant>,
    /// Account -> the lease token this machine's router was armed with.
    armed: BTreeMap<String, String>,
    /// Account -> when a machine that does not read usage next asks peers.
    /// Unlike `deadlines`, other accounts' telemetry changes never move it.
    follow: BTreeMap<String, Instant>,
}
pub(super) struct Telemetry {
    pub(super) store: Arc<GatewayStore>,
    probe: Arc<ProbeWorker>,
    replica: Weak<ReplicaService>,
    auth: Option<Arc<AuthService>>,
    state: Mutex<State>,
    started: Instant,
    turn: tokio::sync::Mutex<()>,
    router: OnceLock<Weak<PolicyRouter>>,
    #[cfg(test)]
    inspect_gate: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    /// Passive messages this node accepted.
    #[cfg(test)]
    pub(super) shared_received: std::sync::atomic::AtomicUsize,
}
impl std::fmt::Debug for Telemetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Telemetry").finish_non_exhaustive()
    }
}
fn unavailable() -> Failure { Failure::unavailable("gateway.telemetry_unavailable") }
fn invalid() -> Failure { Failure::input("gateway.telemetry_invalid", "Invalid telemetry metadata.") }
fn storage(_: impl std::fmt::Display) -> Failure { unavailable() }
fn encode<T: Serialize>(value: &T) -> Result<GatewaySyncPayload> {
    let value = serde_json::to_value(value).map_err(|_| invalid())?;
    if serde_json::to_vec(&value).map_err(|_| invalid())?.len() > MAX_PAYLOAD { return Err(invalid()); }
    Ok(GatewaySyncPayload(value))
}
fn request(account: &AccountRecord, context: &Context, action: Action) -> Request {
    Request { account_telemetry: 1, account_id: account.id.to_string(), generation: context.generation.clone(), action }
}

// Dispatch classification only: admission still performs the full closed decode
// against the executing membership/account snapshot, never this raw selector.
pub(super) fn read_only_inspection(payload: &GatewaySyncPayload) -> bool {
    matches!(
        (
            payload
                .0
                .get("account_telemetry")
                .and_then(serde_json::Value::as_u64),
            payload
                .0
                .get("action")
                .and_then(|action| action.get("kind"))
                .and_then(serde_json::Value::as_str)
        ),
        (Some(1), Some("inspect_recovery"))
    )
}
fn capability_binding(context: &Context) -> Result<String> {
    let keys: BTreeMap<_, _> = context.keys.iter().map(|(author, key)| (author, key.to_bytes())).collect();
    serde_json::to_string(&(&context.group, &context.generation, &context.peers, keys)).map_err(|_| invalid())
}
fn capability(db: &Connection, context: &Context, account: &AccountId, peer: &str) -> Result<bool> {
    let binding = capability_binding(context)?;
    db.query_row("SELECT EXISTS(SELECT 1 FROM gateway_telemetry_capabilities WHERE account_id=?1 AND peer=?2 AND binding=?3)",
        params![account.as_str(), peer, format!("1:{binding}")], |row| row.get(0)).map_err(storage)
}
fn record_capability(
    db: &Connection,
    context: &Context,
    account: &AccountId,
    peer: &str,
) -> Result<()> {
    if !context.peers.values().any(|author| author == peer) {
        return Err(invalid());
    }
    let current = capability_binding(context)?;
    let binding = format!("1:{current}");
    // Binding includes the complete current electorate and verification keys.
    // Old peers/generations cannot accumulate rows or authorize a new binding.
    db.execute(
        "DELETE FROM gateway_telemetry_capabilities WHERE account_id=?1 AND binding<>?2",
        params![account.as_str(), binding],
    )
    .map_err(storage)?;
    db.execute("INSERT INTO gateway_telemetry_capabilities(account_id,peer,binding) VALUES (?1,?2,?3) ON CONFLICT(account_id,peer) DO UPDATE SET binding=excluded.binding WHERE binding IS NOT excluded.binding",
        params![account.as_str(), peer, binding]).map_err(storage)?;
    Ok(())
}

fn decode_reply(payload: GatewaySyncPayload) -> Result<Reply> {
    let malformed = || {
        Failure::input(
            "gateway.telemetry_reply_invalid",
            "Invalid telemetry reply.",
        )
    };
    let reply: Reply = serde_json::from_value(payload.0).map_err(|_| malformed())?;
    if reply.account_telemetry != SHARE {
        return Err(malformed());
    }
    Ok(reply)
}

fn valid_snapshot(snapshot: &ProbeSnapshot, now: i64) -> bool {
    let observation = &snapshot.observation;
    observation.source == QuotaSource::Probe
        && observation.observed_ms >= 0
        && observation.observed_ms <= now.saturating_add(60_000)
        && now.saturating_sub(observation.observed_ms) <= FRESH_MS
        && observation.windows.len() <= 64
        && observation.windows.iter().all(|window| {
            !window.window.trim().is_empty() && window.window.len() <= 128
                && !window.window.chars().any(char::is_control)
                && window.limit_window_seconds.is_none_or(|seconds| seconds > 0 && seconds <= 366 * 24 * 3600)
        })
        && snapshot.absent_windows.len() <= 132
        && snapshot.absent_windows.iter().all(|key| {
            !key.trim().is_empty() && key.len() <= 128 && !key.chars().any(char::is_control)
                && observation.windows.iter().all(|window| window.window != *key)
        })
        && observation.credits.len() <= 32
        && observation.credits.iter().all(|credit| {
            !credit.label.trim().is_empty() && credit.label.len() <= 128
                && !credit.label.chars().any(char::is_control)
                && !credit.unit.trim().is_empty() && credit.unit.len() <= 64
                && !credit.unit.chars().any(char::is_control)
                && [credit.balance, credit.used, credit.limit].into_iter().flatten()
                    .all(|value| value.is_finite() && value >= 0.0)
        })
        && snapshot.plan.as_ref().is_none_or(|plan| {
            !plan.trim().is_empty() && plan.len() <= 128 && !plan.chars().any(char::is_control)
        })
}
struct Row {
    owner: Option<String>, token: Option<String>, reserved: i64, next: i64, result: Option<Completed>,
}
type StoredTelemetryRow = (Option<String>, Option<String>, i64, i64, Option<String>);
fn row(db: &Connection, context: &Context, id: &str) -> Result<Option<Row>> {
    let value: Option<StoredTelemetryRow> = db.query_row(
        "SELECT owner,token,reserved_until_ms,next_probe_ms,result_json FROM gateway_telemetry WHERE group_id=?1 AND account_id=?2",
        params![context.group, id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    ).optional().map_err(storage)?;
    value.map(|(owner, token, reserved, next, json)| Ok(Row {
        owner, token, reserved, next,
        result: json.map(|json| {
            if json.len() > MAX_PAYLOAD { return Err(invalid()); }
            serde_json::from_str(&json).map_err(|_| invalid())
        }).transpose()?,
    })).transpose()
}
impl Telemetry {
    pub(super) fn new(store: Arc<GatewayStore>, probe: Arc<ProbeWorker>, replica: Weak<ReplicaService>, auth: Option<Arc<AuthService>>) -> Self {
        Self { store, probe, replica, auth, state: Mutex::new(State::default()), started: Instant::now(), turn: tokio::sync::Mutex::new(()),
            router: OnceLock::new(),
            #[cfg(test)]
            inspect_gate: Mutex::new(None),
            #[cfg(test)]
            shared_received: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    /// The executor's router, which takes leased usage-limit rechecks.
    pub(super) fn set_router(&self, router: &Arc<PolicyRouter>) {
        let _ = self.router.set(Arc::downgrade(router));
    }
    fn router(&self) -> Option<Arc<PolicyRouter>> {
        self.router.get().and_then(Weak::upgrade)
    }
    pub(super) fn enabled(&self, account: &AccountRecord) -> Result<bool> {
        self.probe.enabled(account).map_err(storage)
    }
    pub(super) fn accepts(&self, account: &AccountRecord) -> Result<bool> {
        self.probe.accepts(account).map_err(storage)
    }
    /// Called only by the executing durable owner, never before a queue wait.
    pub(super) fn try_lock_account(&self, account: &AccountId) -> Result<Option<tokio::sync::OwnedMutexGuard<()>>> {
        match &self.auth {
            Some(auth) => auth.accounts.access.try_lock_generation(account).map(Some).ok_or_else(|| {
                #[cfg(test)]
                eprintln!("telemetry mutation failed: credential permit busy");
                unavailable()
            }),
            None => Ok(None),
        }
    }
    fn restored_fence(&self, context: &Context, id: &str, exists: bool) -> bool {
        exists && !self.state.lock().current.contains(&(context.group.clone(), id.into()))
            && self.started.elapsed() < Duration::from_millis(LEASE_MS as u64)
    }
    fn lease_live(&self, id: &str, token: Option<&String>) -> bool {
        self.state.lock().leases.get(id).is_some_and(|(old, until)| Some(old) == token && Instant::now() < *until)
    }
    fn cooldown_until(&self, id: &str, now: i64) -> i64 {
        self.state.lock().cooldowns.get(id).map_or(0, |(_, until)| {
            // An expired monotonic fence is absent, not the responder's `now`.
            // That later timestamp would veto every coordinator's older turn.
            until.checked_duration_since(Instant::now()).map_or(0, |remaining| {
                now.saturating_add(remaining.as_millis().min(i64::MAX as u128) as i64)
            })
        })
    }
    fn remember_cooldown(&self, id: &str, value: &Completed, now: i64) {
        let mut state = self.state.lock();
        if state.cooldowns.get(id).is_some_and(|(token, _)| token == &value.token) { return; }
        let remaining = value.next_probe_ms.saturating_sub(now).max(0) as u64;
        // checked_add rejects unrepresentable provider delays rather than panic.
        if let Some(until) = Instant::now().checked_add(Duration::from_millis(remaining)) {
            state.cooldowns.insert(id.into(), (value.token.clone(), until));
        }
    }
    fn remember_deadline(&self, account: &AccountRecord, epoch: (u64, u64), deadline: i64, now: i64) -> Result<()> {
        if deadline > now {
            let key = serde_json::to_string(account).map_err(|_| invalid())?;
            if let Some(until) = Instant::now().checked_add(Duration::from_millis(deadline.saturating_sub(now) as u64)) {
                self.state.lock().deadlines.insert(account.id.to_string(), (key, epoch, until));
            }
        }
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn expire_cooldown_for_test(&self, account: &AccountId) -> Result<()> {
        // Advance only persisted/monotonic fixture deadlines. Keep the signed
        // old-generation result intact so stale replay still reaches its fence.
        let deadline = crate::reactor::now_ms() - 100;
        let id = account.to_string();
        self.store.write_blocking(move |db| {
            db.execute("UPDATE gateway_telemetry SET next_probe_ms=?2 WHERE account_id=?1", params![id, deadline])
                .map_err(|_| noli_gateway::store::StoreError::Closed)?;
            Ok(())
        }).map_err(storage)?;
        if let Some((_, until)) = self.state.lock().cooldowns.get_mut(account.as_str()) {
            *until = Instant::now() - Duration::from_millis(100);
        }
        self.state.lock().deadlines.remove(account.as_str());
        Ok(())
    }
    /// Called only while ReplicaService owns current membership's guard.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle(&self, db: &Connection, context: &Context, account: &AccountRecord, author: &str, payload: GatewaySyncPayload, now: i64, eligible: bool) -> Result<GatewaySyncPayload> {
        let incoming = self.decode_request(context, account, payload)?;
        let inspect = matches!(incoming.action, Action::Inspect {});
        if author != context.local {
            if inspect {
                record_capability(db, context, &account.id, author)?;
            } else if !capability(db, context, &account.id, author)? {
                return Err(invalid());
            }
        }
        let reply =
            self.handle_action(db, context, account, author, incoming.action, now, eligible)?;
        encode(&reply)
    }
    fn decode_request(
        &self,
        context: &Context,
        account: &AccountRecord,
        payload: GatewaySyncPayload,
    ) -> Result<Request> {
        if serde_json::to_vec(&payload.0).map_err(|_| invalid())?.len() > MAX_PAYLOAD {
            return Err(invalid());
        }
        let incoming: Request = serde_json::from_value(payload.0).map_err(|_| invalid())?;
        if incoming.account_telemetry != SHARE
            || incoming.account_id != account.id.as_str()
            || incoming.generation != context.generation
            || account.sync != SecretSyncScope::Fleet
        {
            return Err(invalid());
        }
        if incoming.action.shared() {
            return Err(invalid());
        }
        Ok(incoming)
    }
    #[allow(clippy::too_many_arguments)]
    fn handle_action(&self, db: &Connection, context: &Context, account: &AccountRecord, author: &str, action: Action, now: i64, eligible: bool) -> Result<Reply> {
        let id = account.id.as_str();
        let existing = row(db, context, id)?;
        let fence = self.restored_fence(context, id, existing.is_some());
        let mut acknowledged = false;
        match action {
            Action::Inspect {} | Action::InspectRecovery {} => {},
            Action::Passive { .. } | Action::Recheck { .. } | Action::Release { .. } | Action::Expedite {} => return Err(invalid()),
            Action::Reserve { owner, token, participants } => {
                let allowed: BTreeSet<_> = context.peers.values().cloned().chain(std::iter::once(context.local.clone())).collect();
                if owner != author || participants.first() != Some(&owner)
                    || !participants.contains(&context.local) || !participants.is_subset(&allowed)
                    || uuid::Uuid::parse_str(&token).is_err()
                { return Err(invalid()); }
                let blocked = existing.as_ref().is_some_and(|row| row.next > now || row.reserved > now || self.lease_live(id, row.token.as_ref()));
                let blocked = blocked || self.cooldown_until(id, now) > now;
                if eligible && !fence && !blocked {
                    db.execute("INSERT INTO gateway_telemetry(group_id,account_id,electorate_json,owner,token,reserved_until_ms,next_probe_ms) VALUES (?1,?2,?3,?4,?5,?6,0) ON CONFLICT(group_id,account_id) DO UPDATE SET electorate_json=excluded.electorate_json,owner=excluded.owner,token=excluded.token,reserved_until_ms=excluded.reserved_until_ms",
                        params![context.group, id, serde_json::to_string(&participants).map_err(|_| invalid())?, owner, token, now.saturating_add(LEASE_MS)]).map_err(storage)?;
                    let mut state = self.state.lock();
                    state.current.insert((context.group.clone(), id.into()));
                    state.leases.insert(id.into(), (token, Instant::now() + Duration::from_millis(LEASE_MS as u64)));
                    acknowledged = true;
                }
            },
            Action::Complete { value } => {
                if value.owner != author || value.generation != context.generation
                    || uuid::Uuid::parse_str(&value.token).is_err()
                    || value.completed_ms < 0 || value.completed_ms > now.saturating_add(60_000)
                    || now.saturating_sub(value.completed_ms) > FRESH_MS
                    || value.next_probe_ms < value.completed_ms.saturating_add(INTERVAL_MS)
                    || value.snapshot.as_ref().is_some_and(|snapshot| !valid_snapshot(snapshot, now))
                { return Err(invalid()); }
                value.verify(context, &account.id)?;
                if eligible && existing.as_ref().is_some_and(|row| {
                    row.owner.as_deref() == Some(&value.owner) && row.token.as_deref() == Some(&value.token)
                        && (row.reserved > now || self.lease_live(id, row.token.as_ref()))
                }) {
                    let json = serde_json::to_string(&value).map_err(|_| invalid())?;
                    if json.len() > MAX_PAYLOAD { return Err(invalid()); }
                    db.execute("UPDATE gateway_telemetry SET result_json=?3,next_probe_ms=MAX(next_probe_ms,?4),reserved_until_ms=0 WHERE group_id=?1 AND account_id=?2", params![context.group, id, json, value.next_probe_ms]).map_err(storage)?;
                    self.state.lock().leases.remove(id);
                    self.remember_cooldown(id, &value, now);
                    acknowledged = true;
                }
            },
        }
        let current = row(db, context, id)?;
        let accepts = self.accepts(account)?;
        Ok(self.inspection_reply(context, id, current, now, eligible, accepts, acknowledged, fence))
    }
    /// `eligible` is election standing; results read elsewhere are disclosed
    /// whenever this machine `accepts` them, whether or not it reads usage.
    #[allow(clippy::too_many_arguments)]
    fn inspection_reply(&self, context: &Context, id: &str, current: Option<Row>, now: i64, eligible: bool, accepts: bool, acknowledged: bool, fence: bool) -> Reply {
        Reply { account_telemetry: 1, author: context.local.clone(), eligible, acknowledged,
            reserved_until_ms: if fence || current.as_ref().is_some_and(|row| self.lease_live(id, row.token.as_ref())) { now.saturating_add(LEASE_MS) } else { current.as_ref().map_or(0, |r| r.reserved) },
            next_probe_ms: current.as_ref().map_or(0, |r| r.next).max(self.cooldown_until(id, now)),
            result: current.and_then(|r| r.result).filter(|result| accepts && valid_result_owner(context, &result.owner) && result.generation == context.generation && now.saturating_sub(result.completed_ms) <= FRESH_MS),
        }
    }
    async fn send(&self, peer: &str, session: &super::replica::TelemetryPeer, value: Request) -> Result<Reply> {
        let replica = self.replica.upgrade().ok_or_else(unavailable)?;
        let reply = replica.telemetry_send(peer, session, encode(&value)?).await?;
        #[cfg(test)]
        if value.account_telemetry == 1 && matches!(&value.action, Action::Inspect {}) {
            let gate = self.inspect_gate.lock().clone();
            if let Some((entered, release)) = gate {
                entered.notify_one();
                release.notified().await;
            }
        }
        decode_reply(reply)
    }
    async fn local(&self, account: &AccountRecord, context: &Context, action: Action, now: i64) -> Result<Reply> {
        let replica = self.replica.upgrade().ok_or_else(unavailable)?;
        let action = if matches!(action, Action::Inspect {}) {
            Action::InspectRecovery {}
        } else {
            action
        };
        #[cfg(test)]
        let stage = match &action {
            Action::Inspect {} | Action::InspectRecovery {} => "telemetry local failed: inspect",
            Action::Reserve { .. } => "telemetry local failed: reserve",
            Action::Complete { .. } => "telemetry local failed: complete",
            _ => "telemetry local failed: shared",
        };
        let reply = replica
            .telemetry_local(
                account.id.clone(),
                encode(&request(account, context, action))?,
                now,
            )
            .await;
        #[cfg(test)]
        if reply.is_err() { eprintln!("{stage}"); }
        let reply = reply?;
        decode_reply(reply)
    }
    fn missing_ready(&self, peer: &str, reachable: bool) -> bool {
        let mut state = self.state.lock();
        if reachable { state.missing.remove(peer); true }
        else { state.missing.entry(peer.into()).or_insert_with(Instant::now).elapsed() >= Duration::from_millis(LEASE_MS as u64) }
    }
    async fn apply(
        &self,
        account: &AccountRecord,
        context: &Context,
        result: &Completed,
    ) -> Result<()> {
        if result.generation != context.generation || !valid_result_owner(context, &result.owner) {
            return Err(invalid());
        }
        result.verify(context, &account.id)?;
        let Some(snapshot) = result.snapshot.clone() else { return Ok(()); };
        if !valid_snapshot(&snapshot, crate::reactor::now_ms()) { return Err(invalid()); }
        // A completed signature is the immutable result revision. Repeated
        // ticks neither reapply it nor publish moving wall-clock timestamps;
        // a genuine new provider sample must still refresh quota freshness.
        let revision = result.signature.clone();
        if self.state.lock().applied.get(account.id.as_str()) == Some(&revision) { return Ok(()); }
        self.replica.upgrade().ok_or_else(unavailable)?.telemetry_apply_as(account.id.clone(), context.generation.clone(), result.owner.clone(), self.probe.clone(), snapshot, false).await?;
        self.state.lock().applied.insert(account.id.to_string(), revision);
        Ok(())
    }
    pub(super) async fn received(&self, account: AccountId, payload: &GatewaySyncPayload) -> Result<()> {
        let reply: Reply = serde_json::from_value(payload.0.clone()).map_err(|_| invalid())?;
        if reply.account_telemetry != SHARE {
            return Err(invalid());
        }
        if !reply.acknowledged {
            return Ok(());
        }
        let Some(result) = reply.result else {
            return Ok(());
        };
        let record = self.store.get(&account).ok_or_else(invalid)?;
        let context = self.replica.upgrade().ok_or_else(unavailable)?.telemetry_context(account).await?;
        self.apply(&record, &context, &result).await
    }
    pub(super) async fn step(&self, account: &AccountRecord, now: i64, cancel: &CancellationToken) -> Result<()> {
        let _turn = self.turn.lock().await;
        // Every machine holding the account follows the elected owner's
        // results; only machines with usage checks on stand for election.
        if cancel.is_cancelled() || !self.probe.accepts(account).map_err(storage)? { return Ok(()); }
        let probing = self.probe.enabled(account).map_err(storage)?;
        // A machine-only account has no other reader to follow; a follower
        // keeps its own spacing whatever other accounts' telemetry does.
        if !probing && (account.sync == SecretSyncScope::ThisMachine
            || self.state.lock().follow.get(account.id.as_str()).is_some_and(|until| Instant::now() < *until)) { return Ok(()); }
        let replica = self.replica.upgrade().ok_or_else(unavailable)?;
        let epoch = replica.telemetry_epoch()?;
        let key = serde_json::to_string(account).map_err(|_| invalid())?;
        if self.state.lock().deadlines.get(account.id.as_str()).is_some_and(|(old, prior, until)| old == &key && *prior == epoch && Instant::now() < *until) { return Ok(()); }
        if account.sync == SecretSyncScope::ThisMachine {
            return self.solo(account, now, cancel).await;
        }
        let context = replica.telemetry_context(account.id.clone()).await;
        #[cfg(test)]
        if context.is_err() { eprintln!("telemetry step failed: context"); }
        let context = context?;
        let local = self.local(account, &context, Action::Inspect {}, now).await?;
        let electorate = (context.generation.clone(), context.peers.clone());
        let inspected = self.state.lock().inspected.get(account.id.as_str()) == Some(&electorate);
        if inspected && (local.next_probe_ms > now || local.reserved_until_ms > now) {
            if let Some(value) = &local.result {
                let applied = self.apply(account, &context, value).await;
                #[cfg(test)]
                if applied.is_err() { eprintln!("telemetry step failed: cached apply"); }
                applied?;
            }
            let next = local.next_probe_ms.max(local.reserved_until_ms);
            if !probing {
                self.state.lock().follow.insert(account.id.to_string(), Instant::now() + Duration::from_millis(next.saturating_sub(now) as u64));
            }
            self.remember_deadline(account, epoch, next, now)?;
            return Ok(());
        }
        let responses = join_all(context.peers.iter().map(|(peer, expected)| {
            let context = &context;
            let replica = &replica;
            async move {
                let result = async {
                    let session = replica
                        .telemetry_pin(peer, account.id.clone(), context.generation.clone())
                        .await?;
                    if !self
                        .shares(peer, &session, expected, account, &context)
                        .await?
                    {
                        return Err(invalid());
                    }
                    Ok((
                        self.send(
                            peer,
                            &session,
                            request(account, &context, Action::InspectRecovery {}),
                        )
                        .await?,
                        session,
                    ))
                }
                .await;
                (peer.clone(), expected.clone(), result)
            }
        })).await;
        let mut peers = Vec::new();
        let mut participants = BTreeSet::from([context.local.clone()]);
        let mut blocked = local.reserved_until_ms > now || local.next_probe_ms > now;
        let mut latest = local.result;
        for (peer, expected, response) in responses {
            match response {
                Ok((reply, session)) if reply.author == expected => {
                    self.missing_ready(&peer, true);
                    // Any peer's result signed within this context counts, and
                    // its deadline spaces the next read; only readers vote.
                    if reply.result.as_ref().is_some_and(|value| {
                        value.generation == context.generation && valid_result_owner(&context, &value.owner)
                            && latest.as_ref().is_none_or(|old| value.completed_ms > old.completed_ms)
                    }) {
                        latest = reply.result;
                    }
                    if reply.eligible {
                        participants.insert(reply.author.clone());
                        blocked |= reply.reserved_until_ms > now || reply.next_probe_ms > now;
                        peers.push((peer, session));
                    }
                },
                _ => blocked |= !self.missing_ready(&peer, false),
            }
        }
        self.state.lock().inspected.insert(account.id.to_string(), electorate);
        if let Some(value) = &latest {
            // A reconnecting member receives the last owner's sanitized snapshot
            // and cooldown; it does not need to have witnessed the original lease.
            let adopted = replica.telemetry_adopt(account.id.clone(), context.generation.clone(), value.owner.clone(), encode(value)?, now).await;
            #[cfg(test)]
            if adopted.is_err() { eprintln!("telemetry step failed: adopt"); }
            adopted?;
            let applied = self.apply(account, &context, value).await;
            #[cfg(test)]
            if applied.is_err() { eprintln!("telemetry step failed: adopted apply"); }
            applied?;
            blocked |= value.next_probe_ms > now;
            self.remember_deadline(account, epoch, value.next_probe_ms, now)?;
        }
        if !probing {
            // Never reserve or read usage here. Ask again after the owner's
            // next read, or rarely while no peer reads: a peer that turns
            // checks on delivers its first result through catch-up.
            let wait = if participants.len() > 1 {
                let next = latest.as_ref().map_or(0, |value| value.next_probe_ms).saturating_sub(now).max(INTERVAL_MS);
                Duration::from_millis(next as u64)
            } else {
                FOLLOW_IDLE
            };
            self.state.lock().follow.insert(account.id.to_string(), Instant::now() + wait);
            return Ok(());
        }
        if blocked || participants.first() != Some(&context.local) || cancel.is_cancelled() { return Ok(()); }
        let token = uuid::Uuid::new_v4().to_string();
        let reserve = Action::Reserve {
            owner: context.local.clone(),
            token: token.clone(),
            participants,
        };
        if !self
            .local(account, &context, reserve.clone(), now)
            .await?
            .acknowledged
        {
            return Ok(());
        }
        let votes = join_all(peers.iter().map(|(peer, session)| {
            self.send(peer, session, request(account, &context, reserve.clone()))
        }))
        .await;
        if votes
            .iter()
            .any(|reply| !matches!(reply, Ok(reply) if reply.acknowledged))
        {
            return Ok(());
        }
        let current = replica.telemetry_context(account.id.clone()).await;
        #[cfg(test)]
        if current.is_err() { eprintln!("telemetry step failed: prefetch context"); }
        let current = current?;
        if current.generation != context.generation || current.peers != context.peers
            || cancel.is_cancelled() || !self.enabled(account)? { return Ok(()); }
        let started = Instant::now();
        let snapshot = self.fetch_fenced(account, &context, cancel).await;
        if cancel.is_cancelled() { return Ok(()); }
        let completed_ms = now.saturating_add(started.elapsed().as_millis().min(i64::MAX as u128) as i64);
        let (snapshot, wait) = match snapshot {
            Ok(snapshot) => (snapshot, INTERVAL_MS),
            Err(failure) => (None, failure.retry_after_ms.unwrap_or(INTERVAL_MS as u64).min(i64::MAX as u64) as i64),
        };
        let mut value = Completed {
            generation: context.generation.clone(),
            owner: context.local.clone(),
            token,
            completed_ms,
            next_probe_ms: completed_ms.saturating_add(wait.max(INTERVAL_MS)),
            snapshot,
            signature: String::new(),
        };
        let signed = replica
            .telemetry_sign(
                context.clone(),
                account.id.clone(),
                value.signable(&context, &account.id)?,
            )
            .await;
        #[cfg(test)]
        if signed.is_err() { eprintln!("telemetry step failed: sign"); }
        value.signature = signed?;
        // Recheck credential generation and membership after provider I/O; a
        // revoked owner/result never becomes current through a stale clone.
        if !self
            .local(
                account,
                &context,
                Action::Complete {
                    value: value.clone(),
                },
                completed_ms,
            )
            .await?
            .acknowledged
        {
            return Ok(());
        }
        join_all(peers.iter().map(|(peer, session)| {
            self.send(
                peer,
                session,
                request(
                    account,
                    &context,
                    Action::Complete {
                        value: value.clone(),
                    },
                ),
            )
        }))
        .await;
        if cancel.is_cancelled() {
            return Ok(());
        }
        let applied = self.apply(account, &context, &value).await;
        #[cfg(test)]
        if applied.is_err() { eprintln!("telemetry step failed: fresh apply"); }
        applied?;
        self.remember_deadline(account, replica.telemetry_epoch()?, value.next_probe_ms, completed_ms)?;
        replica.wake();
        Ok(())
    }
    async fn fetch_fenced(&self, account: &AccountRecord, context: &Context, cancel: &CancellationToken) -> std::result::Result<Option<ProbeSnapshot>, noli_gateway::quota::probe::ProbeFailure> {
        let fetch = self.probe.fetch(account, crate::reactor::now_ms());
        tokio::pin!(fetch);
        let timeout = tokio::time::sleep(Duration::from_secs(45));
        tokio::pin!(timeout);
        let mut fence = tokio::time::interval(Duration::from_millis(250));
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(None),
                _ = &mut timeout => return Err(noli_gateway::store::StoreError::Closed.into()),
                result = &mut fetch => return result,
                _ = fence.tick() => {
                    let Some(replica) = self.replica.upgrade() else { return Ok(None); };
                    match replica.telemetry_context(account.id.clone()).await {
                        Ok(current) if current.generation == context.generation && current.peers == context.peers
                            && self.probe.enabled(account).unwrap_or(false) => {},
                        _ => return Ok(None),
                    }
                },
            }
        }
    }
    async fn solo(&self, account: &AccountRecord, now: i64, cancel: &CancellationToken) -> Result<()> {
        let replica = self.replica.upgrade().ok_or_else(unavailable)?;
        let context = replica.telemetry_private_context(account).await?;
        let id = account.id.to_string();
        let db_context = context.clone();
        let deadline = self.store.read(move |db| row(db, &db_context, &id).map(|row| row.map_or(0, |r| r.next.max(r.reserved))).map_err(|_| noli_gateway::store::StoreError::Closed)).await.map_err(storage)?;
        if deadline > now {
            self.remember_deadline(account, replica.telemetry_epoch()?, deadline, now)?;
            return Ok(());
        }
        let token = uuid::Uuid::new_v4().to_string();
        let participants = BTreeSet::from([context.local.clone()]);
        let reserve = Action::Reserve { owner: context.local.clone(), token: token.clone(), participants };
        let service = self.replica.upgrade().ok_or_else(unavailable)?;
        if !service.telemetry_private_action(account.clone(), reserve, now, None).await? { return Ok(()); }
        let generation = self.auth.as_ref().map(|auth| auth.accounts.access.generation(&account.id));
        let started = Instant::now();
        let result = tokio::select! { biased; _ = cancel.cancelled() => return Ok(()), result = tokio::time::timeout(Duration::from_secs(45), self.probe.fetch_with_generation(account, crate::reactor::now_ms())) => result };
        let completed_ms = now.saturating_add(started.elapsed().as_millis().min(i64::MAX as u128) as i64);
        // Access can legitimately rotate during preflight. Stamp successful
        // data with the grant actually dispatched, not the preflight epoch.
        let (snapshot, generation, delay) = match result {
            Ok(Ok(Some((snapshot, used)))) => (Some(snapshot), self.auth.as_ref().map(|_| used), INTERVAL_MS),
            Ok(Ok(None)) => (None, generation, INTERVAL_MS),
            Ok(Err(failure)) => (None, generation, failure.retry_after_ms.unwrap_or(INTERVAL_MS as u64).min(i64::MAX as u64) as i64),
            Err(_) => (None, generation, INTERVAL_MS),
        };
        if cancel.is_cancelled() { return Ok(()); }
        let mut value = Completed { generation: None, owner: context.local.clone(), token, completed_ms,
            next_probe_ms: completed_ms.saturating_add(delay.max(INTERVAL_MS)), snapshot, signature: String::new() };
        value.signature = service.telemetry_sign(context.clone(), account.id.clone(), value.signable(&context, &account.id)?).await?;
        if service.telemetry_private_action(account.clone(), Action::Complete { value: value.clone() }, completed_ms, generation).await? {
            self.remember_deadline(account, service.telemetry_epoch()?, value.next_probe_ms, completed_ms)?;
            if let Some(snapshot) = value.snapshot {
                let (probe, account, cancel) = (self.probe.clone(), account.clone(), cancel.clone());
                tokio::task::spawn_blocking(move || {
                    if cancel.is_cancelled() { return Ok(()); }
                    match generation {
                        Some(generation) => probe.observe_granted(&account, snapshot, generation, cancel),
                        None => probe.observe(&account, snapshot),
                    }
                }).await.map_err(storage)?.map_err(storage)?;
            }
        }
        Ok(())
    }
    /// Whether `peer` supports native telemetry under the current binding.
    /// Transport failures are not cached.
    async fn shares(
        &self,
        peer: &str,
        session: &super::replica::TelemetryPeer,
        expected: &str,
        account: &AccountRecord,
        context: &Context,
    ) -> Result<bool> {
        let binding = serde_json::to_string(&(account.id.as_str(), capability_binding(context)?))
            .map_err(|_| invalid())?;
        if let Some((known, supported, asked)) = self.state.lock().shares.get(peer)
            && *known == binding
            && (*supported || asked.elapsed() < UNSUPPORTED_RETRY)
        {
            return Ok(*supported);
        }
        let supported = match self
            .send(peer, session, request(account, context, Action::Inspect {}))
            .await
        {
            Ok(reply) if reply.author == expected && reply.result.is_none() => true,
            Ok(_) => return Err(invalid()),
            Err(Failure::Other { class: noli_ui_api::ErrorClass::Input, code: "gateway.telemetry_invalid", .. }) => false,
            Err(error) => return Err(error),
        };
        if supported {
            let (expected_binding, author, account_id) = (
                capability_binding(context)?,
                expected.to_owned(),
                account.id.clone(),
            );
            self.replica
                .upgrade()
                .ok_or_else(unavailable)?
                .telemetry_with(account_id, move |_, db, current, record, _| {
                    if capability_binding(current)? != expected_binding {
                        return Err(invalid());
                    }
                    record_capability(db, current, &record.id, &author)
                })
                .await?;
        }
        self.state.lock().shares.insert(peer.into(), (binding, supported, Instant::now()));
        Ok(supported)
    }
    /// Sends native sparse data/control only to positively negotiated peers.
    async fn broadcast(
        &self,
        account: &AccountRecord,
        context: &Context,
        action: Action,
    ) -> Vec<(String, Result<Option<bool>>)> {
        let Some(replica) = self.replica.upgrade() else {
            return Vec::new();
        };
        join_all(context.peers.iter().map(|(peer, expected)| {
            let (replica, action) = (&replica, action.clone());
            async move {
                let result = async {
                    let session = replica
                        .telemetry_pin(peer, account.id.clone(), context.generation.clone())
                        .await?;
                    if !self
                        .shares(peer, &session, expected, account, context)
                        .await?
                    {
                        return Ok(None);
                    }
                    let reply = self
                        .send(peer, &session, request(account, context, action))
                        .await?;
                    if reply.author != *expected {
                        return Err(invalid());
                    }
                    Ok(Some(reply.acknowledged))
                }.await;
                (peer.clone(), result)
            }
        })).await
    }
    /// Coalesces this machine's header-derived Claude observations: per
    /// account only the newest reading, at most one send per
    /// [`SHARE_INTERVAL`], never one per request.
    async fn share_passive(self: Arc<Self>, cancel: CancellationToken) {
        let mut pending: BTreeMap<AccountId, QuotaObservation> = BTreeMap::new();
        let mut sent: BTreeMap<AccountId, Instant> = BTreeMap::new();
        loop {
            for (account, observation) in self.store.passive_outbox().take() {
                if pending.get(&account).is_none_or(|queued| queued.observed_ms < observation.observed_ms) {
                    pending.insert(account, observation);
                }
            }
            let now = Instant::now();
            sent.retain(|_, at| now < *at + SHARE_INTERVAL);
            let due: Vec<AccountId> = pending.keys().filter(|account| !sent.contains_key(*account)).cloned().collect();
            for account in due {
                let Some(observation) = pending.remove(&account) else { continue };
                sent.insert(account.clone(), now);
                tokio::select! { biased; _ = cancel.cancelled() => return, shared = self.share(&account, observation) => {
                    #[cfg(test)]
                    if shared.is_err() { eprintln!("telemetry share failed"); }
                    let _ = shared;
                } }
            }
            let wake = pending.keys().filter_map(|account| sent.get(account)).min().map(|at| *at + SHARE_INTERVAL);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = self.store.passive_outbox().changed() => {},
                _ = async { match wake { Some(at) => tokio::time::sleep_until(at).await, None => std::future::pending().await } } => {},
            }
        }
    }
    /// Sends one coalesced observation to every v3 peer sharing the account.
    pub(super) async fn share(&self, account: &AccountId, observation: QuotaObservation) -> Result<()> {
        let Some(record) = self.store.get(account) else { return Ok(()) };
        if record.sync != SecretSyncScope::Fleet || !matches!(record.family, ProviderFamily::Anthropic | ProviderFamily::OpenAi) { return Ok(()); }
        let replica = self.replica.upgrade().ok_or_else(unavailable)?;
        let context = replica.telemetry_context(account.clone()).await?;
        for (_, result) in self.broadcast(&record, &context, Action::Passive { observation }).await {
            result?;
        }
        Ok(())
    }
    /// Leases rechecks for the usage-limited Claude accounts requests skipped.
    async fn recheck_loop(self: Arc<Self>, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let router = self.router();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = tick.tick() => {},
                _ = async { match &router { Some(router) => router.recheck_wanted().await, None => std::future::pending().await } } => {},
            }
            let Some(router) = router else { continue };
            let now = crate::reactor::now_ms();
            for account in router.recheck_demand(now) {
                let Some(record) = self.store.get(&account) else { continue };
                tokio::select! { biased; _ = cancel.cancelled() => return, leased = self.recheck(&record, now, false) => {
                    #[cfg(test)]
                    if leased.is_err() { eprintln!("telemetry recheck failed"); }
                    let _ = leased;
                } }
            }
        }
    }
    /// Takes the account's usage-limit recheck lease for [`RECHECK_MS`] and
    /// arms this machine's router: its next request that would otherwise
    /// skip the account tries it first. Every reachable v3 peer must grant
    /// (a live lease held by another machine refuses); peers unreachable for
    /// the 120 s partition bound are excluded, as for probe elections.
    /// `force` ("check now") replaces any live lease.
    pub(super) async fn recheck(&self, account: &AccountRecord, now: i64, force: bool) -> Result<bool> {
        let Some(router) = self.router() else { return Ok(false) };
        if account.family != ProviderFamily::Anthropic { return Ok(false); }
        let until = now.saturating_add(RECHECK_MS);
        if account.sync == SecretSyncScope::ThisMachine {
            {
                let mut state = self.state.lock();
                if !force && state.local_rechecks.get(account.id.as_str()).is_some_and(|until| Instant::now() < *until) { return Ok(false); }
                state.local_rechecks.insert(account.id.to_string(), Instant::now() + Duration::from_millis(RECHECK_MS as u64));
            }
            router.arm_recheck(&account.id, until);
            return Ok(true);
        }
        let replica = self.replica.upgrade().ok_or_else(unavailable)?;
        let context = replica.telemetry_context(account.id.clone()).await?;
        let (owner, token) = (context.local.clone(), uuid::Uuid::new_v4().to_string());
        let (expected, local_owner, local_token) = (context.clone(), owner.clone(), token.clone());
        let granted = replica.telemetry_with(account.id.clone(), move |_, db, current, record, _| {
            if current.generation != expected.generation || current.peers != expected.peers { return Err(invalid()); }
            grant_recheck(db, current, &record.id, &local_owner, &local_token, until, now, force, |_, _| false)
        }).await?;
        if !granted { return Ok(false); }
        let lease = Action::Recheck { owner: owner.clone(), token: token.clone(), until_ms: until, force };
        let mut refused = false;
        for (peer, result) in self.broadcast(account, &context, lease).await {
            match result {
                Ok(Some(acknowledged)) => { self.missing_ready(&peer, true); refused |= !acknowledged; },
                Ok(None) => { self.missing_ready(&peer, true); },
                Err(_) => refused |= !self.missing_ready(&peer, false),
            }
        }
        if refused {
            // Another machine holds (or is taking) the lease: return ours.
            let release = Action::Release { owner: owner.clone(), token: token.clone() };
            let _ = self.broadcast(account, &context, release).await;
            let _ = replica.telemetry_with(account.id.clone(), move |_, db, current, record, _| release_recheck(db, current, &record.id, &owner, &token)).await;
            return Ok(false);
        }
        // A smaller concurrent requester may have taken the lease meanwhile.
        let (held_owner, held_token) = (owner.clone(), token.clone());
        let held = replica.telemetry_with(account.id.clone(), move |_, db, current, record, _| {
            db.query_row("SELECT EXISTS(SELECT 1 FROM gateway_quota_rechecks WHERE group_id=?1 AND account_id=?2 AND owner=?3 AND token=?4)",
                params![current.group, record.id.as_str(), held_owner, held_token], |row| row.get::<_, bool>(0)).map_err(storage)
        }).await?;
        if !held { return Ok(false); }
        self.state.lock().armed.insert(account.id.to_string(), token);
        router.arm_recheck(&account.id, until);
        Ok(true)
    }
    /// Gives up this machine's lease `token` for `account` unless its router
    /// already used it; true when nothing was (or will be) sent under it.
    fn unarm(&self, account: &AccountId, token: &str) -> bool {
        let mut state = self.state.lock();
        if state.armed.get(account.as_str()).is_none_or(|armed| armed != token) { return true; }
        state.armed.remove(account.as_str());
        self.router().is_some_and(|router| router.disarm_recheck(account))
    }
    /// "Check now" for a usage-limited account: the next request on this
    /// machine may recheck it (a forced fleet lease), and with background
    /// usage polling on, the elected owner's next usage read runs as soon as
    /// its 60 s completion spacing allows.
    pub(super) async fn check_now(&self, account: &AccountRecord) -> Result<()> {
        let now = crate::reactor::now_ms();
        if account.family != ProviderFamily::Anthropic { return Err(invalid()); }
        if let Some(router) = self.router() { router.request_recheck(&account.id, now); }
        self.recheck(account, now, true).await?;
        if self.enabled(account)? {
            let replica = self.replica.upgrade().ok_or_else(unavailable)?;
            let context = match account.sync {
                SecretSyncScope::Fleet => replica.telemetry_context(account.id.clone()).await?,
                SecretSyncScope::ThisMachine => replica.telemetry_private_context(account).await?,
            };
            let next = self.expedite_local(&context.group, &account.id, now).await?;
            self.expedite_memory(account.id.as_str(), next, now);
            if account.sync == SecretSyncScope::Fleet {
                let _ = self.broadcast(account, &context, Action::Expedite {}).await;
            }
        }
        Ok(())
    }
    /// Pulls every persisted probe deadline for the account forward to the
    /// earliest time the 60 s completion spacing allows.
    async fn expedite_local(&self, group: &str, account: &AccountId, now: i64) -> Result<Option<i64>> {
        let (group, id) = (group.to_owned(), account.to_string());
        self.store.write(move |db| expedite_rows(db, &group, &id, now).map_err(|_| noli_gateway::store::StoreError::Closed)).await.map_err(storage)
    }
    fn expedite_memory(&self, id: &str, next: Option<i64>, now: i64) {
        let mut state = self.state.lock();
        state.deadlines.remove(id);
        state.inspected.remove(id);
        state.follow.remove(id);
        let Some(next) = next else { return };
        let until = Instant::now() + Duration::from_millis(next.saturating_sub(now).max(0) as u64);
        if let Some((_, current)) = state.cooldowns.get_mut(id) && until < *current { *current = until; }
    }
    pub(super) async fn run(self: Arc<Self>, cancel: CancellationToken) {
        tokio::spawn(self.clone().share_passive(cancel.clone()));
        tokio::spawn(self.clone().recheck_loop(cancel.clone()));
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! { biased; _ = cancel.cancelled() => return, _ = tick.tick() => {} }
            for account in self.store.list() {
                tokio::select! { biased; _ = cancel.cancelled() => return, _ = self.step(&account, crate::reactor::now_ms(), &cancel) => {} }
            }
        }
    }
}
/// Grants a recheck lease unless another live one (another owner or token)
/// exists; `force` replaces it. Idempotent for the same lease. A lease taken
/// within [`RECHECK_RACE_MS`] yields to a smaller owner when `yields` confirms
/// its holder has not used it, so concurrent requesters converge on one.
#[allow(clippy::too_many_arguments)]
fn grant_recheck(db: &Connection, context: &Context, account: &AccountId, owner: &str, token: &str, until: i64, now: i64, force: bool,
    yields: impl FnOnce(&str, &str) -> bool) -> Result<bool> {
    let live: Option<(String, String, i64)> = db.query_row(
        "SELECT owner,token,until_ms FROM gateway_quota_rechecks WHERE group_id=?1 AND account_id=?2",
        params![context.group, account.as_str()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional().map_err(storage)?;
    if !force && let Some((held, lease, held_until)) = &live
        && *held_until > now && (held != owner || lease != token)
    {
        let young = held_until.saturating_sub(RECHECK_MS) > now.saturating_sub(RECHECK_RACE_MS);
        if !(owner < held.as_str() && young && yields(held, lease)) { return Ok(false); }
    }
    db.execute("INSERT INTO gateway_quota_rechecks(group_id,account_id,owner,token,until_ms) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(group_id,account_id) DO UPDATE SET owner=excluded.owner,token=excluded.token,until_ms=excluded.until_ms",
        params![context.group, account.as_str(), owner, token, until]).map_err(storage)?;
    Ok(true)
}
fn release_recheck(db: &Connection, context: &Context, account: &AccountId, owner: &str, token: &str) -> Result<bool> {
    db.execute("DELETE FROM gateway_quota_rechecks WHERE group_id=?1 AND account_id=?2 AND owner=?3 AND token=?4",
        params![context.group, account.as_str(), owner, token]).map_err(storage)?;
    Ok(true)
}
/// The earliest next probe the 60 s completion spacing allows: a deadline
/// only moves earlier, never before the last completion plus the interval.
fn expedite_rows(db: &Connection, group: &str, account: &str, now: i64) -> rusqlite::Result<Option<i64>> {
    db.execute("UPDATE gateway_telemetry SET next_probe_ms=MAX(?3,COALESCE(json_extract(result_json,'$.completed_ms'),0)+?4) WHERE group_id=?1 AND account_id=?2 AND next_probe_ms>MAX(?3,COALESCE(json_extract(result_json,'$.completed_ms'),0)+?4)",
        params![group, account, now, INTERVAL_MS])?;
    db.query_row("SELECT next_probe_ms FROM gateway_telemetry WHERE group_id=?1 AND account_id=?2", params![group, account], |row| row.get(0)).optional()
}
/// A peer's header-derived observation: the passive source, a bounded clock,
/// the same window bounds as probe snapshots and no credits (Claude headers
/// carry none). Unified state is validated by the quota reader on apply.
fn valid_passive(observation: &QuotaObservation, now: i64) -> bool {
    observation.source == QuotaSource::Passive
        && observation.observed_ms >= 0
        && observation.observed_ms <= now.saturating_add(60_000)
        && now.saturating_sub(observation.observed_ms) <= FRESH_MS
        && observation.credits.is_empty()
        && observation.windows.len() <= 8
        && observation.windows.iter().all(|window| {
            !window.window.trim().is_empty() && window.window.len() <= 128
                && !window.window.chars().any(char::is_control)
                && window.limit_window_seconds.is_none_or(|seconds| seconds > 0 && seconds <= 366 * 24 * 3600)
        })
}
/// Routes sharing/capability actions separately from probe data reads.
pub(super) fn shared_payload(payload: &GatewaySyncPayload) -> bool {
    payload.0.get("account_telemetry").and_then(serde_json::Value::as_u64) == Some(u64::from(SHARE))
        && payload.0.get("action").and_then(|action| action.get("kind")).and_then(serde_json::Value::as_str)
            .is_some_and(|kind| matches!(kind, "inspect" | "passive" | "recheck" | "release" | "expedite"))
}
fn decode_shared(payload: GatewaySyncPayload) -> Result<Request> {
    if serde_json::to_vec(&payload.0).map_err(|_| invalid())?.len() > MAX_PAYLOAD { return Err(invalid()); }
    let request: Request = serde_json::from_value(payload.0).map_err(|_| invalid())?;
    if request.account_telemetry != SHARE || !(request.action.shared() || matches!(request.action, Action::Inspect {})) {
        return Err(invalid());
    }
    Ok(request)
}
fn valid_result_owner(context: &Context, owner: &str) -> bool {
    owner == context.local || context.peers.values().any(|author| author == owner)
}

// ReplicaService exposes fenced entry points here, keeping the codec private.
impl ReplicaService {
    /// Pure inspection validates authority and reads SQL under the current
    /// membership snapshot, then releases the reader before memory-only fences.
    /// A local coordinator retains its fixed clock; peer replies use wall time.
    pub(super) async fn telemetry_inspection(
        &self,
        account: AccountId,
        peer: Option<String>,
        payload: GatewaySyncPayload,
        local_now: Option<i64>,
    ) -> Result<GatewaySyncPayload> {
        let service = self
            .telemetry
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(unavailable)?;
        let (service, context, current, eligible, record) = self
            .telemetry_read(account.clone(), move |db, context, record, eligible| {
                let author = match &peer {
                    Some(peer) => Self::telemetry_peer_author(&context, peer)?,
                    None => context.local.as_str(),
                };
                let incoming = service.decode_request(&context, record, payload)?;
                if !matches!(incoming.action, Action::InspectRecovery {}) {
                    return Err(invalid());
                }
                if author != context.local && !capability(db, &context, &record.id, author)? {
                    return Err(invalid());
                }
                let current = row(db, &context, record.id.as_str())?;
                Ok((service, context, current, eligible, record.clone()))
            })
            .await?;
        tokio::task::spawn_blocking(move || {
            let now = local_now.unwrap_or_else(crate::reactor::now_ms);
            let fence = service.restored_fence(&context, account.as_str(), current.is_some());
            let accepts = service.accepts(&record)?;
            let reply = service.inspection_reply(
                &context,
                account.as_str(),
                current,
                now,
                eligible,
                accepts,
                false,
                fence,
            );
            encode(&reply)
        })
        .await
        .map_err(|_| unavailable())?
    }
    /// Reconnect/watch catch-up uses the existing per-account authorization and
    /// signature fences, never account existence or a remote inference path.
    /// Local disables skip Inspect/admission, not validation failures from an
    /// eligible reply; policy changes during peer I/O cannot authorize adoption.
    pub(super) async fn telemetry_catchup(&self, peer: &str) -> Result<()> {
        let Some(service) = self.telemetry.get().and_then(Weak::upgrade) else { return Ok(()); };
        for account in service.store.list() {
            if account.sync != SecretSyncScope::Fleet { continue; }
            // Usage checks off stop this machine reading, never catching up.
            if !service.accepts(&account)? { continue; }
            let context = self.telemetry_read(account.id.clone(), |_, context, _, _| Ok(context)).await;
            #[cfg(test)]
            if context.is_err() { eprintln!("telemetry catch-up failed: context"); }
            let context = match context {
                Ok(context) => context,
                Err(Failure::Other { class: noli_ui_api::ErrorClass::Auth, .. }) => continue,
                Err(error) => return Err(error),
            };
            let Some(expected) = context.peers.get(peer) else { continue; };
            let session = self.telemetry_pin(peer, account.id.clone(), context.generation.clone()).await;
            #[cfg(test)]
            if session.is_err() { eprintln!("telemetry catch-up failed: pin"); }
            let session = session?;
            if !service
                .shares(peer, &session, expected, &account, &context)
                .await?
            {
                return Err(invalid());
            }
            let reply = service
                .send(
                    peer,
                    &session,
                    request(&account, &context, Action::InspectRecovery {}),
                )
                .await?;
            if &reply.author != expected {
                return Err(invalid());
            }
            // A relayed result signed outside this machine's current context is
            // not ours to use; admission would reject it and stall the watch.
            if let Some(value) = reply.result.filter(|value| value.generation == context.generation && valid_result_owner(&context, &value.owner)) {
                // Eligibility can change while Inspect is in flight. Admission
                // rechecks current local policy without accepting a stale vote.
                let admitted = self.telemetry_admit(account.id.clone(), context.generation.clone(), value.owner.clone(), encode(&value)?, crate::reactor::now_ms(), true).await;
                #[cfg(test)]
                if admitted.is_err() { eprintln!("telemetry catch-up failed: admit"); }
                if admitted? {
                    let applied = service.apply(&account, &context, &value).await;
                    #[cfg(test)]
                    if applied.is_err() { eprintln!("telemetry catch-up failed: apply"); }
                    applied?;
                }
            }
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    pub(super) async fn telemetry_revision(&self, peer: &str) -> Result<String> {
        let Some(service) = self.telemetry.get().and_then(Weak::upgrade) else { return Ok(String::new()); };
        let inputs = service.store.replica_inputs().map_err(storage)?;
        let stamp = self.input_stamp([inputs.telemetry, inputs.secrets, inputs.grants, service.store.account_revision(), 0]);
        if let Some((prior, revision)) = self.telemetry_revisions.lock().get(peer) && *prior == stamp {
            return Ok(revision.clone());
        }
        let mut revisions = Vec::new();
        for account in service.store.list() {
            // Advertise every accepted result, whether or not this machine reads usage.
            if account.sync != SecretSyncScope::Fleet || !service.accepts(&account)? { continue; }
            let target = peer.to_owned();
            let revision = self.telemetry_read(account.id.clone(), move |db, context, record, _| {
                if !context.peers.contains_key(&target) { return Ok(None); }
                row(db, &context, record.id.as_str())?.and_then(|row| row.result)
                    .filter(|value| value.generation == context.generation && valid_result_owner(&context, &value.owner))
                    .map(|mut value| {
                        // Sampling time and lease token do not change metadata.
                        // Explicit provider cooldown and credential generation do.
                        if let Some(snapshot) = &mut value.snapshot { snapshot.observation.observed_ms = 0; }
                        serde_json::to_string(&(record.id.as_str(), &value.generation, &value.snapshot,
                            value.next_probe_ms.saturating_sub(value.completed_ms))).map_err(|_| invalid())
                    }).transpose()
            }).await;
            match revision {
                Ok(Some(revision)) => revisions.push(revision),
                Ok(None) => {},
                Err(Failure::Other { class: noli_ui_api::ErrorClass::Auth, .. }) => {},
                Err(error) => return Err(error),
            }
        }
        revisions.sort();
        use sha2::{Digest, Sha256};
        let revision = if revisions.is_empty() { String::new() } else {
            let bytes = serde_json::to_vec(&revisions).map_err(|_| invalid())?;
            format!("{:x}", Sha256::digest(bytes))
        };
        self.telemetry_revisions.lock().insert(peer.to_owned(), (stamp, revision.clone()));
        Ok(revision)
    }

    /// Native telemetry receiver, for the authenticated transport `peer`. Every
    /// action requires a fleet-shared native account whose current signed
    /// credential generation the sender also holds.
    pub(super) async fn telemetry_shared(
        &self,
        account: AccountId,
        peer: String,
        payload: GatewaySyncPayload,
    ) -> Result<GatewaySyncPayload> {
        let service = self
            .telemetry
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(unavailable)?;
        let request = decode_shared(payload)?;
        if request.account_id != account.as_str() { return Err(invalid()); }
        let (generation, now) = (request.generation, crate::reactor::now_ms());
        let inspection = matches!(&request.action, Action::Inspect {});
        let admit = move |db: &Connection, context: &Context, record: &AccountRecord, peer: &str| -> Result<String> {
            let author = Self::telemetry_peer_author(context, peer)?.to_owned();
            if context.generation != generation
                || !matches!(
                    record.family,
                    ProviderFamily::Anthropic | ProviderFamily::OpenAi
                )
            {
                return Err(invalid());
            }
            if !inspection && !capability(db, context, &record.id, &author)? {
                return Err(invalid());
            }
            Ok(author)
        };
        let (local, acknowledged) = match request.action {
            Action::Inspect {} => {
                self.telemetry_with(account, move |_, db, context, record, _| {
                    let author = admit(db, context, record, &peer)?;
                    record_capability(db, context, &record.id, &author)?;
                    Ok((context.local.clone(), false))
                })
                .await?
            }
            Action::Passive { observation } => {
                if !valid_passive(&observation, now) { return Err(invalid()); }
                let (local, author, generation) = self.telemetry_read(account.clone(), move |db, context, record, _| {
                    let author = admit(db, &context, record, &peer)?;
                    Ok((context.local.clone(), author, context.generation.clone()))
                }).await?;
                let snapshot = ProbeSnapshot { observation, plan: None, absent_windows: Vec::new(), model_windows_complete: false, recovery: None };
                self.telemetry_apply_as(account, generation, author, service.probe.clone(), snapshot, true).await?;
                #[cfg(test)]
                service.shared_received.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (local, true)
            },
            Action::Recheck { owner, token, until_ms, force } => self.telemetry_with(account, move |service, db, context, record, _| {
                let author = admit(db, context, record, &peer)?;
                if author != owner || uuid::Uuid::parse_str(&token).is_err()
                    || until_ms <= now || until_ms > now.saturating_add(RECHECK_MS + 60_000)
                { return Err(invalid()); }
                let local = context.local.clone();
                let yields = |held: &str, lease: &str| held != local || service.unarm(&record.id, lease);
                Ok((context.local.clone(), grant_recheck(db, context, &record.id, &owner, &token, until_ms, now, force, yields)?))
            }).await?,
            Action::Release { owner, token } => self.telemetry_with(account, move |_, db, context, record, _| {
                if admit(db, context, record, &peer)? != owner { return Err(invalid()); }
                Ok((context.local.clone(), release_recheck(db, context, &record.id, &owner, &token)?))
            }).await?,
            Action::Expedite {} => {
                let id = account.to_string();
                let (local, next) = self.telemetry_with(account, move |_, db, context, record, _| {
                    admit(db, context, record, &peer)?;
                    Ok((context.local.clone(), expedite_rows(db, &context.group, &id, now).map_err(storage)?))
                }).await?;
                service.expedite_memory(request.account_id.as_str(), next, now);
                (local, true)
            },
            _ => return Err(invalid()),
        };
        encode(&Reply { account_telemetry: SHARE, author: local, eligible: true, acknowledged,
            reserved_until_ms: 0, next_probe_ms: 0, result: None })
    }
    pub(super) async fn telemetry_adopt(&self, account: AccountId, generation: Option<Generation>, owner: String, payload: GatewaySyncPayload, now: i64) -> Result<()> {
        self.telemetry_admit(account, generation, owner, payload, now, false).await.map(|_| ())
    }
    async fn telemetry_admit(&self, account: AccountId, generation: Option<Generation>, owner: String, payload: GatewaySyncPayload, now: i64, skip_disabled: bool) -> Result<bool> {
        let value: Completed = serde_json::from_value(payload.0).map_err(|_| invalid())?;
        let admitted = self.telemetry_with(account, move |service, db, context, record, _| {
            if generation != context.generation || owner != value.owner || !valid_result_owner(context, &owner)
                || uuid::Uuid::parse_str(&value.token).is_err()
                || value.generation != generation || value.completed_ms < 0
                || value.completed_ms > now.saturating_add(60_000) || now.saturating_sub(value.completed_ms) > FRESH_MS
                || value.next_probe_ms < value.completed_ms.saturating_add(INTERVAL_MS)
                || value.snapshot.as_ref().is_some_and(|snapshot| !valid_snapshot(snapshot, now))
            { return Err(invalid()); }
            value.verify(context, &record.id)?;
            // Results read elsewhere apply whether or not this machine reads usage.
            if !service.accepts(record)? {
                return if skip_disabled { Ok(false) } else { Err(invalid()) };
            }
            let previous = row(db, context, record.id.as_str())?;
            if previous.as_ref().and_then(|row| row.result.as_ref()).is_some_and(|old| old.completed_ms >= value.completed_ms) { return Ok(true); }
            let json = serde_json::to_string(&value).map_err(|_| invalid())?;
            if json.len() > MAX_PAYLOAD { return Err(invalid()); }
            db.execute("INSERT INTO gateway_telemetry(group_id,account_id,electorate_json,next_probe_ms,result_json) VALUES (?1,?2,'[]',?3,?4) ON CONFLICT(group_id,account_id) DO UPDATE SET next_probe_ms=MAX(next_probe_ms,excluded.next_probe_ms),result_json=excluded.result_json", params![context.group, record.id.as_str(), value.next_probe_ms, json]).map_err(storage)?;
            service.remember_cooldown(record.id.as_str(), &value, now);
            Ok(true)
        }).await?;
        if admitted { self.wake(); }
        Ok(admitted)
    }
    async fn telemetry_private_action(&self, account: AccountRecord, action: Action, now: i64, generation: Option<CredentialGeneration>) -> Result<bool> {
        let service = self.telemetry.get().and_then(Weak::upgrade).ok_or_else(unavailable)?;
        let context = self.telemetry_private_context(&account).await?;
        let store = service.store.clone();
        store.write(move |db| {
            // The executing durable owner never waits for auth. A busy refresh
            // or replacement leaves this reservation/sample for the next wake.
            let _guard = match &service.auth {
                Some(auth) => {
                    let Some(guard) = auth.accounts.access.try_lock_generation(&account.id) else { return Ok(false); };
                    Some(guard)
                },
                None => None,
            };
            if generation.is_some_and(|generation| service.auth.as_ref().is_none_or(|auth| auth.accounts.access.generation(&account.id) != generation)) {
                return Ok(false);
            }
            let Some(current) = service.store.get(&account.id) else { return Ok(false); };
            if current.sync != SecretSyncScope::ThisMachine || current.origin.as_str() != context.local { return Ok(false); }
            let eligible = service.enabled(&current).map_err(|_| noli_gateway::store::StoreError::Closed)?;
            service.handle_action(db, &context, &current, &context.local, action, now, eligible)
                .map(|reply| reply.acknowledged).map_err(|_| noli_gateway::store::StoreError::Closed)
        }).await.map_err(storage)
    }
}

#[cfg(test)]
#[path = "telemetry_tests.rs"]
mod tests;
