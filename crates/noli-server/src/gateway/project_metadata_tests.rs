#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::sync::atomic::Ordering;

use super::*;
use crate::gateway::replica::ReplicaService;
use crate::gateway::{GatewayService, rpc_usage};
use crate::runtime::{RuntimeConfig, ServerIdentity};
use noli_core::DecidedEvent;

const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\"><rect width=\"16\" height=\"16\" fill=\"red\"/></svg>";
const OTHER_SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\"><circle cx=\"8\" cy=\"8\" r=\"8\" fill=\"blue\"/></svg>";

struct Fixture {
    dir: tempfile::TempDir,
    runtime: Arc<Runtime>,
    hub: Arc<Hub>,
    replica: Arc<ReplicaService>,
}

impl Fixture {
    /// A runtime whose Gateway pairs (or not) with one usage-sharing peer.
    async fn new(paired: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let core = Arc::new(noli_core::Core::open_in_memory().unwrap());
        let hub = Hub::install(&core).unwrap();
        let gateway = GatewayService::open_with_pricing_feed(
            dir.path(),
            Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))),
            "http://127.0.0.1:0/prices".into(),
        ).unwrap();
        let runtime = Runtime::with_factory_and_gateway(
            core,
            RuntimeConfig {
                identity: ServerIdentity { server_id: "metadata-host".into(), server_version: "0".into(), started_ms: 0 },
                data_dir: dir.path().into(),
                host: noli_host::Host::local(),
                launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: None, path: None }),
                omp_path: None,
                secrets: Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))),
                live: Arc::new(|_, _| {}),
            },
            Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())),
            Some(gateway),
        ).unwrap();
        runtime.gateway.attach_runtime(Arc::downgrade(&runtime));
        // No Mesh: the replica can sign and read but never reaches a peer.
        let replica = Arc::new(ReplicaService::new(
            runtime.gateway.store().unwrap().clone(),
            runtime.native_settings.clone(),
            runtime.gateway.cancellation(),
            Weak::new(),
        ));
        runtime.gateway.replica.set(replica.clone()).unwrap();
        if paired {
            let peer = crate::native_sync::NativeSyncState::new("other-instance".into()).unwrap();
            runtime.native_settings.gateway_admit_pair("mesh-peer".into(), peer.identity().unwrap(),
                "usage-group".into(), "workstation-a".into(), None).await.unwrap();
            replica.heard_from("mesh-peer").await;
        }
        Self { dir, runtime, hub, replica }
    }

    fn machine(&self) -> String {
        self.runtime.gateway.machine().unwrap().to_string()
    }

    fn catalog(&self) -> &Arc<ProjectCatalog> {
        &self.runtime.gateway.projects
    }

    /// A project as it existed before the catalog: no published row yet.
    fn add(&self, id: &str, name: &str, icon: Option<&[u8]>, repository: Option<&str>) {
        let checkout = self.dir.path().join("checkouts").join(id);
        std::fs::create_dir_all(&checkout).unwrap();
        if let Some(icon) = icon { std::fs::write(checkout.join("favicon.svg"), icon).unwrap(); }
        let project = noli_core::ProjectId::new(id);
        let mut events = vec![DecidedEvent::ProjectAdded {
            project_id: project.clone(), name: name.into(), path: checkout.display().to_string(), is_git: true, default_branch: None,
        }];
        if let Some(key) = repository { events.push(DecidedEvent::ProjectRepositorySet { project_id: project, repository: Some(identity(key)) }); }
        self.runtime.core().apply(None, &noli_core::CommandId::generate(), events, vec![]).unwrap();
    }

    fn set_repository(&self, id: &str, key: &str) {
        self.runtime.core().apply(None, &noli_core::CommandId::generate(), vec![DecidedEvent::ProjectRepositorySet {
            project_id: noli_core::ProjectId::new(id), repository: Some(identity(key)),
        }], vec![]).unwrap();
    }

    fn key(&self, id: &str) -> String {
        // The usage aggregate's own project row key: `[caller machine, project]`.
        serde_json::to_string(&(self.machine(), id)).unwrap()
    }

    fn signed(&self) -> i64 {
        let author = self.machine();
        self.runtime.gateway.store().unwrap().read_blocking(move |db| {
            db.query_row("SELECT count(*) FROM replica_ops WHERE author=?1 AND domain='gateway.usage_projects'", [author], |row| row.get(0))
                .map_err(|error| noli_gateway::store::StoreError::Database(error.to_string()))
        }).unwrap()
    }

    async fn catalog_row(&self, id: &str) -> Option<ProjectMetadata> {
        self.replica.usage_projects(vec![(self.machine(), id.to_owned())]).await.unwrap().pop().map(|(_, _, value)| value)
    }
}

fn identity(key: &str) -> noli_ui_api::RepositoryIdentity {
    let (host, path) = key.split_once('/').unwrap();
    noli_ui_api::RepositoryIdentity {
        forge: Some(noli_ui_api::ForgeKind::Github), host: host.into(), path: path.into(), remote: "origin".into(),
        key: key.into(), web_url: None, origin: None, stable: None,
    }
}

fn gitlab(key: &str) -> noli_ui_api::RepositoryIdentity {
    noli_ui_api::RepositoryIdentity { forge: Some(noli_ui_api::ForgeKind::Gitlab), ..identity(key) }
}

#[tokio::test]
async fn project_metadata_superseded_republish_still_signs_into_the_new_group() {
    let fixture = Fixture::new(false).await;
    fixture.add("project-group", "Grouped", None, Some("git.example.com/team/grouped"));
    let catalog = fixture.catalog();
    catalog.state.lock().group = fixture.runtime.native_settings.gateway_membership().group_id.clone();
    catalog.mark_all();
    catalog.pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 0);
    let peer = crate::native_sync::NativeSyncState::new("other-instance".into()).unwrap();
    fixture.runtime.native_settings.gateway_admit_pair("mesh-peer".into(), peer.identity().unwrap(),
        "usage-group".into(), "workstation-a".into(), None).await.unwrap();
    fixture.replica.heard_from("mesh-peer").await;
    catalog.observe_group(fixture.runtime.native_settings.gateway_group().await);
    // The republish pass is superseded by a burst after its snapshot.
    let (taken, previous) = catalog.take();
    catalog.mark_all();
    catalog.publish(&fixture.runtime, &taken, previous).await.unwrap();
    catalog.state.lock().inflight.clear();
    assert_eq!(fixture.signed(), 0, "a superseded pass signs nothing");
    // Unchanged metadata is still owed to the new group.
    catalog.pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 1);
    assert_eq!(fixture.catalog_row("project-group").await.unwrap().name, "Grouped");
    catalog.mark_all();
    catalog.pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 1, "and signed once");
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn project_metadata_newest_icon_observation_wins_pending_and_in_flight() {
    let fixture = Fixture::new(true).await;
    fixture.add("project-icon", "Icon", Some(SVG), Some("git.example.com/team/icon"));
    let catalog = fixture.catalog();
    catalog.mark_all();
    catalog.pass(&fixture.runtime).await.unwrap();
    let checkout = fixture.dir.path().join("checkouts").join("project-icon");
    let current = crate::project_icons::discover(&checkout).unwrap();
    let key = Some("git.example.com/team/icon".to_owned());
    let stale = {
        let other = fixture.dir.path().join("other-icon");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("favicon.svg"), OTHER_SVG).unwrap();
        crate::project_icons::discover(&other).unwrap()
    };
    let signed = fixture.signed();
    // Pending: A then the current icon X; X wins.
    catalog.observe_icon("project-icon", key.clone(), Some(&stale));
    catalog.observe_icon("project-icon", key.clone(), Some(&current));
    catalog.pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), signed);
    assert_eq!(catalog.local("project-icon").unwrap().icon.unwrap().source_hash, current.source_hash);
    // In flight: a pass took A when X arrives; X still wins.
    catalog.observe_icon("project-icon", key.clone(), Some(&stale));
    let (taken, previous) = catalog.take();
    catalog.observe_icon("project-icon", key.clone(), Some(&current));
    catalog.publish(&fixture.runtime, &taken, previous).await.unwrap();
    catalog.state.lock().inflight.clear();
    catalog.pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), signed, "the superseded icon is never signed");
    assert_eq!(fixture.catalog_row("project-icon").await.unwrap().icon.unwrap().source_hash, current.source_hash);
    // Truly unchanged with nothing pending: no work at all.
    let passes = catalog.passes.load(Ordering::Relaxed);
    catalog.observe_icon("project-icon", key, Some(&current));
    catalog.pass(&fixture.runtime).await.unwrap();
    assert_eq!(catalog.passes.load(Ordering::Relaxed), passes);
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn project_metadata_keeps_a_forge_icon_across_restart() {
    let fixture = Fixture::new(true).await;
    fixture.add("project-gitlab", "Forge", None, None);
    fixture.runtime.core().apply(None, &noli_core::CommandId::generate(), vec![DecidedEvent::ProjectRepositorySet {
        project_id: noli_core::ProjectId::new("project-gitlab"), repository: Some(gitlab("gitlab.example.com/team/forge")),
    }], vec![]).unwrap();
    let catalog = fixture.catalog();
    catalog.mark_all();
    catalog.pass(&fixture.runtime).await.unwrap();
    assert!(fixture.catalog_row("project-gitlab").await.unwrap().icon.is_none(), "no avatar is fetched for the catalog");
    // `projects.icon` decides the avatar.
    let avatar = {
        let other = fixture.dir.path().join("avatar");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("favicon.svg"), SVG).unwrap();
        crate::project_icons::discover(&other).unwrap()
    };
    catalog.observe_icon("project-gitlab", Some("gitlab.example.com/team/forge".into()), Some(&avatar));
    catalog.pass(&fixture.runtime).await.unwrap();
    let signed = fixture.signed();
    assert_eq!(fixture.catalog_row("project-gitlab").await.unwrap().icon.unwrap().source_hash, avatar.source_hash);
    // A restart cannot decide the avatar; it keeps the published one.
    let restarted = ProjectCatalog::default();
    restarted.mark_all();
    restarted.pass(&fixture.runtime).await.unwrap();
    assert_eq!(restarted.local("project-gitlab").unwrap().icon.unwrap().source_hash, avatar.source_hash);
    assert_eq!(fixture.signed(), signed);
    // Removed later: the local record leaves memory but historical usage
    // still resolves through the catalog.
    let cursor = fixture.hub.current_head();
    fixture.runtime.core().apply(None, &noli_core::CommandId::generate(),
        vec![DecidedEvent::ProjectRemoved { project_id: noli_core::ProjectId::new("project-gitlab") }], vec![]).unwrap();
    read_journal(&restarted, &fixture.runtime, &fixture.hub, cursor).await;
    restarted.pass(&fixture.runtime).await.unwrap();
    assert!(restarted.local("project-gitlab").is_none());
    assert_eq!(fixture.signed(), signed);
    fixture.runtime.shutdown().await;
}

async fn until(mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..500 {
        if done().await { return; }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not reached");
}

#[tokio::test]
async fn project_metadata_startup_publishes_existing_projects_for_historical_usage() {
    let fixture = Fixture::new(true).await;
    fixture.add("project-icon", "Noli", Some(SVG), Some("git.example.com/team/noli"));
    fixture.add("project-plain", "Scratch", None, None);
    // Startup is the only full pass: O(projects), signed once.
    fixture.catalog().mark_all();
    fixture.catalog().pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 2);
    let keys = vec![fixture.key("project-icon"), "unassigned".into(), fixture.key("project-plain"),
        serde_json::to_string(&("other-instance", "never-published")).unwrap(), fixture.key("project-icon")];
    let rows = rpc_usage::handle_projects(&fixture.runtime.gateway, keys).await.unwrap();
    assert_eq!(rows.iter().map(|row| (row.key.clone(), row.name.as_str())).collect::<Vec<_>>(),
        vec![(fixture.key("project-icon"), "Noli"), (fixture.key("project-plain"), "Scratch")],
        "request order, duplicates once, unknown and unassigned rows have no result");
    assert_eq!(rows[0].repository_key.as_deref(), Some("git.example.com/team/noli"));
    let icon = rows[0].icon.as_ref().unwrap();
    assert!(icon.data_url.starts_with("data:image/png;base64,"));
    assert_eq!(icon.source_hash.len(), 64);
    assert!(rows[1].icon.is_none() && rows[1].repository_key.is_none());
    // The signed catalog, not only memory, holds it: display-safe fields only.
    let stored = fixture.catalog_row("project-icon").await.unwrap();
    assert_eq!(stored.name, "Noli");
    let encoded = serde_json::to_string(&stored).unwrap();
    assert!(!encoded.contains(fixture.dir.path().to_str().unwrap()), "no filesystem path is replicated");
    // A restart recomputes and signs nothing new.
    let revision = fixture.runtime.gateway.store().unwrap().revision();
    let restarted = ProjectCatalog::default();
    restarted.mark_all();
    restarted.pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 2);
    assert_eq!(fixture.runtime.gateway.store().unwrap().revision(), revision, "unchanged metadata writes nothing");
    assert_eq!(restarted.local("project-icon"), Some(stored));
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn project_metadata_updates_publish_only_changed_projects() {
    let fixture = Fixture::new(true).await;
    fixture.add("project-a", "Alpha", Some(SVG), Some("git.example.com/team/alpha"));
    fixture.add("project-b", "Beta", None, None);
    let mut cursor = fixture.hub.current_head();
    fixture.catalog().mark_all();
    fixture.catalog().pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 2);
    // A repository change names one project; only it is signed again.
    fixture.set_repository("project-b", "git.example.com/team/beta");
    cursor = read_journal(fixture.catalog(), &fixture.runtime, &fixture.hub, cursor).await;
    fixture.catalog().pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 3);
    assert_eq!(fixture.catalog_row("project-b").await.unwrap().repository_key.as_deref(), Some("git.example.com/team/beta"));
    // The icon `projects.icon` already shows changes nothing.
    let current = fixture.catalog().local("project-a").unwrap();
    let passes = fixture.catalog().passes.load(Ordering::Relaxed);
    let checkout = fixture.dir.path().join("checkouts").join("project-a");
    let same = crate::project_icons::discover(&checkout).unwrap();
    fixture.catalog().observe_icon("project-a", current.repository_key.clone(), Some(&same));
    fixture.catalog().pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.catalog().passes.load(Ordering::Relaxed), passes, "an unchanged icon schedules no work");
    // A changed icon is signed once.
    std::fs::write(checkout.join("favicon.svg"), OTHER_SVG).unwrap();
    let changed = crate::project_icons::discover(&checkout).unwrap();
    fixture.catalog().observe_icon("project-a", current.repository_key.clone(), Some(&changed));
    fixture.catalog().pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 4);
    assert_eq!(fixture.catalog_row("project-a").await.unwrap().icon.unwrap().source_hash, changed.source_hash);
    // An icon resolved for a repository the project no longer has is stale.
    fixture.catalog().observe_icon("project-a", Some("git.example.com/elsewhere/old".into()), None);
    fixture.catalog().pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 4);
    // Removal keeps the signed record for historical usage.
    fixture.runtime.core().apply(None, &noli_core::CommandId::generate(),
        vec![DecidedEvent::ProjectRemoved { project_id: noli_core::ProjectId::new("project-b") }], vec![]).unwrap();
    read_journal(fixture.catalog(), &fixture.runtime, &fixture.hub, cursor).await;
    fixture.catalog().pass(&fixture.runtime).await.unwrap();
    assert!(fixture.catalog().local("project-b").is_none());
    let rows = rpc_usage::handle_projects(&fixture.runtime.gateway, vec![fixture.key("project-b")]).await.unwrap();
    assert_eq!(rows[0].name, "Beta");
    assert_eq!(fixture.signed(), 4);
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn project_metadata_worker_is_event_driven_and_idle_at_rest() {
    let fixture = Fixture::new(true).await;
    fixture.add("project-live", "Live", None, None);
    start(&fixture.runtime, fixture.hub.clone());
    until(async || fixture.catalog().local("project-live").is_some()).await;
    until(async || fixture.signed() == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let store = fixture.runtime.gateway.store().unwrap().clone();
    let (revision, jobs, passes) = (store.revision(), fixture.replica.db_jobs.load(Ordering::Relaxed), fixture.catalog().passes.load(Ordering::Relaxed));
    // Unrelated shell commits (a thread) and plain time do no catalog work.
    let thread = noli_core::ThreadId::generate();
    fixture.runtime.core().apply(Some(&thread), &noli_core::CommandId::generate(), vec![DecidedEvent::ThreadCreated {
        project_id: None, title: "Unrelated".into(),
        workspace: noli_ui_api::Workspace { kind: noli_ui_api::WorkspaceKind::Temporary, path: "/tmp/project-metadata-idle".into(), branch: None, base: None },
        settings: noli_ui_api::ThreadSettings { approval: noli_ui_api::ApprovalMode::AgentDefault, model: None, thinking: None, profile: None, auto_compaction: None, extended_context: None, prewalk: None },
    }], vec![]).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.catalog().passes.load(Ordering::Relaxed), passes, "no pass without a project change");
    assert_eq!(fixture.replica.db_jobs.load(Ordering::Relaxed), jobs, "no Gateway database job at rest");
    assert_eq!(store.revision(), revision, "no write at rest");
    // A real project change reaches the catalog through the journal hook.
    fixture.set_repository("project-live", "git.example.com/team/live");
    until(async || fixture.catalog_row("project-live").await.and_then(|row| row.repository_key).as_deref() == Some("git.example.com/team/live")).await;
    assert_eq!(fixture.signed(), 2);
    // Shutdown stops the worker: later changes are not published.
    fixture.runtime.gateway.shutdown();
    fixture.set_repository("project-live", "git.example.com/team/after");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.signed(), 2);
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn project_metadata_waits_for_a_fleet_group_then_republishes() {
    let fixture = Fixture::new(false).await;
    fixture.add("project-solo", "Solo", None, Some("git.example.com/team/solo"));
    fixture.catalog().state.lock().group = fixture.runtime.native_settings.gateway_membership().group_id.clone();
    fixture.catalog().mark_all();
    fixture.catalog().pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 0, "an unpaired machine signs nothing");
    // Its own usage still resolves from current metadata.
    let rows = rpc_usage::handle_projects(&fixture.runtime.gateway, vec![fixture.key("project-solo")]).await.unwrap();
    assert_eq!(rows[0].name, "Solo");
    let peer = crate::native_sync::NativeSyncState::new("other-instance".into()).unwrap();
    fixture.runtime.native_settings.gateway_admit_pair("mesh-peer".into(), peer.identity().unwrap(),
        "usage-group".into(), "workstation-a".into(), None).await.unwrap();
    fixture.replica.heard_from("mesh-peer").await;
    fixture.catalog().observe_group(fixture.runtime.native_settings.gateway_membership().group_id.clone());
    fixture.catalog().pass(&fixture.runtime).await.unwrap();
    assert_eq!(fixture.signed(), 1);
    assert_eq!(fixture.catalog_row("project-solo").await.unwrap().name, "Solo");
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn project_metadata_lookup_is_one_bounded_read_without_peer_calls() {
    let fixture = Fixture::new(true).await;
    let keys = |count: usize| (0..count).map(|index| serde_json::to_string(&("other-instance", format!("remote-{index}"))).unwrap()).collect::<Vec<_>>();
    let jobs = fixture.replica.db_jobs.load(Ordering::Relaxed);
    assert!(rpc_usage::handle_projects(&fixture.runtime.gateway, keys(64)).await.unwrap().is_empty());
    assert_eq!(fixture.replica.db_jobs.load(Ordering::Relaxed), jobs + 1, "64 rows cost one pooled read, never one per row");
    assert!(matches!(rpc_usage::handle_projects(&fixture.runtime.gateway, keys(65)).await.unwrap_err(),
        crate::runtime::Failure::Other { code: "gateway.usage_projects_limit", .. }));
    // Rows that name no project read nothing.
    assert!(rpc_usage::handle_projects(&fixture.runtime.gateway, vec!["unassigned".into(), "[\"m\",\"bad id\"]".into()]).await.unwrap().is_empty());
    assert_eq!(fixture.replica.db_jobs.load(Ordering::Relaxed), jobs + 1);
    fixture.runtime.shutdown().await;
}
