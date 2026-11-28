//! Regression cases use the production Core and dispatcher transactions.
use crate::{Core, task_dispatcher::*};
use noli_ui_api::*;

fn observation(id: u64, created_ms: i64, checked_ms: i64) -> DispatchObservation {
    let repository = ForgeRepositoryRef { origin: ForgeOriginId("https://github.com".into()),
        id: StableRepositoryId::Github { repository_id: "17".into(), node_id: "R_17".into() } };
    let context = ForgeCacheContext { repository: repository.clone(), account: ForgeAccountId("019a5f00-0000-7000-8000-000000000001".into()),
        authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None };
    DispatchObservation { issue: ForgeResourceHandle { origin: repository.origin, account: context.account.clone(),
        repository: repository.id, kind: ForgeResourceKind::Issue,
        resource: ForgeResourceId::Github { id: id.to_string(), node_id: Some(format!("I_{id}")), number: Some(id.to_string()) },
        web_url: format!("https://github.com/team/repo/issues/{id}") }, context, state: "open".into(),
        labels: vec!["ready".into()], milestone_id: Some("5".into()), assignee_ids: vec![],
        source_revision: "fixture-observation".into(),
        dependencies_closed: Some(true), created_ms, checked_ms }
}
fn policy() -> TaskDispatcherPolicy {
    TaskDispatcherPolicy { enabled: true, model: Some("model".into()), required_labels: vec!["ready".into()],
        ..Default::default() }
}
fn configured() -> Core {
    let core = Core::open_in_memory().unwrap();
    core.task_dispatcher_configure("project", &policy()).unwrap();
    core
}

#[test]
fn task_dispatcher_is_off_by_default_and_requires_explicit_model() {
    let core = Core::open_in_memory().unwrap();
    let mut value = TaskDispatcherPolicy::default();
    assert!(!value.enabled);
    core.task_dispatcher_configure("project", &value).unwrap();
    core.task_dispatcher_observe("project", &observation(1, 1, 10)).unwrap();
    assert!(core.task_dispatcher_reserve_next("project", 0, 11).unwrap().is_none());
    value.enabled = true;
    assert!(core.task_dispatcher_configure("project", &value).is_err());
}

#[test]
fn task_dispatcher_authoritative_metadata_and_unknown_dependencies_fail_closed() {
    let mut source = observation(1, 1, 10);
    let mut rules = policy();
    rules.milestone_id = Some("5".into());
    assert_eq!(source.eligibility(&rules), TaskDispatchState::Eligible);
    source.dependencies_closed = None;
    assert_eq!(source.eligibility(&rules), TaskDispatchState::WaitingForDependency);
    source.dependencies_closed = Some(false);
    assert_eq!(source.eligibility(&rules), TaskDispatchState::WaitingForDependency);
    source.dependencies_closed = Some(true);
    source.state = "closed".into();
    assert_eq!(source.eligibility(&rules), TaskDispatchState::Ineligible);
    source.state = "open".into();
    source.labels.clear();
    assert_eq!(source.eligibility(&rules), TaskDispatchState::Ineligible);
    source.labels.push("ready".into());
    source.milestone_id = Some("6".into());
    assert_eq!(source.eligibility(&rules), TaskDispatchState::Ineligible);
    source.milestone_id = Some("5".into());
    source.assignee_ids.push("human".into());
    assert_eq!(source.eligibility(&rules), TaskDispatchState::Ineligible);
    rules.assignment = TaskDispatchAssignment::User { id: "human".into() };
    assert_eq!(source.eligibility(&rules), TaskDispatchState::Eligible);
    rules.excluded_labels.push("ready".into());
    assert_eq!(source.eligibility(&rules), TaskDispatchState::Ineligible);
}

#[test]
fn task_dispatcher_stable_order_independent_of_arrival() {
    for input in [[3, 1, 2], [2, 3, 1]] {
        let core = configured();
        for id in input { core.task_dispatcher_observe("project", &observation(id, if id == 3 { 0 } else { 1 }, 10)).unwrap(); }
        let permit = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
        assert!(permit.issue.same_resource(&observation(3, 0, 10).issue));
        assert!(core.task_dispatcher_reserve_next("project", 0, 11).unwrap().is_none());
        assert_eq!(core.task_dispatcher_snapshot("project").unwrap().items.iter().filter(|item| item.state == TaskDispatchState::Admitting).count(), 1);
    }
}

#[test]
fn task_dispatcher_burst_cannot_oversubscribe_daily_model_budget() {
    let core = Core::open_in_memory().unwrap();
    let mut rules = policy();
    rules.max_concurrent = 64;
    rules.max_workspaces = 64;
    rules.daily_usd_micros = 3_000_000;
    rules.model_daily_usd_micros.insert("model".into(), 2_000_000);
    core.task_dispatcher_configure("project", &rules).unwrap();
    for id in 1..=32 { core.task_dispatcher_observe("project", &observation(id, id as i64, 100)).unwrap(); }
    let permits = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..32).map(|_| scope.spawn(|| core.task_dispatcher_reserve_next("project", 0, 101).unwrap())).collect();
        handles.into_iter().filter_map(|handle| handle.join().unwrap()).collect::<Vec<_>>()
    });
    assert_eq!(permits.len(), 2);
    assert_ne!(permits[0].id, permits[1].id);
    assert_eq!(core.task_dispatcher_snapshot("project").unwrap().items.iter().filter(|item| item.state == TaskDispatchState::WaitingForBudget).count(), 30);
}

#[test]
fn task_dispatcher_stop_is_sticky_and_does_not_replay_reservations() {
    let core = configured();
    core.task_dispatcher_observe("project", &observation(1, 1, 10)).unwrap();
    let before = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
    assert!(core.task_dispatcher_stop("project").unwrap().is_empty());
    assert!(core.task_dispatcher_reserve_next("project", 0, 12).unwrap().is_none());
    core.task_dispatcher_configure("project", &policy()).unwrap();
    assert!(core.task_dispatcher_snapshot("project").unwrap().stopped);
    let epoch = core.task_dispatcher_snapshot("project").unwrap().epoch;
    assert!(core.task_dispatcher_resume("project", epoch - 1).is_err());
    core.task_dispatcher_resume("project", epoch).unwrap();
    let after = core.task_dispatcher_reserve_next("project", 0, 13).unwrap().unwrap();
    assert_ne!(before.id, after.id);
    assert_ne!(before.epoch, after.epoch);
}

#[test]
fn task_dispatcher_restart_preserves_waiting_and_stop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dispatcher.sqlite");
    let core = Core::open(&path).unwrap();
    core.task_dispatcher_configure("project", &policy()).unwrap();
    let mut issue = observation(1, 1, 10);
    issue.dependencies_closed = None;
    core.task_dispatcher_observe("project", &issue).unwrap();
    core.task_dispatcher_stop("project").unwrap();
    drop(core);
    let reopened = Core::open(&path).unwrap();
    reopened.task_dispatcher_recover(20).unwrap();
    let state = reopened.task_dispatcher_snapshot("project").unwrap();
    assert!(state.stopped);
    assert_eq!(state.items[0].state, TaskDispatchState::WaitingForDependency);
    assert!(reopened.task_dispatcher_reserve_next("project", 0, 21).unwrap().is_none());
}

#[test]
fn task_dispatcher_retry_is_durable_bounded_and_not_immediate() {
    let core = configured();
    core.task_dispatcher_observe("project", &observation(1, 1, 10)).unwrap();
    let permit = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
    core.task_dispatcher_retry(&permit, 100, 12).unwrap();
    assert!(core.task_dispatcher_retry(&permit, 100, 12).is_err());
    assert!(core.task_dispatcher_reserve_next("project", 0, 99).unwrap().is_none());
    assert!(core.task_dispatcher_reserve_next("project", 0, 100).unwrap().is_some());
}

#[test]
fn task_dispatcher_new_observation_fences_old_hold_and_uses_new_state() {
    let core = configured();
    let mut issue = observation(1, 1, 10);
    core.task_dispatcher_observe("project", &issue).unwrap();
    let permit = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
    issue.state = "closed".into(); issue.checked_ms = 12;
    core.task_dispatcher_observe("project", &issue).unwrap();
    assert!(core.task_dispatcher_retry(&permit, 100, 13).is_err());
    assert!(core.task_dispatcher_reserve_next("project", 0, 13).unwrap().is_none());
    core.task_dispatcher_observe("project", &observation(1, 1, 10)).unwrap();
    assert_eq!(core.task_dispatcher_snapshot("project").unwrap().items[0].state, TaskDispatchState::Ineligible);
}

fn candidate(permit: &DispatchPermit, source: &DispatchObservation) -> TaskAttempt {
    let id = TaskAttemptId(uuid::Uuid::new_v4().to_string());
    TaskAttempt {
        role: TaskAttemptRole::Writer,
        association: TaskAssociation { attempt_id: id.clone(), issue: source.issue.clone(),
            provenance: TaskIssueProvenance { issue: source.issue.clone(), context: source.context.clone(), snapshot_revision: source.source_revision.clone(), fetched_ms: source.checked_ms },
            machine_id: "fixture-machine".into(), project_id: permit.project_id.clone(), thread_id: format!("thread-{}", id.as_str()), workspace: None },
        phase: TaskSagaPhase::Reserved, revision: 0, base: "refs/heads/main".into(), base_oid: "a".repeat(40),
        branch: format!("noli/{}", id.as_str()), workspace_path: format!("/fixture/{}", id.as_str()),
        branch_created: false, worktree_created: false, thread_created: false, seed_created: false, watcher_id: None,
        settings: ThreadSettings { approval: ApprovalMode::AlwaysAsk, model: Some(permit.model.clone()), thinking: None, auto_compaction: None, extended_context: None, prewalk: None, profile: None }, created_ms: 11, updated_ms: 11, blocked_reason: None,
    }
}

fn bind(core: &Core, permit: &DispatchPermit, candidate: &TaskAttempt) -> crate::Result<TaskAttempt> {
    core.task_attempt_reserve(candidate, |tx, attempt| {
        crate::task_admission::reserve_in(tx, &attempt.association.attempt_id,
            &crate::task_saga::task_key(&attempt.association.issue)?, "/fixture/project", attempt.role, 11)?;
        bind_permit(tx, permit, attempt)
    })
}

#[test]
fn task_dispatcher_stop_before_saga_rolls_back_canonical_reservation() {
    let core = configured();
    let source = observation(1, 1, 10);
    core.task_dispatcher_observe("project", &source).unwrap();
    let permit = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
    let attempt = candidate(&permit, &source);
    core.task_dispatcher_stop("project").unwrap();
    assert!(bind(&core, &permit, &attempt).is_err());
    assert!(core.task_attempt(&attempt.association.attempt_id).unwrap().is_none());
    assert!(core.task_admission(&attempt.association.attempt_id).unwrap().is_none());
}

#[test]
fn task_dispatcher_saga_before_stop_returns_exact_attempt_for_verified_cancellation() {
    let core = configured();
    let source = observation(1, 1, 10);
    core.task_dispatcher_observe("project", &source).unwrap();
    let permit = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
    let attempt = bind(&core, &permit, &candidate(&permit, &source)).unwrap();
    let stopped = core.task_dispatcher_stop("project").unwrap();
    assert_eq!(stopped, vec![attempt.association.attempt_id.clone()]);
    assert_eq!(core.task_admission(&attempt.association.attempt_id).unwrap().unwrap().state, TaskAdmissionState::Reserved);
    assert!(core.task_dispatcher_thread_budget(&attempt.association.thread_id).is_err());
}

#[test]
fn task_dispatcher_all_waiting_states_survive_restart_without_becoming_eligible() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("waiting.sqlite");
    let core = Core::open(&path).unwrap();
    let mut rules = policy(); rules.max_concurrent = 4; rules.max_workspaces = 4;
    core.task_dispatcher_configure("project", &rules).unwrap();
    let waiting = [TaskDispatchState::WaitingForReview, TaskDispatchState::WaitingForCi,
        TaskDispatchState::WaitingForInput, TaskDispatchState::WaitingForDependency];
    for (index, state) in waiting.iter().enumerate() {
        let source = observation(index as u64 + 1, index as i64, 10);
        core.task_dispatcher_observe("project", &source).unwrap();
        let permit = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
        let attempt = bind(&core, &permit, &candidate(&permit, &source)).unwrap();
        let item = core.task_dispatcher_snapshot("project").unwrap().items.into_iter()
            .find(|item| item.attempt_id.as_ref() == Some(&attempt.association.attempt_id)).unwrap();
        core.task_dispatcher_transition(&attempt.association.attempt_id, item.revision, *state, 12).unwrap();
    }
    drop(core);
    let core = Core::open(&path).unwrap(); core.task_dispatcher_recover(20).unwrap();
    let snapshot = core.task_dispatcher_snapshot("project").unwrap();
    assert_eq!(snapshot.items.iter().map(|item| item.state).collect::<Vec<_>>(), waiting);
    assert!(core.task_dispatcher_reserve_next("project", 0, 21).unwrap().is_none());
}

#[test]
fn task_dispatcher_retry_attention_and_backoff_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retry.sqlite");
    let core = Core::open(&path).unwrap();
    core.task_dispatcher_configure("project", &policy()).unwrap();
    core.task_dispatcher_error("project", Some("Waiting for native service.")).unwrap();
    assert_eq!(core.task_dispatcher_retry_due("project", 1_000, 10).unwrap(), 60_010);
    drop(core);
    let core = Core::open(&path).unwrap();
    core.task_dispatcher_recover(20).unwrap();
    assert_eq!(core.task_dispatcher_snapshot("project").unwrap().error.as_deref(), Some("Waiting for native service."));
    assert_eq!(core.task_dispatcher_retry_due("project", 1_000, 20).unwrap(), 120_020);
    assert_eq!(core.task_dispatcher_retry_due("project", 7_200_000, 20).unwrap(), 7_200_020);
    core.task_dispatcher_error("project", None).unwrap();
    assert_eq!(core.task_dispatcher_retry_due("project", 1_000, 30).unwrap(), 60_030);
}

#[test]
fn task_dispatcher_refresh_does_not_erase_retry_deadline_or_state() {
    let core = configured();
    let mut source = observation(1, 1, 10);
    core.task_dispatcher_observe("project", &source).unwrap();
    let permit = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
    core.task_dispatcher_retry(&permit, 100, 12).unwrap();
    source.checked_ms = 20;
    core.task_dispatcher_observe("project", &source).unwrap();
    assert_eq!(core.task_dispatcher_snapshot("project").unwrap().items[0].state, TaskDispatchState::RetryableError);
    assert!(core.task_dispatcher_reserve_next("project", 0, 99).unwrap().is_none());
    assert!(core.task_dispatcher_reserve_next("project", 0, 100).unwrap().is_some());
}

#[test]
fn task_dispatcher_internal_work_is_not_renderer_truncated() {
    let core = configured();
    for id in 1..=300 { core.task_dispatcher_observe("project", &observation(id, id as i64, 1_000)).unwrap(); }
    assert!(core.task_dispatcher_snapshot("project").unwrap().truncated);
    assert_eq!(core.task_dispatcher_pending("project").unwrap().len(), 300);
}

#[test]
fn task_dispatcher_actor_change_revokes_unbound_selection() {
    let core = configured();
    let source = observation(1, 1, 10);
    core.task_dispatcher_observe("project", &source).unwrap();
    let permit = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
    let mut next = source.context.clone(); next.account = ForgeAccountId("019a5f00-0000-7000-8000-000000000002".into());
    core.task_dispatcher_reauthorize("project", &next, 12).unwrap();
    assert!(bind(&core, &permit, &candidate(&permit, &source)).is_err());
    assert!(core.task_dispatcher_reserve_next("project", 0, 13).unwrap().is_none());
    assert_eq!(core.task_dispatcher_snapshot("project").unwrap().items[0].state, TaskDispatchState::Ineligible);
}

#[test]
fn task_dispatcher_no_native_turn_is_not_completion() {
    let core = configured();
    assert_eq!(core.task_dispatcher_native_state(&crate::ThreadId::new("not-created")).unwrap(), Some(TaskDispatchState::Admitting));
}

#[test]
fn task_dispatcher_compact_control_matches_defaults_and_stop_epochs() {
    let core = Core::open_in_memory().unwrap();
    let defaults = core.task_dispatcher_control("unconfigured").unwrap();
    let snapshot = core.task_dispatcher_snapshot("unconfigured").unwrap();
    assert_eq!(defaults, DispatchControl { policy: snapshot.policy, epoch: snapshot.epoch, stopped: snapshot.stopped });
    assert_eq!(defaults.policy, TaskDispatcherPolicy::default());
    assert_eq!(defaults.epoch, 0);
    assert!(!defaults.stopped);
    // A compact default does not create admission authority or a durable project row.
    assert!(core.task_dispatcher_reserve_next("unconfigured", 0, 1).is_err());
    core.task_dispatcher_configure("project", &policy()).unwrap();
    let enabled = core.task_dispatcher_control("project").unwrap();
    core.task_dispatcher_configure("project", &policy()).unwrap();
    assert_eq!(core.task_dispatcher_control("project").unwrap(), enabled);
    core.task_dispatcher_stop("project").unwrap();
    let stopped = core.task_dispatcher_control("project").unwrap();
    assert!(stopped.stopped);
    assert_eq!(stopped.epoch, enabled.epoch + 1);
    let mut changed = policy();
    changed.enabled = false;
    core.task_dispatcher_configure("project", &changed).unwrap();
    let disabled = core.task_dispatcher_control("project").unwrap();
    assert_eq!(disabled.policy, changed);
    assert!(disabled.stopped);
    assert_eq!(disabled.epoch, stopped.epoch + 1);
    core.task_dispatcher_configure("project", &policy()).unwrap();
    let reenabled = core.task_dispatcher_control("project").unwrap();
    assert!(reenabled.policy.enabled && reenabled.stopped);
    assert_eq!(reenabled.epoch, disabled.epoch + 1);
    assert!(core.task_dispatcher_resume("project", stopped.epoch).is_err());
    core.task_dispatcher_resume("project", reenabled.epoch).unwrap();
    let resumed = core.task_dispatcher_control("project").unwrap();
    assert!(!resumed.stopped);
    assert_eq!(resumed.epoch, reenabled.epoch + 1);
    core.task_dispatcher_recover(20).unwrap();
    assert_eq!(core.task_dispatcher_control("project").unwrap().epoch, resumed.epoch + 1);
}

#[test]
fn task_dispatcher_compact_control_does_not_decode_retained_history() {
    let core = Core::open_in_memory().unwrap();
    for index in 0..16 {
        let project = format!("retained-{index}");
        core.task_dispatcher_configure(&project, &policy()).unwrap();
        for id in 1..=300 {
            core.task_dispatcher_observe(&project, &observation(id, id as i64, 1_000)).unwrap();
        }
        let snapshot = core.task_dispatcher_snapshot(&project).unwrap();
        assert!(snapshot.truncated);
        assert_eq!(snapshot.items.len(), 256);
        assert_eq!(snapshot.items[0].issue, observation(1, 1, 1_000).issue);
    }
    // A private decode canary makes any accidental renderer read fail. Start with
    // real retained rows and first prove that the renderer could read them.
    core.conn().execute("UPDATE task_dispatcher_items SET issue_json='{}'", []).unwrap();
    for index in 0..16 {
        let project = format!("retained-{index}");
        assert_eq!(core.task_dispatcher_control(&project).unwrap().policy, policy());
        assert!(core.task_dispatcher_snapshot(&project).is_err(), "positive decode canary");
    }
}

#[test]
fn task_dispatcher_policy_projects_match_current_repository_presence() {
    let core = Core::open_in_memory().unwrap();
    let locator = |provider: serde_json::Value, key: &str| {
        serde_json::json!({
            "forge": provider, "host": "forge.example", "path": "team/repo",
            "remote": "origin", "key": key,
        })
        .to_string()
    };
    {
        let conn = core.conn();
        for (id, provider) in [
            ("github", Some("github")),
            ("gitlab", Some("gitlab")),
            ("custom", None),
            ("active", Some("github")),
            ("disconnected", None),
            ("null-repository", None),
            ("missing-projection", None),
        ] {
            conn.execute(
                "INSERT INTO projects(id,name,path,is_git,created_ms) VALUES(?1,?1,?1,1,0)",
                [id],
            )
            .unwrap();
            if id == "missing-projection" {
                continue;
            }
            let repository = (!matches!(id, "disconnected" | "null-repository"))
                .then(|| locator(serde_json::json!(provider), &format!("forge.example/{id}")));
            conn.execute("INSERT INTO project_forge(project_id,repository) VALUES(?1,?2)", rusqlite::params![id, repository]).unwrap();
        }
    }
    let canonical = || core.list_projects().unwrap().into_iter().filter_map(|project| {
        project.repository.map(|repository| DispatchPolicyProject { project_id: project.id, repository_key: repository.key })
    }).collect::<Vec<_>>();
    let selected = core.task_dispatcher_policy_projects().unwrap();
    assert_eq!(selected, canonical());
    assert_eq!(
        selected
            .iter()
            .map(|project| project.project_id.as_str())
            .collect::<Vec<_>>(),
        ["active", "custom", "github", "gitlab"]
    );
    // Reconnect, disconnect and a changed locator are read durably, not cached.
    {
        let conn = core.conn();
        conn.execute(
            "UPDATE project_forge SET repository=NULL WHERE project_id='custom'",
            [],
        )
        .unwrap();
        for id in ["disconnected", "gitlab"] {
            conn.execute(
                "UPDATE project_forge SET repository=?2 WHERE project_id=?1",
                rusqlite::params![
                    id,
                    locator(
                        serde_json::json!("gitlab"),
                        &format!("forge.example/changed/{id}")
                    )
                ],
            )
            .unwrap();
        }
    }
    let selected = core.task_dispatcher_policy_projects().unwrap();
    assert_eq!(selected, canonical());
    assert!(
        !selected
            .iter()
            .any(|project| project.project_id == "custom")
    );
    assert!(
        selected
            .iter()
            .any(|project| project.project_id == "disconnected"
                && project.repository_key == "forge.example/changed/disconnected")
    );
    assert!(selected.iter().any(|project| project.project_id == "gitlab"
        && project.repository_key == "forge.example/changed/gitlab"));
}

#[test]
fn task_dispatcher_budget_control_is_not_renderer_truncated() {
    let core = configured();
    for id in 1..=300 { core.task_dispatcher_observe("project", &observation(id, id as i64, 1_000)).unwrap(); }
    assert!(!core.task_dispatcher_waiting_for_budget("project").unwrap());
    core.conn().execute("UPDATE task_dispatcher_items SET state='waiting_for_budget' WHERE created_ms=300", []).unwrap();
    assert!(!core.task_dispatcher_snapshot("project").unwrap().items.iter().any(|item| item.state == TaskDispatchState::WaitingForBudget));
    assert!(core.task_dispatcher_waiting_for_budget("project").unwrap());
    assert!(!core.task_dispatcher_waiting_for_budget("unconfigured").unwrap());
}

#[cfg(feature = "snapshot-profile")]
#[test]
fn task_dispatcher_compact_control_executes_one_statement_with_retained_items() {
    // Run this opt-in profiling control with --test-threads=1. The existing
    // profiler owns process-wide samples and must not mix independent fixtures.
    let core = configured();
    for id in 1..=300 { core.task_dispatcher_observe("project", &observation(id, id as i64, 1_000)).unwrap(); }
    let _ = crate::snapshot_profile::drain();
    let control = core.task_dispatcher_control("project").unwrap();
    let measured = crate::snapshot_profile::drain();
    assert_eq!(control.policy, policy());
    assert_eq!(measured.queries.len(), 1, "one indexed project-control statement, no item-history statement");
    assert_eq!(measured.locks.len(), 1);
    assert!(measured.bodies.is_empty());
    println!("DISPATCHER_COMPACT_CONTROL_MEASUREMENTS {}", serde_json::to_string(&measured).unwrap());
}

#[test]
fn task_dispatcher_observations_read_only_requested_identities_by_primary_key() {
    let core = configured();
    // A large retained history of ineligible issues and a small current backlog.
    for id in 1..=5_000u64 { let mut retained = observation(id, id as i64, 1_000); retained.state = "closed".into(); core.task_dispatcher_observe("project", &retained).unwrap(); }
    let current = [observation(17, 17, 1_000).issue, observation(4_999, 4_999, 1_000).issue, observation(9_999, 9_999, 1_000).issue];
    let found = core.task_dispatcher_observations("project", &current).unwrap();
    assert_eq!(found.len(), 2, "only stored, requested identities are read");
    assert!(found.iter().all(|stored| current.iter().any(|issue| issue.same_resource(&stored.issue))));
    let many = (1..=450u64).map(|id| observation(id, id as i64, 1_000).issue).collect::<Vec<_>>();
    assert_eq!(core.task_dispatcher_observations("project", &many).unwrap().len(), 450, "batches cover every requested identity");
    let plan: Vec<String> = core.conn().prepare("EXPLAIN QUERY PLAN SELECT observation_json FROM task_dispatcher_items WHERE project_id=?1 AND issue_key IN (?2,?3) AND attempt_id IS NULL").unwrap()
        .query_map(["project", "a", "b"], |row| row.get::<_, String>(3)).unwrap().map(Result::unwrap).collect();
    assert!(plan.iter().any(|detail| detail.contains("USING INDEX") || detail.contains("PRIMARY KEY")), "{plan:?}");
}

#[test]
fn task_dispatcher_retention_removes_released_holds_and_closed_items_only() {
    const DAY: i64 = 86_400_000;
    let core = configured();
    let closed = |id: u64, checked: i64| { let mut issue = observation(id, id as i64, checked); issue.state = "closed".into(); issue };
    // A hold released before it bound an attempt, on an issue that then closed.
    core.task_dispatcher_observe("project", &observation(1, 1, 10)).unwrap();
    let released = core.task_dispatcher_reserve_next("project", 0, 11).unwrap().unwrap();
    core.task_dispatcher_fail(&released, 12).unwrap();
    core.task_dispatcher_observe("project", &closed(1, 20)).unwrap();
    // A closed issue, an open but ineligible one, and a bound attempt whose issue closed.
    core.task_dispatcher_observe("project", &closed(2, 10)).unwrap();
    let mut unlabeled = observation(3, 3, 10); unlabeled.labels.clear();
    core.task_dispatcher_observe("project", &unlabeled).unwrap();
    let source = observation(4, 4, 10);
    core.task_dispatcher_observe("project", &source).unwrap();
    let bound = core.task_dispatcher_reserve_next("project", 0, 13).unwrap().unwrap();
    bind(&core, &bound, &candidate(&bound, &source)).unwrap();
    core.task_dispatcher_observe("project", &closed(4, 30)).unwrap();
    let items = |core: &Core| core.task_dispatcher_snapshot("project").unwrap().items.iter()
        .map(|item| match &item.issue.resource { ForgeResourceId::Github { id, .. } => id.clone(), _ => unreachable!() }).collect::<Vec<_>>();
    let reservations = |core: &Core| core.conn().prepare("SELECT id FROM task_dispatcher_reservations ORDER BY created_ms").unwrap()
        .query_map([], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect::<Vec<_>>();
    // Within the window nothing is removed.
    assert!(core.task_dispatcher_reserve_next("project", 0, 7 * DAY).unwrap().is_none());
    assert_eq!(items(&core), ["1", "2", "3", "4"]);
    assert_eq!(reservations(&core), [released.id.clone(), bound.id.clone()]);
    // A recently closed issue is retained past the others' window.
    core.task_dispatcher_observe("project", &closed(5, 8 * DAY)).unwrap();
    assert!(core.task_dispatcher_reserve_next("project", 0, 8 * DAY + 1).unwrap().is_none());
    assert_eq!(items(&core), ["3", "4", "5"], "closed, never-bound issues observed over seven days ago are removed");
    assert_eq!(reservations(&core), std::slice::from_ref(&bound.id), "the released hold is removed; the bound one stays with its attempt");
    // A reopened issue is observed afresh.
    core.task_dispatcher_observe("project", &observation(2, 2, 8 * DAY + 2)).unwrap();
    assert_eq!(items(&core), ["2", "3", "4", "5"]);
}
