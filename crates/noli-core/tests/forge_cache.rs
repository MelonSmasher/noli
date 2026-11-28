#![allow(clippy::unwrap_used)]
use noli_core::forge_cache::{ForgeResourceCache, CACHE_FILE_NAME};
use noli_ui_api::*;

fn fixture(account: &str) -> (ForgeCacheContext, ForgeResource) {
    let repository = StableRepositoryId::Gitlab { project_id: "9007199254740993".into() };
    let context = ForgeCacheContext { repository: ForgeRepositoryRef { origin: ForgeOriginId("https://git.example".into()), id: repository.clone() },
        account: ForgeAccountId(account.into()), authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None };
    let resource = ForgeResource { handle: ForgeResourceHandle { origin: context.repository.origin.clone(), account: context.account.clone(), repository,
        kind: ForgeResourceKind::Label, resource: ForgeResourceId::Gitlab { id: "88".into(), number: None }, web_url: "https://git.example/group/project/-/labels/88".into() },
        data: ForgeResourceData::Label(LabelResource { name: "security".into(), description: None, color: "#123456".into(), extension: ForgeExtension::Gitlab(GitlabLabel { text_color: "#ffffff".into(), priority: None, is_project_label: true, archived: false }) }) };
    (context, resource)
}
const A: &str = "019a12a0-0000-7000-8000-000000000001";
const B: &str = "019a12a0-0000-7000-8000-000000000002";
fn validators() -> ForgeValidators { ForgeValidators { etag: Some("\"one\"".into()), last_modified: None } }

#[test]
fn offline_partition_and_rename_keep_identity_not_freshness() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (context, resource) = fixture(A);
    cache.reauthorize(&context.account, 1).unwrap();
    cache.store_200(&context, resource.clone(), 100, validators()).unwrap();
    let mut renamed = resource.handle.clone(); renamed.web_url = "https://git.example/group/renamed/-/labels/88".into();
    assert!(renamed.same_resource(&resource.handle));
    let cached = cache.read(&context, &renamed, true).unwrap().unwrap();
    assert_eq!(cached.fetched_ms, 100);
    assert_eq!(cached.freshness, ForgeFreshness::Stale { checked_ms: 100, reason: ForgeStaleReason::Offline });
    let (other, other_resource) = fixture(B);
    cache.reauthorize(&other.account, 1).unwrap();
    assert!(cache.read(&other, &other_resource.handle, true).unwrap().is_none());
    let mut changed = context.clone(); changed.origin_revision += 1;
    assert!(cache.conditional(&changed, &resource.handle).unwrap().is_none());
}

#[test]
fn conditional_ticket_is_exact_single_use_and_revocation_fences_late_writes() {
    let dir = tempfile::tempdir().unwrap(); let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (context, resource) = fixture(A); cache.reauthorize(&context.account, 1).unwrap();
    cache.store_200(&context, resource.clone(), 100, validators()).unwrap();
    let replaced = cache.conditional(&context, &resource.handle).unwrap().unwrap();
    cache.store_200(&context, resource.clone(), 110, validators()).unwrap();
    assert!(cache.confirm_304(&context, &resource.handle, replaced, 120).is_err());
    let ticket = cache.conditional(&context, &resource.handle).unwrap().unwrap();
    let fresh = cache.confirm_304(&context, &resource.handle, ticket, 130).unwrap();
    assert_eq!(fresh.fetched_ms, 110);
    assert_eq!(fresh.freshness, ForgeFreshness::Fresh { checked_ms: 130 });
    assert_eq!(cache.purge_account(&context.account).unwrap(), 1);
    assert!(cache.read(&context, &resource.handle, true).is_err());
    assert!(cache.store_200(&context, resource.clone(), 140, validators()).is_err());
    assert!(cache.reauthorize(&context.account, 1).is_err());
    cache.reauthorize(&context.account, 2).unwrap();
    let mut renewed = context.clone(); renewed.authorization_generation = 2;
    assert!(cache.read(&renewed, &resource.handle, true).unwrap().is_none());
}

#[test]
fn overlapping_304_tickets_keep_one_body_incarnation_until_replace_or_purge() {
    let dir = tempfile::tempdir().unwrap(); let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (context, resource) = fixture(A); cache.reauthorize(&context.account, 1).unwrap();
    cache.store_200(&context, resource.clone(), 100, validators()).unwrap();
    let first = cache.conditional(&context, &resource.handle).unwrap().unwrap();
    let second = cache.conditional(&context, &resource.handle).unwrap().unwrap();
    for (ticket, checked_ms) in [(first, 130), (second, 140)] {
        let snapshot = cache.confirm_304(&context, &resource.handle, ticket, checked_ms).unwrap();
        assert_eq!(snapshot.resource, resource);
        assert_eq!(snapshot.fetched_ms, 100);
        assert_eq!(snapshot.freshness, ForgeFreshness::Fresh { checked_ms });
        assert_eq!(snapshot.validators, validators());
    }
    let first = cache.conditional(&context, &resource.handle).unwrap().unwrap();
    let second = cache.conditional(&context, &resource.handle).unwrap().unwrap();
    cache.store_200(&context, resource.clone(), 150, validators()).unwrap();
    for ticket in [first, second] {
        assert!(cache.confirm_304(&context, &resource.handle, ticket, 160).is_err());
    }
    let first = cache.conditional(&context, &resource.handle).unwrap().unwrap();
    let second = cache.conditional(&context, &resource.handle).unwrap().unwrap();
    assert_eq!(cache.purge_account(&context.account).unwrap(), 1);
    for ticket in [first, second] {
        assert!(cache.confirm_304(&context, &resource.handle, ticket, 170).is_err());
    }
}

#[test]
fn provider_origin_repository_and_unknown_data_fail_closed() {
    let dir = tempfile::tempdir().unwrap(); let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (context, resource) = fixture(A); cache.reauthorize(&context.account, 1).unwrap();
    for url in ["https://attacker.example/group/project", "https://user:password@git.example/group/project", "https://git.example/group/project?token=secret", "http://git.example/group/project"] {
        let mut wrong = resource.clone(); wrong.handle.web_url = url.into();
        assert!(cache.store_200(&context, wrong, 100, validators()).is_err());
    }
    let mut wrong = resource.clone(); wrong.handle.resource = ForgeResourceId::Github { id: "88".into(), node_id: None, number: None };
    assert!(cache.store_200(&context, wrong, 100, validators()).is_err());
    let mut wrong = resource.clone(); wrong.handle.repository = StableRepositoryId::Gitlab { project_id: "123".into() };
    assert!(cache.store_200(&context, wrong, 100, validators()).is_err());
    let mut body = serde_json::to_value(resource).unwrap(); body["data"]["data"]["unknown"] = true.into();
    assert!(serde_json::from_value::<ForgeResource>(body).is_err());
    assert!(dir.path().join(CACHE_FILE_NAME).is_file());
    assert!(!dir.path().join("state.db").exists());
}

#[test]
fn oversized_observations_and_foreign_databases_are_not_modified() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (context, mut resource) = fixture(A); cache.reauthorize(&context.account, 1).unwrap();
    if let ForgeResourceData::Label(label) = &mut resource.data {
        label.description = Some("x".repeat(noli_core::forge_cache::MAX_RESOURCE_BYTES));
    }
    assert!(cache.store_200(&context, resource, 100, validators()).is_err());
    let other = tempfile::tempdir().unwrap();
    let foreign = rusqlite::Connection::open(other.path().join(CACHE_FILE_NAME)).unwrap();
    foreign.execute_batch("CREATE TABLE durable_history(value TEXT); INSERT INTO durable_history VALUES('retained');").unwrap();
    assert!(ForgeResourceCache::open(other.path()).is_err());
    assert_eq!(foreign.query_row("SELECT value FROM durable_history", [], |r| r.get::<_, String>(0)).unwrap(), "retained");
    assert_eq!(foreign.query_row("SELECT count(*) FROM sqlite_schema WHERE name IN('actors','resources')", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn row_capacity_evicts_old_observations_not_latest_or_other_state() {
    let dir = tempfile::tempdir().unwrap(); let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (context, original) = fixture(A); cache.reauthorize(&context.account, 1).unwrap();
    for index in 1..=noli_core::forge_cache::MAX_CACHE_ROWS + 1 {
        let mut value = original.clone();
        value.handle.resource = ForgeResourceId::Gitlab { id: index.to_string(), number: None };
        cache.store_200(&context, value, i64::try_from(index).unwrap(), validators()).unwrap();
    }
    let mut first = original.handle.clone(); first.resource = ForgeResourceId::Gitlab { id: "1".into(), number: None };
    let mut latest = original.handle.clone(); latest.resource = ForgeResourceId::Gitlab { id: (noli_core::forge_cache::MAX_CACHE_ROWS + 1).to_string(), number: None };
    assert!(cache.read(&context, &first, true).unwrap().is_none());
    assert!(cache.read(&context, &latest, true).unwrap().is_some());
    let db = rusqlite::Connection::open(dir.path().join(CACHE_FILE_NAME)).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM resources", [], |r| r.get::<_, i64>(0)).unwrap(), i64::try_from(noli_core::forge_cache::MAX_CACHE_ROWS).unwrap());
}

#[test]
fn revoke_before_activation_cannot_resurrect_or_purge_a_newer_reconnect() {
    let dir = tempfile::tempdir().unwrap(); let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (mut context, resource) = fixture(A);
    assert_eq!(cache.purge_account_generation(&context.account, 1).unwrap(), 0);
    assert!(cache.reauthorize(&context.account, 1).is_err());
    context.authorization_generation = 2;
    cache.reauthorize(&context.account, 2).unwrap();
    cache.store_200(&context, resource.clone(), 100, validators()).unwrap();
    assert_eq!(cache.purge_account_generation(&context.account, 1).unwrap(), 0);
    assert!(cache.read(&context, &resource.handle, true).unwrap().is_some());
    assert_eq!(cache.purge_account_generation(&context.account, 2).unwrap(), 1);
    assert!(cache.read(&context, &resource.handle, true).is_err());
    assert!(cache.reauthorize(&context.account, u64::MAX).is_err());
}

#[test]
fn linked_job_metadata_cannot_claim_a_label_is_its_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (context, label) = fixture(A);
    cache.reauthorize(&context.account, 1).unwrap();
    let mut handle = label.handle.clone(); handle.kind = ForgeResourceKind::Job;
    let mut job = ForgeResource { handle, data: ForgeResourceData::Job(JobResource {
        pipeline: label.handle, name: "test".into(), started_ms: None, finished_ms: None,
        extension: ForgeExtension::Gitlab(GitlabJob { status: GitlabJobStatus::Manual, stage: "test".into(), allow_failure: false,
            retried: false, runner_id: None, failure_reason: None, environment: None, artifacts_expire_ms: None }),
    }) };
    assert!(cache.store_200(&context, job.clone(), 100, validators()).is_err());
    let ForgeResourceData::Job(body) = &mut job.data else { panic!("job metadata"); };
    body.pipeline.kind = ForgeResourceKind::Pipeline;
    cache.store_200(&context, job.clone(), 100, validators()).unwrap();
    assert_eq!(cache.read(&context, &job.handle, true).unwrap().unwrap().resource, job);
}

#[test]
fn numbered_endpoints_do_not_borrow_other_number_validators() {
    let dir = tempfile::tempdir().unwrap(); let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (context, mut resource) = fixture(A);
    resource.handle.kind = ForgeResourceKind::Issue;
    resource.handle.resource = ForgeResourceId::Gitlab { id: "88".into(), number: Some("17".into()) };
    resource.handle.web_url = "https://git.example/group/project/-/issues/17".into();
    resource.data = ForgeResourceData::Issue(IssueResource {
        title: "Numbered issue".into(), body: None, author: None, assignees: vec![], labels: vec![], milestone: None,
        created_ms: 100, updated_ms: 100, extension: ForgeExtension::Gitlab(GitlabIssue {
            state: GitlabIssueState::Opened, confidential: false, discussion_locked: false, issue_type: "issue".into(), weight: None, due_date: None,
        }),
    });
    cache.reauthorize(&context.account, 1).unwrap();
    cache.store_200(&context, resource.clone(), 100, validators()).unwrap();
    assert!(cache.conditional(&context, &resource.handle).unwrap().is_some());
    let mut different_endpoint = resource.handle.clone();
    different_endpoint.resource = ForgeResourceId::Gitlab { id: "88".into(), number: Some("18".into()) };
    assert!(different_endpoint.same_resource(&resource.handle));
    assert!(cache.conditional(&context, &different_endpoint).unwrap().is_none());
    assert!(cache.read(&context, &different_endpoint, true).unwrap().is_none());
}

#[test]
fn cached_github_node_claims_must_agree_with_numeric_identity() {
    let dir = tempfile::tempdir().unwrap(); let cache = ForgeResourceCache::open(dir.path()).unwrap();
    let (mut context, mut resource) = fixture(A);
    context.repository.id = StableRepositoryId::Github { repository_id: "99".into(), node_id: "repo-node".into() };
    resource.handle.repository = context.repository.id.clone();
    resource.handle.resource = ForgeResourceId::Github { id: "88".into(), node_id: Some("label-node".into()), number: None };
    let ForgeResourceData::Label(body) = &mut resource.data else { panic!("label metadata"); };
    body.extension = ForgeExtension::Github(GithubLabel { node_id: "label-node".into(), default: false });
    cache.reauthorize(&context.account, 1).unwrap();
    cache.store_200(&context, resource.clone(), 100, validators()).unwrap();
    let mut contradictory = resource.handle.clone();
    contradictory.resource = ForgeResourceId::Github { id: "88".into(), node_id: Some("different-node".into()), number: None };
    assert!(!contradictory.same_resource(&resource.handle));
    assert!(cache.read(&context, &contradictory, true).is_err());
    let ticket = cache.conditional(&context, &contradictory).unwrap().unwrap();
    assert!(cache.confirm_304(&context, &contradictory, ticket, 200).is_err());
    assert_eq!(cache.read(&context, &resource.handle, true).unwrap().unwrap().freshness,
        ForgeFreshness::Stale { checked_ms: 100, reason: ForgeStaleReason::Offline });
}

#[test]
fn repository_handle_node_must_agree_with_known_stable_identity() {
    let (mut context, resource) = fixture(A);
    context.repository.id = StableRepositoryId::Github { repository_id: "99".into(), node_id: "repository-node".into() };
    let mut handle = resource.handle;
    handle.repository = context.repository.id.clone(); handle.kind = ForgeResourceKind::Repository;
    handle.resource = ForgeResourceId::Github { id: "99".into(), node_id: Some("different-node".into()), number: None };
    assert!(handle.validate_for(&context).is_err());
    handle.resource = ForgeResourceId::Github { id: "99".into(), node_id: Some("repository-node".into()), number: None };
    assert!(handle.validate_for(&context).is_ok());
}

/// The trigger-maintained totals equal a full count after inserts, replaces,
/// purges and evictions, and persist across reopen.
#[test]
fn eviction_totals_equal_a_full_count_and_persist_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let full = |db: &rusqlite::Connection| -> (i64, i64) {
        db.query_row("SELECT count(*),coalesce(sum(bytes),0) FROM resources", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    };
    let totals = |db: &rusqlite::Connection| -> (i64, i64) {
        db.query_row("SELECT rows,bytes FROM cache_totals WHERE id=1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    };
    {
        let cache = ForgeResourceCache::open(dir.path()).unwrap();
        let (context, original) = fixture(A);
        let (other, other_original) = fixture(B);
        cache.reauthorize(&context.account, 1).unwrap();
        cache.reauthorize(&other.account, 1).unwrap();
        for index in 1..=40_u32 {
            let mut value = original.clone();
            value.handle.resource = ForgeResourceId::Gitlab { id: (index % 25 + 1).to_string(), number: None };
            if let ForgeResourceData::Label(label) = &mut value.data { label.description = Some("d".repeat(index as usize * 7)); }
            cache.store_200(&context, value, i64::from(index), validators()).unwrap();
            let mut value = other_original.clone();
            value.handle.resource = ForgeResourceId::Gitlab { id: index.to_string(), number: None };
            cache.store_200(&other, value, i64::from(index), validators()).unwrap();
        }
        let db = rusqlite::Connection::open(dir.path().join(CACHE_FILE_NAME)).unwrap();
        assert_eq!(totals(&db), full(&db));
        cache.purge_account(&other.account).unwrap();
        assert_eq!(totals(&db), full(&db));
        assert_eq!(full(&db).0, 25);
    }
    let db = rusqlite::Connection::open(dir.path().join(CACHE_FILE_NAME)).unwrap();
    let expected = full(&db);
    let _cache = ForgeResourceCache::open(dir.path()).unwrap();
    assert_eq!(totals(&db), expected);
}
