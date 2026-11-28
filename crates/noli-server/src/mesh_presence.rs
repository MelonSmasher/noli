//! What this server observed of each paired Mesh controller (noli#325).
//!
//! The Mesh helper's status says who may control this machine, but not what
//! each controller is: a phone and a desktop look the same in its grants.
//! This records, per controller application key, what its latest
//! authenticated connection presented (client kind and client) and when it
//! was last connected, and derives each controller's role fail-closed for
//! `mesh.controllers`.
//!
//! These records only describe devices in the owner's list. They never feed
//! authorization or fleet-sync admission, and the kind is self-declared. The
//! application key is the device, so a key paired again is the same device
//! and keeps its record. An observation is made when the connection is
//! admitted, which the helper allows only for a currently paired key, so
//! nothing is recorded for a connection that already closed.
//!
//! [`MeshPresence::reconcile`] deletes records of keys that are no longer
//! paired (revoke, reset). Those changes happen in the helper (from the
//! desktop app or `noli-server mesh`), not in this process, and the helper
//! sends no change notification, so reconciliation runs with every Mesh status
//! this server reads: each controller connection, `mesh.controllers`, and the
//! fleet replica loop when Gateway storage is available. A list always
//! reconciles first, so it never shows an unpaired key.
//!
//! The record is small (one entry per paired controller) and persisted to
//! `mesh-controllers.json` in the data directory, so a restart doesn't turn
//! every phone back into an unknown device. Writes happen only when an
//! observation changes, when a connection closes and when reconciliation
//! deletes a record; they coalesce and run off the async workers.
//! [`MeshPresence::close`] ends them when the server shuts down, before it
//! gives up the data directory: a save still running finishes first, the
//! controllers still connected are recorded as last seen then, and nothing
//! is written after it returns.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use noli_ui_api::{self as ui, ClientKind, MeshControllerView, MeshPeerRole};
use noli_wire::ClientInfo;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::runtime::{Failure, Result, Runtime};

const FILE: &str = "mesh-controllers.json";
/// Entries are created only by authenticated connections, which need a
/// grant, and unpaired keys are deleted on reconciliation. The bound keeps a
/// host whose helper is never reachable from growing.
const MAX_ENTRIES: usize = 256;
/// Reconciling after a connection is a local helper call; past this it waits
/// for the next status read.
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// A controller's role from what this machine can prove. Server ingress is
/// observed, not claimed: Mesh Core lists a peer only after its discovery
/// endpoint answered over a TLS session bound to that same application key,
/// and a controller-only node never listens. So ingress wins over anything a
/// client says about itself. Without it, only a controller that presented
/// itself as Noli Mobile is client-only; everything else stays unknown.
/// Names never decide: two devices can share one.
pub(crate) fn controller_role(
    status: &noli_mesh::MeshStatus,
    controller_id: &str,
    kind: Option<ClientKind>,
) -> MeshPeerRole {
    let serves = status.peers.iter().any(|peer| peer.instance_id == controller_id)
        || status.servers.iter().any(|server| server.instance_id == controller_id);
    match (serves, kind) {
        (true, _) => MeshPeerRole::ServerCapable,
        (false, Some(ClientKind::Mobile)) => MeshPeerRole::ClientOnly,
        (false, Some(ClientKind::Desktop) | None) => MeshPeerRole::Unknown,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    kind: Option<ClientKind>,
    client: Option<String>,
    last_seen_ms: Option<i64>,
}

#[derive(Debug, Default)]
struct Entry {
    record: Record,
    /// Open authenticated connections.
    live: u32,
    /// [`MeshPresence::revision`] at its latest admission; a status snapshot
    /// taken before it can't prune it.
    revision: u64,
}

pub(crate) struct MeshPresence {
    path: PathBuf,
    entries: Mutex<BTreeMap<String, Entry>>,
    /// A save is queued; changes made before it snapshots ride along.
    queued: AtomicBool,
    /// Bumped by every admission. A status read captures it first.
    revision: AtomicU64,
    /// Held while snapshotting and writing, so saves land in snapshot order.
    write: Mutex<()>,
    /// Set by [`Self::close`] under `write`: no save writes after it.
    closed: AtomicBool,
    #[cfg(test)]
    saves: std::sync::atomic::AtomicUsize,
}

/// Keeps a controller connected; dropping it records when it was last seen.
pub(crate) struct PresenceGuard {
    presence: Arc<MeshPresence>,
    controller_id: String,
}

impl Drop for PresenceGuard {
    fn drop(&mut self) {
        let now = crate::rpc::now_ms();
        {
            let mut entries = self.presence.entries.lock();
            // Deleted meanwhile: the key was unpaired, and stays forgotten.
            let Some(entry) = entries.get_mut(&self.controller_id) else { return };
            entry.live = entry.live.saturating_sub(1);
            entry.record.last_seen_ms = Some(now);
        }
        self.presence.save();
    }
}

impl MeshPresence {
    /// Loads the saved record. An unreadable one is replaced, not fatal:
    /// it only describes devices, it never grants anything.
    pub(crate) fn load(data_dir: &std::path::Path) -> Arc<Self> {
        let path = data_dir.join(FILE);
        let saved = match noli_platform::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<BTreeMap<String, Record>>(&bytes).unwrap_or_else(|_| {
                tracing::warn!("Ignoring an unreadable Mesh controller record");
                BTreeMap::new()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(_) => {
                tracing::warn!("Mesh controller record unavailable; starting empty");
                BTreeMap::new()
            }
        };
        let entries = saved.into_iter().take(MAX_ENTRIES).map(|(id, record)| (id, Entry { record, ..Entry::default() })).collect();
        Arc::new(Self {
            path,
            entries: Mutex::new(entries),
            queued: AtomicBool::new(false),
            revision: AtomicU64::new(0),
            write: Mutex::new(()),
            closed: AtomicBool::new(false),
            #[cfg(test)]
            saves: Default::default(),
        })
    }

    /// Records an admitted Mesh connection from `controller_id` and what it
    /// presented. `client` is `None` for internal peer clients (replication,
    /// telemetry), which count as presence but don't describe the device; a
    /// client presenting no kind keeps the kind presented earlier.
    pub(crate) fn connected(self: &Arc<Self>, controller_id: &str, client: Option<&ClientInfo>) -> PresenceGuard {
        let changed = {
            let mut entries = self.entries.lock();
            if !entries.contains_key(controller_id) && entries.len() >= MAX_ENTRIES {
                // Drop the longest-unseen idle entry; a live one is in use.
                let oldest = entries.iter().filter(|(_, entry)| entry.live == 0)
                    .min_by_key(|(_, entry)| entry.record.last_seen_ms.unwrap_or(i64::MIN)).map(|(id, _)| id.clone());
                if let Some(oldest) = oldest { entries.remove(&oldest); }
            }
            let entry = entries.entry(controller_id.to_owned()).or_default();
            entry.live += 1;
            entry.revision = self.revision.fetch_add(1, Ordering::AcqRel) + 1;
            let before = entry.record.clone();
            if let Some(client) = client {
                if client.kind.is_some() { entry.record.kind = client.kind; }
                entry.record.client = Some(format!("{} {} on {}", client.name, client.version, client.device));
            }
            entry.record != before
        };
        if changed { self.save(); }
        PresenceGuard { presence: self.clone(), controller_id: controller_id.to_owned() }
    }

    /// The admission revision a status read captures before asking the
    /// helper, for [`Self::reconcile`].
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Deletes the records of keys a status snapshot no longer lists as
    /// paired. `since` is [`Self::revision`] captured before the snapshot was
    /// requested: a key admitted after that (paired after the snapshot was
    /// taken) is kept, so a stale read can't prune a fresh admission.
    pub(crate) fn reconcile(self: &Arc<Self>, status: &noli_mesh::MeshStatus, since: u64) {
        let changed = {
            let mut entries = self.entries.lock();
            let before = entries.len();
            entries.retain(|id, entry| entry.revision > since || status.controllers.iter().any(|controller| &controller.controller_id == id));
            entries.len() != before
        };
        if changed { self.save(); }
    }

    /// Every controller in `status`, in its order, with what was observed of
    /// it. `since` is as for [`Self::reconcile`].
    pub(crate) fn views(self: &Arc<Self>, status: &noli_mesh::MeshStatus, since: u64) -> Vec<MeshControllerView> {
        self.reconcile(status, since);
        let entries = self.entries.lock();
        status.controllers.iter().map(|controller| {
            let entry = entries.get(&controller.controller_id);
            let kind = entry.and_then(|entry| entry.record.kind);
            MeshControllerView {
                controller_id: controller.controller_id.clone(),
                role: controller_role(status, &controller.controller_id, kind),
                kind,
                client: entry.and_then(|entry| entry.record.client.clone()),
                connected: entry.is_some_and(|entry| entry.live > 0),
                last_seen_ms: entry.and_then(|entry| entry.record.last_seen_ms),
            }
        }).collect()
    }

    /// Queues one save of the latest state on the blocking pool.
    fn save(self: &Arc<Self>) {
        if self.closed.load(Ordering::Acquire) || self.queued.swap(true, Ordering::AcqRel) { return; }
        let this = self.clone();
        let write = move || this.write_now();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => { handle.spawn_blocking(write); }
            Err(_) => write(),
        }
    }

    fn write_now(&self) {
        let _write = self.write.lock();
        // Closed while this save waited: the final write already has its state.
        if self.closed.load(Ordering::Acquire) { return; }
        self.write_locked();
    }

    /// Writes the current state; the caller holds `write`.
    fn write_locked(&self) {
        self.queued.store(false, Ordering::Release);
        let snapshot: BTreeMap<String, Record> = self.entries.lock().iter().map(|(id, entry)| (id.clone(), entry.record.clone())).collect();
        let Ok(bytes) = serde_json::to_vec(&snapshot) else { return };
        if crate::paths::write_atomic(&self.path, &bytes, 0o600).is_err() {
            tracing::warn!("Could not save the Mesh controller record");
        }
        #[cfg(test)]
        self.saves.fetch_add(1, Ordering::Relaxed);
    }

    /// Ends persistence for shutdown. Waits for a save that is writing,
    /// records every controller still connected as last seen now, and writes
    /// once more if anything is unsaved. Saves queued earlier, and every
    /// change after this (connections closing, reconciliation), write
    /// nothing, so the record is settled once this returns.
    pub(crate) async fn close(self: &Arc<Self>) {
        let this = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _write = this.write.lock();
            if this.closed.swap(true, Ordering::AcqRel) { return; }
            let now = crate::rpc::now_ms();
            let mut stamped = false;
            for entry in this.entries.lock().values_mut().filter(|entry| entry.live > 0) {
                entry.record.last_seen_ms = Some(now);
                stamped = true;
            }
            if stamped || this.queued.load(Ordering::Acquire) { this.write_locked(); }
        }).await;
    }
}

impl Runtime {
    /// `mesh.controllers`: this machine's controllers and their roles.
    pub(crate) async fn mesh_controllers(&self) -> Result<Vec<MeshControllerView>> {
        let client = self.native_mesh.lock().clone()
            .ok_or_else(|| Failure::other(ui::ErrorClass::Unavailable, "mesh.unavailable", "Noli Mesh isn't running on this machine."))?;
        let since = self.mesh_presence.revision();
        let status = client.status().await
            .map_err(|_| Failure::other(ui::ErrorClass::Unavailable, "mesh.offline", "The Noli Mesh helper is unavailable."))?;
        Ok(self.mesh_presence.views(&status, since))
    }

    /// Deletes records of unpaired keys beside a new controller connection,
    /// never in front of it.
    pub(crate) fn reconcile_mesh_presence(self: &Arc<Self>) {
        let Some(mesh) = self.native_mesh.lock().clone() else { return };
        let presence = self.mesh_presence.clone();
        tokio::spawn(async move {
            let since = presence.revision();
            if let Ok(Ok(status)) = tokio::time::timeout(STATUS_TIMEOUT, mesh.status()).await { presence.reconcile(&status, since); }
        });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const PHONE: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const DESKTOP: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const SERVER: &str = "3333333333333333333333333333333333333333333333333333333333333333";

    fn status() -> noli_mesh::MeshStatus {
        let mut status = noli_mesh::MeshStatus::disabled();
        status.peers.push(noli_mesh::MeshPeer { peer_id: "node-d".into(), instance_id: DESKTOP.into(), name: "Studio".into(), online: false, paired: false });
        status.servers.push(noli_mesh::PairedServer { instance_id: SERVER.into(), peer_id: "node-s".into(), name: "Rack".into() });
        for id in [PHONE, DESKTOP, SERVER] {
            status.controllers.push(noli_mesh::Controller { controller_id: id.into(), name: "Same name".into(), created_ms: 1, generation: "g1".into() });
        }
        status
    }

    fn revoked() -> noli_mesh::MeshStatus {
        let mut status = status();
        status.controllers.retain(|controller| controller.controller_id != PHONE);
        status
    }

    fn client(kind: Option<ClientKind>) -> ClientInfo {
        ClientInfo { name: "Noli".into(), version: "1".into(), device: "Pixel".into(), kind }
    }

    async fn flushed(presence: &MeshPresence) {
        while presence.queued.load(Ordering::Acquire) { tokio::task::yield_now().await; }
        drop(presence.write.lock());
    }

    fn saved(dir: &std::path::Path) -> BTreeMap<String, Record> {
        std::fs::read(dir.join(FILE)).map(|bytes| serde_json::from_slice(&bytes).unwrap()).unwrap_or_default()
    }

    #[test]
    fn server_ingress_wins_and_only_mobile_is_client_only() {
        let status = status();
        // Discovered or paired as a server: ingress was observed, even if
        // the controller claims to be a phone.
        assert_eq!(controller_role(&status, DESKTOP, Some(ClientKind::Mobile)), MeshPeerRole::ServerCapable);
        assert_eq!(controller_role(&status, SERVER, None), MeshPeerRole::ServerCapable);
        assert_eq!(controller_role(&status, PHONE, Some(ClientKind::Mobile)), MeshPeerRole::ClientOnly);
        // A desktop this machine hasn't reached, and any silent controller,
        // are unknown: nothing proves them a server or a phone.
        assert_eq!(controller_role(&status, PHONE, Some(ClientKind::Desktop)), MeshPeerRole::Unknown);
        assert_eq!(controller_role(&status, PHONE, None), MeshPeerRole::Unknown);
        // Identity is the application key, never the name.
        let mut renamed = status.clone();
        renamed.peers[0].name = "Same name".into();
        renamed.peers[0].instance_id = SERVER.into();
        assert_eq!(controller_role(&renamed, DESKTOP, None), MeshPeerRole::Unknown);
    }

    #[tokio::test]
    async fn views_carry_kind_presence_and_role_and_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let presence = MeshPresence::load(dir.path());
        let views = presence.views(&status(), presence.revision());
        assert!(views.iter().all(|view| view.kind.is_none() && !view.connected && view.last_seen_ms.is_none()));
        assert_eq!(views.iter().map(|view| view.role).collect::<Vec<_>>(), [MeshPeerRole::Unknown, MeshPeerRole::ServerCapable, MeshPeerRole::ServerCapable]);

        let guard = presence.connected(PHONE, Some(&client(Some(ClientKind::Mobile))));
        let phone = presence.views(&status(), presence.revision()).remove(0);
        assert_eq!((phone.role, phone.kind, phone.connected), (MeshPeerRole::ClientOnly, Some(ClientKind::Mobile), true));
        assert_eq!(phone.client.as_deref(), Some("Noli 1 on Pixel"));
        drop(guard);
        flushed(&presence).await;
        let phone = presence.views(&status(), presence.revision()).remove(0);
        assert!(!phone.connected && phone.last_seen_ms.is_some());

        let restarted = MeshPresence::load(dir.path());
        let phone = restarted.views(&status(), restarted.revision()).remove(0);
        assert_eq!((phone.role, phone.kind, phone.connected), (MeshPeerRole::ClientOnly, Some(ClientKind::Mobile), false));
        assert!(phone.last_seen_ms.is_some());
    }

    #[tokio::test]
    async fn internal_and_kindless_connections_keep_the_presented_kind() {
        let dir = tempfile::tempdir().unwrap();
        let presence = MeshPresence::load(dir.path());
        drop(presence.connected(PHONE, Some(&client(Some(ClientKind::Mobile)))));
        drop(presence.connected(PHONE, None));
        drop(presence.connected(PHONE, Some(&client(None))));
        let phone = presence.views(&status(), presence.revision()).remove(0);
        assert_eq!((phone.role, phone.kind), (MeshPeerRole::ClientOnly, Some(ClientKind::Mobile)));
        assert_eq!(phone.client.as_deref(), Some("Noli 1 on Pixel"));
    }

    #[tokio::test]
    async fn an_unchanged_connection_writes_only_when_it_closes() {
        let dir = tempfile::tempdir().unwrap();
        let presence = MeshPresence::load(dir.path());
        drop(presence.connected(PHONE, Some(&client(Some(ClientKind::Mobile)))));
        flushed(&presence).await;
        let before = presence.saves.load(Ordering::Relaxed);
        let guard = presence.connected(PHONE, Some(&client(Some(ClientKind::Mobile))));
        flushed(&presence).await;
        assert_eq!(presence.saves.load(Ordering::Relaxed), before, "an unchanged connect writes nothing");
        presence.views(&status(), presence.revision());
        presence.reconcile(&status(), presence.revision());
        flushed(&presence).await;
        assert_eq!(presence.saves.load(Ordering::Relaxed), before, "reconciling unchanged grants writes nothing");
        drop(guard);
        flushed(&presence).await;
        assert_eq!(presence.saves.load(Ordering::Relaxed), before + 1);
    }

    /// Revoking a controller, the last one, or resetting Mesh deletes the
    /// records on reconciliation alone; nobody has to open the settings page.
    #[tokio::test]
    async fn revoke_and_reset_prune_without_listing() {
        let dir = tempfile::tempdir().unwrap();
        let presence = MeshPresence::load(dir.path());
        drop(presence.connected(PHONE, Some(&client(Some(ClientKind::Mobile)))));
        drop(presence.connected(DESKTOP, Some(&client(Some(ClientKind::Desktop)))));
        flushed(&presence).await;
        assert_eq!(saved(dir.path()).len(), 2);

        presence.reconcile(&revoked(), presence.revision());
        flushed(&presence).await;
        assert_eq!(saved(dir.path()).keys().cloned().collect::<Vec<_>>(), [DESKTOP]);

        // Log out and reset: no controllers remain, so no records do.
        presence.reconcile(&noli_mesh::MeshStatus::disabled(), presence.revision());
        flushed(&presence).await;
        assert!(saved(dir.path()).is_empty());
        assert!(MeshPresence::load(dir.path()).entries.lock().is_empty());
    }

    /// A connection still open when its key is unpaired doesn't bring the
    /// record back when it closes.
    #[tokio::test]
    async fn a_close_after_revocation_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let presence = MeshPresence::load(dir.path());
        let open = presence.connected(PHONE, Some(&client(Some(ClientKind::Mobile))));
        presence.reconcile(&revoked(), presence.revision());
        drop(open);
        flushed(&presence).await;
        assert!(!presence.entries.lock().contains_key(PHONE));
        assert!(!saved(dir.path()).contains_key(PHONE));
    }

    /// The application key is the device: paired again (a new generation),
    /// it keeps its own record until it connects again.
    #[tokio::test]
    async fn a_repaired_key_keeps_its_own_record() {
        let dir = tempfile::tempdir().unwrap();
        let presence = MeshPresence::load(dir.path());
        drop(presence.connected(PHONE, Some(&client(Some(ClientKind::Mobile)))));
        let mut repaired = status();
        repaired.controllers[0].generation = "g2".into();
        presence.reconcile(&repaired, presence.revision());
        let phone = presence.views(&repaired, presence.revision()).remove(0);
        assert_eq!((phone.role, phone.kind, phone.client.as_deref()), (MeshPeerRole::ClientOnly, Some(ClientKind::Mobile), Some("Noli 1 on Pixel")));
        assert!(phone.last_seen_ms.is_some());
    }

    /// A status read that snapshotted the grants before a key was paired
    /// can't prune that key's fresh admission; a later fresh read still
    /// prunes it once it's revoked.
    #[tokio::test]
    async fn a_stale_snapshot_never_prunes_a_fresh_admission() {
        let presence = MeshPresence::load(tempfile::tempdir().unwrap().path());
        let since = presence.revision();
        let before_pairing = revoked(); // taken before the phone was paired
        let open = presence.connected(PHONE, Some(&client(Some(ClientKind::Mobile))));
        presence.reconcile(&before_pairing, since);
        let phone = presence.views(&status(), since).remove(0);
        assert_eq!((phone.role, phone.kind, phone.connected), (MeshPeerRole::ClientOnly, Some(ClientKind::Mobile), true));
        assert_eq!(presence.entries.lock()[PHONE].live, 1);

        // Revoked later: a snapshot requested after the admission prunes it.
        presence.reconcile(&revoked(), presence.revision());
        assert!(!presence.entries.lock().contains_key(PHONE));
        drop(open);
    }

    /// `Runtime::shutdown` hands the data directory back with the record
    /// settled, since the caller releases the directory lock next: a save
    /// writing when shutdown starts finishes before it returns, a controller
    /// still connected is recorded as last seen then, and nothing (a
    /// connection closing, a new one, reconciliation) writes afterwards.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn runtime_shutdown_settles_the_record_before_it_returns() {
        use crate::runtime::{RuntimeConfig, ServerIdentity};
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(Arc::new(noli_core::Core::open(&dir.path().join("state.db")).unwrap()), RuntimeConfig {
            identity: ServerIdentity { server_id: "presence-shutdown".into(), server_version: "fixture".into(), started_ms: 0 },
            data_dir: dir.path().into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
            secrets: Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))), live: Arc::new(|_, _| {}),
        }).unwrap();
        let presence = runtime.mesh_presence.clone();
        let open = presence.connected(DESKTOP, Some(&client(Some(ClientKind::Desktop))));
        flushed(&presence).await;
        assert_eq!(saved(dir.path())[DESKTOP].last_seen_ms, None);

        // A save in flight: `write` is held as `write_now` holds it while writing.
        let writing = presence.write.lock();
        drop(presence.connected(PHONE, Some(&client(Some(ClientKind::Mobile)))));
        let shutdown = tokio::spawn({ let runtime = runtime.clone(); async move { runtime.shutdown().await } });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!shutdown.is_finished(), "shutdown waits for the save that is writing");
        drop(writing);
        shutdown.await.unwrap();
        let settled = saved(dir.path());
        assert_eq!(settled[PHONE].kind, Some(ClientKind::Mobile));
        assert!(settled[PHONE].last_seen_ms.is_some());
        assert!(settled[DESKTOP].last_seen_ms.is_some(), "connected at shutdown: last seen then");

        let saves = presence.saves.load(Ordering::Relaxed);
        drop(open);
        drop(presence.connected(SERVER, Some(&client(None))));
        presence.reconcile(&noli_mesh::MeshStatus::disabled(), presence.revision());
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(presence.write.lock());
        assert_eq!(presence.saves.load(Ordering::Relaxed), saves, "nothing saves after shutdown");
        assert_eq!(saved(dir.path()), settled);
        let files: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("mesh-controllers")).collect();
        assert_eq!(files, [FILE], "no temporary file is left behind");
    }
}
