//! Mesh-only replica exchange, native membership pinning and independent worker.
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{SigningKey, VerifyingKey};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::replica::{
    Authority, Domain, Envelope, Member, Operation, ReplicaError, compaction, domains, exchange,
    journal,
};
use noli_ui_api::{GatewaySyncPayload, UiCommand, UiCommandResult};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::GatewayService;
use crate::native_settings::GatewayMembership;
use crate::native_settings::NativeSettingsStore;
use crate::runtime::{Failure, Result, Runtime};

#[derive(Debug, Clone)]
struct RetainedPeer {
    connection: Arc<noli_client::ServerConnection>,
    lifetime: CancellationToken,
}

/// One existing authenticated session for a whole telemetry election/catch-up.
/// A replacement retained connection cannot inherit this session's capability.
#[derive(Debug)]
pub(super) enum TelemetryPeer {
    Remote {
        commands: noli_client::connection::PinnedConnection,
        lifetime: CancellationToken,
    },
    #[cfg(test)]
    Direct {
        target: Weak<ReplicaService>,
        caller: String,
    },
}

#[derive(Clone)]
pub(super) struct InputStamp {
    membership: Arc<GatewayMembership>,
    revisions: [u64; 5],
}
impl std::fmt::Debug for InputStamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputStamp")
            .field("revisions", &self.revisions)
            .finish_non_exhaustive()
    }
}
impl PartialEq for InputStamp {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.membership, &other.membership) && self.revisions == other.revisions
    }
}

#[derive(Debug)]
struct PeerUpdate {
    signature: Option<String>,
    offers: Option<(InputStamp, noli_gateway::replica::ops::DomainAuthors)>,
    sender: tokio::sync::watch::Sender<u64>,
}

/// How often a continuing fleet sync refusal is logged again (PERFORMANCE.md §10).
const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(3600);
/// A refused controller still counts as trying for three of its longest
/// retry waits (`run_peer` backs off to 300 s).
const REFUSAL_ATTEMPT_WINDOW: Duration = Duration::from_secs(900);

/// One peer's refused fleet sync (noli#142).
#[derive(Debug, Clone, Copy)]
struct Refusal {
    /// The latest refused attempt.
    seen: std::time::Instant,
    /// When it was last logged.
    logged: std::time::Instant,
}

/// Refused fleet sync in both directions, kept in memory for status views and
/// the log's rate limit. Each map holds at most one entry per paired peer.
#[derive(Debug, Default)]
struct Refusals {
    /// Outgoing servers that refused this device's bootstrap, until one admits it.
    hosts: BTreeMap<String, Refusal>,
    /// Incoming controllers this host refused, until one is admitted.
    controllers: BTreeMap<String, Refusal>,
}

/// Records a refused attempt and returns whether to log it: the first time,
/// then at most hourly while it continues.
fn note_refusal(
    refusals: &mut BTreeMap<String, Refusal>,
    peer: &str,
    now: std::time::Instant,
) -> bool {
    if let Some(refusal) = refusals.get_mut(peer) {
        refusal.seen = now;
        if now.saturating_duration_since(refusal.logged) < REFUSAL_LOG_INTERVAL {
            return false;
        }
        refusal.logged = now;
        return true;
    }
    refusals.insert(peer.into(), Refusal { seen: now, logged: now });
    true
}

#[derive(Debug)]
pub struct ReplicaService {
    store: Arc<GatewayStore>,
    settings: Arc<NativeSettingsStore>,
    changed: Notify,
    peer_updates: parking_lot::Mutex<BTreeMap<String, PeerUpdate>>,
    revision_inputs: parking_lot::Mutex<Option<InputStamp>>,
    prepared_view: parking_lot::Mutex<Option<InputStamp>>,
    usage_inputs: parking_lot::Mutex<Option<InputStamp>>,
    applied_inputs: parking_lot::Mutex<Option<InputStamp>>,
    lease_inputs: parking_lot::Mutex<Option<InputStamp>>,
    secret_tick_inputs: parking_lot::Mutex<Option<InputStamp>>,
    published_accounts: parking_lot::Mutex<Option<u64>>,
    published_policy: parking_lot::Mutex<Option<InputStamp>>,
    pub(super) telemetry_revisions: parking_lot::Mutex<BTreeMap<String, (InputStamp, String)>>,
    peer_telemetry: parking_lot::Mutex<BTreeMap<String, String>>,
    retained_peers: parking_lot::Mutex<BTreeMap<String, RetainedPeer>>,
    refusals: parking_lot::Mutex<Refusals>,
    /// Refusals logged, both directions.
    #[cfg(test)]
    pub(super) refusal_warnings: std::sync::atomic::AtomicUsize,
    /// Whether each retained peer connection answered the forge renewal probe,
    /// keyed by transport with the connection's identity; reconnects probe again.
    forge_renewal_peers: parking_lot::Mutex<BTreeMap<String, (usize, bool)>>,
    /// Transports that advertised policy capabilities (`PolicyCapabilities`),
    /// from either side's probe. Fail closed: a member not yet heard from
    /// counts as unsupported. Shared with policy writes, never held across I/O.
    policy_capable: Arc<parking_lot::Mutex<BTreeMap<String, bool>>>,
    prepared_membership: Arc<parking_lot::Mutex<Option<String>>>,
    cancel: CancellationToken,
    runtime: Weak<Runtime>,
    pub(super) secrets: OnceLock<Arc<super::secrets_sync::SecretSync>>,
    /// The accounting task owns the worker. Its auth and probe reach this
    /// replica through the stored account settings, so a strong reference
    /// here would keep the gateway alive after shutdown.
    pub(super) telemetry: OnceLock<Weak<super::telemetry::Telemetry>>,
    /// Told when peer catalog records are applied, so live usage readers
    /// refetch project metadata.
    pub(super) projects: OnceLock<Arc<super::project_metadata::ProjectCatalog>>,
    #[cfg(test)]
    pub(super) telemetry_peers: parking_lot::Mutex<BTreeMap<String, Weak<ReplicaService>>>,
    #[cfg(any(test, feature = "snapshot-profile"))]
    pub(super) watch_disabled: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "snapshot-profile"))]
    native_watch_disabled: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    machine_icons_disabled: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    machine_icon_fleet_disabled: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(super) forge_renewal_disabled: std::sync::atomic::AtomicBool,
    /// Answers the policy capability probe as an older peer does.
    #[cfg(test)]
    pub(super) policy_capabilities_disabled: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "snapshot-profile"))]
    native_exchanges: std::sync::atomic::AtomicUsize,
    #[cfg(any(test, feature = "snapshot-profile"))]
    pub(super) legacy_interval_seconds: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    pub(super) db_jobs: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(super) mesh_status_reads: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(super) publications: [std::sync::atomic::AtomicUsize; 2],
    /// This node's retained peer sessions waiting on a watch reply.
    #[cfg(any(test, feature = "snapshot-profile"))]
    pub(super) session_parks: Parks,
    /// Peers' watch requests this node holds with nothing new to send.
    #[cfg(any(test, feature = "snapshot-profile"))]
    pub(super) watch_parks: Parks,
    /// This node's legacy peer sessions waiting for a change or their
    /// bounded deadline, and how many deadlines they have polled on.
    #[cfg(test)]
    pub(super) legacy_parks: Parks,
    #[cfg(test)]
    pub(super) legacy_polls: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    revision_read_pause: parking_lot::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    #[cfg(test)]
    pub(super) maintenance_events: tokio::sync::watch::Sender<(u64, u64)>,
}

/// Qualification gauge of exchange loops parked with nothing to send. `entries`
/// counts every park and `parked` how many are parked now, so a test or the
/// native peer smoke can find a quiescent peer pair instead of inferring it
/// from a silent interval.
#[cfg(any(test, feature = "snapshot-profile"))]
#[derive(Debug, Default)]
pub(super) struct Parks {
    entries: std::sync::atomic::AtomicU64,
    parked: std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "snapshot-profile"))]
struct Parked<'a>(&'a Parks);

#[cfg(any(test, feature = "snapshot-profile"))]
impl Parks {
    fn enter(&self) -> Parked<'_> {
        self.entries
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.parked
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Parked(self)
    }
    /// (parks so far, parked now)
    pub(super) fn snapshot(&self) -> (u64, usize) {
        (
            self.entries.load(std::sync::atomic::Ordering::SeqCst),
            self.parked.load(std::sync::atomic::Ordering::SeqCst),
        )
    }
}

#[cfg(any(test, feature = "snapshot-profile"))]
impl Drop for Parked<'_> {
    fn drop(&mut self) {
        self.0
            .parked
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Initialized synchronously from Runtime::start, before RPC admission starts.
pub(super) type ReplicaSlot = Arc<OnceLock<Arc<ReplicaService>>>;

fn failure(error: ReplicaError) -> Failure {
    match error {
        ReplicaError::Unauthorized | ReplicaError::Signature => Failure::other(
            noli_ui_api::ErrorClass::Auth,
            "gateway.sync_authorization",
            error.to_string(),
        ),
        ReplicaError::Storage(_) => Failure::unavailable("gateway.unavailable"),
        ReplicaError::Recovering => Failure::other(
            noli_ui_api::ErrorClass::Unavailable,
            "gateway.recovering",
            error.to_string(),
        ),
        _ => Failure::input("gateway.sync_invalid", error.to_string()),
    }
}

/// The host's replica eligibility refused the peer: it has not allowed it to
/// sync (noli#205). Its own code lets the peer tell this apart from other
/// authorization failures, which an allow would not fix (noli#142). Older
/// peers treat any unknown code as unavailable.
fn not_allowed() -> Failure {
    Failure::other(
        noli_ui_api::ErrorClass::Auth,
        "gateway.sync_not_allowed",
        "This host has not allowed this device to sync the fleet.",
    )
}

fn authority(state: &GatewayMembership) -> Result<Authority> {
    let signer = state
        .signer()
        .map_err(|_| failure(ReplicaError::Signature))?;
    let group = state
        .group_id
        .clone()
        .unwrap_or_else(|| noli_gateway::policy::replicate::solo_group(&state.instance_id));
    let mut members = BTreeMap::new();
    for transport in state.grants.keys() {
        if let Ok(grant) = state.check_peer(transport) {
            let bytes: [u8; 32] = STANDARD
                .decode(&grant.identity.public_key)
                .map_err(|_| failure(ReplicaError::Signature))?
                .try_into()
                .map_err(|_| failure(ReplicaError::Signature))?;
            let key =
                VerifyingKey::from_bytes(&bytes).map_err(|_| failure(ReplicaError::Signature))?;
            members.insert(
                transport.clone(),
                Member {
                    transport: transport.clone(),
                    author: grant.identity.instance_id.clone(),
                    key,
                },
            );
        }
    }
    Ok(Authority {
        group,
        local_author: state.instance_id.clone(),
        local_key: signer.verifying_key(),
        members,
    })
}
/// Public-key bootstrap rides the existing authenticated Mesh-only command.
/// No credential, native settings grant, or claimed transport identity is carried.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchRequest {
    gateway_watch: u32,
    after: Option<String>,
    envelope: Envelope,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchReply {
    gateway_watch: u32,
    revision: String,
    envelope: Envelope,
    telemetry_revision: String,
}

// V1 codecs reject unknown fields. Negotiate a separate wrapper before using
// it; never add fields to WatchRequest, WatchReply, or pairing bootstrap.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeWatchCapabilities {
    native_watch_capabilities: u32,
    omp_sync_exchange: u32,
}

/// Separate probe: older strict native-watch codecs must remain unchanged.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineIconCapabilities {
    machine_icon_preferences: u32,
}

/// Separate probe: fleet machine icons ride Gateway pairing. A peer that cannot
/// answer never receives the icon journal and is reported as unsupported.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineIconFleetCapabilities {
    machine_icon_fleet: u32,
}

/// Both directions carry the sender's machine-icon journal for this peer.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineIconFleetExchange {
    machine_icon_fleet_exchange: u32,
    envelope: crate::native_sync::NativeSyncEnvelope,
}

/// Separate probe: a peer whose connection cannot answer it never receives a
/// forge renewal request (an older peer rejects both as invalid).
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgeRenewalCapabilities {
    forge_renewal_capabilities: u32,
}

/// Asks the refresh lease holder of a fleet forge credential to renew it or to
/// hand over the renewal right (`SecretSync::renewal_request`).
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgeRenewalRequest {
    forge_renewal: u32,
    account_id: String,
    epoch: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgeRenewalReply {
    forge_renewal: u32,
    decision: super::secrets_sync::ForgeRenewalDecision,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeWatchRequest {
    native_watch: u32,
    watch: WatchRequest,
    native_after: Option<u64>,
    /// Sent only to peers that answered the fleet-icon probe; older codecs reject it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icons: Option<IconWatch>,
}

/// Last seen (request) or current (reply) revision of the fleet-icon journal
/// this peer may exchange; `None` while the peer is not a member.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct IconWatch {
    revision: Option<u64>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeWatchReply {
    native_watch: u32,
    watch: WatchReply,
    native_revision: Option<u64>,
    /// Present only when the request carried `icons`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icons: Option<IconWatch>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CompactionCapabilities {
    gateway_compaction_capabilities: u32,
}

/// Separate probe: the sender accepts the policy fields gated by
/// `settings::FLEET_CAPABILITY_FIELDS` and keeps (without applying) policy
/// fields it does not know. An older peer rejects the probe as invalid, and
/// no gated field is written while any policy member has not answered it.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyCapabilities {
    gateway_policy_capabilities: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointExchange {
    gateway_usage_checkpoints: u32,
    frontier: noli_gateway::replica::Frontier,
    stored: noli_gateway::replica::Frontier,
    checkpoints: Vec<compaction::Checkpoint>,
}

fn content_revision(value: &impl serde::Serialize) -> Result<String> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(value).map_err(|_| failure(ReplicaError::Invalid))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn membership_revision(
    db: &rusqlite::Connection,
    membership: &str,
) -> noli_gateway::replica::Result<String> {
    let grants: u64 = db.query_row(
        "SELECT grants FROM replica_input_revision WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    content_revision(&(membership, grants)).map_err(|_| ReplicaError::Invalid)
}

/// Runs `op` as one Gateway writer job with native membership read inside it.
///
/// The native-settings lock is never taken (PERFORMANCE.md §3). The job reads
/// the published authorization snapshot and registers under its generation
/// only while the job itself runs, never during the writer-queue wait. A revoke
/// publishes a new generation, releases the settings lock and then waits for
/// the old generation's jobs, so jobs that run later see the new membership and
/// one already running commits before revoke returns. There is no busy or retry
/// path: the job keeps its writer-queue position. Call only from a blocking
/// thread.
fn pinned_write<R, F>(
    settings: &Arc<NativeSettingsStore>,
    store: &GatewayStore,
    op: F,
) -> std::result::Result<R, noli_gateway::store::StoreError>
where
    R: Send + 'static,
    F: FnOnce(&mut rusqlite::Connection, &GatewayMembership) -> R + Send + 'static,
{
    let pinned = settings.clone();
    store.write_blocking(move |db| {
        Ok(pinned.with_gateway_membership(|membership| op(db, membership)))
    })
}

/// Public identity bootstrap remains byte-compatible with older peers.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PairBootstrap {
    paired_credentials: u32,
    identity: crate::native_sync::NativeSyncIdentity,
    group: Option<String>,
}

/// Current Mesh pairing seen through the host's replica decisions (noli#205).
/// A paired controller can use this server; only these peers replicate with it.
struct ReplicaPeers {
    status: noli_mesh::MeshStatus,
    /// Outgoing servers and host-approved incoming controllers.
    replicas: std::collections::BTreeSet<String>,
}

impl ReplicaPeers {
    fn admits(&self, peer: &str) -> bool {
        self.replicas.contains(peer)
    }
}

/// The views the host's approval UI and CLI show: every paired peer once.
fn replica_views(
    status: &noli_mesh::MeshStatus,
    approvals: &BTreeMap<String, crate::native_settings::ReplicaApproval>,
    refusals: &Refusals,
    now: std::time::Instant,
) -> Vec<noli_ui_api::gateway::FleetReplicaView> {
    use noli_ui_api::gateway::{FleetReplicaBasis, FleetReplicaView};
    let mut views = BTreeMap::new();
    for server in &status.servers {
        views.insert(
            server.instance_id.clone(),
            FleetReplicaView {
                peer: server.instance_id.clone(),
                machine_label: server.name.clone(),
                basis: FleetReplicaBasis::OutgoingServer,
                controller: false,
                refused: refusals.hosts.contains_key(&server.instance_id),
            },
        );
    }
    for controller in &status.controllers {
        if let Some(view) = views.get_mut(&controller.controller_id) {
            view.controller = true;
            continue;
        }
        let grant = crate::native_settings::MeshGrant {
            generation: controller.generation.clone(),
        };
        let basis = match approvals.get(&controller.controller_id) {
            Some(approval) if crate::native_settings::approval_admits(approval, &grant) => {
                FleetReplicaBasis::HostApproved
            }
            _ => FleetReplicaBasis::ControllerOnly,
        };
        let refused = basis == FleetReplicaBasis::ControllerOnly
            && refusals
                .controllers
                .get(&controller.controller_id)
                .is_some_and(|refusal| {
                    now.saturating_duration_since(refusal.seen) < REFUSAL_ATTEMPT_WINDOW
                });
        views.insert(
            controller.controller_id.clone(),
            FleetReplicaView {
                peer: controller.controller_id.clone(),
                machine_label: controller.name.clone(),
                basis,
                controller: true,
                refused,
            },
        );
    }
    views.into_values().collect()
}

impl ReplicaService {
    async fn mesh_status(&self) -> Result<noli_mesh::MeshStatus> {
        let runtime = self.runtime.upgrade().ok_or_else(unavailable_sync)?;
        let mesh = runtime
            .native_mesh
            .lock()
            .clone()
            .ok_or_else(unavailable_sync)?;
        #[cfg(test)]
        self.mesh_status_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        mesh.status().await.map_err(|_| unavailable_sync())
    }
    /// An outgoing server refused this device's bootstrap: its host has not
    /// allowed this device to sync (noli#142). Status shows the refusal until
    /// a bootstrap succeeds; the log names the command that host runs.
    async fn host_refused(&self, peer: &str, name: &str) {
        if !note_refusal(&mut self.refusals.lock().hosts, peer, std::time::Instant::now()) {
            return;
        }
        #[cfg(test)]
        self.refusal_warnings
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Read only to log, so at most hourly per server.
        let this = self.mesh_status().await.map_or_else(
            |_| "<this device's Mesh ID>".into(),
            |status| status.instance_id,
        );
        tracing::warn!(
            server = %peer,
            "Fleet sync refused: {name:?} has not allowed this device to sync fleet settings, provider accounts and forge accounts. To allow it, run on {name:?}: noli-server mesh replica {this} --allow"
        );
    }
    /// This host refused fleet sync from an incoming controller it has not
    /// allowed (noli#142). `mesh replicas` shows it while it keeps trying.
    /// Returns the refusal, or the generic one for a peer no longer paired,
    /// which needs to pair again rather than an allow.
    fn controller_refused(&self, status: &noli_mesh::MeshStatus, peer: &str) -> Failure {
        let Some(controller) = status
            .controllers
            .iter()
            .find(|controller| controller.controller_id == peer)
        else {
            return failure(ReplicaError::Unauthorized);
        };
        if note_refusal(
            &mut self.refusals.lock().controllers,
            peer,
            std::time::Instant::now(),
        ) {
            #[cfg(test)]
            self.refusal_warnings
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tracing::warn!(
                controller = %peer,
                "Fleet sync refused: {:?} tried to sync fleet settings, provider accounts and forge accounts, but this host has not allowed it. If it is your own computer, run: noli-server mesh replica {peer} --allow",
                controller.name
            );
        }
        not_allowed()
    }
    /// Revokes Gateway grants and retained sessions of every peer that is not
    /// (or no longer) a replica, and returns the peers that are.
    async fn reconcile_pairs(&self) -> Result<ReplicaPeers> {
        let epoch = self.settings.gateway_pairing_epoch().await;
        // Captured before the read: a controller admitted meanwhile isn't pruned by it.
        let presence = self.runtime.upgrade().map(|runtime| {
            (
                runtime.mesh_presence.clone(),
                runtime.mesh_presence.revision(),
            )
        });
        let status = self.mesh_status().await?;
        // The same grants decide which controllers this host describes (noli#325).
        if let Some((presence, since)) = presence {
            presence.reconcile(&status, since);
        }
        let servers = status
            .servers
            .iter()
            .map(|peer| peer.instance_id.clone())
            .collect();
        let controllers = status
            .controllers
            .iter()
            .map(|peer| {
                (
                    peer.controller_id.clone(),
                    crate::native_settings::MeshGrant {
                        generation: peer.generation.clone(),
                    },
                )
            })
            .collect();
        let replicas = self
            .settings
            .gateway_reconcile_pairs(&servers, &controllers, epoch)
            .await
            .map_err(|_| failure(ReplicaError::Unauthorized))?;
        self.retained_peers.lock().retain(|peer, retained| {
            if replicas.contains(peer) {
                true
            } else {
                retained.lifetime.cancel();
                false
            }
        });
        Ok(ReplicaPeers { status, replicas })
    }
    async fn bootstrap(&self) -> Result<PairBootstrap> {
        Ok(PairBootstrap {
            paired_credentials: 1,
            identity: self
                .settings
                .identity()
                .await
                .map_err(|_| failure(ReplicaError::Signature))?,
            group: self.settings.gateway_group().await,
        })
    }
    async fn admit_bootstrap(
        &self,
        peer: &str,
        value: PairBootstrap,
        peers: ReplicaPeers,
    ) -> Result<()> {
        if !peers.admits(peer) {
            return Err(failure(ReplicaError::Unauthorized));
        }
        let status = peers.status;
        let (name, controller) = match status
            .servers
            .iter()
            .find(|server| server.instance_id == peer)
        {
            Some(server) => (server.name.clone(), None),
            None => status
                .controllers
                .iter()
                .find(|controller| controller.controller_id == peer)
                .map(|controller| (controller.name.clone(), Some(controller.generation.clone())))
                .ok_or_else(|| failure(ReplicaError::Unauthorized))?,
        };
        if value.paired_credentials != 1 {
            return Err(failure(ReplicaError::Invalid));
        }
        let local = self.settings.gateway_group().await;
        if local
            .as_ref()
            .zip(value.group.as_ref())
            .is_some_and(|(a, b)| a != b)
        {
            return Err(failure(ReplicaError::Unauthorized));
        }
        let group = local
            .or(value.group)
            .unwrap_or_else(|| "gateway.paired.v1".into());
        let changed = self
            .settings
            .gateway_admit_pair(
                peer.into(),
                value.identity,
                group,
                name,
                controller.as_deref(),
            )
            .await
            .map_err(|_| failure(ReplicaError::Unauthorized))?;
        if changed {
            self.changed.notify_one();
        }
        Ok(())
    }
}

impl ReplicaService {
    /// Restore committed admission fences before any credential reader starts.
    pub(super) fn startup_secret_withdrawals(
        &self,
        private: std::collections::BTreeSet<String>,
    ) -> std::result::Result<
        Vec<noli_gateway::secrets_sync::Withdrawal>,
        noli_gateway::store::StoreError,
    > {
        use noli_gateway::store::StoreError;
        if self.cancel.is_cancelled() {
            return Err(StoreError::Closed);
        }
        let result = pinned_write(&self.settings, &self.store, move |db, state| {
            use noli_gateway::secrets_sync as sync;
            let membership = authority(state).map_err(|_| StoreError::Closed)?;
            let mut active = Vec::new();
            let rows = sync::withdrawals(db, &membership.group).map_err(|_| StoreError::Closed)?;
            for withdrawal in rows {
                if sync::head(db, &membership.group, &withdrawal.account_id)
                    .map_err(|_| StoreError::Closed)?
                    .is_some()
                {
                    continue;
                }
                if private.contains(&withdrawal.account_id)
                    && withdrawal.operation.author != membership.local_author
                {
                    let generation = sync::withdrawn_generation(db, &withdrawal)
                        .map_err(|_| StoreError::Closed)?;
                    let installed: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM secret_sync_installed WHERE group_id=?1 AND account_id=?2 AND author=?3 AND seq=?4)",
                        rusqlite::params![membership.group, withdrawal.account_id, generation.author,
                            sync::sql_number(generation.seq).map_err(|_| StoreError::Closed)?],
                        |row| row.get(0),
                    ).map_err(|_| StoreError::Closed)?;
                    if !installed {
                        continue;
                    }
                }
                active.push(withdrawal);
            }
            Ok(active)
        });
        result.and_then(|result| result)
    }

    /// Synchronous AccountSettings calls already execute off the async reactor.
    pub(crate) fn policy_transaction<T: Send + 'static>(
        &self,
        op: impl FnOnce(
            &mut rusqlite::Connection,
            &Authority,
            &SigningKey,
        ) -> std::result::Result<T, noli_gateway::store::StoreError>
        + Send
        + 'static,
    ) -> std::result::Result<T, noli_gateway::store::StoreError> {
        use noli_gateway::store::StoreError;
        if self.cancel.is_cancelled() {
            return Err(StoreError::Closed);
        }
        let result = pinned_write(&self.settings, &self.store, move |db, state| {
            let membership = authority(state).map_err(|_| StoreError::Closed)?;
            let signer = state.signer().map_err(|_| StoreError::Closed)?;
            noli_gateway::policy::replicate::promote(
                db,
                &membership,
                &signer,
                crate::reactor::now_ms(),
            )
            .map_err(|_| StoreError::Corrupt("Policy publication failed.".into()))?;
            op(db, &membership, &signer)
        })
        .and_then(|result| result);
        if result.is_ok() {
            self.changed.notify_one();
        }
        result
    }

    pub(super) fn new(
        store: Arc<GatewayStore>,
        settings: Arc<NativeSettingsStore>,
        cancel: CancellationToken,
        runtime: Weak<Runtime>,
    ) -> Self {
        Self {
            store,
            settings,
            changed: Notify::new(),
            peer_updates: parking_lot::Mutex::new(BTreeMap::new()),
            revision_inputs: parking_lot::Mutex::new(None),
            prepared_view: parking_lot::Mutex::new(None),
            usage_inputs: parking_lot::Mutex::new(None),
            applied_inputs: parking_lot::Mutex::new(None),
            lease_inputs: parking_lot::Mutex::new(None),
            secret_tick_inputs: parking_lot::Mutex::new(None),
            published_accounts: parking_lot::Mutex::new(None),
            published_policy: parking_lot::Mutex::new(None),
            telemetry_revisions: parking_lot::Mutex::new(BTreeMap::new()),
            peer_telemetry: parking_lot::Mutex::new(BTreeMap::new()),
            retained_peers: parking_lot::Mutex::new(BTreeMap::new()),
            refusals: parking_lot::Mutex::new(Refusals::default()),
            #[cfg(test)]
            refusal_warnings: std::sync::atomic::AtomicUsize::new(0),
            forge_renewal_peers: parking_lot::Mutex::new(BTreeMap::new()),
            policy_capable: Arc::new(parking_lot::Mutex::new(BTreeMap::new())),
            prepared_membership: Arc::new(parking_lot::Mutex::new(None)),
            cancel,
            runtime,
            secrets: OnceLock::new(),
            telemetry: OnceLock::new(),
            projects: OnceLock::new(),
            #[cfg(test)]
            telemetry_peers: parking_lot::Mutex::new(BTreeMap::new()),
            #[cfg(any(test, feature = "snapshot-profile"))]
            watch_disabled: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "snapshot-profile"))]
            native_watch_disabled: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            machine_icons_disabled: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            machine_icon_fleet_disabled: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            forge_renewal_disabled: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            policy_capabilities_disabled: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "snapshot-profile"))]
            native_exchanges: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(any(test, feature = "snapshot-profile"))]
            legacy_interval_seconds: std::sync::atomic::AtomicU64::new(300),
            #[cfg(test)]
            db_jobs: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            mesh_status_reads: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            publications: std::array::from_fn(|_| std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(any(test, feature = "snapshot-profile"))]
            session_parks: Parks::default(),
            #[cfg(any(test, feature = "snapshot-profile"))]
            watch_parks: Parks::default(),
            #[cfg(test)]
            legacy_parks: Parks::default(),
            #[cfg(test)]
            legacy_polls: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            revision_read_pause: parking_lot::Mutex::new(None),
            #[cfg(test)]
            maintenance_events: tokio::sync::watch::channel((0, 0)).0,
        }
    }

    /// Uses the existing paired Mesh session only. No dial, retry, receipt
    /// resolution, or credential/settings replication is started by this call.
    pub(crate) async fn peer_call(
        &self,
        peer: &str,
        command: UiCommand,
        cancel: &CancellationToken,
    ) -> Result<UiCommandResult> {
        let work = async {
            let status = self.mesh_status().await?;
            if !status
                .servers
                .iter()
                .any(|server| server.instance_id == peer)
            {
                return Err(Failure::other(
                    noli_ui_api::ErrorClass::Auth,
                    "peer.pair_required",
                    "Pair with this machine before delegating work.",
                ));
            }
            let retained = self
                .retained_peers
                .lock()
                .get(peer)
                .cloned()
                .ok_or_else(|| Failure::unavailable("peer.unreachable"))?;
            tokio::select! {
                biased;
                _ = retained.lifetime.cancelled() => Err(Failure::unavailable("peer.outcome_unknown")),
                result = retained.connection.call_connected(command, None) => {
                    result.map_err(|error| Failure::other(error.class, "peer.request_failed", error.message))
                }
            }
        };
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(Failure::unavailable("peer.outcome_unknown")),
            _ = cancel.cancelled() => Err(Failure::unavailable("peer.outcome_unknown")),
            result = tokio::time::timeout(Duration::from_secs(30), work) => {
                result.unwrap_or_else(|_| Err(Failure::unavailable("peer.outcome_unknown")))
            }
        }
    }

    pub(super) fn input_stamp(&self, revisions: [u64; 5]) -> InputStamp {
        InputStamp {
            membership: self.settings.gateway_membership(),
            revisions,
        }
    }

    async fn prepare_membership(&self) -> Result<()> {
        let stamp = self.input_stamp([
            self.store
                .replica_inputs()
                .map_err(|_| unavailable_sync())?
                .grants,
            u64::from(self.secrets.get().is_some()),
            0,
            0,
            0,
        ]);
        if self.prepared_view.lock().as_ref() == Some(&stamp) {
            return Ok(());
        }
        let grants = self
            .transaction(|db, _, _| {
                Ok(db.query_row(
                    "SELECT grants FROM replica_input_revision WHERE singleton=1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await?;
        // Keep the captured membership, never a replacement published in flight.
        let mut prepared = stamp;
        prepared.revisions[0] = grants;
        *self.prepared_view.lock() = Some(prepared);
        Ok(())
    }

    async fn observe_leases(&self) -> Result<()> {
        let inputs = self
            .store
            .replica_inputs()
            .map_err(|_| unavailable_sync())?;
        let stamp = self.input_stamp([
            inputs.secrets,
            inputs.grants,
            self.store.account_revision(),
            0,
            0,
        ]);
        if self.lease_inputs.lock().as_ref() == Some(&stamp) {
            return Ok(());
        }
        if let Some(secrets) = self.secrets.get() {
            secrets.observe_leases().await?;
        }
        *self.lease_inputs.lock() = Some(stamp);
        Ok(())
    }

    fn subscribe_peer(&self, peer: &str) -> tokio::sync::watch::Receiver<u64> {
        let mut peers = self.peer_updates.lock();
        let membership = self.settings.gateway_membership();
        peers.retain(|peer, update| {
            update.sender.receiver_count() != 0 || membership.check_peer(peer).is_ok()
        });
        let key = peer.to_owned();
        if !peers.contains_key(&key) {
            *self.revision_inputs.lock() = None;
        }
        peers
            .entry(key)
            .or_insert_with(|| PeerUpdate {
                signature: None,
                offers: None,
                sender: tokio::sync::watch::channel(0).0,
            })
            .sender
            .subscribe()
    }

    fn continue_peer(&self, peer: &str) {
        if let Some(update) = self.peer_updates.lock().get_mut(peer) {
            update
                .sender
                .send_modify(|value| *value = value.wrapping_add(1));
        }
    }

    /// Native membership is read inside the writer job (see [`pinned_write`]),
    /// so the settings lock is never held while this job waits in the writer
    /// queue. Once read, it stays held through the job's commit, even if the
    /// async request is cancelled: no stale cloned grant outlives revoke.
    pub(super) async fn transaction<T: Send + 'static>(
        &self,
        op: impl FnOnce(
            &mut rusqlite::Connection,
            &Authority,
            &SigningKey,
        ) -> noli_gateway::replica::Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        if self.cancel.is_cancelled() {
            return Err(Failure::unavailable("gateway.unavailable"));
        }
        #[cfg(test)]
        self.db_jobs
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let settings = self.settings.clone();
        let store = self.store.clone();
        let cancel = self.cancel.clone();
        let sync_secrets = self.secrets.get().is_some();
        let prepared = self.prepared_membership.clone();
        tokio::task::spawn_blocking(move || {
            pinned_write(&settings, &store, move |db, state| {
                if cancel.is_cancelled() {
                    return Err(failure(ReplicaError::Unauthorized));
                }
                let membership = authority(state)?;
                let native_grants: Vec<_> = state
                    .grants
                    .values()
                    .filter(|grant| sync_secrets && grant.group_id == membership.group)
                    .map(|grant| {
                        (
                            grant.transport_id.clone(),
                            grant.identity.instance_id.clone(),
                            !grant.revoked,
                        )
                    })
                    .collect();
                let membership_digest = content_revision(&(
                    &membership.group,
                    &membership.local_author,
                    membership.local_key.to_bytes(),
                    membership
                        .members
                        .iter()
                        .map(|(transport, member)| {
                            (transport, &member.author, member.key.to_bytes())
                        })
                        .collect::<Vec<_>>(),
                    &native_grants,
                ))?;
                let signer = state
                    .signer()
                    .map_err(|_| failure(ReplicaError::Signature))?;
                let result = (|| {
                    let digest = membership_revision(db, &membership_digest)?;
                    if prepared.lock().as_ref() != Some(&digest) {
                        domains::offer_defaults(db, &membership, crate::reactor::now_ms())?;
                        // A journal taking its own history back from the fleet
                        // signs nothing yet; leave publication pending so the
                        // receive that recovers it can run.
                        if !noli_gateway::replica::journal::signing_paused(db, &membership)? {
                            noli_gateway::policy::replicate::promote(
                                db,
                                &membership,
                                &signer,
                                crate::reactor::now_ms(),
                            )?;
                            for (transport, author, native) in native_grants {
                                let granted =
                                    native && domains::has_grant(db, &transport, Domain::Secrets)?;
                                noli_gateway::secrets_sync::set_local_grant(
                                    db,
                                    &membership,
                                    &signer,
                                    &author,
                                    granted,
                                )?;
                            }
                            // Defaults may have inserted grants. Cache their committed shape.
                            *prepared.lock() = Some(membership_revision(db, &membership_digest)?);
                        }
                    }
                    op(db, &membership, &signer)
                })();
                result.map_err(failure)
            })
            .map_err(|_| Failure::unavailable("gateway.unavailable"))?
        })
        .await
        .map_err(|_| Failure::unavailable("gateway.unavailable"))?
    }

    async fn read_membership<T: Send + 'static>(
        &self,
        op: impl FnOnce(&rusqlite::Connection, &Authority) -> noli_gateway::replica::Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        if self.cancel.is_cancelled() {
            return Err(unavailable_sync());
        }
        #[cfg(test)]
        self.db_jobs
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let settings = self.settings.clone();
        let store = self.store.clone();
        let cancel = self.cancel.clone();
        tokio::task::spawn_blocking(move || {
            // This is a revocation fence ticket, not the settings mutex: no
            // settings lock crosses the bounded reader-pool wait (PERFORMANCE §3).
            // Revoke drains admitted readers so stale authority cannot escape.
            settings.with_gateway_membership(|state| {
                if cancel.is_cancelled() {
                    return Err(failure(ReplicaError::Unauthorized));
                }
                let membership = authority(state)?;
                store
                    .read_blocking(move |db| Ok(op(db, &membership)))
                    .map_err(|_| unavailable_sync())?
                    .map_err(failure)
            })
        })
        .await
        .map_err(|_| unavailable_sync())?
    }

    async fn maintain(&self, changed: bool) {
        if changed {
            let _ = self.publish_usage().await;
            let _ = self.apply_pending().await;
            let _ = self.refresh_revision().await;
        } else if let Some(secrets) = self.secrets.get()
            && secrets.idle_due()
        {
            // Idle ticks only retry failed work or take over a lapsed lease;
            // every other secret input arrives through a change signal.
            let _ = secrets.tick().await;
        }
    }

    pub(super) fn telemetry_epoch(&self) -> Result<(u64, u64)> {
        let inputs = self
            .store
            .replica_inputs()
            .map_err(|_| unavailable_sync())?;
        Ok((
            inputs
                .telemetry
                .wrapping_add(inputs.secrets)
                .wrapping_add(inputs.grants)
                .wrapping_add(self.store.account_revision()),
            *self.settings.replication_revision().borrow(),
        ))
    }

    pub(super) fn wake(&self) {
        self.changed.notify_one();
    }

    /// Sends the local change signal peer sessions wake on, with nothing changed.
    #[cfg(test)]
    pub(super) fn signal_unchanged(&self) {
        for update in self.peer_updates.lock().values() {
            update
                .sender
                .send_modify(|revision| *revision = revision.wrapping_add(1));
        }
    }

    /// Refresh recovery pulls signed ciphertext without applying vault effects:
    /// its caller already owns the account mutex. It reuses each peer's
    /// retained Mesh connection (Rule 7) and never dials one per call.
    pub(super) async fn pull_secrets(&self) -> Result<()> {
        let Some(owner) = self.runtime.upgrade() else {
            return Ok(());
        };
        let meshed = owner.native_mesh.lock().is_some();
        drop(owner);
        if !meshed {
            return Ok(());
        }
        let status = self.reconcile_pairs().await?.status;
        for peer in status.servers {
            let id = peer.instance_id;
            let Ok(retained) = self.retained_connection(&id, &peer.name, RECOVERY_CLIENT) else {
                return Ok(());
            };
            // A superseded retained connection says nothing about the peer:
            // its replacement reports reachability from its own session.
            let reachable = tokio::select! {
                biased;
                _ = retained.lifetime.cancelled() => None,
                result = tokio::time::timeout(Duration::from_secs(10), self.pull_peer(&retained.connection, &id)) => Some(matches!(result, Ok(Ok(())))),
            };
            if let (Some(reachable), Some(secrets)) = (reachable, self.secrets.get()) {
                secrets.reachability(&id, reachable).await;
            }
        }
        Ok(())
    }

    /// One bounded replication exchange with `id` over its retained connection,
    /// receiving without applying vault effects (the caller owns those).
    async fn pull_peer(&self, connection: &noli_client::ServerConnection, id: &str) -> Result<()> {
        let supported = negotiate_compaction(connection).await?;
        let target = id.to_owned();
        self.transaction(move |db, membership, _| {
            domains::offer_defaults(db, membership, crate::reactor::now_ms())?;
            compaction::set_capability(db, membership, &target, supported)
        })
        .await?;
        for turn in 0..4 {
            if supported {
                self.checkpoint_exchange(connection, id).await?;
            }
            let outgoing = if turn == 0 {
                self.handshake(id.to_owned()).await?
            } else {
                self.outgoing(id.to_owned()).await?
            };
            let payload = GatewaySyncPayload(
                serde_json::to_value(outgoing).map_err(|_| failure(ReplicaError::Invalid))?,
            );
            let result = connection
                .call(UiCommand::GatewaySync { payload }, None)
                .await
                .map_err(|_| unavailable_sync())?;
            let UiCommandResult::GatewaySync(payload) = result else {
                return Err(failure(ReplicaError::Invalid));
            };
            let incoming: Envelope =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            let more = incoming.more || turn == 0;
            self.receive(id.to_owned(), incoming).await?;
            if !more {
                break;
            }
        }
        Ok(())
    }

    pub async fn append(
        &self,
        domain: Domain,
        key: String,
        payload: serde_json::Value,
    ) -> Result<Operation> {
        let op = self
            .transaction(move |db, membership, signer| {
                journal::append(
                    db,
                    membership,
                    signer,
                    domain,
                    key,
                    payload,
                    crate::reactor::now_ms(),
                )
            })
            .await?;
        self.changed.notify_one();
        self.refresh_revision().await?;
        Ok(op)
    }

    /// Signs changed project metadata into this machine's catalog chain in one
    /// writer transaction under the pinned membership. Unchanged values, and
    /// any value before this machine joins a fleet group, write nothing.
    pub(super) async fn publish_projects(
        &self,
        values: Vec<(String, noli_gateway::replica::projects::ProjectMetadata)>,
    ) -> Result<bool> {
        let published = self
            .transaction(move |db, membership, signer| {
                noli_gateway::replica::projects::publish(
                    db,
                    membership,
                    signer,
                    &values,
                    crate::reactor::now_ms(),
                )
            })
            .await?;
        if published {
            self.changed.notify_one();
            self.refresh_revision().await?;
        }
        Ok(published)
    }

    /// One pooled read of the catalog rows for (origin, project id) keys. Only
    /// this machine's and currently usage-authorized origins answer.
    pub(super) async fn usage_projects(
        &self,
        keys: Vec<(String, String)>,
    ) -> Result<
        Vec<(
            String,
            String,
            noli_gateway::replica::projects::ProjectMetadata,
        )>,
    > {
        self.read_membership(move |db, membership| {
            noli_gateway::replica::projects::lookup(db, membership, &keys)
        })
        .await
    }

    pub async fn grants(&self) -> Result<Vec<noli_ui_api::gateway::FleetGrantView>> {
        let peers = self.settings.gateway_membership_status().await.peers;
        if peers.is_empty() {
            return Ok(Vec::new());
        }
        let grants = self
            .transaction(|db, membership, _| {
                domains::offer_defaults(db, membership, crate::reactor::now_ms())?;
                let mut result = BTreeMap::new();
                for peer in membership.members.keys() {
                    let mut granted = Vec::new();
                    for domain in [Domain::Policy, Domain::Usage, Domain::Secrets] {
                        if domains::has_grant(db, peer, domain)? {
                            granted.push(domain);
                        }
                    }
                    result.insert(peer.clone(), granted);
                }
                Ok(result)
            })
            .await?;
        let mesh = self
            .runtime
            .upgrade()
            .and_then(|runtime| runtime.native_mesh.lock().clone());
        let online = match mesh {
            Some(mesh) => mesh
                .status()
                .await
                .ok()
                .map(|status| {
                    status
                        .peers
                        .into_iter()
                        .filter(|peer| peer.online)
                        .map(|peer| peer.instance_id)
                        .collect::<std::collections::BTreeSet<_>>()
                })
                .unwrap_or_default(),
            None => std::collections::BTreeSet::new(),
        };
        Ok(peers
            .into_iter()
            .map(|peer| noli_ui_api::gateway::FleetGrantView {
                online: online.contains(&peer.instance_id),
                domains: grants
                    .get(&peer.instance_id)
                    .into_iter()
                    .flatten()
                    .copied()
                    .map(ui_domain)
                    .collect(),
                peer: peer.instance_id,
                machine_label: peer.name,
            })
            .collect())
    }

    /// RPC admission requires target-local administrator trust before this call.
    pub async fn set_grants(
        &self,
        peer: String,
        requested: Vec<noli_ui_api::gateway::GatewayDomain>,
        granted: bool,
    ) -> Result<noli_ui_api::gateway::FleetGrantView> {
        let target = peer.clone();
        let secrets = requested.contains(&noli_ui_api::gateway::GatewayDomain::Secrets);
        self.transaction(move |db, membership, signer| {
            let tx = db.transaction()?;
            domains::offer_defaults(&tx, membership, crate::reactor::now_ms())?;
            membership.peer(&target)?;
            for domain in requested {
                domains::set_grant(
                    &tx,
                    membership,
                    &target,
                    replica_domain(domain),
                    granted,
                    crate::reactor::now_ms(),
                )?;
            }
            tx.commit()?;
            if secrets {
                noli_gateway::secrets_sync::set_local_grant(
                    db,
                    membership,
                    signer,
                    &membership.peer(&target)?.author,
                    granted,
                )?;
            }
            Ok(())
        })
        .await?;
        self.changed.notify_one();
        self.refresh_revision().await?;
        self.grants()
            .await?
            .into_iter()
            .find(|view| view.peer == peer)
            .ok_or_else(|| failure(ReplicaError::Unauthorized))
    }

    /// Every paired Mesh peer and whether it may replicate with this host.
    /// A pure read: decisions are applied by the next reconcile, not here.
    pub async fn replicas(&self) -> Result<Vec<noli_ui_api::gateway::FleetReplicaView>> {
        let status = self.mesh_status().await?;
        let approvals = self.settings.gateway_replica_approvals().await;
        Ok(replica_views(
            &status,
            &approvals,
            &self.refusals.lock(),
            std::time::Instant::now(),
        ))
    }

    /// The host's own decision for one incoming controller's current grant.
    /// RPC admission refuses Mesh callers before this runs (host-local only).
    /// Withdrawal revokes the peer's Gateway grant and retained session before
    /// returning, so it stops replicating at once.
    pub async fn set_replica(
        &self,
        peer: String,
        replicate: bool,
    ) -> Result<Vec<noli_ui_api::gateway::FleetReplicaView>> {
        let status = self.mesh_status().await?;
        if status
            .servers
            .iter()
            .any(|server| server.instance_id == peer)
        {
            // Outgoing pairing is its own eligibility; an incoming decision
            // would neither grant nor stop anything.
            return Err(Failure::input(
                "gateway.replica_outgoing",
                "This device also controls that machine, so they sync as long as that pairing exists. Forget it under Servers this device controls to stop.",
            ));
        }
        let generation = if replicate {
            let controller = status.controllers.iter().find(|controller| controller.controller_id == peer).ok_or_else(|| {
                Failure::input("gateway.replica_unpaired", "Only a device currently paired to control this one can be allowed to sync the fleet.")
            })?;
            Some(controller.generation.clone())
        } else {
            None
        };
        self.settings
            .gateway_replica_decide(&peer, generation)
            .await
            .map_err(|message| Failure::input("gateway.replica_unpaired", message))?;
        self.reconcile_pairs().await?;
        self.refresh_revision().await?;
        self.changed.notify_one();
        self.replicas().await
    }

    pub async fn exchange(
        &self,
        peer: String,
        payload: GatewaySyncPayload,
    ) -> Result<GatewaySyncPayload> {
        let bound = if payload.0.get("gateway_usage_checkpoints").is_some() {
            2 * compaction::MAX_CHECKPOINT_BYTES
        } else {
            MAX_ENVELOPE_BYTES
        };
        if noli_gateway::replica::ops::encoded_len(&payload.0).map_err(failure)? > bound {
            return Err(failure(ReplicaError::TooLarge));
        }
        // Replica eligibility gates every payload kind before any of them is
        // decoded or changes state. Being paired is not enough (noli#205).
        let peers = if self.runtime.upgrade().is_some() {
            let peers = self.reconcile_pairs().await?;
            if !peers.admits(&peer) {
                return Err(self.controller_refused(&peers.status, &peer));
            }
            self.refusals.lock().controllers.remove(&peer);
            Some(peers)
        } else {
            None
        };
        if payload.0.get("native_watch").is_some() {
            let request: NativeWatchRequest =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if request.native_watch != 1 {
                return Err(failure(ReplicaError::Invalid));
            }
            let icons_after = request.icons.map(|icons| icons.revision);
            return self
                .watch_peer_inner(peer, request.watch, Some(request.native_after), icons_after)
                .await;
        }
        if payload.0.get("gateway_watch").is_some() {
            #[cfg(any(test, feature = "snapshot-profile"))]
            if self
                .watch_disabled
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(failure(ReplicaError::Invalid));
            }
            let request: WatchRequest =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            return self.watch_peer(peer, request).await;
        }
        if payload.0.get("paired_credentials").is_some() {
            let value: PairBootstrap =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            let peers = match peers {
                Some(peers) => peers,
                None => self.reconcile_pairs().await?,
            };
            self.admit_bootstrap(&peer, value, peers).await?;
            return Ok(GatewaySyncPayload(
                serde_json::to_value(self.bootstrap().await?)
                    .map_err(|_| failure(ReplicaError::Invalid))?,
            ));
        }
        if payload.0.get("gateway_compaction_capabilities").is_some() {
            #[cfg(any(test, feature = "snapshot-profile"))]
            if self
                .watch_disabled
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(failure(ReplicaError::Invalid));
            }
            let request: CompactionCapabilities =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if request.gateway_compaction_capabilities != 1 {
                return Err(failure(ReplicaError::Invalid));
            }
            self.transaction(move |db, membership, _| {
                compaction::set_capability(db, membership, &peer, true)
            })
            .await?;
            return sync_payload(&request);
        }
        if payload.0.get("gateway_usage_checkpoints").is_some() {
            let request: CheckpointExchange =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if request.gateway_usage_checkpoints != exchange::PROTOCOL {
                return Err(failure(ReplicaError::Invalid));
            }
            self.prepare_membership().await?;
            let (unchanged, request, peer) = self
                .read_membership(move |db, membership| {
                    membership.peer(&peer)?;
                    if !compaction::capable(db, &peer)? {
                        return Err(ReplicaError::Invalid);
                    }
                    let reply = if !domains::has_grant(db, &peer, Domain::Usage)? {
                        Some(CheckpointExchange {
                            gateway_usage_checkpoints: request.gateway_usage_checkpoints,
                            frontier: BTreeMap::new(),
                            stored: BTreeMap::new(),
                            checkpoints: Vec::new(),
                        })
                    } else if request.checkpoints.is_empty()
                        && !compaction::acknowledgement_needed(
                            db,
                            membership,
                            &peer,
                            &request.stored,
                        )?
                    {
                        Some(CheckpointExchange {
                            gateway_usage_checkpoints: exchange::PROTOCOL,
                            frontier: journal::frontier(db, Domain::Usage)?,
                            stored: compaction::checkpoint_frontier(db, membership)?,
                            checkpoints: compaction::outgoing(
                                db,
                                membership,
                                &peer,
                                &request.frontier,
                                &request.stored,
                            )?,
                        })
                    } else {
                        None
                    };
                    Ok((reply, request, peer))
                })
                .await?;
            if let Some(reply) = unchanged {
                return sync_payload(&reply);
            }
            let reply = self
                .transaction(move |db, membership, _| {
                    if !compaction::capable(db, &peer)? {
                        return Err(ReplicaError::Invalid);
                    }
                    if !domains::has_grant(db, &peer, Domain::Usage)? {
                        return Ok(CheckpointExchange {
                            gateway_usage_checkpoints: request.gateway_usage_checkpoints,
                            frontier: BTreeMap::new(),
                            stored: BTreeMap::new(),
                            checkpoints: Vec::new(),
                        });
                    }
                    compaction::receive(
                        db,
                        membership,
                        &peer,
                        &request.checkpoints,
                        crate::reactor::now_ms(),
                    )?;
                    compaction::acknowledge(db, membership, &peer, &request.stored)?;
                    let checkpoints = compaction::outgoing(
                        db,
                        membership,
                        &peer,
                        &request.frontier,
                        &request.stored,
                    )?;
                    Ok(CheckpointExchange {
                        gateway_usage_checkpoints: exchange::PROTOCOL,
                        frontier: journal::frontier(db, Domain::Usage)?,
                        stored: compaction::checkpoint_frontier(db, membership)?,
                        checkpoints,
                    })
                })
                .await?;
            self.refresh_revision().await?;
            return sync_payload(&reply);
        }
        if payload.0.get("gateway_policy_capabilities").is_some() {
            #[cfg(test)]
            if self
                .policy_capabilities_disabled
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(failure(ReplicaError::Invalid));
            }
            let request: PolicyCapabilities =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if request.gateway_policy_capabilities != 1 {
                return Err(failure(ReplicaError::Invalid));
            }
            // Asking proves the asker accepts gated policy fields too.
            self.policy_capable.lock().insert(peer, true);
            return sync_payload(&request);
        }
        if payload.0.get("forge_renewal_capabilities").is_some()
            || payload.0.get("forge_renewal").is_some()
        {
            #[cfg(test)]
            if self
                .forge_renewal_disabled
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(failure(ReplicaError::Invalid));
            }
            if payload.0.get("forge_renewal_capabilities").is_some() {
                let request: ForgeRenewalCapabilities = serde_json::from_value(payload.0)
                    .map_err(|_| failure(ReplicaError::Invalid))?;
                if request.forge_renewal_capabilities != 1 {
                    return Err(failure(ReplicaError::Invalid));
                }
                return sync_payload(&request);
            }
            let request: ForgeRenewalRequest =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if request.forge_renewal != 1 {
                return Err(failure(ReplicaError::Invalid));
            }
            // The signed membership names the asking machine; its payload cannot.
            let requester = authority(&self.settings.gateway_membership())?
                .peer(&peer)
                .map_err(failure)?
                .author
                .clone();
            let secrets = self.secrets.get().cloned().ok_or_else(unavailable_sync)?;
            let decision = secrets
                .renewal_request(&requester, &request.account_id, request.epoch)
                .await?;
            return sync_payload(&ForgeRenewalReply {
                forge_renewal: 1,
                decision,
            });
        }
        if payload.0.get("machine_icon_preferences").is_some() {
            #[cfg(test)]
            if self
                .machine_icons_disabled
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(failure(ReplicaError::Invalid));
            }
            let request: MachineIconCapabilities =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if request.machine_icon_preferences != 1 {
                return Err(failure(ReplicaError::Invalid));
            }
            return sync_payload(&request);
        }
        if payload.0.get("machine_icon_fleet").is_some() {
            #[cfg(test)]
            if self
                .machine_icon_fleet_disabled
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(failure(ReplicaError::Invalid));
            }
            let request: MachineIconFleetCapabilities =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if request.machine_icon_fleet != 1 {
                return Err(failure(ReplicaError::Invalid));
            }
            return sync_payload(&request);
        }
        if payload.0.get("machine_icon_fleet_exchange").is_some() {
            let request: MachineIconFleetExchange =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if request.machine_icon_fleet_exchange != 1 {
                return Err(failure(ReplicaError::Invalid));
            }
            // Replica eligibility was checked above; the journal rechecks its own grant.
            // Boxed so this rare branch does not grow every exchange future.
            let envelope = Box::pin(async {
                self.settings
                    .machine_icons_merge(&peer, request.envelope)
                    .await?;
                self.settings.machine_icons_encode_for(&peer).await
            })
            .await
            .map_err(|message| Failure::input("gateway.machine_icons", message))?;
            return sync_payload(&MachineIconFleetExchange {
                machine_icon_fleet_exchange: 1,
                envelope,
            });
        }
        if payload.0.get("native_watch_capabilities").is_some() {
            #[cfg(any(test, feature = "snapshot-profile"))]
            if self
                .watch_disabled
                .load(std::sync::atomic::Ordering::Acquire)
                || self
                    .native_watch_disabled
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(failure(ReplicaError::Invalid));
            }
            let request: NativeWatchCapabilities =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if request.native_watch_capabilities != 1 || request.omp_sync_exchange != 1 {
                return Err(failure(ReplicaError::Invalid));
            }
            // Pairing admits capability discovery, not native settings access.
            // Each revision read and OmpSyncExchange checks the native grant.
            return sync_payload(&request);
        }
        if payload.0.get("credential_refresh").is_some() {
            return self.credential_refresh_handle(peer, payload).await;
        }
        if payload.0.get("account_telemetry").is_some() {
            let account = payload
                .0
                .get("account_id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                .ok_or_else(|| failure(ReplicaError::Invalid))?;
            let account = noli_gateway::ids::AccountId::new(account);
            if super::telemetry::shared_payload(&payload) {
                return Box::pin(self.telemetry_shared(account, peer, payload)).await;
            }
            if super::telemetry::read_only_inspection(&payload) {
                return self
                    .telemetry_inspection(account, Some(peer), payload, None)
                    .await;
            }
            let applied = account.clone();
            let response = self
                .telemetry_with(account, move |service, db, context, record, eligible| {
                    let author = Self::telemetry_peer_author(context, &peer)?;
                    service.handle(
                        db,
                        context,
                        record,
                        author,
                        payload,
                        crate::reactor::now_ms(),
                        eligible,
                    )
                })
                .await?;
            if let Some(service) = self.telemetry.get().and_then(Weak::upgrade) {
                service.received(applied, &response).await?;
            }
            return Ok(response);
        }
        // Bound the opaque envelope before deserializing operation vectors.
        if noli_gateway::replica::ops::encoded_len(&payload.0).map_err(failure)?
            > MAX_ENVELOPE_BYTES
        {
            return Err(failure(ReplicaError::TooLarge));
        }
        let envelope: Envelope =
            serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
        let known = envelope.frontier.clone();
        let accepted = envelope.authors.clone();
        self.receive(peer.clone(), envelope).await?;
        let response = self
            .read_membership(move |db, membership| {
                exchange::page(db, membership, &peer, &known, &accepted)
            })
            .await?;
        Ok(GatewaySyncPayload(
            serde_json::to_value(response).map_err(|_| failure(ReplicaError::Invalid))?,
        ))
    }

    /// Runs immediately after the existing hourly raw-history retention pass.
    pub(crate) async fn compact_usage(&self) -> Result<()> {
        if self.settings.gateway_group().await.is_none() {
            return Ok(());
        }
        let changed = self
            .transaction(|db, membership, signer| {
                let now = crate::reactor::now_ms();
                let emitted = compaction::emit(db, membership, signer, now)?.is_some();
                let deleted = compaction::prune(db, membership, now)?;
                Ok(emitted || deleted != 0)
            })
            .await?;
        if changed {
            self.refresh_revision().await?;
        }
        Ok(())
    }

    async fn checkpoint_exchange(
        &self,
        connection: &noli_client::ServerConnection,
        peer: &str,
    ) -> Result<()> {
        loop {
            let target = peer.to_owned();
            let request = self.read_membership(move |db,membership| {
                let stored = {
                    let mut stmt = db.prepare("SELECT author,through_seq FROM replica_checkpoint_frontier WHERE peer=?1")?;
                    stmt.query_map([&target],|r|Ok((r.get(0)?,r.get::<_,i64>(1)? as u64)))?.collect::<std::result::Result<BTreeMap<_,_>,_>>()?
                };
                let known = journal::peer_frontier(db,&target)?.remove(&Domain::Usage).unwrap_or_default();
                let shared = domains::has_grant(db,&target,Domain::Usage)?;
                Ok(CheckpointExchange {gateway_usage_checkpoints:exchange::PROTOCOL,
                    frontier:if shared {journal::frontier(db,Domain::Usage)?}else{BTreeMap::new()},
                    stored:if shared {compaction::checkpoint_frontier(db,membership)?}else{BTreeMap::new()},
                    checkpoints:compaction::outgoing(db,membership,&target,&known,&stored)?})
            }).await?;
            let response = sync_call(connection, sync_payload(&request)?).await?;
            let reply: CheckpointExchange =
                serde_json::from_value(response.0).map_err(|_| failure(ReplicaError::Invalid))?;
            if reply.gateway_usage_checkpoints != exchange::PROTOCOL {
                return Err(failure(ReplicaError::Invalid));
            }
            let received = !reply.checkpoints.is_empty();
            let target = peer.to_owned();
            let (needed, target, reply) = self
                .read_membership(move |db, membership| {
                    membership.peer(&target)?;
                    let needed = domains::has_grant(db, &target, Domain::Usage)?
                        && (!reply.checkpoints.is_empty()
                            || compaction::acknowledgement_needed(
                                db,
                                membership,
                                &target,
                                &reply.stored,
                            )?);
                    Ok((needed, target, reply))
                })
                .await?;
            if !needed {
                return Ok(());
            }
            self.transaction(move |db, membership, _| {
                if domains::has_grant(db, &target, Domain::Usage)? {
                    compaction::receive(
                        db,
                        membership,
                        &target,
                        &reply.checkpoints,
                        crate::reactor::now_ms(),
                    )?;
                    compaction::acknowledge(db, membership, &target, &reply.stored)?;
                }
                Ok(())
            })
            .await?;
            self.refresh_revision().await?;
            if !received {
                return Ok(());
            }
        }
    }

    async fn publish_usage(&self) -> Result<()> {
        let stamp = self.input_stamp([
            self.store
                .replica_inputs()
                .map_err(|_| unavailable_sync())?
                .outbox,
            0,
            0,
            0,
            0,
        ]);
        if self.usage_inputs.lock().as_ref() == Some(&stamp) {
            return Ok(());
        }
        // Before pairing, keep history in the durable outbox rather than signing
        // it into the policy editor's temporary solo group.
        if self.settings.gateway_group().await.is_none() {
            return Ok(());
        }
        let (published, outbox) = self
            .transaction(|db, membership, signer| {
                let published = noli_gateway::replica::usage::publish_pending(
                    db,
                    membership,
                    signer,
                    crate::reactor::now_ms(),
                )?;
                let outbox = db.query_row(
                    "SELECT outbox FROM replica_input_revision WHERE singleton=1",
                    [],
                    |row| row.get(0),
                )?;
                Ok((published, outbox))
            })
            .await?;
        if published < exchange::MAX_PAGE_OPS {
            let mut drained = stamp;
            drained.revisions[0] = outbox;
            *self.usage_inputs.lock() = Some(drained);
        }
        if published == exchange::MAX_PAGE_OPS {
            self.changed.notify_one();
        }
        Ok(())
    }

    pub(super) async fn apply_pending(&self) -> Result<()> {
        self.apply_operations().await?;
        let Some(owner) = self.runtime.upgrade() else {
            return Ok(());
        };
        let accounts = self.store.account_revision();
        if self.published_accounts.lock().as_ref() != Some(&accounts) {
            owner.gateway.auth()?.publish_accounts().await?;
            #[cfg(test)]
            self.publications[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            *self.published_accounts.lock() = Some(accounts);
        }
        let policy = self.input_stamp([
            self.store.policy_revision(),
            accounts,
            self.store.catalog_generation(),
            *self.settings.replication_revision().borrow(),
            0,
        ]);
        if self.published_policy.lock().as_ref() != Some(&policy) {
            super::rpc_policy::refresh(&owner.gateway).await?;
            #[cfg(test)]
            self.publications[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            *self.published_policy.lock() = Some(policy);
        }
        Ok(())
    }

    async fn apply_operations(&self) -> Result<()> {
        let inputs = self
            .store
            .replica_inputs()
            .map_err(|_| unavailable_sync())?;
        let stamp = self.input_stamp([
            inputs.journal,
            inputs.grants,
            inputs.secrets,
            self.store.account_revision(),
            0,
        ]);
        if self.applied_inputs.lock().as_ref() == Some(&stamp) {
            return Ok(());
        }
        let projects = self.projects.get().cloned();
        let more = self
            .transaction(move |db, membership, _| {
                let mut ids =
                    journal::ready(db, membership, Domain::Policy, exchange::MAX_PAGE_OPS)?;
                ids.extend(journal::ready(
                    db,
                    membership,
                    Domain::Usage,
                    exchange::MAX_PAGE_OPS,
                )?);
                let catalog = journal::ready(
                    db,
                    membership,
                    Domain::UsageProjects,
                    exchange::MAX_PAGE_OPS,
                )?;
                let applied_catalog = !catalog.is_empty();
                ids.extend(catalog);
                let applied = journal::apply_batch(db, membership, &ids, |tx, op| {
                    if op.domain == Domain::Policy {
                        noli_gateway::policy::replicate::validate_operation(op)?;
                        journal::project_builtin(tx, op)?;
                        noli_gateway::policy::settings::materialize(
                            tx,
                            &membership.local_author,
                            true,
                        )
                        .map_err(|_| ReplicaError::Invalid)?;
                        Ok(())
                    } else {
                        journal::project_builtin(tx, op)
                    }
                });
                // apply_batch commits earlier operations before returning an
                // error. Those catalog rows must still wake usage readers.
                if applied_catalog && let Some(projects) = &projects {
                    projects.metadata_changed();
                }
                applied?;
                let mut more = false;
                for domain in [Domain::Policy, Domain::Usage, Domain::UsageProjects] {
                    more |= !journal::ready(db, membership, domain, 1)?.is_empty();
                }
                noli_gateway::policy::settings::materialize(db, &membership.local_author, false)
                    .map_err(|_| ReplicaError::Invalid)?;
                Ok(more)
            })
            .await?;
        if more {
            self.changed.notify_one();
        }
        let inputs = self
            .store
            .replica_inputs()
            .map_err(|_| unavailable_sync())?;
        let secrets_stamp = self.input_stamp([
            inputs.secrets,
            inputs.grants,
            self.store.account_revision(),
            0,
            0,
        ]);
        if self.secret_tick_inputs.lock().as_ref() != Some(&secrets_stamp) {
            if let Some(secrets) = self.secrets.get() {
                secrets.tick().await?;
            }
            *self.secret_tick_inputs.lock() = Some(secrets_stamp);
        }
        if !more {
            *self.applied_inputs.lock() = Some(stamp);
        }
        Ok(())
    }

    pub(super) async fn handshake(&self, peer: String) -> Result<Envelope> {
        self.prepare_membership().await?;
        self.read_membership(move |db, membership| {
            exchange::page(db, membership, &peer, &BTreeMap::new(), &BTreeMap::new())
        })
        .await
    }

    async fn outgoing(&self, peer: String) -> Result<Envelope> {
        self.prepare_membership().await?;
        self.read_membership(move |db, membership| {
            membership.peer(&peer)?;
            exchange::page(
                db,
                membership,
                &peer,
                &journal::peer_frontier(db, &peer)?,
                &journal::peer_authors(db, &peer)?,
            )
        })
        .await
    }

    async fn receive(&self, peer: String, envelope: Envelope) -> Result<()> {
        self.prepare_membership().await?;
        let target = peer.clone();
        let (needed, envelope) = if envelope.operations.is_empty() {
            self.read_membership(move |db, membership| {
                Ok((
                    journal::receive_needed(db, membership, &target, &envelope)?,
                    envelope,
                ))
            })
            .await?
        } else {
            (true, envelope)
        };
        if needed {
            let inserted = self
                .transaction(move |db, membership, _| {
                    journal::receive(db, membership, &peer, &envelope, crate::reactor::now_ms())
                })
                .await?;
            if inserted != 0 {
                self.changed.notify_one();
            }
        }
        self.refresh_revision().await?;
        self.observe_leases().await?;
        Ok(())
    }

    /// Receipts and local usage timestamps are not replication revisions.
    /// Durable journal heads, authorization and signed telemetry results are.
    async fn refresh_revision(&self) -> Result<()> {
        let inputs = self
            .store
            .replica_inputs()
            .map_err(|_| unavailable_sync())?;
        let stamp = self.input_stamp([
            inputs.journal,
            inputs.grants,
            inputs.secrets,
            inputs.telemetry,
            self.store.account_revision(),
        ]);
        if self.revision_inputs.lock().as_ref() == Some(&stamp) {
            return Ok(());
        }
        let membership_changed = self
            .revision_inputs
            .lock()
            .as_ref()
            .is_none_or(|prior| !Arc::ptr_eq(&prior.membership, &stamp.membership));
        let targets: Vec<_> = {
            let mut peers = self.peer_updates.lock();
            if membership_changed {
                peers.retain(|peer, _| stamp.membership.check_peer(peer).is_ok());
            }
            peers
                .iter()
                .map(|(key, update)| (key.clone(), update.offers.clone()))
                .collect()
        };
        if membership_changed {
            self.telemetry_revisions
                .lock()
                .retain(|peer, _| stamp.membership.check_peer(peer).is_ok());
        }
        if targets.is_empty() {
            *self.revision_inputs.lock() = Some(stamp);
            return Ok(());
        }
        let grants_stamp = InputStamp {
            membership: stamp.membership.clone(),
            revisions: [inputs.grants, 0, 0, 0, 0],
        };
        let (group, heads, checkpoints) = self
            .read_membership(|db, membership| {
                Ok((
                    membership.group.clone(),
                    journal::frontiers(db)?,
                    compaction::checkpoint_frontier(db, membership)?,
                ))
            })
            .await?;
        #[cfg(test)]
        {
            let pause = self.revision_read_pause.lock().take();
            if let Some((entered, resume)) = pause {
                let _ = entered.send(());
                let _ = resume.await;
            }
        }
        let mut revisions = Vec::with_capacity(targets.len());
        for (peer, cached) in targets {
            let offers = if let Some((prior, offers)) = cached
                && prior == grants_stamp
            {
                offers
            } else {
                let target = peer.clone();
                self.read_membership(move |db, membership| {
                    if membership.peer(&target).is_err() {
                        return Ok(BTreeMap::new());
                    }
                    exchange::author_offers(db, membership, &target)
                })
                .await?
            };
            let frontier: BTreeMap<_, _> = heads
                .iter()
                .filter(|(domain, _)| offers.contains_key(domain))
                .collect();
            let checkpoint = offers.contains_key(&Domain::Usage).then_some(&checkpoints);
            let telemetry = if stamp.membership.check_peer(&peer).is_ok() {
                self.telemetry_revision(&peer).await?
            } else {
                String::new()
            };
            let signature = content_revision(&(&group, frontier, &offers, checkpoint, telemetry))?;
            revisions.push((peer, signature, offers));
        }
        // Publish what was read, even when unrelated inputs advanced meanwhile.
        // Retain the pre-read stamp so the next pass also sees the newer inputs.
        let changed = self.store.replica_inputs().map_or(true, |current| {
            stamp
                != self.input_stamp([
                    current.journal,
                    current.grants,
                    current.secrets,
                    current.telemetry,
                    self.store.account_revision(),
                ])
        });
        let mut peers = self.peer_updates.lock();
        for (key, signature, offers) in revisions {
            if let Some(update) = peers.get_mut(&key) {
                update.offers = Some((grants_stamp.clone(), offers));
                if update.signature.as_ref() != Some(&signature) {
                    update.signature = Some(signature);
                    update
                        .sender
                        .send_modify(|revision| *revision = revision.wrapping_add(1));
                }
            }
        }
        *self.revision_inputs.lock() = Some(stamp);
        if changed {
            self.changed.notify_one();
        }
        Ok(())
    }

    async fn watch_peer(&self, peer: String, request: WatchRequest) -> Result<GatewaySyncPayload> {
        self.watch_peer_inner(peer, request, None, None).await
    }

    async fn native_revision(
        &self,
        peer: &str,
        revision: &tokio::sync::watch::Receiver<u64>,
    ) -> Option<u64> {
        let settings = self.settings.state.lock().await;
        settings
            .sync
            .check_peer(peer)
            .ok()
            .map(|_| *revision.borrow())
    }

    /// Pairing, not the settings-sync grant, admits the fleet-icon journal.
    async fn icon_revision(&self, peer: &str) -> Option<u64> {
        let settings = self.settings.state.lock().await;
        settings
            .machine_icon_journal()
            .filter(|journal| journal.check_peer(peer).is_ok())
            .map(|journal| journal.replication_revision)
    }

    async fn watch_peer_inner(
        &self,
        peer: String,
        request: WatchRequest,
        native_after: Option<Option<u64>>,
        icons_after: Option<Option<u64>>,
    ) -> Result<GatewaySyncPayload> {
        if request.gateway_watch != 1 {
            return Err(failure(ReplicaError::Invalid));
        }
        // Validate/receive before allocating a granted-domain-scoped watch.
        // Subscribe before the first outgoing read so changes cannot be lost.
        self.receive(peer.clone(), request.envelope).await?;
        let mut updates = self.subscribe_peer(&peer);
        let mut native_updates = self.settings.replication_revision();
        self.refresh_revision().await?;
        let mut admitted = true; // `exchange` already read current Mesh status.
        loop {
            if !admitted
                && self.runtime.upgrade().is_some()
                && !self.reconcile_pairs().await?.admits(&peer)
            {
                return Err(failure(ReplicaError::Unauthorized));
            }
            admitted = false;
            let envelope = self.outgoing(peer.clone()).await?;
            let telemetry_revision = self.telemetry_revision(&peer).await?;
            let inputs_revision = self
                .peer_updates
                .lock()
                .get(&peer)
                .and_then(|update| update.signature.clone());
            let revision = content_revision(&(
                &envelope.group,
                &envelope.frontier,
                &envelope.authors,
                &telemetry_revision,
                inputs_revision,
            ))?;
            let native_revision = if native_after.is_some() {
                self.native_revision(&peer, &native_updates).await
            } else {
                None
            };
            let icon_revision = if icons_after.is_some() {
                self.icon_revision(&peer).await
            } else {
                None
            };
            if request.after.as_ref() != Some(&revision)
                || !envelope.operations.is_empty()
                || envelope.more
                || native_after.is_some_and(|after| after != native_revision)
                || icons_after.is_some_and(|after| after != icon_revision)
            {
                let watch = WatchReply {
                    gateway_watch: 1,
                    revision,
                    envelope,
                    telemetry_revision,
                };
                return if native_after.is_some() {
                    sync_payload(&NativeWatchReply {
                        native_watch: 1,
                        watch,
                        native_revision,
                        icons: icons_after.map(|_| IconWatch {
                            revision: icon_revision,
                        }),
                    })
                } else {
                    sync_payload(&watch)
                };
            }
            #[cfg(any(test, feature = "snapshot-profile"))]
            let _parked = self.watch_parks.enter();
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err(unavailable_sync()),
                changed = updates.changed() => if changed.is_err() { return Err(unavailable_sync()); },
                // Icon journal changes publish through the same store revision.
                changed = native_updates.changed(), if native_after.is_some() => if changed.is_err() { return Err(unavailable_sync()); },
            }
        }
    }
}

impl GatewayService {
    pub fn replica(&self) -> Result<&Arc<ReplicaService>> {
        self.replica
            .get()
            .ok_or_else(|| Failure::unavailable("gateway.unavailable"))
    }

    pub(crate) fn start_replica(&self, runtime: Weak<Runtime>) {
        self.start_replica_with(runtime, Duration::from_secs(10));
    }

    #[cfg(test)]
    pub(super) fn start_replica_with_tick(&self, runtime: Weak<Runtime>, tick: Duration) {
        self.start_replica_with(runtime, tick);
    }

    fn start_replica_with(&self, runtime: Weak<Runtime>, tick: Duration) {
        let Ok(store) = self.store() else {
            return;
        };
        if self.cancel.is_cancelled() {
            return;
        }
        let Some(owner) = runtime.upgrade() else {
            return;
        };
        let replica = Arc::new(ReplicaService::new(
            store.clone(),
            owner.native_settings.clone(),
            self.cancellation(),
            runtime.clone(),
        ));
        if let (Ok(auth), Ok(vault)) = (self.auth(), self.vault()) {
            let secrets = Arc::new(super::secrets_sync::SecretSync::new(
                Arc::downgrade(&replica),
                auth.accounts.clone(),
                vault.clone(),
            ));
            if secrets.attach_forge(&owner.forge_accounts()).is_err() {
                tracing::error!("Native forge credential synchronization recovery is unavailable");
            }
            auth.accounts.access.set_gate(secrets.clone());
            let _ = replica.secrets.set(secrets);
        }
        drop(owner);
        let _ = replica.projects.set(self.projects.clone());
        if self.replica.set(replica.clone()).is_err() {
            return;
        }
        let auth = self.auth().ok().cloned();
        tokio::spawn(async move {
            let _ = replica.apply_pending().await;
            if let Some(auth) = auth {
                auth.start();
            }
            run(replica, runtime, tick).await;
        });
    }
}

const REPLICATION_CLIENT: &str = "Noli gateway replication";
const TELEMETRY_CLIENT: &str = "Noli account telemetry";
const RECOVERY_CLIENT: &str = "Noli credential recovery";
// Legacy codecs cannot advertise remote revisions. Retain a slow discovery
// backstop while local changes continue to send immediately.
pub(super) const LEGACY_DELTA_INTERVAL: Duration = Duration::from_secs(300);
/// One bounded page per domain plus envelope framing.
const MAX_ENVELOPE_BYTES: usize = (Domain::ALL.len() + 1) * exchange::MAX_PAGE_BYTES;

pub(crate) fn internal_peer_client(name: &str) -> bool {
    [REPLICATION_CLIENT, TELEMETRY_CLIENT, RECOVERY_CLIENT].contains(&name)
}

pub(super) async fn run(replica: Arc<ReplicaService>, runtime: Weak<Runtime>, tick: Duration) {
    // Only time-based lease/pair maintenance runs on the timer.
    let mut interval = tokio::time::interval(tick);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut peers = BTreeMap::<String, (CancellationToken, tokio::task::JoinHandle<()>)>::new();
    let mut native = replica.settings.replication_revision();
    let mut catalog = replica.store.subscribe_catalog_generation();
    let mut initial = true;
    loop {
        let changed = tokio::select! {
            biased;
            _ = replica.cancel.cancelled() => break,
            _ = replica.changed.notified() => true,
            _ = replica.store.usage_changed().notified() => true,
            changed = native.changed() => { if changed.is_err() { break; } true },
            changed = catalog.changed() => { if changed.is_err() { break; } true },
            _ = interval.tick() => std::mem::take(&mut initial),
        };
        if changed {
            #[cfg(test)]
            replica
                .maintenance_events
                .send_modify(|events| events.0 += 1);
            // A single bounded window batches terminal-attempt bursts; no
            // deadline exists while idle, and shutdown never waits for it.
            tokio::select! {
                _ = replica.cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(100)) => {},
            }
            native.borrow_and_update();
            catalog.borrow_and_update();
            // Each Notify stores at most one pending permit. Consume the burst
            // already covered by this pass, not changes arriving during work.
            let _ = futures::FutureExt::now_or_never(replica.changed.notified());
            let _ = futures::FutureExt::now_or_never(replica.store.usage_changed().notified());
        }
        let Some(owner) = runtime.upgrade() else {
            break;
        };
        let mesh = owner.native_mesh.lock().clone();
        let local = owner.identity().server_id.clone();
        drop(owner);
        let status = if mesh.is_some() {
            replica
                .reconcile_pairs()
                .await
                .ok()
                .map(|peers| peers.status)
        } else {
            None
        };
        if mesh.is_some() && status.is_none() {
            continue;
        }
        replica.maintain(changed).await;
        #[cfg(test)]
        if changed {
            replica
                .maintenance_events
                .send_modify(|events| events.1 += 1);
        }
        let Some(status) = status else {
            continue;
        };
        // Refusals of controllers no longer paired here are forgotten (noli#142).
        replica.refusals.lock().controllers.retain(|id, _| {
            status
                .controllers
                .iter()
                .any(|controller| &controller.controller_id == id)
        });
        let Some(mesh) = mesh else {
            continue;
        };
        let removed: Vec<_> = peers
            .keys()
            .filter(|id| !status.servers.iter().any(|peer| &peer.instance_id == *id))
            .cloned()
            .collect();
        for id in removed {
            if let Some((cancel, worker)) = peers.remove(&id) {
                cancel.cancel();
                let _ = worker.await;
            }
            replica.refusals.lock().hosts.remove(&id);
        }
        for peer in status.servers {
            if peers.contains_key(&peer.instance_id) {
                continue;
            }
            let cancel = replica.cancel.child_token();
            let worker = tokio::spawn(run_peer(
                replica.clone(),
                mesh.clone(),
                peer.clone(),
                local.clone(),
                cancel.clone(),
            ));
            peers.insert(peer.instance_id, (cancel, worker));
        }
    }
    for (_, (cancel, worker)) in peers {
        cancel.cancel();
        let _ = worker.await;
    }
}

async fn sync_call(
    connection: &noli_client::ServerConnection,
    payload: GatewaySyncPayload,
) -> Result<GatewaySyncPayload> {
    match tokio::time::timeout(
        Duration::from_secs(45),
        connection.call(UiCommand::GatewaySync { payload }, None),
    )
    .await
    {
        Ok(Ok(UiCommandResult::GatewaySync(payload))) => Ok(payload),
        Ok(Err(error)) if error.code == "gateway.sync_invalid" => {
            Err(failure(ReplicaError::Invalid))
        }
        // The peer has not allowed this device to sync (noli#142).
        Ok(Err(error)) if error.code == "gateway.sync_not_allowed" => Err(not_allowed()),
        _ => Err(unavailable_sync()),
    }
}

async fn watch_call(
    connection: &noli_client::ServerConnection,
    payload: GatewaySyncPayload,
) -> Result<GatewaySyncPayload> {
    match connection
        .call(UiCommand::GatewaySync { payload }, None)
        .await
    {
        Ok(UiCommandResult::GatewaySync(payload)) => Ok(payload),
        Err(error) if error.code == "gateway.sync_invalid" => Err(failure(ReplicaError::Invalid)),
        _ => Err(unavailable_sync()),
    }
}

fn sync_payload(value: &impl serde::Serialize) -> Result<GatewaySyncPayload> {
    serde_json::to_value(value)
        .map(GatewaySyncPayload)
        .map_err(|_| failure(ReplicaError::Invalid))
}

async fn negotiate_compaction(connection: &noli_client::ServerConnection) -> Result<bool> {
    let request = CompactionCapabilities {
        gateway_compaction_capabilities: 1,
    };
    match tokio::time::timeout(
        Duration::from_secs(45),
        connection.call(
            UiCommand::GatewaySync {
                payload: sync_payload(&request)?,
            },
            None,
        ),
    )
    .await
    {
        Ok(Ok(UiCommandResult::GatewaySync(payload))) => {
            let reply: CompactionCapabilities =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            Ok(reply.gateway_compaction_capabilities == 1)
        }
        Ok(Err(error))
            if error.code == "gateway.sync_invalid"
                && matches!(
                    connection.state(),
                    noli_client::ConnectionState::Connected { .. }
                ) =>
        {
            Ok(false)
        }
        _ => Err(unavailable_sync()),
    }
}

async fn negotiate_native_watch(connection: &noli_client::ServerConnection) -> Result<bool> {
    let request = NativeWatchCapabilities {
        native_watch_capabilities: 1,
        omp_sync_exchange: 1,
    };
    match tokio::time::timeout(
        Duration::from_secs(45),
        connection.call(
            UiCommand::GatewaySync {
                payload: sync_payload(&request)?,
            },
            None,
        ),
    )
    .await
    {
        Ok(Ok(UiCommandResult::GatewaySync(payload))) => {
            let reply: NativeWatchCapabilities =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            Ok(reply.native_watch_capabilities == 1 && reply.omp_sync_exchange == 1)
        }
        Ok(Err(error))
            if error.code == "gateway.sync_invalid"
                && matches!(
                    connection.state(),
                    noli_client::ConnectionState::Connected { .. }
                ) =>
        {
            Ok(false)
        }
        _ => Err(unavailable_sync()),
    }
}

async fn negotiate_machine_icons(connection: &noli_client::ServerConnection) -> Result<bool> {
    let request = MachineIconCapabilities {
        machine_icon_preferences: 1,
    };
    match tokio::time::timeout(
        Duration::from_secs(45),
        connection.call(
            UiCommand::GatewaySync {
                payload: sync_payload(&request)?,
            },
            None,
        ),
    )
    .await
    {
        Ok(Ok(UiCommandResult::GatewaySync(payload))) => {
            let reply: MachineIconCapabilities =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            Ok(reply.machine_icon_preferences == 1)
        }
        Ok(Err(error))
            if error.code == "gateway.sync_invalid"
                && matches!(
                    connection.state(),
                    noli_client::ConnectionState::Connected { .. }
                ) =>
        {
            Ok(false)
        }
        _ => Err(unavailable_sync()),
    }
}

async fn negotiate_machine_icon_fleet(connection: &noli_client::ServerConnection) -> Result<bool> {
    let request = MachineIconFleetCapabilities {
        machine_icon_fleet: 1,
    };
    match tokio::time::timeout(
        Duration::from_secs(45),
        connection.call(
            UiCommand::GatewaySync {
                payload: sync_payload(&request)?,
            },
            None,
        ),
    )
    .await
    {
        Ok(Ok(UiCommandResult::GatewaySync(payload))) => {
            let reply: MachineIconFleetCapabilities =
                serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
            Ok(reply.machine_icon_fleet == 1)
        }
        Ok(Err(error))
            if error.code == "gateway.sync_invalid"
                && matches!(
                    connection.state(),
                    noli_client::ConnectionState::Connected { .. }
                ) =>
        {
            Ok(false)
        }
        _ => Err(unavailable_sync()),
    }
}

/// `icons` is `Some(last seen)` only after the peer answered the fleet-icon probe.
fn watch_payload(
    watch: WatchRequest,
    native: bool,
    native_after: Option<u64>,
    icons: Option<Option<u64>>,
) -> Result<GatewaySyncPayload> {
    if native {
        sync_payload(&NativeWatchRequest {
            native_watch: 1,
            watch,
            native_after,
            icons: icons.map(|revision| IconWatch { revision }),
        })
    } else {
        sync_payload(&watch)
    }
}

fn watch_reply(
    payload: GatewaySyncPayload,
    native: bool,
) -> Result<(WatchReply, Option<u64>, Option<u64>)> {
    if native {
        let reply: NativeWatchReply =
            serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
        if reply.native_watch != 1 {
            return Err(failure(ReplicaError::Invalid));
        }
        Ok((
            reply.watch,
            reply.native_revision,
            reply.icons.and_then(|icons| icons.revision),
        ))
    } else {
        Ok((
            serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?,
            None,
            None,
        ))
    }
}

// Keep bootstrap and the initial watch in separate poll frames: their command
// temporaries must not accumulate in the long-lived session's polling stack.
async fn bootstrap_peer_session(
    replica: &ReplicaService,
    connection: &noli_client::ServerConnection,
    peer: &str,
) -> Result<bool> {
    let bootstrap = match sync_call(connection, sync_payload(&replica.bootstrap().await?)?).await {
        Ok(payload) => payload,
        // The host has not allowed this device (noli#142).
        Err(error @ Failure::Other { code: "gateway.sync_not_allowed", .. }) => {
            replica
                .host_refused(peer, &connection.machine().label)
                .await;
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    replica.refusals.lock().hosts.remove(peer);
    let peers = replica.reconcile_pairs().await?;
    replica
        .admit_bootstrap(
            peer,
            serde_json::from_value(bootstrap.0).map_err(|_| failure(ReplicaError::Invalid))?,
            peers,
        )
        .await?;
    replica.apply_pending().await?;
    replica.refresh_revision().await?;
    replica.peer_telemetry.lock().remove(peer);
    let checkpoints = negotiate_compaction(connection).await?;
    let target = peer.to_owned();
    replica
        .transaction(move |db, membership, _| {
            domains::offer_defaults(db, membership, crate::reactor::now_ms())?;
            compaction::set_capability(db, membership, &target, checkpoints)
        })
        .await?;
    if checkpoints {
        replica.checkpoint_exchange(connection, peer).await?;
    }
    replica.negotiate_policy(connection, peer).await;
    Ok(checkpoints)
}

async fn begin_peer_watch(
    replica: &ReplicaService,
    connection: &noli_client::ServerConnection,
    peer: &str,
    outgoing: Envelope,
    native: bool,
    icon_fleet: bool,
) -> Result<(bool, Option<String>, Option<u64>, Option<u64>)> {
    let probe = tokio::time::timeout(
        Duration::from_secs(45),
        connection.call(
            UiCommand::GatewaySync {
                payload: watch_payload(
                    WatchRequest {
                        gateway_watch: 1,
                        after: None,
                        envelope: outgoing.clone(),
                    },
                    native,
                    None,
                    icon_fleet.then_some(None),
                )?,
            },
            None,
        ),
    )
    .await;
    let mut remote_revision = None;
    let mut remote_native = None;
    let mut remote_icons = None;
    let watching = match probe {
        Ok(Ok(UiCommandResult::GatewaySync(payload))) => {
            let (reply, revision, icons) = watch_reply(payload, native)?;
            remote_native = revision;
            remote_icons = icons;
            remote_revision = Some(reply.revision.clone());
            replica.accept_watch(peer, reply).await?;
            true
        }
        Ok(Err(error))
            if !native
                && error.code == "gateway.sync_invalid"
                && matches!(
                    connection.state(),
                    noli_client::ConnectionState::Connected { .. }
                ) =>
        {
            let response = sync_call(connection, sync_payload(&outgoing)?).await?;
            replica
                .receive(
                    peer.into(),
                    serde_json::from_value(response.0)
                        .map_err(|_| failure(ReplicaError::Invalid))?,
                )
                .await?;
            replica.apply_pending().await?;
            false
        }
        _ => return Err(unavailable_sync()),
    };
    Ok((watching, remote_revision, remote_native, remote_icons))
}

/// A retained session carries a pending watch in one direction and changed
/// pages in the other. Only reconnect repeats bootstrap; normal updates do not.
async fn peer_session(
    replica: &ReplicaService,
    connection: &noli_client::ServerConnection,
    peer: &str,
) -> Result<()> {
    // Subscribe after capability negotiation, before the first page read.
    let mut native_updates = replica.settings.replication_revision();
    let checkpoints = bootstrap_peer_session(replica, connection, peer).await?;
    let mut updates = replica.subscribe_peer(peer);
    let outgoing = replica.handshake(peer.into()).await?;
    let native = negotiate_native_watch(connection).await?;
    // Captured per retained peer connection; reconnects always probe again.
    let machine_icons = native && negotiate_machine_icons(connection).await?;
    // Fleet icons need the native watch to learn of the peer's changes.
    let icon_fleet = native && Box::pin(negotiate_machine_icon_fleet(connection)).await?;
    let caps = NativeCaps {
        native,
        machine_icons,
        icon_fleet,
    };
    // The old watch request remains unchanged when native negotiation fails.
    // Only old Gateway deltas may poll; native state has no timer fallback.
    let (watching, mut remote_revision, mut remote_native, mut remote_icons) =
        begin_peer_watch(replica, connection, peer, outgoing, native, icon_fleet).await?;
    let mut offered_icons = None;
    native_updates.borrow_and_update();
    // Boxed at every call site: inline catchup futures overflow the session's stack frame.
    Box::pin(replica.local_catchup(connection, peer, caps, remote_native, &mut offered_icons))
        .await?;
    let mut sent = None;
    #[cfg(any(test, feature = "snapshot-profile"))]
    let legacy_interval = Duration::from_secs(
        replica
            .legacy_interval_seconds
            .load(std::sync::atomic::Ordering::Relaxed),
    );
    #[cfg(not(any(test, feature = "snapshot-profile")))]
    let legacy_interval = LEGACY_DELTA_INTERVAL;
    let mut legacy_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + legacy_interval,
        legacy_interval,
    );
    legacy_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        updates.borrow_and_update();
        if checkpoints {
            replica.checkpoint_exchange(connection, peer).await?;
        }
        if native_updates
            .has_changed()
            .map_err(|_| unavailable_sync())?
        {
            native_updates.borrow_and_update();
            Box::pin(replica.local_catchup(
                connection,
                peer,
                caps,
                remote_native,
                &mut offered_icons,
            ))
            .await?;
        }
        let outgoing = replica.outgoing(peer.into()).await?;
        let stamp = content_revision(&(&outgoing.group, &outgoing.frontier, &outgoing.authors))?;
        if sent.as_ref() != Some(&stamp) || !outgoing.operations.is_empty() || outgoing.more {
            let response = sync_call(connection, sync_payload(&outgoing)?).await?;
            let incoming: Envelope =
                serde_json::from_value(response.0).map_err(|_| failure(ReplicaError::Invalid))?;
            let more = incoming.more;
            replica.receive(peer.into(), incoming).await?;
            replica.apply_pending().await?;
            sent = if !watching && more { None } else { Some(stamp) };
            tokio::task::yield_now().await;
            continue;
        }
        let pending = outgoing;
        let mut state = connection.watch();
        if !matches!(
            connection.state(),
            noli_client::ConnectionState::Connected { .. }
        ) {
            return Err(unavailable_sync());
        }
        if !watching {
            #[cfg(test)]
            let parked = replica.legacy_parks.enter();
            tokio::select! {
                changed = updates.changed() => {
                    #[cfg(test)]
                    drop(parked);
                    if changed.is_err() { return Err(unavailable_sync()); }
                },
                changed = native_updates.changed() => {
                    #[cfg(test)]
                    drop(parked);
                    if changed.is_err() { return Err(unavailable_sync()); }
                    Box::pin(replica.local_catchup(connection, peer, caps, remote_native, &mut offered_icons)).await?;
                },
                _ = legacy_tick.tick() => {
                    #[cfg(test)]
                    {
                        drop(parked);
                        replica.legacy_polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    let payload = sync_call(connection, sync_payload(&pending)?).await?;
                    let incoming: Envelope = serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
                    let more = incoming.more;
                    replica.receive(peer.into(), incoming).await?;
                    replica.apply_pending().await?;
                    if more { sent = None; }
                },
                _ = state.changed() => return Err(unavailable_sync()),
            }
            continue;
        }
        let request = WatchRequest {
            gateway_watch: 1,
            after: remote_revision.clone(),
            envelope: pending,
        };
        let response = watch_call(
            connection,
            watch_payload(
                request,
                native,
                remote_native,
                icon_fleet.then_some(remote_icons),
            )?,
        );
        tokio::pin!(response);
        loop {
            #[cfg(any(test, feature = "snapshot-profile"))]
            let parked = replica.session_parks.enter();
            tokio::select! {
                result = &mut response => {
                    #[cfg(any(test, feature = "snapshot-profile"))]
                    drop(parked);
                    let (reply, revision, icons) = watch_reply(result?, native)?;
                    if remote_native != revision {
                        remote_native = revision;
                        Box::pin(replica.native_catchup(connection, peer, native, machine_icons, remote_native)).await?;
                    }
                    if remote_icons != icons {
                        remote_icons = icons;
                        Box::pin(replica.machine_icon_catchup(connection, peer, icon_fleet, &mut offered_icons, true)).await?;
                    }
                    remote_revision = Some(reply.revision.clone());
                    replica.accept_watch(peer, reply).await?;
                    break;
                },
                changed = native_updates.changed() => {
                    #[cfg(any(test, feature = "snapshot-profile"))]
                    drop(parked);
                    if changed.is_err() { return Err(unavailable_sync()); }
                    Box::pin(replica.local_catchup(connection, peer, caps, remote_native, &mut offered_icons)).await?;
                },
                changed = updates.changed() => {
                    #[cfg(any(test, feature = "snapshot-profile"))]
                    drop(parked);
                    if changed.is_err() { return Err(unavailable_sync()); }
                    if checkpoints {replica.checkpoint_exchange(connection,peer).await?;}
                    let outgoing = replica.outgoing(peer.into()).await?;
                    let current = content_revision(&(&outgoing.group, &outgoing.frontier, &outgoing.authors))?;
                    if sent.as_ref() != Some(&current) || !outgoing.operations.is_empty() || outgoing.more {
                        let payload = sync_call(connection, sync_payload(&outgoing)?).await?;
                        replica.receive(peer.into(), serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?).await?;
                        replica.apply_pending().await?;
                        sent = Some(current);
                        // Page continuation is driven by durable peer receipts,
                        // not a global dirty bit consumed by another peer.
                        let pending = replica.outgoing(peer.into()).await?;
                        if pending.more || !pending.operations.is_empty() {
                            replica.continue_peer(peer);
                        }
                    }
                },
                _ = state.changed() => return Err(unavailable_sync()),
            }
        }
    }
}

/// Capabilities negotiated once per retained peer connection.
#[derive(Clone, Copy)]
struct NativeCaps {
    native: bool,
    machine_icons: bool,
    icon_fleet: bool,
}

impl ReplicaService {
    /// A local change may touch either journal; offer both. `offered` is the icon
    /// journal revision this session last offered, so unrelated changes skip it.
    async fn local_catchup(
        &self,
        connection: &noli_client::ServerConnection,
        peer: &str,
        caps: NativeCaps,
        remote_native: Option<u64>,
        offered: &mut Option<u64>,
    ) -> Result<()> {
        self.machine_icon_catchup(connection, peer, caps.icon_fleet, offered, false)
            .await?;
        self.native_catchup(
            connection,
            peer,
            caps.native,
            caps.machine_icons,
            remote_native,
        )
        .await
    }

    async fn native_catchup(
        &self,
        connection: &noli_client::ServerConnection,
        peer: &str,
        supported: bool,
        machine_icons: bool,
        remote_revision: Option<u64>,
    ) -> Result<()> {
        if self
            .settings
            .state
            .lock()
            .await
            .sync
            .check_peer(peer)
            .is_err()
        {
            return Ok(());
        }
        if !supported {
            let _ = self.settings.mark_unsupported(peer).await;
            return Ok(());
        }
        if remote_revision.is_none() {
            let _ = self
                .settings
                .mark_error(
                    peer,
                    "The peer has not authorized native settings exchange.",
                )
                .await;
            return Ok(());
        }
        // Signed contexts span profiles; encoders omit only provably held ops.
        // Both encoders and receipt application recheck explicit native grants;
        // Gateway pairing/domain grants never authorize this exchange.
        let payload = match async {
            let Some(settings) = self
                .settings
                .encode_for_capabilities(peer, machine_icons)
                .await?
            else {
                self.settings.mark_unsupported(peer).await?;
                return Ok(None);
            };
            let mut payload = serde_json::json!({
                "settings": settings,
                "content": self.settings.encode_content_for(peer).await?,
            });
            if machine_icons {
                payload["machine_icon_preferences"] = 1.into();
            }
            Ok::<_, String>(Some(payload))
        }
        .await
        {
            Ok(Some(payload)) => payload,
            Ok(None) => return Ok(()),
            Err(error) => {
                // Revocation during encoding remains denied. Other encoding
                // failures leave an honest pending diagnostic, not a timer retry.
                let _ = self.settings.mark_error(peer, &error).await;
                return Ok(());
            }
        };
        #[cfg(any(test, feature = "snapshot-profile"))]
        self.native_exchanges
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let reply = tokio::time::timeout(
            Duration::from_secs(45),
            connection.call(UiCommand::OmpSyncExchange { payload }, None),
        )
        .await;
        match reply {
            Ok(Ok(UiCommandResult::OmpSyncExchange(payload))) => {
                let runtime = self.runtime.upgrade().ok_or_else(unavailable_sync)?;
                if let Err(error) = runtime.native_sync_receive(peer, payload).await {
                    let _ = self
                        .settings
                        .mark_error(peer, &error.to_ui("").message)
                        .await;
                }
            }
            Ok(Err(error)) if error.code == "sync.unsupported" => {
                let _ = self.settings.mark_unsupported(peer).await;
            }
            Ok(Err(error))
                if matches!(
                    connection.state(),
                    noli_client::ConnectionState::Connected { .. }
                ) =>
            {
                let _ = self.settings.mark_error(peer, &error.message).await;
            }
            _ => return Err(unavailable_sync()),
        }
        Ok(())
    }

    /// Gateway pairing, not the settings-sync group, authorizes fleet icons.
    /// `force` pulls after the peer's journal changed even if ours did not.
    async fn machine_icon_catchup(
        &self,
        connection: &noli_client::ServerConnection,
        peer: &str,
        supported: bool,
        offered: &mut Option<u64>,
        force: bool,
    ) -> Result<()> {
        let Some(revision) = self.settings.machine_icons_revision(peer).await else {
            return Ok(());
        };
        if !force && *offered == Some(revision) {
            return Ok(());
        }
        *offered = Some(revision);
        if !supported {
            self.settings
                .machine_icons_delivery(
                    peer,
                    "unsupported",
                    Some("Update Noli on this machine to share machine icons.".into()),
                )
                .await;
            return Ok(());
        }
        let envelope = match self.settings.machine_icons_encode_for(peer).await {
            Ok(envelope) => envelope,
            // Revoked while encoding: the next membership change retries.
            Err(_) => return Ok(()),
        };
        let request = sync_payload(&MachineIconFleetExchange {
            machine_icon_fleet_exchange: 1,
            envelope,
        })?;
        match tokio::time::timeout(
            Duration::from_secs(45),
            connection.call(UiCommand::GatewaySync { payload: request }, None),
        )
        .await
        {
            Ok(Ok(UiCommandResult::GatewaySync(payload))) => {
                let reply: MachineIconFleetExchange = serde_json::from_value(payload.0)
                    .map_err(|_| failure(ReplicaError::Invalid))?;
                if reply.machine_icon_fleet_exchange != 1 {
                    return Err(failure(ReplicaError::Invalid));
                }
                if let Err(error) = self
                    .settings
                    .machine_icons_merge(peer, reply.envelope)
                    .await
                {
                    self.settings
                        .machine_icons_delivery(peer, "error", Some(error))
                        .await;
                }
            }
            Ok(Err(error))
                if matches!(
                    connection.state(),
                    noli_client::ConnectionState::Connected { .. }
                ) =>
            {
                self.settings
                    .machine_icons_delivery(peer, "error", Some(error.message))
                    .await;
            }
            _ => return Err(unavailable_sync()),
        }
        Ok(())
    }

    async fn accept_watch(&self, peer: &str, reply: WatchReply) -> Result<()> {
        if reply.gateway_watch != 1 {
            return Err(failure(ReplicaError::Invalid));
        }
        self.receive(peer.into(), reply.envelope).await?;
        self.apply_pending().await?;
        let changed = self.peer_telemetry.lock().get(peer) != Some(&reply.telemetry_revision);
        if changed {
            self.telemetry_catchup(peer).await?;
            self.peer_telemetry
                .lock()
                .insert(peer.into(), reply.telemetry_revision);
        }
        Ok(())
    }

    pub(crate) fn peer_dialed(&self, _peer: &str) {
        // Mesh authentication supplies identity; actual membership/domain
        // authorization is rechecked by bootstrap and every watch/page.
        self.wake();
    }
}

async fn run_peer(
    replica: Arc<ReplicaService>,
    mesh: noli_mesh::MeshClient,
    peer: noli_mesh::PairedServer,
    local: String,
    cancel: CancellationToken,
) {
    let mut retry = Duration::from_secs(1);
    loop {
        let machine = noli_client::Machine {
            id: peer.instance_id.clone(),
            label: peer.name.clone(),
            name_override: None,
            hostname: None,
            transport: noli_client::TransportSpec::Mesh {
                instance_id: peer.instance_id.clone(),
            },
        };
        let connection = Arc::new(noli_client::ServerConnection::start(
            machine,
            Arc::new(noli_client::MeshTunnel::new(
                mesh.clone(),
                peer.instance_id.clone(),
            )),
            noli_client::ConnectOptions::new(noli_wire::ClientInfo {
                name: REPLICATION_CLIENT.into(),
                version: crate::SERVER_VERSION.into(),
                device: local.clone(),
                kind: None,
            }),
        ));
        let lifetime = cancel.child_token();
        if let Some(previous) = replica.retained_peers.lock().insert(
            peer.instance_id.clone(),
            RetainedPeer {
                connection: connection.clone(),
                lifetime: lifetime.clone(),
            },
        ) {
            previous.lifetime.cancel();
        }
        let mut state = connection.watch();
        let started = tokio::time::Instant::now();
        {
            let session = peer_session(&replica, &connection, &peer.instance_id);
            tokio::pin!(session);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {},
                _ = &mut session => {},
                _ = async {
                    loop {
                        if let Some(secrets) = replica.secrets.get() {
                            let reachable = matches!(&*state.borrow(), noli_client::ConnectionState::Connected { .. });
                            secrets.reachability(&peer.instance_id, reachable).await;
                        }
                        if state.changed().await.is_err() { break; }
                    }
                } => {},
            }
        }
        lifetime.cancel();
        replica.retained_peers.lock().retain(|id, retained| {
            id != &peer.instance_id || !Arc::ptr_eq(&retained.connection, &connection)
        });
        connection.shutdown().await;
        if let Some(secrets) = replica.secrets.get() {
            secrets.reachability(&peer.instance_id, false).await;
        }
        let _ = replica.settings.mark_offline(&peer.instance_id).await;
        if started.elapsed() >= Duration::from_secs(30) {
            retry = Duration::from_secs(1);
        }
        if cancel.is_cancelled() {
            return;
        }
        tokio::select! { biased; _ = cancel.cancelled() => return, _ = tokio::time::sleep(retry) => {} }
        retry = retry.saturating_mul(2).min(Duration::from_secs(300));
    }
}

fn ui_domain(domain: Domain) -> noli_ui_api::gateway::GatewayDomain {
    use noli_ui_api::gateway::GatewayDomain as Ui;
    match domain {
        Domain::Policy => Ui::Policy,
        // The project catalog has no grant of its own: it follows Usage.
        Domain::Usage | Domain::UsageProjects => Ui::Usage,
        Domain::Secrets => Ui::Secrets,
        Domain::Serve => Ui::Serve,
    }
}

fn replica_domain(domain: noli_ui_api::gateway::GatewayDomain) -> Domain {
    use noli_ui_api::gateway::GatewayDomain as Ui;
    match domain {
        Ui::Policy => Domain::Policy,
        Ui::Usage => Domain::Usage,
        Ui::Secrets => Domain::Secrets,
        Ui::Serve => Domain::Serve,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
impl ReplicaService {
    /// Test fixtures stand for paired machines that already exchanged offers:
    /// a journal that has heard from no member signs nothing
    /// (`journal::signing_paused`). Records `transport`'s first, empty offer.
    pub(crate) async fn heard_from(&self, transport: &str) {
        let peer = transport.to_owned();
        self.transaction(move |db, membership, _| {
            let sender = membership.peer(&peer)?.author.clone();
            let domains = [
                Domain::Policy,
                Domain::Usage,
                Domain::Secrets,
                Domain::UsageProjects,
            ];
            let offer = Envelope {
                protocol: exchange::PROTOCOL,
                group: membership.group.clone(),
                sender: sender.clone(),
                frontier: domains
                    .into_iter()
                    .map(|domain| (domain, BTreeMap::new()))
                    .collect(),
                authors: domains
                    .into_iter()
                    .map(|domain| (domain, [sender.clone()].into()))
                    .collect(),
                operations: Vec::new(),
                more: false,
            };
            journal::receive(db, membership, &peer, &offer, crate::reactor::now_ms())
        })
        .await
        .unwrap();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Node {
        dir: tempfile::TempDir,
        service: Arc<ReplicaService>,
    }

    impl Node {
        fn new(id: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
            let settings = Arc::new(NativeSettingsStore::open(dir.path(), id.into()).unwrap());
            let service = Arc::new(ReplicaService::new(
                store,
                settings,
                CancellationToken::new(),
                Weak::new(),
            ));
            Self { dir, service }
        }

        async fn authorize(&self, peer: &Self, name: &str) {
            self.service
                .settings
                .authorize(
                    name.into(),
                    peer.service.settings.identity().await.unwrap(),
                    "fleet".into(),
                    name.into(),
                    true,
                )
                .await
                .unwrap();
            self.service.heard_from(name).await;
        }

        async fn usage(&self, attempt: &str) -> Operation {
            self.usage_failure(attempt, None).await
        }

        async fn usage_failure(
            &self,
            attempt: &str,
            failure: Option<noli_gateway::ledger::AttemptFailure>,
        ) -> Operation {
            let identity = self.service.settings.identity().await.unwrap();
            use noli_gateway::{
                ledger::{AttemptStatus, CostKind},
                replica::usage::{Attribution, UsageRecord},
            };
            let record = UsageRecord {
                http_status: None,
                failure,
                request_id: attempt.into(),
                n: 1,
                created_ms: 0,
                started_ms: 0,
                finished_ms: 10,
                caller: Attribution {
                    machine: identity.instance_id.clone(),
                    project: None,
                    fleet_project: None,
                    thread: None,
                    task: None,
                    component: None,
                },
                account_id: "account".into(),
                account_label: "Work".into(),
                provider: "open_ai".into(),
                model: "model".into(),
                status: AttemptStatus::Succeeded,
                usage: Default::default(),
                accounting: None,
                latency_ms: Some(10),
                ttft_ms: Some(1),
                cost_micros: None,
                cost_partial: false,
                cost_kind: CostKind::Unknown,
                price_card_id: None,
                response_id: None,
            };
            self.service
                .append(
                    Domain::Usage,
                    attempt.into(),
                    json!({"origin":identity.instance_id,"attempt_id":attempt,"record":record}),
                )
                .await
                .unwrap()
        }

        async fn count(&self) -> i64 {
            self.service
                .store
                .write(|db| {
                    db.query_row("SELECT count(*) FROM fleet_attempts", [], |row| row.get(0))
                        .map_err(|_| noli_gateway::store::StoreError::Closed)
                })
                .await
                .unwrap()
        }

        /// The gateway database is lost; native identity and membership remain.
        async fn lose_journal(self) -> Self {
            let identity = self.service.settings.identity().await.unwrap();
            self.service.cancel.cancel();
            // Close the database before removing it: Windows refuses to
            // delete files that are still open.
            let Self { dir, service } = self;
            drop(service);
            std::fs::remove_dir_all(dir.path().join("gateway")).unwrap();
            let service = Self::reopen(&dir, &identity).await;
            Self { dir, service }
        }

        async fn restart(&mut self) {
            let identity = self.service.settings.identity().await.unwrap();
            self.service.cancel.cancel();
            self.service = Self::reopen(&self.dir, &identity).await;
        }

        async fn reopen(dir: &tempfile::TempDir, identity: &crate::native_sync::NativeSyncIdentity) -> Arc<ReplicaService> {
            let service = Arc::new(ReplicaService::new(
                Arc::new(GatewayStore::open(dir.path()).unwrap()),
                Arc::new(NativeSettingsStore::open(dir.path(), identity.instance_id.clone()).unwrap()),
                CancellationToken::new(),
                Weak::new(),
            ));
            assert_eq!(&service.settings.identity().await.unwrap(), identity);
            service
        }
    }

    #[tokio::test]
    async fn empty_exchange_work_budget() {
        let a = Node::new("empty-a");
        let b = Node::new("empty-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        let envelope = b.service.handshake("mesh-a".into()).await.unwrap();
        a.service
            .exchange("mesh-b".into(), sync_payload(&envelope).unwrap())
            .await
            .unwrap();
        let before = a.service.store.job_counts();
        let revision = a.service.store.revision();
        a.service
            .exchange("mesh-b".into(), sync_payload(&envelope).unwrap())
            .await
            .unwrap();
        let after = a.service.store.job_counts();
        eprintln!(
            "empty exchange: writer_jobs={}, reader_jobs={}",
            after.0 - before.0,
            after.1 - before.1
        );
        assert_eq!(a.service.store.revision(), revision);
        assert_eq!(
            after.0 - before.0,
            0,
            "an empty exchange must never queue a writer"
        );
        assert_eq!(after.1 - before.1, 2, "only receipt/head reads are allowed");
    }

    #[tokio::test]
    async fn idle_minute_skips_replica_database_maintenance() {
        let a = Node::new("idle-a");
        let b = Node::new("idle-b");
        a.authorize(&b, "mesh-b").await;
        // Settle startup materialization and its own committed revision.
        for _ in 0..3 {
            a.service.maintain(true).await;
        }
        let before = a.service.store.job_counts();
        for _ in 0..6 {
            a.service.maintain(true).await;
            a.service.maintain(false).await;
        }
        assert_eq!(
            a.service.store.job_counts(),
            before,
            "unchanged notifications and idle ticks perform no database jobs"
        );
    }

    #[tokio::test]
    async fn usage_wakes_only_granted_protocol_consumers() {
        let a = Node::new("wake-a");
        let b = Node::new("wake-b");
        let c = Node::new("wake-c");
        a.authorize(&b, "mesh-b").await;
        a.authorize(&c, "mesh-c").await;
        a.service
            .transaction(|db, membership, _| {
                domains::set_grant(db, membership, "mesh-c", Domain::Usage, false, 1)
            })
            .await
            .unwrap();
        let mut consumers = [
            a.service.subscribe_peer("mesh-b"),
            a.service.subscribe_peer("mesh-c"),
        ];
        a.service.refresh_revision().await.unwrap();
        for consumer in &mut consumers {
            consumer.borrow_and_update();
        }
        a.usage("single").await;
        let changed: Vec<_> = consumers
            .iter()
            .map(|consumer| consumer.has_changed().unwrap())
            .collect();
        assert_eq!(changed, [true, false]);
        eprintln!(
            "one usage op: 2 subscribed consumers, scoped watch={}",
            changed.iter().filter(|changed| **changed).count()
        );
        for consumer in &mut consumers {
            consumer.borrow_and_update();
        }
        let before = a.service.store.job_counts();
        a.service.refresh_revision().await.unwrap();
        assert_eq!(a.service.store.job_counts(), before);
        assert!(
            consumers
                .iter()
                .all(|consumer| !consumer.has_changed().unwrap())
        );
    }

    #[tokio::test]
    async fn review_gateway_invalid_watch_protocol_keeps_no_subscription() {
        let a = Node::new("invalid-watch-a");
        let b = Node::new("invalid-watch-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        let mut envelope = b.service.handshake("mesh-a".into()).await.unwrap();
        a.service
            .receive("mesh-b".into(), envelope.clone())
            .await
            .unwrap();
        envelope.protocol = 99;
        assert!(
            a.service
                .watch_peer(
                    "mesh-b".into(),
                    WatchRequest {
                        gateway_watch: 1,
                        after: None,
                        envelope
                    }
                )
                .await
                .is_err()
        );
        assert!(a.service.peer_updates.lock().is_empty());
        let before = a.service.store.job_counts();
        a.service.refresh_revision().await.unwrap();
        assert_eq!(
            a.service.store.job_counts(),
            before,
            "rejected watches cannot add refresh work"
        );
    }

    #[tokio::test]
    async fn review_gateway_account_churn_does_not_starve_journal_wakes() {
        use noli_gateway::AccountStore;
        let a = Node::new("churn-a");
        let b = Node::new("churn-b");
        a.authorize(&b, "mesh-b").await;
        a.usage("before").await;
        let mut consumer = a.service.subscribe_peer("mesh-b");
        a.service.refresh_revision().await.unwrap();
        consumer.borrow_and_update();
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (resume, resumed) = tokio::sync::oneshot::channel();
        *a.service.revision_read_pause.lock() = Some((entered, resumed));
        let append = a.usage("after");
        tokio::pin!(append);
        tokio::select! { _ = &mut append => panic!("refresh must pause after reading heads"), _ = waiting => {} }
        let before = a.service.store.account_revision();
        let store = a.service.store.clone();
        tokio::task::spawn_blocking(move || {
            store
                .upsert(crate::gateway::rpc_catalog::fixture::account(
                    "concurrent-account",
                    noli_gateway::ProviderFamily::Anthropic,
                    noli_gateway::Channel::ApiKey { workspace_id: None },
                ))
                .unwrap()
        })
        .await
        .unwrap();
        assert!(a.service.store.account_revision() > before);
        resume.send(()).unwrap();
        append.await;
        assert!(
            consumer.has_changed().unwrap(),
            "an unrelated concurrent commit cannot discard a journal wake"
        );
        consumer.borrow_and_update();
        a.service.refresh_revision().await.unwrap();
        assert!(
            !consumer.has_changed().unwrap(),
            "retry reads the newer stamp without a duplicate content wake"
        );
    }

    #[tokio::test]
    async fn review_gateway_absent_runtime_is_not_successful_publication() {
        let a = Node::new("unpublished");
        a.service.apply_pending().await.unwrap();
        assert!(a.service.published_accounts.lock().is_none());
        assert!(a.service.published_policy.lock().is_none());
    }

    #[tokio::test]
    async fn review_gateway_removed_peers_release_revision_caches() {
        let a = Node::new("cache-a");
        let b = Node::new("cache-b");
        a.authorize(&b, "mesh-b").await;
        a.service.prepare_membership().await.unwrap();
        let receiver = a.service.subscribe_peer("mesh-b");
        a.service.refresh_revision().await.unwrap();
        a.service.telemetry_revisions.lock().insert(
            "mesh-b".into(),
            (a.service.input_stamp([0; 5]), "cached revision".into()),
        );
        a.service.settings.revoke("mesh-b").await.unwrap();
        a.service.refresh_revision().await.unwrap();
        assert!(a.service.peer_updates.lock().is_empty());
        assert!(a.service.telemetry_revisions.lock().is_empty());
        assert!(
            receiver.has_changed().is_err(),
            "revocation closes an active stale watch as well as removing its cache"
        );
    }

    #[tokio::test]
    async fn checkpoint_capabilities_persist_and_unnegotiated_messages_are_rejected() {
        let mut a = Node::new("checkpoint-a");
        let b = Node::new("checkpoint-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        let empty = || CheckpointExchange {
            gateway_usage_checkpoints: 1,
            frontier: BTreeMap::new(),
            stored: BTreeMap::new(),
            checkpoints: Vec::new(),
        };
        assert!(
            a.service
                .exchange("mesh-b".into(), sync_payload(&empty()).unwrap())
                .await
                .is_err()
        );
        a.service
            .exchange(
                "mesh-b".into(),
                sync_payload(&CompactionCapabilities {
                    gateway_compaction_capabilities: 1,
                })
                .unwrap(),
            )
            .await
            .unwrap();
        a.restart().await;
        assert!(
            a.service
                .read_membership(|db, _| compaction::capable(db, "mesh-b"))
                .await
                .unwrap()
        );
        let reply = a
            .service
            .exchange("mesh-b".into(), sync_payload(&empty()).unwrap())
            .await
            .unwrap();
        assert!(
            serde_json::from_value::<CheckpointExchange>(reply.0)
                .unwrap()
                .checkpoints
                .is_empty()
        );
        assert!(
            a.service
                .exchange(
                    "unpaired".into(),
                    sync_payload(&CompactionCapabilities {
                        gateway_compaction_capabilities: 1
                    })
                    .unwrap()
                )
                .await
                .is_err()
        );
    }

    async fn setting(
        node: &Node,
        profile: &str,
        field: &str,
        desired: noli_gateway::replica::DesiredValue,
    ) {
        let service = node.service.clone();
        let profile = profile.to_owned();
        let field = field.to_owned();
        tokio::task::spawn_blocking(move || {
            service.policy_transaction(move |db, authority, signer| {
                noli_gateway::policy::replicate::append(
                    db, authority, signer, profile, field, desired, 1_000,
                )
                .map_err(|_| noli_gateway::store::StoreError::Closed)?;
                noli_gateway::policy::settings::materialize(db, &authority.local_author, true)?;
                Ok(())
            })
        })
        .await
        .unwrap()
        .unwrap();
    }

    #[tokio::test]
    async fn gateway_policy_solo_edits_join_fleet_without_changing_native_group() {
        use noli_gateway::replica::DesiredValue;
        let mut a = Node::new("native-a");
        let b = Node::new("native-b");
        setting(
            &a,
            "fleet",
            "/schedule",
            DesiredValue::Set(json!("take_turns")),
        )
        .await;
        assert!(a.service.settings.status().await.group_id.is_none());
        assert_eq!(
            a.service.store.policy().unwrap().policy.schedule,
            noli_gateway::policy::ScheduleMode::TakeTurns
        );
        a.restart().await;
        assert_eq!(
            a.service.store.policy().unwrap().policy.schedule,
            noli_gateway::policy::ScheduleMode::TakeTurns
        );
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        assert_eq!(
            b.service.store.policy().unwrap().policy.schedule,
            noli_gateway::policy::ScheduleMode::TakeTurns
        );
        let shared = a.service.outgoing("mesh-b".into()).await.unwrap();
        assert!(shared.operations.iter().all(|op| op.group == "fleet"));
    }

    #[tokio::test]
    async fn gateway_policy_machine_precedence_default_inherit_and_conflicts() {
        use noli_gateway::{policy::ScheduleMode, replica::DesiredValue};
        let a = Node::new("native-a");
        let b = Node::new("native-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        setting(
            &a,
            "fleet",
            "/schedule",
            DesiredValue::Set(json!("take_turns")),
        )
        .await;
        setting(
            &b,
            "fleet",
            "/schedule",
            DesiredValue::Set(json!("fastest")),
        )
        .await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        assert_eq!(
            a.service.store.policy().unwrap().policy.schedule,
            ScheduleMode::ExpiringSoonest
        );
        assert_eq!(
            a.service
                .store
                .write(|db| journal::policy_conflicts(db)
                    .map_err(|_| noli_gateway::store::StoreError::Closed))
                .await
                .unwrap()
                .len(),
            1
        );
        setting(
            &a,
            "fleet",
            "/schedule",
            DesiredValue::Set(json!("your_order")),
        )
        .await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        assert_eq!(
            b.service.store.policy().unwrap().policy.schedule,
            ScheduleMode::YourOrder
        );
        let machine = a.service.settings.identity().await.unwrap().instance_id;
        let profile = format!("machine:{machine}");
        setting(
            &a,
            &profile,
            "/schedule",
            DesiredValue::Set(json!("fastest")),
        )
        .await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        assert_eq!(
            a.service.store.policy().unwrap().policy.schedule,
            ScheduleMode::Fastest
        );
        assert_eq!(
            b.service.store.policy().unwrap().policy.schedule,
            ScheduleMode::YourOrder
        );
        setting(&a, &profile, "/schedule", DesiredValue::Default).await;
        assert_eq!(
            a.service.store.policy().unwrap().policy.schedule,
            ScheduleMode::ExpiringSoonest
        );
        setting(&a, &profile, "/schedule", DesiredValue::Inherit).await;
        assert_eq!(
            a.service.store.policy().unwrap().policy.schedule,
            ScheduleMode::YourOrder
        );
    }

    async fn exchange_nodes(a: &Node, b: &Node, a_peer: &str, b_peer: &str) {
        for turn in 0..3 {
            let outgoing = if turn == 0 {
                a.service.handshake(b_peer.into()).await.unwrap()
            } else {
                a.service.outgoing(b_peer.into()).await.unwrap()
            };
            let response = b
                .service
                .exchange(
                    a_peer.into(),
                    GatewaySyncPayload(serde_json::to_value(outgoing).unwrap()),
                )
                .await
                .unwrap();
            a.service
                .receive(b_peer.into(), serde_json::from_value(response.0).unwrap())
                .await
                .unwrap();
        }
        a.service.apply_pending().await.unwrap();
        b.service.apply_pending().await.unwrap();
    }

    #[tokio::test]
    async fn usage_schema_preserves_signed_diagnostics() {
        use noli_gateway::{
            canonical::{
                UpstreamDiagnostic, UpstreamErrorCode, UpstreamPhase, error::PreflightKind,
            },
            ledger::AttemptFailure,
        };
        let a = Node::new("diagnostic-a");
        let b = Node::new("diagnostic-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        let mut failures = vec![AttemptFailure::Preflight {
            kind: PreflightKind::TokenRateLimited,
            status: Some(429),
            retry_after_ms: Some(7000),
        }];
        for code in [
            UpstreamErrorCode::ApiError,
            UpstreamErrorCode::RequestTooLarge,
        ] {
            let mut diagnostic = UpstreamDiagnostic::inferred(UpstreamPhase::SseStream);
            diagnostic.error_type = Some(code);
            failures.push(AttemptFailure::Upstream { diagnostic });
        }
        let mut originals = Vec::new();
        for (index, failure) in failures.iter().enumerate() {
            originals.push(
                a.usage_failure(&format!("diagnostic-{index}"), Some(*failure))
                    .await,
            );
        }
        exchange_nodes(&b, &a, "mesh-b", "mesh-a").await;
        assert_eq!(b.count().await, 3);
        for original in originals {
            let id = original.id.clone();
            let received = b
                .service
                .read_membership(move |db, _| journal::operation(db, &id))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(received, original);
            let parsed = noli_gateway::replica::usage::validate_operation(&received).unwrap();
            let noli_gateway::replica::usage::UsageEvent::Attempt(value) = parsed else {
                panic!("attempt expected");
            };
            assert!(failures.contains(&value.record.failure.unwrap()));
        }
    }

    fn project(name: &str) -> noli_gateway::replica::projects::ProjectMetadata {
        noli_gateway::replica::projects::ProjectMetadata {
            name: name.into(),
            repository_key: Some("git.example.com/team/noli".into()),
            icon: None,
        }
    }

    #[tokio::test]
    async fn project_metadata_reads_only_local_and_usage_authorized_origins() {
        use noli_ui_api::gateway::GatewayDomain;
        let a = Node::new("catalog-a");
        let b = Node::new("catalog-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        let author = a.service.settings.identity().await.unwrap().instance_id;
        assert!(
            a.service
                .publish_projects(vec![("project-1".into(), project("Noli"))])
                .await
                .unwrap()
        );
        assert!(
            !a.service
                .publish_projects(vec![("project-1".into(), project("Noli"))])
                .await
                .unwrap(),
            "unchanged metadata signs nothing"
        );
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        let key = vec![(author.clone(), "project-1".to_owned())];
        assert_eq!(
            b.service.usage_projects(key.clone()).await.unwrap(),
            vec![(author.clone(), "project-1".into(), project("Noli"))],
            "a peer's catalog answers without pairing with its origin"
        );
        // Usage sharing is the only gate: revoking it hides the origin at once
        // and restoring it shows the retained history again.
        b.service
            .set_grants("mesh-a".into(), vec![GatewayDomain::Usage], false)
            .await
            .unwrap();
        assert!(
            b.service
                .usage_projects(key.clone())
                .await
                .unwrap()
                .is_empty()
        );
        b.service
            .set_grants("mesh-a".into(), vec![GatewayDomain::Usage], true)
            .await
            .unwrap();
        assert_eq!(
            b.service.usage_projects(key.clone()).await.unwrap().len(),
            1
        );
        assert!(
            b.service
                .usage_projects(vec![("stranger".into(), "project-1".into())])
                .await
                .unwrap()
                .is_empty(),
            "non-members never answer"
        );
        // Revoked before a change: the change never reaches the peer.
        b.service
            .set_grants("mesh-a".into(), vec![GatewayDomain::Usage], false)
            .await
            .unwrap();
        assert!(
            a.service
                .publish_projects(vec![("project-1".into(), project("Renamed"))])
                .await
                .unwrap()
        );
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        b.service
            .set_grants("mesh-a".into(), vec![GatewayDomain::Usage], true)
            .await
            .unwrap();
        assert_eq!(
            b.service.usage_projects(key).await.unwrap()[0].2.name,
            "Noli"
        );
    }

    /// A machine whose gateway database was lost keeps its native identity and
    /// membership. It takes its own signed history back from the fleet before
    /// signing again: a fresh sequence 1 would reuse numbers peers already
    /// hold, and refusing its own echoed operations failed every page it got.
    #[tokio::test]
    async fn lost_gateway_journal_takes_its_history_back_before_signing() {
        let a = Node::new("lost-a");
        let b = Node::new("lost-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        a.usage("before-loss").await;
        assert!(
            a.service
                .publish_projects(vec![("project-1".into(), project("Noli"))])
                .await
                .unwrap()
        );
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        assert_eq!(b.count().await, 1);
        let a = a.lose_journal().await;
        let author = a.service.settings.identity().await.unwrap().instance_id;
        // Until a member answers, nothing is signed over B's copy of A's history.
        let paused = a
            .service
            .publish_projects(vec![("project-2".into(), project("Other"))])
            .await;
        assert!(matches!(
            paused,
            Err(Failure::Other {
                code: "gateway.recovering",
                ..
            })
        ));
        // The exchange's own membership preparation cannot sign either; it
        // must not block the receive that brings the history back.
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        assert_eq!(a.count().await, 1, "A's own usage came back");
        assert_eq!(
            a.service
                .usage_projects(vec![(author, "project-1".into())])
                .await
                .unwrap()
                .len(),
            1
        );
        // The next operation continues A's own sequence: B accepts it.
        a.usage("after-loss").await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        assert_eq!(b.count().await, 2);
    }

    #[tokio::test]
    async fn project_metadata_partial_apply_still_notifies_readers() {
        let a = Node::new("catalog-partial-a");
        let b = Node::new("catalog-partial-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        let catalog = Arc::new(super::super::project_metadata::ProjectCatalog::default());
        let changed = catalog.subscribe_metadata();
        b.service.projects.set(catalog).unwrap();
        let author = a.service.settings.identity().await.unwrap().instance_id;
        a.service
            .publish_projects(vec![
                ("project-good".into(), project("Saved")),
                ("project-fail".into(), project("Failed")),
            ])
            .await
            .unwrap();
        let envelope = a.service.outgoing("mesh-b".into()).await.unwrap();
        b.service.receive("mesh-a".into(), envelope).await.unwrap();
        b.service.store.write_blocking(|db| {
            db.execute_batch("CREATE TEMP TRIGGER fail_catalog BEFORE INSERT ON replica_usage_projects WHEN NEW.project_id='project-fail' BEGIN SELECT RAISE(ABORT, 'injected catalog failure'); END").unwrap();
            Ok(())
        }).unwrap();
        assert!(b.service.apply_pending().await.is_err());
        let rows = b
            .service
            .usage_projects(vec![
                (author.clone(), "project-good".into()),
                (author, "project-fail".into()),
            ])
            .await
            .unwrap();
        assert_eq!(
            rows.len(),
            1,
            "earlier catalog records commit despite the later failure"
        );
        assert_eq!(rows[0].2.name, "Saved");
        assert!(
            changed.has_changed().unwrap(),
            "committed metadata must wake readers even when the batch fails"
        );
    }

    #[tokio::test]
    async fn unchanged_exchange_keeps_committed_store_revision() {
        let a = Node::new("native-a");
        let b = Node::new("native-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        a.usage("existing").await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        let envelope = a.service.outgoing("mesh-b".into()).await.unwrap();
        assert!(envelope.operations.is_empty());
        let revision = b.service.store.revision();
        b.service
            .exchange("mesh-a".into(), sync_payload(&envelope).unwrap())
            .await
            .unwrap();
        assert_eq!(b.service.store.revision(), revision);
    }

    #[tokio::test]
    async fn gateway_replica_three_native_identities_catch_up_and_restart_mid_exchange() {
        let a = Node::new("native-a");
        let b = Node::new("native-b");
        let mut c = Node::new("native-c");
        a.authorize(&b, "mesh-b").await;
        a.authorize(&c, "mesh-c").await;
        b.authorize(&a, "mesh-a").await;
        b.authorize(&c, "mesh-c").await;
        c.authorize(&a, "mesh-a").await;
        c.authorize(&b, "mesh-b").await;
        let operation = a.usage("one").await;
        let identity = a.service.settings.identity().await.unwrap();
        let bytes: [u8; 32] = STANDARD
            .decode(identity.public_key)
            .unwrap()
            .try_into()
            .unwrap();
        operation
            .verify(&VerifyingKey::from_bytes(&bytes).unwrap())
            .unwrap();
        assert_eq!(operation.id.author, "native-a");
        tokio::time::timeout(Duration::from_secs(1), a.service.changed.notified())
            .await
            .unwrap();
        b.usage("two").await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        // C was offline. Bootstrap negotiates the allowed domains first.
        let bootstrap = c.service.outgoing("mesh-a".into()).await.unwrap();
        assert!(bootstrap.operations.is_empty());
        let response = a
            .service
            .exchange(
                "mesh-c".into(),
                GatewaySyncPayload(serde_json::to_value(bootstrap).unwrap()),
            )
            .await
            .unwrap();
        let response: Envelope = serde_json::from_value(response.0).unwrap();
        c.service
            .receive("mesh-a".into(), response.clone())
            .await
            .unwrap();
        c.restart().await; // Durable receive but no acknowledgement/application.
        c.service.receive("mesh-a".into(), response).await.unwrap();
        c.service.apply_pending().await.unwrap();
        assert_eq!(c.count().await, 2);
        exchange_nodes(&c, &b, "mesh-c", "mesh-b").await;
        assert_eq!(a.count().await, 2);
        assert_eq!(b.count().await, 2);
        assert_eq!(c.count().await, 2);
        c.service.cancel.cancel();
        assert!(c.service.outgoing("mesh-a".into()).await.is_err());
    }

    #[tokio::test]
    async fn gateway_replica_domain_revocation_negotiates_without_poisoning_other_domains() {
        let a = Node::new("native-a");
        let b = Node::new("native-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await; // Persisted offers precede revoke.
        a.usage("held-back").await;
        b.service
            .set_grants(
                "mesh-a".into(),
                vec![noli_ui_api::gateway::GatewayDomain::Usage],
                false,
            )
            .await
            .unwrap();
        a.service
            .append(
                Domain::Policy,
                "/schedule".into(),
                json!({"profile":"fleet","desired":{"mode":"set","value":"balanced"}}),
            )
            .await
            .unwrap();
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        assert_eq!(b.count().await, 0);
        b.service
            .set_grants(
                "mesh-a".into(),
                vec![noli_ui_api::gateway::GatewayDomain::Usage],
                true,
            )
            .await
            .unwrap();
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        assert_eq!(b.count().await, 1);
    }

    #[tokio::test]
    async fn gateway_replica_cancelled_request_keeps_native_membership_pinned_until_commit() {
        let a = Node::new("native-a");
        let b = Node::new("native-b");
        a.authorize(&b, "mesh-b").await;
        let (entered, received) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let service = a.service.clone();
        let request = tokio::spawn(async move {
            service
                .transaction(move |_, _, _| {
                    let _ = entered.send(());
                    blocked.recv().unwrap();
                    Ok(())
                })
                .await
        });
        received.await.unwrap();
        request.abort();
        // The running op pins membership, not the settings lock.
        tokio::time::timeout(Duration::from_secs(2), a.service.settings.status())
            .await
            .expect("settings reads must not wait for a running Gateway op");
        let settings = a.service.settings.clone();
        let mut revoke = tokio::spawn(async move { settings.revoke("mesh-b").await });
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut revoke)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        revoke.await.unwrap().unwrap();
        assert!(a.service.outgoing("mesh-b".into()).await.is_err());
    }

    #[tokio::test]
    async fn gateway_replica_transaction_queued_behind_writer_leaves_native_settings_free() {
        let a = Node::new("queued-a");
        let b = Node::new("queued-b");
        a.authorize(&b, "mesh-b").await;
        a.service.transaction(|_, _, _| Ok(())).await.unwrap();
        // Occupy the writer so the next transaction waits in its queue.
        let (entered, writer_busy) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let store = a.service.store.clone();
        let blocker = std::thread::spawn(move || {
            store
                .write_blocking(move |_| {
                    entered.send(()).unwrap();
                    blocked.recv().unwrap();
                    Ok(())
                })
                .unwrap();
        });
        writer_busy.recv().unwrap();
        let service = a.service.clone();
        let queued = tokio::spawn(async move {
            service
                .transaction(|_, membership, _| Ok(membership.peer("mesh-b").is_ok()))
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!queued.is_finished());
        // The native-settings lock is free while the job waits on the writer:
        // status reads and a revoke both finish before the writer is released.
        tokio::time::timeout(Duration::from_secs(2), a.service.settings.status())
            .await
            .expect("settings status must not wait behind a queued Gateway write");
        tokio::time::timeout(Duration::from_secs(2), a.service.settings.revoke("mesh-b"))
            .await
            .expect("revoke must not wait behind a queued Gateway write")
            .unwrap();
        release.send(()).unwrap();
        blocker.join().unwrap();
        // Membership is read inside the writer job, so the revoke is honoured.
        assert!(
            !queued.await.unwrap().unwrap(),
            "a queued transaction must see the revoked membership"
        );
    }

    #[tokio::test]
    async fn gateway_replica_transactions_keep_queue_order_while_settings_lock_is_held() {
        let a = Node::new("held-a");
        let b = Node::new("held-b");
        a.authorize(&b, "mesh-b").await;
        a.service.transaction(|_, _, _| Ok(())).await.unwrap();
        // A slow native-settings holder (e.g. a publication's fsync).
        let held = a.service.settings.state.clone().lock_owned().await;
        let order = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let (entered, writer_busy) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let store = a.service.store.clone();
        let blocker = std::thread::spawn(move || {
            store
                .write_blocking(move |_| {
                    entered.send(()).unwrap();
                    blocked.recv().unwrap();
                    Ok(())
                })
                .unwrap();
        });
        writer_busy.recv().unwrap();
        let (service, first) = (a.service.clone(), order.clone());
        let transaction = tokio::spawn(async move {
            service
                .transaction(move |_, membership, _| {
                    first.lock().push("transaction");
                    Ok(membership.peer("mesh-b").is_ok())
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while a.service.store.queue_depth() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let (store, second) = (a.service.store.clone(), order.clone());
        let later = tokio::spawn(async move {
            store
                .write(move |_| {
                    second.lock().push("later");
                    Ok(())
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while a.service.store.queue_depth() < 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        release.send(()).unwrap();
        blocker.join().unwrap();
        // Both jobs run once, in submission order, while settings stay held.
        assert!(
            tokio::time::timeout(Duration::from_secs(2), transaction)
                .await
                .expect("a Gateway transaction must not wait for the settings lock")
                .unwrap()
                .unwrap()
        );
        tokio::time::timeout(Duration::from_secs(2), later)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(*order.lock(), ["transaction", "later"]);
        drop(held);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gateway_revoke_drain_waits_only_for_old_generation_jobs() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let a = Node::new("drain-a");
        let b = Node::new("drain-b");
        a.authorize(&b, "mesh-b").await;
        let settings = a.service.settings.clone();
        // One job authorized by the current membership is still running.
        let (entered, running) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let old = settings.clone();
        let old_job = std::thread::spawn(move || {
            old.with_gateway_membership(|membership| {
                entered.send(()).unwrap();
                blocked.recv().unwrap();
                membership.check_peer("mesh-b").is_ok()
            })
        });
        running.recv().unwrap();
        let revoking = settings.clone();
        let mut revoke = tokio::spawn(async move { revoking.revoke("mesh-b").await });
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut revoke)
                .await
                .is_err()
        );
        // Revoke publishes before it drains. Publication persists native
        // settings, which a busy disk can delay past any fixed sleep, so wait
        // for it: the workers below must start under the revoked generation.
        tokio::time::timeout(Duration::from_secs(30), async {
            while settings.gateway_membership().check_peer("mesh-b").is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("revoke publication");
        // Continuous overlapping new-generation jobs, as busy replication would run.
        let stop = Arc::new(AtomicBool::new(false));
        let new_jobs = Arc::new(AtomicUsize::new(0));
        let workers: Vec<_> = (0..3)
            .map(|_| {
                let (settings, stop, new_jobs) = (settings.clone(), stop.clone(), new_jobs.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        settings.with_gateway_membership(|membership| {
                            assert!(
                                membership.check_peer("mesh-b").is_err(),
                                "new jobs see the revoked membership"
                            );
                            std::thread::sleep(Duration::from_millis(2));
                        });
                        new_jobs.fetch_add(1, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        tokio::time::timeout(Duration::from_secs(30), async {
            while new_jobs.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("new-generation jobs run");
        assert!(!revoke.is_finished(), "the old job still runs");
        // A long job of the revoke's generation, then a second membership
        // publication while the first drain is still pending.
        let (long_entered, long_running) = std::sync::mpsc::channel();
        let (long_release, long_blocked) = std::sync::mpsc::channel::<()>();
        let long = settings.clone();
        let long_job = std::thread::spawn(move || {
            long.with_gateway_membership(|membership| {
                long_entered.send(()).unwrap();
                long_blocked.recv().unwrap();
                membership.check_peer("mesh-b").is_err()
            })
        });
        long_running.recv().unwrap();
        let c = Node::new("drain-c");
        let (authorizing, identity) = (
            settings.clone(),
            c.service.settings.identity().await.unwrap(),
        );
        let mut authorize = tokio::spawn(async move {
            authorizing
                .authorize(
                    "mesh-c".into(),
                    identity,
                    "fleet".into(),
                    "mesh-c".into(),
                    true,
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            while settings.gateway_membership().check_peer("mesh-c").is_err() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("second publication");
        release.send(()).unwrap();
        assert!(
            old_job.join().unwrap(),
            "the old job ran under the membership it registered with"
        );
        // Workers keep new-generation jobs running until `stop`, so a drain
        // that waited for them would never finish; the bound is a hang guard.
        tokio::time::timeout(Duration::from_secs(30), revoke)
            .await
            .expect("later generations' jobs must not delay the first drain")
            .unwrap()
            .unwrap();
        // The second publication drains its own predecessors, the long job included.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut authorize)
                .await
                .is_err()
        );
        long_release.send(()).unwrap();
        assert!(long_job.join().unwrap());
        tokio::time::timeout(Duration::from_secs(30), authorize)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        stop.store(true, Ordering::Relaxed);
        for worker in workers {
            worker.join().unwrap();
        }
    }

    #[tokio::test]
    async fn gateway_membership_snapshot_rebuilds_only_for_authorization_changes() {
        let a = Node::new("budget-a");
        let b = Node::new("budget-b");
        a.authorize(&b, "mesh-b").await;
        let settings = a.service.settings.clone();
        let builds = settings.gateway_membership_builds();
        // Delivery status and receipts change native state, not authorization.
        for _ in 0..5 {
            settings.mark_offline("mesh-b").await.unwrap();
            settings.mark_error("mesh-b", "unreachable").await.unwrap();
        }
        assert_eq!(
            settings.gateway_membership_builds(),
            builds,
            "status-only publications reuse the snapshot"
        );
        settings.revoke("mesh-b").await.unwrap();
        assert_eq!(
            settings.gateway_membership_builds(),
            builds + 1,
            "one rebuild per authorization change"
        );
        assert!(settings.gateway_membership().check_peer("mesh-b").is_err());
    }

    #[tokio::test]
    async fn gateway_replica_worker_stops_on_shutdown_and_degraded_service_never_starts() {
        let node = Node::new("native-a");
        let worker = tokio::spawn(run(
            node.service.clone(),
            Weak::new(),
            Duration::from_secs(10),
        ));
        node.service.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap();
        let degraded = GatewayService::unavailable(noli_gateway::store::StoreError::Closed);
        degraded.start();
        degraded.start_replica(Weak::new());
        assert!(degraded.replica().is_err());
        degraded.shutdown();
    }

    #[tokio::test]
    async fn gateway_watch_ack_is_quiet_change_is_durable_and_cancel_is_bounded() {
        let a = Node::new("native-a");
        let b = Node::new("native-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        let initial = a
            .service
            .exchange(
                "mesh-b".into(),
                sync_payload(&WatchRequest {
                    gateway_watch: 1,
                    after: None,
                    envelope: b.service.handshake("mesh-a".into()).await.unwrap(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        let reply: WatchReply = serde_json::from_value(initial.0).unwrap();
        b.service
            .receive("mesh-a".into(), reply.envelope)
            .await
            .unwrap();
        let request = WatchRequest {
            gateway_watch: 1,
            after: Some(reply.revision),
            envelope: b.service.outgoing("mesh-a".into()).await.unwrap(),
        };
        let service = a.service.clone();
        let mut pending = tokio::spawn(async move {
            service
                .exchange("mesh-b".into(), sync_payload(&request).unwrap())
                .await
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(25), &mut pending)
                .await
                .is_err(),
            "empty ack must remain parked"
        );
        a.service.refresh_revision().await.unwrap();
        a.service.refresh_revision().await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(25), &mut pending)
                .await
                .is_err(),
            "unchanged maintenance must not answer watch"
        );
        a.usage("watch-change").await;
        let response = tokio::time::timeout(Duration::from_secs(1), pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let reply: WatchReply = serde_json::from_value(response.0).unwrap();
        assert_eq!(reply.envelope.operations.len(), 1);
        b.service
            .receive("mesh-a".into(), reply.envelope)
            .await
            .unwrap();
        b.service.apply_pending().await.unwrap();
        assert_eq!(b.count().await, 1, "real durable consumer changed");
        let request = WatchRequest {
            gateway_watch: 1,
            after: Some(reply.revision),
            envelope: b.service.outgoing("mesh-a".into()).await.unwrap(),
        };
        let service = a.service.clone();
        let mut parked = tokio::spawn(async move {
            service
                .exchange("mesh-b".into(), sync_payload(&request).unwrap())
                .await
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(25), &mut parked)
                .await
                .is_err(),
            "post-change ack returns to quiet"
        );
        a.service.cancel.cancel();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), parked)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
    }

    #[tokio::test]
    async fn gateway_watch_revocation_changes_offers_and_rejects_revoked_transport() {
        let a = Node::new("native-a");
        let b = Node::new("native-b");
        a.authorize(&b, "mesh-b").await;
        b.authorize(&a, "mesh-a").await;
        let payload = a
            .service
            .exchange(
                "mesh-b".into(),
                sync_payload(&WatchRequest {
                    gateway_watch: 1,
                    after: None,
                    envelope: b.service.handshake("mesh-a".into()).await.unwrap(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        let reply: WatchReply = serde_json::from_value(payload.0).unwrap();
        b.service
            .receive("mesh-a".into(), reply.envelope)
            .await
            .unwrap();
        let request = WatchRequest {
            gateway_watch: 1,
            after: Some(reply.revision),
            envelope: b.service.outgoing("mesh-a".into()).await.unwrap(),
        };
        let service = a.service.clone();
        let mut pending = tokio::spawn(async move {
            service
                .exchange("mesh-b".into(), sync_payload(&request).unwrap())
                .await
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(25), &mut pending)
                .await
                .is_err()
        );
        a.service
            .set_grants(
                "mesh-b".into(),
                vec![noli_ui_api::gateway::GatewayDomain::Usage],
                false,
            )
            .await
            .unwrap();
        let payload = tokio::time::timeout(Duration::from_secs(1), pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let reply: WatchReply = serde_json::from_value(payload.0).unwrap();
        assert!(
            !reply.envelope.frontier.contains_key(&Domain::Usage),
            "withdrawn domain cannot be offered or acknowledged"
        );
        assert!(
            reply
                .envelope
                .operations
                .iter()
                .all(|op| op.domain != Domain::Usage)
        );
        a.service.settings.revoke("mesh-b").await.unwrap();
        a.service.refresh_revision().await.unwrap();
        assert!(
            a.service
                .exchange(
                    "mesh-b".into(),
                    sync_payload(&WatchRequest {
                        gateway_watch: 1,
                        after: None,
                        envelope: b.service.handshake("mesh-a".into()).await.unwrap(),
                    })
                    .unwrap()
                )
                .await
                .is_err(),
            "native revoke still gates watch admission"
        );
    }

    #[tokio::test]
    async fn gateway_replica_filters_stale_forwarded_author_and_negotiates_fresh_offers() {
        let a = Node::new("native-a");
        let b = Node::new("native-b");
        let mut c = Node::new("native-c");
        a.authorize(&b, "mesh-b").await;
        a.authorize(&c, "mesh-c").await;
        b.authorize(&a, "mesh-a").await;
        b.authorize(&c, "mesh-c").await;
        c.authorize(&a, "mesh-a").await;
        c.authorize(&b, "mesh-b").await;
        exchange_nodes(&b, &c, "mesh-b", "mesh-c").await;
        b.usage("independent-live").await;
        a.usage("revoked-author").await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        let stale = b.service.outgoing("mesh-c".into()).await.unwrap();
        assert_eq!(stale.operations.len(), 2);
        c.service
            .set_grants(
                "mesh-a".into(),
                vec![noli_ui_api::gateway::GatewayDomain::Usage],
                false,
            )
            .await
            .unwrap();
        let response = c
            .service
            .exchange(
                "mesh-b".into(),
                GatewaySyncPayload(serde_json::to_value(stale).unwrap()),
            )
            .await
            .unwrap();
        b.service
            .receive("mesh-c".into(), serde_json::from_value(response.0).unwrap())
            .await
            .unwrap();
        c.restart().await;
        c.service.apply_pending().await.unwrap();
        assert_eq!(c.count().await, 1);
        assert!(
            b.service
                .outgoing("mesh-c".into())
                .await
                .unwrap()
                .operations
                .is_empty()
        );
        c.service
            .set_grants(
                "mesh-a".into(),
                vec![noli_ui_api::gateway::GatewayDomain::Usage],
                true,
            )
            .await
            .unwrap();
        exchange_nodes(&b, &c, "mesh-b", "mesh-c").await;
        assert_eq!(c.count().await, 2);
    }

    #[tokio::test]
    async fn gateway_fleet_outbox_replication_feeds_default_and_machine_scoped_rpcs() {
        use noli_gateway::{
            caller::{CallerIdentity, CallerKind, Component, TokenScope},
            canonical::{Count, UsageReport, WireProtocol},
            ids::{AccountId, AttemptId, MachineId, RequestId},
            ledger::{
                AttemptOutcome, AttemptStatus, Ledger, NewAttempt, NewRequest, RequestOutcome,
                RequestStatus,
            },
            policy::ScheduleMode,
            provider::{Channel, ProviderFamily},
            router::ReasonCode,
        };
        use noli_ui_api::gateway::{UsageMachines, UsageQuery};
        let a = Node::new("native-a");
        let b = Node::new("native-b");
        let c = Node::new("native-c");
        a.authorize(&b, "mesh-b").await;
        a.authorize(&c, "mesh-c").await;
        b.authorize(&a, "mesh-a").await;
        b.authorize(&c, "mesh-c").await;
        c.authorize(&a, "mesh-a").await;
        c.authorize(&b, "mesh-b").await;
        for (node, id, tokens) in [
            (&a, "native-a", 10),
            (&b, "native-b", 20),
            (&c, "native-c", 30),
        ] {
            let store = &node.service.store;
            let request = store
                .begin_request(NewRequest {
                    id: RequestId::generate(),
                    origin: MachineId::new(id),
                    caller: CallerIdentity {
                        machine: MachineId::new(id),
                        kind: CallerKind::Background {
                            component: Component::ThreadTitle,
                            task_id: "title".into(),
                        },
                        scope: TokenScope {
                            models: None,
                            budget_usd_micros: None,
                            expires_ms: i64::MAX,
                        },
                    },
                    subagent_hint: None,
                    project_id: None,
                    fleet_project_id: None,
                    client_protocol: WireProtocol::OpenAiResponses,
                    requested_model: "model".into(),
                    resolved_model: None,
                    created_ms: 10,
                })
                .await
                .unwrap();
            let attempt = store
                .begin_attempt(NewAttempt {
                    id: AttemptId::generate(),
                    request: request.clone(),
                    n: 1,
                    account: AccountId::new("account"),
                    provider: ProviderFamily::OpenAi,
                    channel: Channel::ApiKey { workspace_id: None },
                    upstream_model: "model".into(),
                    upstream_protocol: WireProtocol::OpenAiResponses,
                    route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
                    started_ms: 10,
                    injected_tools: Default::default(),
                })
                .await
                .unwrap();
            store
                .finish_attempt(
                    &attempt,
                    AttemptOutcome {
                        failure: None,
                        status: AttemptStatus::Succeeded,
                        http_status: Some(200),
                        error_class: None,
                        retry_after_ms: None,
                        upstream_response_id: None,
                        usage: UsageReport {
                            input: Count::Reported(tokens),
                            ..Default::default()
                        },
                        accounting: noli_gateway::pricing::normalize::account(
                            ProviderFamily::OpenAi,
                            WireProtocol::OpenAiResponses,
                            Some(&json!({"input_tokens":tokens,"output_tokens":2})),
                            &noli_gateway::pricing::normalize::UsageApplicability {
                                cache_read:
                                    noli_gateway::pricing::normalize::Applicability::Applicable,
                                cache_write_5m:
                                    noli_gateway::pricing::normalize::Applicability::NotApplicable,
                                cache_write_1h:
                                    noli_gateway::pricing::normalize::Applicability::NotApplicable,
                                ..Default::default()
                            },
                        ),
                        finished_ms: 20,
                    },
                )
                .await
                .unwrap();
            store
                .finish_request(
                    &request,
                    RequestOutcome {
                        status: RequestStatus::Succeeded,
                        resolved_model: None,
                        first_byte_ms: None,
                        finished_ms: 20,
                    },
                )
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(1), store.usage_changed().notified())
                .await
                .unwrap();
            node.service.publish_usage().await.unwrap();
            node.service.apply_pending().await.unwrap();
        }
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        exchange_nodes(&c, &b, "mesh-c", "mesh-b").await;
        exchange_nodes(&a, &b, "mesh-a", "mesh-b").await;
        exchange_nodes(&c, &a, "mesh-c", "mesh-a").await;
        for (node, id, expected) in [
            (&a, "native-a", 10),
            (&b, "native-b", 20),
            (&c, "native-c", 30),
        ] {
            let gateway = GatewayService::open_with_pricing_feed(
                node.dir.path(),
                Arc::new(crate::secrets::FileStore::new(
                    node.dir.path().join("secrets.json"),
                )),
                "http://127.0.0.1:0/pricing".into(),
            )
            .unwrap();
            gateway.initialize_auth(MachineId::new(id)).unwrap();
            let q: UsageQuery = serde_json::from_value(json!({"from_ms":0,"to_ms":100})).unwrap();
            assert_eq!(q.machines, UsageMachines::Fleet);
            let all = super::super::rpc_usage::handle_overview(&gateway, q.clone())
                .await
                .unwrap();
            assert_eq!(
                (
                    all.totals.requests,
                    all.totals.attempts,
                    all.totals.input.value
                ),
                (3, 3, Some(60))
            );
            assert_eq!(all.freshness.len(), 3);
            assert!(
                all.freshness
                    .iter()
                    .filter(|f| !f.online)
                    .all(|f| f.status_label == "Updated just now" && f.last_event_ms.unwrap() > 20)
            );
            let local = super::super::rpc_usage::handle_overview(
                &gateway,
                UsageQuery {
                    machines: UsageMachines::ThisMachine,
                    ..q.clone()
                },
            )
            .await
            .unwrap();
            assert_eq!(local.totals.input.value, Some(expected));
            let only = super::super::rpc_usage::handle_overview(
                &gateway,
                UsageQuery {
                    machines: UsageMachines::Only(vec!["native-b".into()]),
                    ..q
                },
            )
            .await
            .unwrap();
            assert_eq!(only.totals.input.value, Some(20));
        }
    }

    /// PERFORMANCE.md §10: a continuing refusal is logged once, then at most
    /// hourly, and each peer is limited on its own (noli#142).
    #[test]
    fn a_continuing_refusal_is_logged_once_then_hourly() {
        let mut refusals = BTreeMap::new();
        let start = std::time::Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        assert!(note_refusal(&mut refusals, "desktop", at(0)));
        assert!(!note_refusal(&mut refusals, "desktop", at(300)));
        assert!(!note_refusal(&mut refusals, "desktop", at(3_599)));
        assert!(note_refusal(&mut refusals, "laptop", at(3_599)), "another peer is logged on its own");
        assert_eq!(refusals["desktop"].seen, at(3_599), "every attempt is still recorded");
        assert!(note_refusal(&mut refusals, "desktop", at(3_600)));
        assert!(!note_refusal(&mut refusals, "desktop", at(3_700)));
    }
}

// Unix only: the fake Mesh helper splices half-closed Unix sockets.
#[cfg(all(test, unix))]
#[path = "secrets_sync_tests.rs"]
mod secrets_sync_tests;

#[cfg(all(test, unix))]
#[path = "native_cli_mesh_tests.rs"]
mod native_cli_mesh_tests;

fn unavailable_sync() -> Failure {
    Failure::unavailable("gateway.sync_offline")
}

impl ReplicaService {
    pub(super) fn paired(&self) -> bool {
        self.settings.gateway_paired()
    }
    /// Peers holding a retained Mesh session, for negative-control assertions.
    #[cfg(test)]
    pub(super) fn retained_peer_ids(&self) -> Vec<String> {
        self.retained_peers.lock().keys().cloned().collect()
    }
    pub(super) async fn peer_identity(&self, transport: &str) -> Option<(String, bool)> {
        self.settings.gateway_peer_identity(transport).await
    }
    pub(super) async fn usage_machine_names(&self) -> BTreeMap<String, String> {
        self.settings.gateway_machine_names().await
    }
}

impl ReplicaService {
    pub(super) fn telemetry_peer_author<'a>(
        context: &'a super::telemetry::Context,
        peer: &str,
    ) -> Result<&'a str> {
        context
            .peers
            .get(peer)
            .map(String::as_str)
            .ok_or_else(|| failure(ReplicaError::Unauthorized))
    }
    /// Account existence is not credential authorization: a live signed envelope
    /// must include both caller and target, with no native/domain/fleet veto.
    fn telemetry_membership(
        db: &rusqlite::Connection,
        membership: &Authority,
        record: &noli_gateway::accounts::AccountRecord,
    ) -> Result<super::telemetry::Context> {
        use noli_gateway::accounts::SecretSyncScope;
        use noli_gateway::secrets_sync as sync;
        if record.sync != SecretSyncScope::Fleet {
            return Err(failure(ReplicaError::Unauthorized));
        }
        let mut recipients = std::collections::BTreeSet::new();
        let authorized = |author: &str| {
            author == membership.local_author
                || membership.author(author).ok().is_some_and(|member| {
                    domains::has_grant(db, &member.transport, Domain::Secrets).unwrap_or(false)
                })
        };
        let generation = if let Some(head) =
            sync::head(db, &membership.group, record.id.as_str()).map_err(failure)?
        {
            let revoked: std::collections::BTreeSet<_> = sync::revocations(db, membership, false)
                .map_err(failure)?
                .into_iter()
                .map(|(author, _)| author)
                .collect();
            if revoked.contains(&membership.local_author) {
                return Err(failure(ReplicaError::Unauthorized));
            }
            if !revoked.contains(&head.author) && authorized(&head.author) {
                recipients.insert(head.author.clone());
            }
            for recipient in head.recipients {
                if !revoked.contains(&recipient.instance_id) && authorized(&recipient.instance_id) {
                    recipients.insert(recipient.instance_id);
                }
            }
            if !recipients.contains(&membership.local_author) {
                return Err(failure(ReplicaError::Unauthorized));
            }
            Some(super::telemetry::Generation {
                author: head.author,
                version: head.version,
            })
        } else {
            // No shared generation exists yet. Only its native origin may do
            // local metadata work; stale remotely installed records cannot.
            if record.origin.as_str() != membership.local_author
                || sync::withdrawal(db, &membership.group, record.id.as_str())
                    .map_err(failure)?
                    .is_some()
            {
                return Err(failure(ReplicaError::Unauthorized));
            }
            None
        };
        let peers = membership
            .members
            .iter()
            .filter(|(_, member)| recipients.contains(&member.author))
            .filter(|(transport, _)| {
                domains::has_grant(db, transport, Domain::Secrets).unwrap_or(false)
            })
            .map(|(transport, member)| (transport.clone(), member.author.clone()))
            .collect();
        let mut keys = BTreeMap::from([(membership.local_author.clone(), membership.local_key)]);
        for member in membership
            .members
            .values()
            .filter(|member| recipients.contains(&member.author))
        {
            keys.insert(member.author.clone(), member.key);
        }
        Ok(super::telemetry::Context {
            group: membership.group.clone(),
            local: membership.local_author.clone(),
            generation,
            peers,
            keys,
        })
    }
    /// Metadata snapshots use the reader pool, not the credential mutation
    /// permit. Every subsequent reservation, adoption and apply revalidates.
    pub(super) async fn telemetry_read<T: Send + 'static>(
        &self,
        account: noli_gateway::ids::AccountId,
        op: impl FnOnce(
            &rusqlite::Connection,
            super::telemetry::Context,
            &noli_gateway::accounts::AccountRecord,
            bool,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        use noli_gateway::accounts::AccountStore;
        let service = self
            .telemetry
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(unavailable_sync)?;
        // Take memory-only account/policy inputs before leasing a SQL reader.
        let record = self
            .store
            .get(&account)
            .ok_or_else(|| failure(ReplicaError::Unauthorized))?;
        let eligible = service.enabled(&record)?;
        let cancel = self.cancel.clone();
        self.read_membership(move |db, membership| {
            if cancel.is_cancelled() {
                return Ok(Err(unavailable_sync()));
            }
            Ok(Self::telemetry_membership(db, membership, &record)
                .and_then(|context| op(db, context, &record, eligible)))
        })
        .await?
    }
    pub(super) async fn telemetry_with<T: Send + 'static>(
        &self,
        account: noli_gateway::ids::AccountId,
        op: impl FnOnce(
            &super::telemetry::Telemetry,
            &rusqlite::Connection,
            &super::telemetry::Context,
            &noli_gateway::accounts::AccountRecord,
            bool,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        #[cfg(test)]
        self.db_jobs
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let settings = self.settings.clone();
        let store = self.store.clone();
        let service = self
            .telemetry
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(unavailable_sync)?;
        let cancel = self.cancel.clone();
        let request = CancellationToken::new();
        let _request_guard = request.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            if cancel.is_cancelled() {
                return Err(unavailable_sync());
            }
            use noli_gateway::accounts::AccountStore;
            let accounts = store.clone();
            pinned_write(&settings, &store, move |db, state| {
                if request.is_cancelled() || cancel.is_cancelled() {
                    return Err(unavailable_sync());
                }
                // Try only while this writer job executes; never retain an
                // account mutex through queueing, network work or an await.
                let _account_guard = service.try_lock_account(&account)?;
                let record = accounts
                    .get(&account)
                    .ok_or_else(|| failure(ReplicaError::Unauthorized))?;
                let eligible = service.enabled(&record)?;
                let membership = authority(state)?;
                Self::telemetry_membership(db, &membership, &record)
                    .and_then(|context| op(&service, db, &context, &record, eligible))
            })
            .map_err(|_| unavailable_sync())?
        })
        .await
        .map_err(|_| unavailable_sync())?
    }
    pub(super) async fn telemetry_context(
        &self,
        account: noli_gateway::ids::AccountId,
    ) -> Result<super::telemetry::Context> {
        use noli_gateway::accounts::AccountStore;
        #[cfg(test)]
        self.db_jobs
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let settings = self.settings.clone();
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            settings.with_gateway_membership(|state| {
                let membership = authority(state)?;
                let record = store
                    .get(&account)
                    .ok_or_else(|| failure(ReplicaError::Unauthorized))?;
                store
                    .read_blocking(move |db| {
                        Ok(Self::telemetry_membership(db, &membership, &record))
                    })
                    .map_err(|_| unavailable_sync())?
            })
        })
        .await
        .map_err(|_| unavailable_sync())?
    }
    pub(super) async fn telemetry_local(
        &self,
        account: noli_gateway::ids::AccountId,
        payload: GatewaySyncPayload,
        now: i64,
    ) -> Result<GatewaySyncPayload> {
        if super::telemetry::read_only_inspection(&payload) {
            return self
                .telemetry_inspection(account, None, payload, Some(now))
                .await;
        }
        self.telemetry_with(account, move |service, db, context, record, eligible| {
            service.handle(db, context, record, &context.local, payload, now, eligible)
        })
        .await
    }
    pub(super) async fn telemetry_private_context(
        &self,
        record: &noli_gateway::accounts::AccountRecord,
    ) -> Result<super::telemetry::Context> {
        let identity = self
            .settings
            .identity()
            .await
            .map_err(|_| unavailable_sync())?;
        let local = identity.instance_id;
        if record.origin.as_str() != local
            || record.sync != noli_gateway::accounts::SecretSyncScope::ThisMachine
        {
            return Err(failure(ReplicaError::Unauthorized));
        }
        let bytes: [u8; 32] = STANDARD
            .decode(identity.public_key)
            .map_err(|_| failure(ReplicaError::Signature))?
            .try_into()
            .map_err(|_| failure(ReplicaError::Signature))?;
        let key = VerifyingKey::from_bytes(&bytes).map_err(|_| failure(ReplicaError::Signature))?;
        Ok(super::telemetry::Context {
            group: format!("telemetry.private.{local}"),
            local: local.clone(),
            generation: None,
            peers: BTreeMap::new(),
            keys: BTreeMap::from([(local, key)]),
        })
    }
    /// Applies a fleet member's quota reading under the current membership:
    /// a signed probe result (`passive: false`, applied whenever this machine
    /// accepts results for the account, whether or not it reads usage itself)
    /// or a peer's header-derived observation (`passive: true`, any
    /// fleet-shared Claude account). Newer readings always win.
    pub(super) async fn telemetry_apply_as(
        &self,
        account: noli_gateway::ids::AccountId,
        generation: Option<super::telemetry::Generation>,
        owner: String,
        probe: Arc<noli_gateway::quota::probe::ProbeWorker>,
        snapshot: noli_gateway::quota::probe::ProbeSnapshot,
        passive: bool,
    ) -> Result<()> {
        let settings = self.settings.clone();
        let store = self.store.clone();
        let cancel = self.cancel.clone();
        let service = self
            .telemetry
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(unavailable_sync)?;
        let request = CancellationToken::new();
        let _request_guard = request.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            // Registration (not the settings lock) spans the check and the
            // quota write, so a revoke cannot land between them. The quota
            // write is its own writer job (it coordinates with the quota cache),
            // so this registration can include a writer-queue wait: that delays
            // only a concurrent revoke's return, never settings readers.
            settings.with_gateway_membership(|state| {
                if request.is_cancelled() || cancel.is_cancelled() {
                    return Err(unavailable_sync());
                }
                let membership = authority(state)?;
                use noli_gateway::accounts::AccountStore;
                let record = store
                    .get(&account)
                    .ok_or_else(|| failure(ReplicaError::Unauthorized))?;
                probe
                    .observe_fenced(&record, snapshot, move |db| {
                        use noli_gateway::store::StoreError;
                        if request.is_cancelled() || cancel.is_cancelled() {
                            return Err(StoreError::Closed);
                        }
                        let guard = service
                            .try_lock_account(&account)
                            .map_err(|_| StoreError::Closed)?;
                        let current = store.get(&account).ok_or(StoreError::NotFound)?;
                        let eligible = if passive {
                            current.family == noli_gateway::provider::ProviderFamily::Anthropic
                                && current.sync == noli_gateway::accounts::SecretSyncScope::Fleet
                        } else {
                            service.accepts(&current).map_err(|_| StoreError::Closed)?
                        };
                        if !eligible {
                            return Err(StoreError::Closed);
                        }
                        let context = Self::telemetry_membership(db, &membership, &current)
                            .map_err(|_| StoreError::Closed)?;
                        if context.generation != generation
                            || !(owner == context.local
                                || context.peers.values().any(|author| author == &owner))
                        {
                            return Err(StoreError::Closed);
                        }
                        Ok(Some(guard))
                    })
                    .map_err(|_| unavailable_sync())
            })
        })
        .await
        .map_err(|_| unavailable_sync())?
    }
    /// The peer's retained Mesh connection: the replica session's when it runs,
    /// otherwise one dialled once and retained (incoming-only controllers run no
    /// outgoing session) until unpaired, superseded or shut down. Telemetry votes
    /// and credential recovery reuse it rather than redialling per call.
    fn retained_connection(&self, peer: &str, label: &str, client: &str) -> Result<RetainedPeer> {
        let mut peers = self.retained_peers.lock();
        if let Some(retained) = peers.get(peer) {
            return Ok(retained.clone());
        }
        let runtime = self.runtime.upgrade().ok_or_else(unavailable_sync)?;
        let mesh = runtime
            .native_mesh
            .lock()
            .clone()
            .ok_or_else(unavailable_sync)?;
        let machine = noli_client::Machine {
            id: peer.into(),
            label: label.into(),
            name_override: None,
            hostname: None,
            transport: noli_client::TransportSpec::Mesh {
                instance_id: peer.into(),
            },
        };
        let connection = Arc::new(noli_client::ServerConnection::start(
            machine,
            Arc::new(noli_client::MeshTunnel::new(mesh, peer.into())),
            noli_client::ConnectOptions::new(noli_wire::ClientInfo {
                name: client.into(),
                version: crate::SERVER_VERSION.into(),
                device: runtime.identity().server_id.clone(),
                kind: None,
            }),
        ));
        let lifetime = self.cancel.child_token();
        let retained = RetainedPeer {
            connection: connection.clone(),
            lifetime: lifetime.clone(),
        };
        peers.insert(peer.into(), retained.clone());
        tokio::spawn(async move {
            lifetime.cancelled().await;
            connection.shutdown().await;
        });
        Ok(retained)
    }

    /// Records whether `peer` accepts gated policy fields, probed once per
    /// session connection. A failed probe forgets the peer (fail closed)
    /// without failing the session; an older peer answers it as invalid.
    async fn negotiate_policy(&self, connection: &noli_client::ServerConnection, peer: &str) {
        let probe = sync_payload(&PolicyCapabilities { gateway_policy_capabilities: 1 });
        let supported = match probe {
            Ok(payload) => match tokio::time::timeout(
                Duration::from_secs(45),
                connection.call(UiCommand::GatewaySync { payload }, None),
            )
            .await
            {
                Ok(Ok(UiCommandResult::GatewaySync(reply))) => Some(
                    serde_json::from_value::<PolicyCapabilities>(reply.0)
                        .is_ok_and(|reply| reply.gateway_policy_capabilities == 1),
                ),
                Ok(Err(error)) if error.code == "gateway.sync_invalid" => Some(false),
                _ => None,
            },
            Err(_) => None,
        };
        let mut capable = self.policy_capable.lock();
        match supported {
            Some(supported) => capable.insert(peer.to_owned(), supported),
            None => capable.remove(peer),
        };
    }

    /// Peer transports known to accept gated policy fields; see `PolicyCapabilities`.
    pub(super) fn policy_capable(&self) -> Arc<parking_lot::Mutex<BTreeMap<String, bool>>> {
        self.policy_capable.clone()
    }

    /// Asks the machine `holder` (a Gateway author) to renew a fleet forge
    /// credential or hand over its renewal right, over its retained Mesh
    /// connection. A connection that does not answer the capability probe (an
    /// older peer) is never asked: `None`. The holder may probe the forge first.
    pub(super) async fn forge_renewal(
        &self,
        holder: &str,
        account_id: &str,
        epoch: u64,
    ) -> Result<Option<super::secrets_sync::ForgeRenewalDecision>> {
        let transport = authority(&self.settings.gateway_membership())?
            .author(holder)
            .map_err(failure)?
            .transport
            .clone();
        let retained =
            self.retained_connection(&transport, "Credential renewal peer", RECOVERY_CLIENT)?;
        let request = sync_payload(&ForgeRenewalRequest {
            forge_renewal: 1,
            account_id: account_id.into(),
            epoch,
        })?;
        let work = async {
            let mut state = retained.connection.watch();
            while !matches!(
                retained.connection.state(),
                noli_client::ConnectionState::Connected { .. }
            ) {
                state.changed().await.map_err(|_| unavailable_sync())?;
            }
            let identity = Arc::as_ptr(&retained.connection) as usize;
            let known = self
                .forge_renewal_peers
                .lock()
                .get(&transport)
                .filter(|(connection, _)| *connection == identity)
                .map(|(_, supported)| *supported);
            let supported = match known {
                Some(supported) => supported,
                None => {
                    let probe = sync_payload(&ForgeRenewalCapabilities {
                        forge_renewal_capabilities: 1,
                    })?;
                    let supported = match retained
                        .connection
                        .call_connected(UiCommand::GatewaySync { payload: probe }, None)
                        .await
                    {
                        Ok(UiCommandResult::GatewaySync(reply)) => {
                            serde_json::from_value::<ForgeRenewalCapabilities>(reply.0)
                                .is_ok_and(|reply| reply.forge_renewal_capabilities == 1)
                        }
                        Err(error) if error.code == "gateway.sync_invalid" => false,
                        _ => return Err(unavailable_sync()),
                    };
                    self.forge_renewal_peers
                        .lock()
                        .insert(transport.clone(), (identity, supported));
                    supported
                }
            };
            if !supported {
                return Ok(None);
            }
            match retained
                .connection
                .call_connected(UiCommand::GatewaySync { payload: request }, None)
                .await
            {
                Ok(UiCommandResult::GatewaySync(reply)) => {
                    let reply: ForgeRenewalReply = serde_json::from_value(reply.0)
                        .map_err(|_| failure(ReplicaError::Invalid))?;
                    if reply.forge_renewal != 1 {
                        return Err(failure(ReplicaError::Invalid));
                    }
                    Ok(Some(reply.decision))
                }
                _ => Err(unavailable_sync()),
            }
        };
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(unavailable_sync()),
            _ = retained.lifetime.cancelled() => Err(unavailable_sync()),
            // Bounds the holder's forge probe as well as both round trips.
            result = tokio::time::timeout(Duration::from_secs(30), work) => result.unwrap_or_else(|_| Err(unavailable_sync())),
        }
    }

    pub(super) fn telemetry_call_error(error: noli_ui_api::UiError) -> Failure {
        if error.class == noli_ui_api::ErrorClass::Input
            && error.code == "gateway.telemetry_invalid"
        {
            Failure::input("gateway.telemetry_invalid", "Telemetry metadata rejected.")
        } else {
            Failure::other(
                error.class,
                "gateway.telemetry_remote_error",
                "Telemetry request rejected by peer.",
            )
        }
    }

    pub(super) async fn telemetry_pin(
        &self,
        peer: &str,
        account: noli_gateway::ids::AccountId,
        generation: Option<super::telemetry::Generation>,
    ) -> Result<TelemetryPeer> {
        let context = self.telemetry_context(account).await?;
        if context.generation != generation
            || !context.peers.contains_key(peer)
            || self.cancel.is_cancelled()
        {
            return Err(failure(ReplicaError::Unauthorized));
        }
        #[cfg(test)]
        {
            let target = self.telemetry_peers.lock().get(peer).cloned();
            if let Some(target) = target {
                let caller = self
                    .settings
                    .identity()
                    .await
                    .map_err(|_| unavailable_sync())?
                    .instance_id;
                return Ok(TelemetryPeer::Direct { target, caller });
            }
        }
        let retained = self.retained_connection(peer, "Telemetry peer", TELEMETRY_CLIENT)?;
        let work = async {
            let mut state = retained.connection.watch();
            while !matches!(
                retained.connection.state(),
                noli_client::ConnectionState::Connected { .. }
            ) {
                state.changed().await.map_err(|_| unavailable_sync())?;
            }
            let commands = retained
                .connection
                .pin_commands()
                .map_err(|_| unavailable_sync())?;
            Ok(TelemetryPeer::Remote {
                commands,
                lifetime: retained.lifetime.clone(),
            })
        };
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(unavailable_sync()),
            _ = retained.lifetime.cancelled() => Err(unavailable_sync()),
            result = tokio::time::timeout(Duration::from_secs(15), work) => result.map_err(|_| unavailable_sync())?,
        }
    }
    pub(super) async fn telemetry_send(
        &self,
        peer: &str,
        session: &TelemetryPeer,
        payload: GatewaySyncPayload,
    ) -> Result<GatewaySyncPayload> {
        let account = payload
            .0
            .get("account_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| failure(ReplicaError::Invalid))?;
        let generation: Option<super::telemetry::Generation> = serde_json::from_value(
            payload
                .0
                .get("generation")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
        .map_err(|_| failure(ReplicaError::Invalid))?;
        let context = self
            .telemetry_context(noli_gateway::ids::AccountId::new(account))
            .await?;
        if context.generation != generation
            || !context.peers.contains_key(peer)
            || self.cancel.is_cancelled()
        {
            return Err(failure(ReplicaError::Unauthorized));
        }
        let work = async {
            match session {
                #[cfg(test)]
                TelemetryPeer::Direct { target, caller } => {
                    let target = target.upgrade().ok_or_else(unavailable_sync)?;
                    Box::pin(target.exchange(caller.clone(), payload)).await
                }
                TelemetryPeer::Remote { commands, lifetime } => tokio::select! {
                    biased;
                    _ = lifetime.cancelled() => Err(unavailable_sync()),
                    result = commands.call_connected(UiCommand::GatewaySync { payload }, None) => match result {
                        Ok(UiCommandResult::GatewaySync(payload)) => Ok(payload),
                        Ok(_) => Err(unavailable_sync()),
                        Err(error) => Err(Self::telemetry_call_error(error)),
                    },
                },
            }
        };
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(unavailable_sync()),
            result = tokio::time::timeout(Duration::from_secs(15), work) => result.map_err(|_| unavailable_sync())?,
        }
    }
    pub(super) async fn telemetry_sign(
        &self,
        expected: super::telemetry::Context,
        account: noli_gateway::ids::AccountId,
        bytes: Vec<u8>,
    ) -> Result<String> {
        let settings = self.settings.clone();
        let store = self.store.clone();
        let cancel = self.cancel.clone();
        tokio::task::spawn_blocking(move || {
            use ed25519_dalek::Signer;
            use noli_gateway::accounts::{AccountStore, SecretSyncScope};
            settings.with_gateway_membership(|state| {
                if cancel.is_cancelled() {
                    return Err(unavailable_sync());
                }
                let membership = authority(state)?;
                let record = store
                    .get(&account)
                    .ok_or_else(|| failure(ReplicaError::Unauthorized))?;
                if record.sync == SecretSyncScope::Fleet {
                    let current = store
                        .read_blocking(move |db| {
                            Ok(Self::telemetry_membership(db, &membership, &record))
                        })
                        .map_err(|_| unavailable_sync())??;
                    if current.generation != expected.generation || current.peers != expected.peers
                    {
                        return Err(failure(ReplicaError::Unauthorized));
                    }
                } else if record.origin.as_str() != expected.local {
                    return Err(failure(ReplicaError::Unauthorized));
                }
                let signer = state
                    .signer()
                    .map_err(|_| failure(ReplicaError::Signature))?;
                Ok(STANDARD.encode(signer.sign(&bytes).to_bytes()))
            })
        })
        .await
        .map_err(|_| unavailable_sync())?
    }
}

/// `credential_refresh` v1: a fleet follower about to use an account whose
/// Claude token is inside the native lazy threshold (or was rejected by
/// inference) asks the refresh-lease holder to renew it. Carries only the
/// account id and the follower's observed signed credential generation; the
/// rotation itself arrives through ordinary secrets sync. Older peers reject
/// the unknown payload, which the follower treats as "no refresh".
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialRefreshRequest {
    credential_refresh: u32,
    account_id: String,
    generation: super::telemetry::Generation,
    rejected: bool,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialRefreshReply {
    credential_refresh: u32,
    /// Newer material may now be pulled from the holder.
    pull: bool,
}
/// Covers the holder's single 30 s token POST, its publication and one pull.
const CREDENTIAL_REFRESH_WAIT: Duration = Duration::from_secs(45);

impl ReplicaService {
    /// Follower side: ask `holder` (a credential author) and, when it reports
    /// newer material, pull it over the same retained connection.
    pub(super) async fn credential_refresh(
        &self,
        account: noli_gateway::ids::AccountId,
        holder: String,
        rejected: bool,
    ) -> Result<bool> {
        use noli_gateway::accounts::AccountStore;
        let record = self
            .store
            .get(&account)
            .ok_or_else(|| failure(ReplicaError::Unauthorized))?;
        let (context, transport) = self
            .read_membership(move |db, membership| {
                let transport = membership
                    .author(&holder)
                    .ok()
                    .map(|member| member.transport.clone());
                Ok(Self::telemetry_membership(db, membership, &record)
                    .map(|context| (context, transport)))
            })
            .await??;
        let (Some(generation), Some(transport)) = (context.generation, transport) else {
            return Ok(false);
        };
        if !context.peers.contains_key(&transport) || self.cancel.is_cancelled() {
            return Ok(false);
        }
        let payload = sync_payload(&CredentialRefreshRequest {
            credential_refresh: 1,
            account_id: account.to_string(),
            generation,
            rejected,
        })?;
        let retained = self.retained_connection(&transport, "Credential peer", RECOVERY_CLIENT)?;
        // Boxed: the mesh HTTP/2 call and pull would otherwise be inlined into
        // every credential access future and exceed the trait solver's depth.
        let work: std::pin::Pin<Box<dyn Future<Output = Result<bool>> + Send + '_>> =
            Box::pin(async {
                let mut state = retained.connection.watch();
                while !matches!(
                    retained.connection.state(),
                    noli_client::ConnectionState::Connected { .. }
                ) {
                    state.changed().await.map_err(|_| unavailable_sync())?;
                }
                let UiCommandResult::GatewaySync(reply) = retained
                    .connection
                    .call(UiCommand::GatewaySync { payload }, None)
                    .await
                    .map_err(|_| unavailable_sync())?
                else {
                    return Err(failure(ReplicaError::Invalid));
                };
                let reply: CredentialRefreshReply =
                    serde_json::from_value(reply.0).map_err(|_| failure(ReplicaError::Invalid))?;
                if reply.credential_refresh != 1 {
                    return Err(failure(ReplicaError::Invalid));
                }
                if reply.pull {
                    self.pull_peer(&retained.connection, &transport).await?;
                }
                Ok(reply.pull)
            });
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(unavailable_sync()),
            _ = retained.lifetime.cancelled() => Err(unavailable_sync()),
            result = tokio::time::timeout(CREDENTIAL_REFRESH_WAIT, work) => result.map_err(|_| unavailable_sync())?,
        }
    }

    /// Holder side, for the authenticated transport `peer`. Refreshes (single
    /// flight, native threshold unless `rejected`) only while this machine
    /// holds the lease and its signed head is the generation the peer saw.
    async fn credential_refresh_handle(
        &self,
        peer: String,
        payload: GatewaySyncPayload,
    ) -> Result<GatewaySyncPayload> {
        use noli_gateway::accounts::AccountStore;
        let request: CredentialRefreshRequest =
            serde_json::from_value(payload.0).map_err(|_| failure(ReplicaError::Invalid))?;
        if request.credential_refresh != 1 || uuid::Uuid::parse_str(&request.account_id).is_err() {
            return Err(failure(ReplicaError::Invalid));
        }
        let account = noli_gateway::ids::AccountId::new(&request.account_id);
        let record = self
            .store
            .get(&account)
            .ok_or_else(|| failure(ReplicaError::Unauthorized))?;
        let context = self
            .read_membership(move |db, membership| {
                Ok(Self::telemetry_membership(db, membership, &record))
            })
            .await??;
        if !context.peers.contains_key(&peer) {
            return Err(failure(ReplicaError::Unauthorized));
        }
        let reply = |pull| {
            sync_payload(&CredentialRefreshReply {
                credential_refresh: 1,
                pull,
            })
        };
        if context.generation.as_ref() != Some(&request.generation) {
            // A different signed head exists here: the peer should pull it.
            return reply(context.generation.is_some());
        }
        let secrets = self.secrets.get().cloned().ok_or_else(unavailable_sync)?;
        if !noli_gateway::auth::RefreshGate::may_refresh(&*secrets, &account) {
            return reply(false);
        }
        reply(secrets.refresh_for_peer(&account, request.rejected).await)
    }
}

// Unix only: the disposable Mesh fixture serves real control IPC on Unix
// sockets with SIGTERM handling and process groups.
#[cfg(all(unix, any(test, feature = "snapshot-profile")))]
#[path = "../native_peer_tests.rs"]
pub mod native_peer_tests;
