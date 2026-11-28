//! This machine's publisher into the signed fleet project catalog
//! (`gateway.usage_projects`).
//!
//! Usage rows name a project only by `[machine, project id]`. Each machine
//! signs its projects' display metadata (name, canonical repository key, 32px
//! icon) into its own catalog chain, so every machine and controller paired
//! with any one host can label the historical usage of every origin currently
//! sharing usage with that host, without pairing with the origin itself.
//!
//! Cost: one pass over the projects at startup. Afterwards the worker wakes on
//! shell journal announcements, `projects.icon` observations and fleet-group
//! changes, recomputes only the projects they name and signs only metadata that
//! differs from what it last published. At rest it does nothing: no timer, no
//! database job, no filesystem read. Core reads, checkout discovery and the
//! signed append run on the blocking pool, never on a Tokio worker.
//!
//! Icons follow `project_icon`'s precedence but never read the network here:
//! a checkout image or the replicated shared thumbnail is published directly.
//! A GitLab avatar is learned only when `projects.icon` resolves it; until
//! then the catalog keeps the icon it last published for that repository.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use noli_core::{Cursor, JournalEntry, JournalFilter};
use noli_gateway::replica::projects::{self, ProjectIcon, ProjectMetadata};
use noli_ui_api::ProjectIconAsset;
use tokio_util::sync::CancellationToken;

use crate::hub::{Hub, HubEvent};
use crate::project_icons::CatalogIcon;
use crate::runtime::Runtime;

/// Values signed per writer transaction, bounding each writer hold.
const PUBLISH_BATCH: usize = 64;
/// Shell entries read per announcement. A larger burst recomputes every
/// project once instead of paging, since a page may split one commit.
const JOURNAL_PAGE: usize = 2048;
const MAX_BACKOFF: Duration = Duration::from_secs(300);

/// Pending work and the metadata this machine currently publishes.
#[derive(Debug)]
pub(crate) struct ProjectCatalog {
    state: parking_lot::Mutex<State>,
    wake: tokio::sync::Notify,
    /// Bumped when `usage.projects` may answer differently: this machine's
    /// metadata changed or the replica applied catalog records from a peer.
    metadata: tokio::sync::watch::Sender<u64>,
    /// Passes that reached storage or the filesystem (tests prove idleness).
    #[cfg(test)]
    passes: std::sync::atomic::AtomicUsize,
}

impl Default for ProjectCatalog {
    fn default() -> Self {
        Self {
            state: Default::default(),
            wake: tokio::sync::Notify::new(),
            metadata: tokio::sync::watch::channel(0).0,
            #[cfg(test)]
            passes: Default::default(),
        }
    }
}

#[derive(Debug, Default)]
struct State {
    /// Recompute every project: startup, a group change, or a burst past one
    /// journal page.
    all: bool,
    dirty: BTreeSet<String>,
    /// Projects whose checkout may have gained an image (clone finished).
    rediscover: BTreeSet<String>,
    /// Icons `projects.icon` decided, with the repository key they belong to.
    /// The newest observation per project replaces any older pending one.
    observed: BTreeMap<String, (Option<String>, Option<ProjectIcon>)>,
    /// Projects whose observation the running pass took; a newer observation
    /// for one of them must mark it, even when it equals `current`.
    inflight: BTreeSet<String>,
    /// Marks are numbered; a pass publishes a project only if nothing marked
    /// it again after the pass took its snapshot.
    mark: u64,
    marked: BTreeMap<String, u64>,
    all_marked: u64,
    /// What this machine publishes for each current project, and the fleet
    /// group it was signed into. A value whose group differs from `group` is
    /// still pending publication, however many passes are superseded.
    current: BTreeMap<String, Published>,
    /// This machine's current fleet group (`None` before pairing).
    group: Option<String>,
}

#[derive(Debug, Clone)]
struct Published {
    value: ProjectMetadata,
    group: Option<String>,
}

/// One pass's snapshot of pending work.
struct Taken {
    all: bool,
    dirty: BTreeSet<String>,
    rediscover: BTreeSet<String>,
    observed: BTreeMap<String, (Option<String>, Option<ProjectIcon>)>,
    mark: u64,
    /// The group current values must be signed into.
    group: Option<String>,
}

impl Taken {
    fn is_empty(&self) -> bool {
        !self.all && self.dirty.is_empty() && self.observed.is_empty()
    }
}

enum Icon {
    Known(Option<ProjectIcon>),
    /// Keep what was last published for the same repository.
    Keep,
}

struct Resolved {
    id: String,
    name: String,
    repository_key: Option<String>,
    icon: Icon,
}

fn catalog_icon(asset: &ProjectIconAsset) -> ProjectIcon {
    ProjectIcon { source_hash: asset.source_hash.clone(), data_url: asset.data_url.clone() }
}

/// The catalog's bounded validation applies to the whole signed batch. Drop
/// the parts of one value it rejects (an oversized icon, an unusual remote)
/// rather than withholding every project; a project without a usable name is
/// not published.
fn publishable(mut value: ProjectMetadata) -> Option<ProjectMetadata> {
    if value.validate().is_ok() { return Some(value); }
    value.icon = None;
    if value.validate().is_ok() { return Some(value); }
    value.repository_key = None;
    value.validate().is_ok().then_some(value)
}

impl ProjectCatalog {
    fn mark_locked(state: &mut State, id: &str) {
        state.mark += 1;
        state.dirty.insert(id.to_owned());
        state.marked.insert(id.to_owned(), state.mark);
    }

    fn mark_all(&self) {
        let mut state = self.state.lock();
        Self::mark_all_locked(&mut state);
        drop(state);
        self.wake.notify_one();
    }

    fn mark_all_locked(state: &mut State) {
        state.mark += 1;
        state.all = true;
        state.all_marked = state.mark;
    }

    /// Records shell journal entries. Memory only.
    fn note(&self, entries: &[JournalEntry]) {
        let mut state = self.state.lock();
        let mut changed = false;
        for entry in entries {
            match entry {
                JournalEntry::Project { project_id, .. } | JournalEntry::ProjectRemoved { project_id, .. } => {
                    Self::mark_locked(&mut state, project_id.as_str());
                    changed = true;
                }
                JournalEntry::CloneFinished { project_id, .. } => {
                    Self::mark_locked(&mut state, project_id.as_str());
                    state.rediscover.insert(project_id.as_str().to_owned());
                    changed = true;
                }
                _ => {}
            }
        }
        drop(state);
        if changed { self.wake.notify_one(); }
    }

    /// `projects.icon` decided `icon` for `project_id` while it belonged to
    /// `repository_key`. Memory only. The newest observation always wins: it
    /// replaces a pending one and supersedes one a running pass took, even
    /// when it equals what this machine publishes. Only an observation equal
    /// to the published value with nothing older pending schedules nothing.
    pub(crate) fn observe_icon(&self, project_id: &str, repository_key: Option<String>, icon: Option<&ProjectIconAsset>) {
        // An icon the catalog would reject is published as none.
        let icon = icon.map(catalog_icon).filter(|icon| icon.validate().is_ok());
        let mut state = self.state.lock();
        let unchanged = state.current.get(project_id)
            .is_some_and(|published| published.value.repository_key == repository_key && published.value.icon == icon);
        if unchanged && !state.observed.contains_key(project_id) && !state.inflight.contains(project_id) {
            return;
        }
        state.observed.insert(project_id.to_owned(), (repository_key, icon));
        Self::mark_locked(&mut state, project_id);
        drop(state);
        self.wake.notify_one();
    }

    /// The metadata this machine publishes for one of its current projects.
    pub(crate) fn local(&self, project_id: &str) -> Option<ProjectMetadata> {
        self.state.lock().current.get(project_id).map(|published| published.value.clone())
    }

    /// Wakes live usage consumers (the Gateway `Live` item) after metadata
    /// `usage.projects` returns changed. Memory only.
    pub(crate) fn metadata_changed(&self) {
        self.metadata.send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    pub(super) fn subscribe_metadata(&self) -> tokio::sync::watch::Receiver<u64> {
        self.metadata.subscribe()
    }

    /// Recompute after this machine's fleet group changed. Values signed into
    /// another group stay pending (see `State::current`) until a pass that no
    /// newer change superseded signs them into this one.
    fn observe_group(&self, group: Option<String>) {
        let mut state = self.state.lock();
        if state.group == group { return; }
        state.group = group;
        Self::mark_all_locked(&mut state);
        drop(state);
        self.wake.notify_one();
    }

    fn take(&self) -> (Taken, BTreeMap<String, ProjectMetadata>) {
        let mut state = self.state.lock();
        let taken = Taken {
            all: std::mem::take(&mut state.all),
            dirty: std::mem::take(&mut state.dirty),
            rediscover: std::mem::take(&mut state.rediscover),
            observed: std::mem::take(&mut state.observed),
            mark: state.mark,
            group: state.group.clone(),
        };
        state.inflight = taken.observed.keys().cloned().collect();
        let previous = if taken.all {
            state.current.iter().map(|(id, published)| (id.clone(), published.value.clone())).collect()
        } else {
            taken.dirty.iter().filter_map(|id| state.current.get(id).map(|published| (id.clone(), published.value.clone()))).collect()
        };
        (taken, previous)
    }

    /// Puts failed work back for the next attempt; newer pending work wins.
    fn restore(&self, taken: Taken) {
        let mut state = self.state.lock();
        state.all |= taken.all;
        state.dirty.extend(taken.dirty);
        state.rediscover.extend(taken.rediscover);
        for (id, observed) in taken.observed {
            state.observed.entry(id).or_insert(observed);
        }
    }

    /// One pass over the pending work. `Err` leaves it pending for a retry.
    pub(super) async fn pass(&self, runtime: &Arc<Runtime>) -> Result<(), ()> {
        let (taken, previous) = self.take();
        if taken.is_empty() { return Ok(()); }
        #[cfg(test)]
        self.passes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let result = self.publish(runtime, &taken, previous).await;
        self.state.lock().inflight.clear();
        match result {
            Ok(()) => Ok(()),
            Err(()) => {
                self.restore(taken);
                Err(())
            }
        }
    }

    async fn publish(&self, runtime: &Arc<Runtime>, taken: &Taken, previous: BTreeMap<String, ProjectMetadata>) -> Result<(), ()> {
        let gateway = &runtime.gateway;
        let local = gateway.machine().map_err(|_| ())?.to_string();
        let core = runtime.core().clone();
        let data_dir = runtime.data_dir.clone();
        let (all, ids, rediscover, observed) = (taken.all, taken.dirty.clone(), taken.rediscover.clone(), taken.observed.clone());
        let kept = previous.clone();
        // Core reads and checkout discovery: blocking work, one job.
        let (resolved, removed) = tokio::task::spawn_blocking(move || -> Result<(Vec<Resolved>, BTreeSet<String>), noli_core::CoreError> {
            let mut removed = BTreeSet::new();
            let projects = if all {
                let projects = core.list_projects()?;
                let present: BTreeSet<&str> = projects.iter().map(|project| project.id.as_str()).collect();
                removed.extend(kept.keys().filter(|id| !present.contains(id.as_str())).cloned());
                projects
            } else {
                let mut projects = Vec::with_capacity(ids.len());
                for id in &ids {
                    match core.project(&noli_core::ProjectId::new(id.clone())) {
                        Ok(project) => projects.push(project),
                        Err(noli_core::CoreError::UnknownProject(_)) => { removed.insert(id.clone()); }
                        Err(error) => return Err(error),
                    }
                }
                projects
            };
            let repository = |project: &noli_ui_api::Project| project.repository.as_ref().map(|identity| identity.key.clone());
            // Known without discovery: an observed icon for the current
            // repository, or what was published for an unchanged repository.
            let known = |project: &noli_ui_api::Project| match observed.get(&project.id) {
                Some((key, icon)) if *key == repository(project) => Some(icon.clone()),
                _ => kept.get(&project.id)
                    .filter(|value| value.repository_key == repository(project) && !rediscover.contains(&project.id))
                    .map(|value| value.icon.clone()),
            };
            let discover: Vec<&noli_ui_api::Project> = projects.iter().filter(|project| known(*project).is_none()).collect();
            let mut discovered = crate::project_icons::catalog_icons(&discover, &data_dir).into_iter();
            let resolved = projects.iter().map(|project| {
                let icon = match known(project) {
                    Some(icon) => Icon::Known(icon),
                    None => match discovered.next() {
                        Some(CatalogIcon::Found(asset)) => Icon::Known(Some(catalog_icon(&asset))),
                        Some(CatalogIcon::Absent) => Icon::Known(None),
                        Some(CatalogIcon::Unknown) | None => Icon::Keep,
                    },
                };
                Resolved { id: project.id.clone(), name: project.name.trim().to_owned(), repository_key: repository(project), icon }
            }).collect();
            Ok((resolved, removed))
        }).await.map_err(|_| ())?.map_err(|_| ())?;
        let replica = gateway.replica().ok().cloned();
        // A GitLab avatar only `projects.icon` can resolve: keep the icon last
        // published for the same repository, from memory or, after a restart,
        // from this machine's own catalog rows.
        let unknown: Vec<(String, String)> = resolved.iter()
            .filter(|value| matches!(value.icon, Icon::Keep) && !previous.contains_key(&value.id))
            .map(|value| (local.clone(), value.id.clone()))
            .collect();
        let mut published = BTreeMap::new();
        if let Some(replica) = &replica {
            for chunk in unknown.chunks(projects::MAX_LOOKUP_KEYS) {
                for (_, id, value) in replica.usage_projects(chunk.to_vec()).await.map_err(|_| ())? {
                    published.insert(id, value);
                }
            }
        }
        let mut values = BTreeMap::new();
        for value in resolved.into_iter().filter(|value| projects::validate_project_id(&value.id)) {
            let icon = match value.icon {
                Icon::Known(icon) => icon,
                Icon::Keep => previous.get(&value.id).or_else(|| published.get(&value.id))
                    .filter(|kept| kept.repository_key == value.repository_key)
                    .and_then(|kept| kept.icon.clone()),
            };
            let metadata = ProjectMetadata { name: value.name, repository_key: value.repository_key, icon };
            if let Some(metadata) = publishable(metadata) { values.insert(value.id, metadata); }
        }
        // Sign what differs from its published value or was signed into
        // another group, and only what no newer mark superseded: a superseded
        // project is already pending for the next pass, and its published
        // group still records that it needs signing.
        let changes: Vec<(String, ProjectMetadata)> = {
            let state = self.state.lock();
            values.iter()
                .filter(|(id, value)| state.current.get(*id).is_none_or(|published| published.value != **value || published.group != taken.group))
                .filter(|(id, _)| state.all_marked <= taken.mark && state.marked.get(*id).is_none_or(|mark| *mark <= taken.mark))
                .map(|(id, value)| (id.clone(), value.clone()))
                .collect()
        };
        if let Some(replica) = &replica {
            for chunk in changes.chunks(PUBLISH_BATCH) {
                replica.publish_projects(chunk.to_vec()).await.map_err(|_| ())?;
            }
        }
        let mut state = self.state.lock();
        let mut answered = false;
        for (id, value) in changes {
            let published = Published { value, group: taken.group.clone() };
            if let Some(old) = state.current.insert(id, published.clone()) {
                answered |= old.value != published.value;
            } else {
                answered = true;
            }
        }
        for id in removed {
            // Signed records stay in the catalog: historical usage keeps them.
            if state.marked.get(&id).is_none_or(|mark| *mark <= taken.mark) {
                answered |= state.current.remove(&id).is_some();
                state.marked.remove(&id);
            }
        }
        state.marked.retain(|_, mark| *mark > taken.mark);
        drop(state);
        if answered { self.metadata_changed(); }
        Ok(())
    }
}

/// Starts the publisher for a running server. Its worker stops with the
/// Gateway's cancellation, which runtime shutdown triggers.
pub(crate) fn start(runtime: &Arc<Runtime>, hub: Arc<Hub>) {
    let gateway = &runtime.gateway;
    if !gateway.available() || gateway.machine().is_err() { return; }
    let catalog = gateway.projects.clone();
    // Subscribe before reading the head: no change between them is missed.
    let shell = hub.subscribe_shell();
    let cursor = hub.current_head();
    let settings = runtime.native_settings.clone();
    let preferences = settings.preference_updates();
    catalog.state.lock().group = settings.gateway_membership().group_id.clone();
    catalog.mark_all();
    tokio::spawn(run(catalog, Arc::downgrade(runtime), hub, shell, cursor, preferences, gateway.cancellation()));
}

async fn run(
    catalog: Arc<ProjectCatalog>,
    runtime: Weak<Runtime>,
    hub: Arc<Hub>,
    mut shell: crate::hub::Subscription,
    mut cursor: Cursor,
    mut settings: tokio::sync::watch::Receiver<u64>,
    cancel: CancellationToken,
) {
    let mut backoff: Option<Duration> = None;
    loop {
        let Some(owner) = runtime.upgrade() else { return; };
        let failed = backoff.is_some();
        backoff = match catalog.pass(&owner).await {
            Ok(()) => None,
            Err(()) => {
                let next = backoff.map_or(Duration::from_secs(1), |delay| delay.saturating_mul(2).min(MAX_BACKOFF));
                if owner.warnings.allow("gateway.project_catalog", "publication failed") {
                    tracing::warn!("Project metadata could not be published to the fleet catalog; retrying");
                }
                Some(next)
            }
        };
        if backoff.is_none() && failed { owner.warnings.clear("gateway.project_catalog"); }
        drop(owner);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            _ = catalog.wake.notified() => {}
            event = shell.recv() => match event {
                Ok(HubEvent::Head { head, .. }) if head > cursor => {
                    let Some(owner) = runtime.upgrade() else { return; };
                    cursor = read_journal(&catalog, &owner, &hub, cursor).await;
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    let Some(owner) = runtime.upgrade() else { return; };
                    cursor = read_journal(&catalog, &owner, &hub, cursor).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            },
            changed = settings.changed() => {
                if changed.is_err() { return; }
                let Some(owner) = runtime.upgrade() else { return; };
                // The settings lock orders this read after the publication
                // that sent the change signal.
                catalog.observe_group(owner.native_settings.gateway_group().await);
            }
            _ = tokio::time::sleep(backoff.unwrap_or(MAX_BACKOFF)), if backoff.is_some() => {}
        }
    }
}

/// Marks the projects named by shell entries after `cursor`; returns the new
/// cursor. The ring read may fall back to SQLite, so it runs off the workers.
async fn read_journal(catalog: &ProjectCatalog, runtime: &Arc<Runtime>, hub: &Arc<Hub>, cursor: Cursor) -> Cursor {
    let (core, ring) = (runtime.core().clone(), hub.clone());
    let read = tokio::task::spawn_blocking(move || ring.entries_after(&core, cursor, JournalFilter::Shell, JOURNAL_PAGE)).await;
    match read {
        Ok(Ok(entries)) if entries.len() < JOURNAL_PAGE => {
            catalog.note(&entries);
            entries.last().map_or(cursor, JournalEntry::position)
        }
        _ => {
            let head = hub.current_head();
            catalog.mark_all();
            head
        }
    }
}

#[cfg(test)]
#[path = "project_metadata_tests.rs"]
mod tests;
