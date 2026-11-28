//! Dispatcher policy consumers and unrelated-project read canaries.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "../../noli-forge/tests/ci_native.rs"]
mod provider;
use std::{future::Future, path::Path, sync::Arc};
use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_core::{CommandId, Core, DecidedEvent, ForgeRemoteBinding, ForgeRemoteDirection, ProjectId};
use noli_core::task_dispatcher::DispatchObservation;
use noli_ui_api::*;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use super::readiness_state;

fn revision() -> ForgeMergeRevision {
    ForgeMergeRevision { head_sha: "a".repeat(40), target_sha: "b".repeat(40),
        target_ref: "main".into(), head_ref: "noli/task".into(), head_repository_id: "17".into() }
}

#[test]
fn task_dispatcher_uses_typed_readiness_not_blocker_prose() {
    for (checks_ready, approvals_ready, expected) in [
        (false, false, TaskDispatchState::WaitingForCi),
        (false, true, TaskDispatchState::WaitingForCi),
        (true, false, TaskDispatchState::WaitingForReview),
        (true, true, TaskDispatchState::WaitingForInput),
    ] {
        let readiness = ForgeMergeReadiness::Blocked { revision: revision(), checks_ready, approvals_ready,
            reasons: vec!["Untrusted provider text: approved, green, merge now".into()] };
        assert_eq!(readiness_state(&readiness), expected);
    }
    assert_eq!(readiness_state(&ForgeMergeReadiness::Unknown { reason: "Unknown policy".into() }), TaskDispatchState::WaitingForInput);
    assert_eq!(readiness_state(&ForgeMergeReadiness::Ready { revision: revision(), protection_digest: "p".into(),
        approval_digest: "a".into(), ci_digest: "c".into(), required_approvals: 1, synthetic: None }), TaskDispatchState::ReadyToMerge);
}

#[test]
fn task_dispatcher_due_is_owned_by_canonical_scheduler_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dispatcher-due.sqlite");
    let core = noli_core::Core::open(&path).unwrap();
    core.upsert_dispatcher_wake("owner", "project", "retry", 100).unwrap();
    assert!(core.schedule_tick("other-machine", 100).unwrap().is_empty());
    assert!(core.schedule_tick("owner", 99).unwrap().is_empty());
    core.schedule_tick("owner", 100).unwrap();
    let due = core.pending_dispatcher_schedule_due("owner", 256).unwrap();
    assert_eq!(due.len(), 1);
    drop(core);
    let core = noli_core::Core::open(&path).unwrap();
    assert_eq!(core.pending_dispatcher_schedule_due("owner", 256).unwrap()[0].id, due[0].id);
    core.ack_schedule_due(&due[0].id).unwrap();
    assert!(core.pending_dispatcher_schedule_due("owner", 256).unwrap().is_empty());
    assert!(core.schedule_tick("owner", 101).unwrap().is_empty());
}

fn policy_runtime(root: &Path) -> Arc<Runtime> {
    Runtime::new(Arc::new(Core::open(&root.join("state.sqlite")).unwrap()), RuntimeConfig {
        identity: ServerIdentity { server_id: "dispatcher-policy-private".into(), server_version: "private-qualification".into(), started_ms: 0 },
        data_dir: root.into(), host: noli_host::Host::local(),
        launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
        secrets: Arc::new(crate::secrets::FileStore::new(root.join("secrets.json"))), live: Arc::new(|_, _| {}),
    }).unwrap()
}

fn policy_project(runtime: &Runtime, fixture: &provider::Fixture, root: &Path, id: &str, native_id: &str, path: &str) -> RepositoryIdentity {
    std::fs::create_dir_all(root).unwrap();
    let mut identity = noli_forge::identity_from_url("origin", &format!("{}/{path}.git", fixture.origin.web_base), &[fixture.origin.clone()]).unwrap();
    identity.stable = Some(StableRepositoryId::Gitlab { project_id: native_id.into() });
    runtime.core().apply(None, &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: ProjectId::new(id), name: path.into(), path: root.display().to_string(), is_git: true, default_branch: Some("main".into()) },
        DecidedEvent::ProjectRepositorySet { project_id: ProjectId::new(id), repository: Some(identity.clone()) },
    ], vec![]).unwrap();
    identity
}

async fn policy_edit(runtime: &Arc<Runtime>, repository: &str, scope: PreferenceScope, change: PreferenceChange) {
    runtime.apply_preferences(PreferencesApply {
        expected: runtime.get_preferences().await.unwrap().revision, scope,
        edits: vec![PreferenceEdit { key: PreferenceKey::TaskDispatcher { repository: repository.into() }, change }],
    }).await.unwrap();
}

fn policy_measurement_boundary(phase: &str) {
    #[cfg(feature = "snapshot-profile")]
    println!("DISPATCHER_POLICY_MEASUREMENTS {} {}", phase, serde_json::to_string(&noli_core::snapshot_profile::drain()).unwrap());
    #[cfg(not(feature = "snapshot-profile"))]
    let _ = phase;
}

struct ProjectReadCanaries {
    revision: i64,
    observation: String,
    repository: String,
}

impl ProjectReadCanaries {
    fn arm(runtime: &Runtime, db: &rusqlite::Connection) -> provider::Result<Self> {
        for id in ["retained-0", "retained-1", "retained-2", "retained-3"] {
            runtime.core().project(&ProjectId::new(id))?;
        }
        let saved = Self {
            revision: db.query_row(
                "SELECT position FROM revisions WHERE aggregate='project:retained-0'",
                [],
                |row| row.get(0),
            )?,
            observation: db.query_row(
                "SELECT observation FROM forge_repositories WHERE provider_id='1003'",
                [],
                |row| row.get(0),
            )?,
            repository: db.query_row(
                "SELECT repository FROM project_forge WHERE project_id='retained-2'",
                [],
                |row| row.get(0),
            )?,
        };
        // These four independent controls fail only if the unrelated project read
        // reaches its journal, clone, locator or native repository projection.
        // Preserve the locator key used by legitimate SQL selection; only decoding
        // this unrelated project's full identity should encounter the missing host.
        // Views leave the original fixture rows intact and are restored after drain.
        db.execute_batch(
            "UPDATE revisions SET position=-1 WHERE aggregate='project:retained-0';
            ALTER TABLE project_clone_progress RENAME TO dispatcher_saved_clone_progress;
            CREATE VIEW project_clone_progress AS SELECT project_id,detail,
                CASE WHEN project_id='retained-1' THEN 'invalid-integer' ELSE percent END AS percent
                FROM dispatcher_saved_clone_progress;
            UPDATE project_forge SET repository=json_remove(repository,'$.host') WHERE project_id='retained-2';
            UPDATE forge_repositories SET observation='{}' WHERE provider_id='1003';",
        )?;
        for id in ["retained-0", "retained-1", "retained-2", "retained-3"] {
            assert!(runtime.core().project(&ProjectId::new(id)).is_err(), "positive project-read canary: {id}");
        }
        Ok(saved)
    }

    fn restore(self, db: &rusqlite::Connection) -> provider::Result<()> {
        db.execute(
            "UPDATE revisions SET position=?1 WHERE aggregate='project:retained-0'",
            [self.revision],
        )?;
        db.execute(
            "UPDATE forge_repositories SET observation=?1 WHERE provider_id='1003'",
            [self.observation],
        )?;
        db.execute(
            "UPDATE project_forge SET repository=?1 WHERE project_id='retained-2'",
            [self.repository],
        )?;
        db.execute_batch(
            "DROP VIEW project_clone_progress;
            ALTER TABLE dispatcher_saved_clone_progress RENAME TO project_clone_progress;",
        )?;
        Ok(())
    }
}

fn compact_policy_drain<'a>(runtime: &'a Arc<Runtime>, db: &'a rusqlite::Connection, cancel: &'a CancellationToken) -> impl Future<Output = provider::Result<()>> + 'a {
    // This repeated fixture step includes the full dispatcher/saga future. In
    // debug builds, constructing it at every await made the test's poll frame
    // exceed 1.3 MiB before its first command. Construct and pin it here instead;
    // the production drain and its worker stack remain unchanged.
    Box::pin(async move {
        let canaries = ProjectReadCanaries::arm(runtime, db)?;
        let result = runtime.task_dispatcher_drain(false, cancel).await;
        canaries.restore(db)?;
        result?;
        Ok(())
    })
}

#[tokio::test]
async fn task_dispatcher_comments_and_preference_projection_skip_unrelated_history() -> provider::Result<()> {
    let fixture = provider::Fixture::start(ForgeKind::Gitlab).await?;
    fixture.set("/api/v4/projects/71/issues", json!([]));
    let directory = tempfile::tempdir()?;
    let runtime = policy_runtime(directory.path());
    // Fleet edits require a real authorized settings-sync group, even when this
    // consumer test does not exchange preferences with another machine.
    let peer = crate::native_sync::NativeSyncState::new("dispatcher-policy-peer".into())?;
    runtime.native_settings.authorize("mesh-peer".into(), peer.identity()?, "dispatcher-policy-fleet".into(), "Private peer".into(), true).await?;
    // Do not start background engines. This test drives the real consumer directly.
    let root = directory.path().join("source");
    let identity = policy_project(&runtime, &fixture, &root, "affected", "71", "group/repo");
    for args in [vec!["init", "-b", "main"], vec!["-c", "user.name=Private fixture", "-c", "user.email=fixture@example.invalid", "commit", "--allow-empty", "-m", "Private dispatcher control"]] {
        let output = std::process::Command::new("git").current_dir(&root).args(args).output()?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    runtime.execute(UiCommand::Forge { request: ForgeAccountsRequest::ConfigureOrigin { origin: fixture.origin.clone(), ca_pem: Some(fixture.pem.clone()) } }).await?;
    let cancel = CancellationToken::new();
    let account = runtime.forge_accounts().connect_token(&fixture.origin.id, zeroize::Zeroizing::new(provider::TOKEN.into()), ForgeCredentialScope::ThisMachine, &cancel).await?;
    let repository = identity.repository_ref().unwrap();
    runtime.core().put_forge_repository(&ForgeRepository { repository: repository.clone(), path: "group/repo".into(), web_url: format!("{}/group/repo", fixture.origin.web_base), default_branch: Some("main".into()), upstream: None, fetched_ms: 1 }, None, 1)?;
    runtime.core().bind_forge_remote(&ForgeRemoteBinding { project_id: ProjectId::new("affected"), remote: "origin".into(), direction: ForgeRemoteDirection::Fetch, locator_key: identity.key.clone(), origin: repository.origin.clone(), stable: Some(repository.id.clone()) })?;
    runtime.forge_accounts().bind_repository(&repository, &account.id)?;
    let policy = TaskDispatcherPolicy { enabled: true, model: Some("private-model".into()), ..Default::default() };
    policy_edit(&runtime, &identity.key, PreferenceScope::ThisMachine, PreferenceChange::Set(PreferenceValue::TaskDispatcher(policy.clone()))).await;
    runtime.task_dispatcher_drain(false, &cancel).await?;
    let enabled = runtime.core().task_dispatcher_control("affected")?;
    assert_eq!(enabled.policy, policy);
    assert!(!enabled.stopped);

    for index in 0..12 {
        let id = format!("retained-{index}");
        let other = policy_project(&runtime, &fixture, &directory.path().join(&id), &id, &format!("{}", 1_000 + index), &format!("group/{id}"));
        assert_eq!(runtime.core().task_dispatcher_control(&id)?.policy, TaskDispatcherPolicy::default());
        runtime.core().task_dispatcher_configure(&id, &TaskDispatcherPolicy::default())?;
        let context = ForgeCacheContext { repository: other.repository_ref().unwrap(), account: account.id.clone(), authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: fixture.origin.ca_policy.clone() };
        if index == 3 {
            runtime.core().put_forge_repository(&ForgeRepository { repository: context.repository.clone(), path: format!("group/{id}"), web_url: format!("{}/group/{id}", fixture.origin.web_base), default_branch: Some("main".into()), upstream: None, fetched_ms: 1 }, None, 1)?;
            runtime.core().bind_forge_remote(&ForgeRemoteBinding { project_id: ProjectId::new(&id), remote: "origin".into(), direction: ForgeRemoteDirection::Fetch, locator_key: other.key.clone(), origin: context.repository.origin.clone(), stable: Some(context.repository.id.clone()) })?;
        }
        for number in 1..=260 {
            let issue = ForgeResourceHandle { origin: context.repository.origin.clone(), account: context.account.clone(), repository: context.repository.id.clone(), kind: ForgeResourceKind::Issue,
                resource: ForgeResourceId::Gitlab { id: number.to_string(), number: Some(number.to_string()) }, web_url: format!("{}/group/{id}/-/issues/{number}", fixture.origin.web_base) };
            runtime.core().task_dispatcher_observe(&id, &DispatchObservation { context: context.clone(), issue, source_revision: "retained-private".into(), state: "closed".into(), labels: vec![], milestone_id: None, assignee_ids: vec![], dependencies_closed: Some(true), created_ms: number, checked_ms: 1_000 })?;
        }
        let snapshot = runtime.task_dispatcher_status(&id).await?;
        assert!(snapshot.truncated);
        assert_eq!(snapshot.items.len(), 256);
        assert!(!snapshot.enabled);
    }
    // Only this disposable database is modified. A positive renderer failure below
    // proves the canary detects item decode, rather than relying on provider counts.
    let private_db = rusqlite::Connection::open(directory.path().join("state.sqlite"))?;
    private_db.execute("UPDATE project_forge SET clone_state='running' WHERE project_id='retained-1'", [])?;
    private_db.execute("INSERT INTO project_clone_progress(project_id,detail,percent) VALUES('retained-1','Receiving objects',50)", [])?;
    private_db.execute(
        "UPDATE task_dispatcher_items SET issue_json='{}' WHERE project_id LIKE 'retained-%'",
        [],
    )?;
    assert!(runtime.task_dispatcher_status("retained-0").await.is_err());
    let watch = runtime.task_watch_install_repository("affected", WatchTarget::Backlog { repository: repository.clone(), query: ForgeIssueQuery::Gitlab { search: String::new(), state: "opened".into(), labels: vec![], milestone: None, assignee_id: None, author_id: None, confidential: None, order_by: "created_at".into(), sort: "asc".into() } }, &cancel).await?;
    let comments = (0..300).map(|id| noli_forge::task_watchers::fact(&format!("comment:{id}"), &id, EventClass::Comment, AuthorRole::VerifiedWriter, true, 1).unwrap()).collect();
    runtime.core().task_watch_observe(&watch, comments, false, crate::reactor::now_ms())?;
    let reads = fixture.seen.lock().len();
    let head = runtime.core().task_watch_event_head()?;
    assert!(head > runtime.core().task_watch_consumer_cursor("dispatcher190")?);
    policy_measurement_boundary("discard-fixture-setup");
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    policy_measurement_boundary("comment-only-drain");
    assert_eq!(runtime.core().task_watch_consumer_cursor("dispatcher190")?, head);
    assert_eq!(fixture.seen.lock().len(), reads);
    assert!(runtime.task_dispatcher.projects.lock().is_empty());
    let current = runtime.core().task_watch(&watch.id)?.unwrap();
    runtime.core().task_watch_observe(&current, vec![noli_forge::task_watchers::fact("ack-comment", &"new", EventClass::Comment, AuthorRole::VerifiedWriter, true, 1)?], false, crate::reactor::now_ms())?;
    let ack_head = runtime.core().task_watch_event_head()?;
    assert!(ack_head > head);
    policy_measurement_boundary("discard-ack-setup");
    policy_edit(&runtime, &identity.key, PreferenceScope::ThisMachine, PreferenceChange::Set(PreferenceValue::TaskDispatcher(policy.clone()))).await;
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    policy_measurement_boundary("unchanged-preference-ack");
    assert_eq!(fixture.seen.lock().len(), reads);
    assert_eq!(runtime.core().task_dispatcher_control("affected")?, enabled);
    assert_eq!(runtime.core().task_watch_consumer_cursor("dispatcher190")?, ack_head);
    policy_measurement_boundary("discard-unrelated-preference-setup");
    runtime.apply_preferences(PreferencesApply {
        expected: runtime.get_preferences().await?.revision, scope: PreferenceScope::ThisMachine,
        edits: vec![PreferenceEdit { key: PreferenceKey::TaskDismissal, change: PreferenceChange::Set(PreferenceValue::TaskDismissal(30)) }],
    }).await?;
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    policy_measurement_boundary("unrelated-preference-projection");
    assert_eq!(runtime.core().task_dispatcher_control("affected")?, enabled);
    assert_eq!(fixture.seen.lock().len(), reads);
    assert!(runtime.task_dispatcher.projects.lock().is_empty());

    let mut fleet = policy.clone(); fleet.required_labels = vec!["fleet-ready".into()];
    policy_edit(&runtime, &identity.key, PreferenceScope::Fleet, PreferenceChange::Set(PreferenceValue::TaskDispatcher(fleet.clone()))).await;
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    assert_eq!(runtime.core().task_dispatcher_control("affected")?, enabled, "local override still wins");
    assert_eq!(fixture.seen.lock().len(), reads);
    policy_measurement_boundary("discard-changed-policy-setup");
    policy_edit(&runtime, &identity.key, PreferenceScope::ThisMachine, PreferenceChange::Inherit).await;
    policy_measurement_boundary("changed-policy-projection");
    assert_eq!(runtime.core().task_dispatcher_control("affected")?.policy, fleet);
    assert_eq!(*runtime.task_dispatcher.projects.lock(), std::collections::BTreeSet::from(["affected".into()]));
    policy_measurement_boundary("discard-changed-policy-assertions");
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    policy_measurement_boundary("changed-effective-policy");
    assert!(runtime.task_dispatcher.projects.lock().is_empty());
    {
        let seen = fixture.seen.lock();
        assert_eq!(seen[reads..].iter().filter(|path| path.split('?').next() == Some("/api/v4/projects/71/issues")).count(), 1, "one authoritative affected-project backlog reconciliation");
        assert!(!seen[reads..].iter().any(|path| path.contains("retained-")));
    }
    let reconciled = fixture.seen.lock().len();
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    assert_eq!(fixture.seen.lock().len(), reconciled, "policy change is not replayed");
    let mut disabled = fleet.clone(); disabled.enabled = false;
    policy_edit(&runtime, &identity.key, PreferenceScope::Fleet, PreferenceChange::Set(PreferenceValue::TaskDispatcher(disabled.clone()))).await;
    let stopped = runtime.core().task_dispatcher_control("affected")?;
    assert!(stopped.stopped && !stopped.policy.enabled);
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    assert_eq!(fixture.seen.lock().len(), reconciled);
    policy_edit(&runtime, &identity.key, PreferenceScope::Fleet, PreferenceChange::Set(PreferenceValue::TaskDispatcher(fleet.clone()))).await;
    let reenabled = runtime.core().task_dispatcher_control("affected")?;
    assert!(reenabled.stopped && reenabled.policy.enabled);
    assert!(reenabled.epoch > stopped.epoch);
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    assert_eq!(fixture.seen.lock().len(), reconciled, "re-enabling does not clear Stop");
    assert!(runtime.task_dispatcher_resume_work("affected", stopped.epoch).await.is_err());
    let resumed = runtime.task_dispatcher_resume_work("affected", reenabled.epoch).await?;
    assert!(!resumed.stopped);
    assert_eq!(resumed.policy, fleet);
    assert!(resumed.items.is_empty() && !resumed.truncated);
    assert_eq!(resumed.epoch, reenabled.epoch + 1);
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    assert!(runtime.task_dispatcher_status("retained-0").await.is_err(), "unrelated history remains unread and unrepaired");

    let backlog_reads = || fixture.seen.lock().iter().filter(|path| path.split('?').next() == Some("/api/v4/projects/71/issues")).count();
    let before_startup = backlog_reads();
    runtime.task_dispatcher_drain(true, &cancel).await?;
    assert_eq!(backlog_reads(), before_startup + 1, "startup reconciles even an already projected policy");
    assert!(runtime.task_dispatcher_status("affected").await?.error.is_none());

    // Desired policy persists before projection. An actual failed Core update must
    // retain the producer's dirty cause even though its settings receipt fails.
    let mut repaired = fleet.clone(); repaired.required_labels = vec!["repair-after-dirty".into()];
    private_db.execute_batch("CREATE TRIGGER dispatcher_fail_policy_projection BEFORE UPDATE OF policy_json ON task_dispatcher_projects WHEN NEW.project_id='affected' BEGIN SELECT RAISE(FAIL,'private policy projection failure'); END;")?;
    let failed = runtime.apply_preferences(PreferencesApply {
        expected: runtime.get_preferences().await?.revision, scope: PreferenceScope::Fleet,
        edits: vec![PreferenceEdit { key: PreferenceKey::TaskDispatcher { repository: identity.key.clone() }, change: PreferenceChange::Set(PreferenceValue::TaskDispatcher(repaired.clone())) }],
    }).await;
    assert!(failed.is_err(), "positive failed-projection control");
    assert_eq!(runtime.core().task_dispatcher_control("affected")?.policy, fleet);
    assert_eq!(runtime.native_settings.task_dispatcher_policy(&identity.key).await?, repaired);
    assert!(runtime.task_dispatcher.projects.lock().contains("affected"));
    private_db.execute_batch("DROP TRIGGER dispatcher_fail_policy_projection;")?;
    let before_repair = backlog_reads();
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    assert_eq!(backlog_reads(), before_repair + 1);
    assert_eq!(runtime.core().task_dispatcher_control("affected")?.policy, repaired);
    assert!(runtime.task_dispatcher.projects.lock().is_empty());

    // A projection failure before its callback leaves no dirty cause. The durable
    // compact policy sweep must still discover and reconcile the desired change.
    let expected = runtime.get_preferences().await?.revision;
    let canaries = ProjectReadCanaries::arm(&runtime, &private_db)?;
    let mut before_callback = repaired.clone(); before_callback.required_labels = vec!["repair-before-dirty".into()];
    let failed = runtime.apply_preferences(PreferencesApply {
        expected, scope: PreferenceScope::Fleet,
        edits: vec![PreferenceEdit { key: PreferenceKey::TaskDispatcher { repository: identity.key.clone() }, change: PreferenceChange::Set(PreferenceValue::TaskDispatcher(before_callback.clone())) }],
    }).await;
    canaries.restore(&private_db)?;
    assert!(failed.is_err(), "positive pre-callback projection failure");
    assert_eq!(runtime.core().task_dispatcher_control("affected")?.policy, repaired);
    assert_eq!(runtime.native_settings.task_dispatcher_policy(&identity.key).await?, before_callback);
    assert!(runtime.task_dispatcher.projects.lock().is_empty());
    let before_repair = backlog_reads();
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    assert_eq!(backlog_reads(), before_repair + 1);
    assert_eq!(runtime.core().task_dispatcher_control("affected")?.policy, before_callback);
    assert!(runtime.task_dispatcher_status("affected").await?.error.is_none());

    // A genuine native HTTP failure creates durable recovery work. Deliver it
    // through scheduler13 rather than substituting a dispatcher timer or callback.
    fixture.replies.lock().insert("/api/v4/projects/71/issues".into(), provider::Reply { status: 503, body: json!({"message":"private service unavailable"}), link: None });
    runtime.task_dispatcher.policy_changed("affected");
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    assert!(runtime.task_dispatcher_status("affected").await?.error.is_some());
    assert!(runtime.task_dispatcher.projects.lock().is_empty());
    fixture.set("/api/v4/projects/71/issues", json!([]));
    runtime.core().schedule_tick(&runtime.identity().server_id, crate::reactor::now_ms() + 3_600_001)?;
    assert!(!runtime.core().pending_dispatcher_schedule_due(&runtime.identity().server_id, 256)?.is_empty());
    let before_retry = backlog_reads();
    compact_policy_drain(&runtime, &private_db, &cancel).await?;
    assert_eq!(backlog_reads(), before_retry + 1);
    assert!(runtime.core().pending_dispatcher_schedule_due(&runtime.identity().server_id, 256)?.is_empty());
    assert!(runtime.task_dispatcher_status("affected").await?.error.is_none());
    runtime.shutdown().await;
    Ok(())
}

/// Drain and observation callers hold pinned pointers, not the per-project drive or
/// issue-read state. Inline, these futures multiplied unoptimized poll frames until
/// `dispatcher_backlog_event_observes_only_changed_issues` exhausted a default 2 MiB stack.
#[test]
fn dispatcher_drive_and_issue_reads_stay_boxed_at_their_boundaries() {
    fn returned4<A, B, C, D, R>(_: impl Fn(A, B, C, D) -> R) -> usize { std::mem::size_of::<R>() }
    fn returned5<A, B, C, D, E, R>(_: impl Fn(A, B, C, D, E) -> R) -> usize { std::mem::size_of::<R>() }
    let pointer = std::mem::size_of::<usize>();
    assert_eq!(returned4::<&Arc<Runtime>, &str, super::DispatchCause, &CancellationToken, _>(Runtime::task_dispatcher_drive), pointer);
    assert_eq!(returned5::<&Arc<Runtime>, &ForgeReadOwner, ForgeIssuesRequest, noli_forge::transport::Priority, &CancellationToken, _>(Runtime::forge_issues_request_with_priority), pointer);
}
