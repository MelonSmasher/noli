//! Throwaway runtime proof. Never opens an existing profile or user's database.
use noli_core::{BindingId, CommandId, Core, DecidedEvent, NewOperation, ThreadId};
use noli_core::forge_cache::{ForgeResourceCache, CACHE_FILE_NAME};
use noli_protocol::{NativeSessionId, Operation, ResumeHandle};
use noli_ui_api::*;

fn resource(context: &ForgeCacheContext) -> ForgeResource {
    ForgeResource { handle: ForgeResourceHandle { origin: context.repository.origin.clone(), account: context.account.clone(), repository: context.repository.id.clone(), kind: ForgeResourceKind::Label,
        resource: ForgeResourceId::Gitlab { id: "9007199254740997".into(), number: None }, web_url: "https://git.example/group/project/-/labels/9007199254740997".into() },
        data: ForgeResourceData::Label(LabelResource { name: "private label".into(), description: Some("actor-separated observation".into()), color: "#123456".into(),
            extension: ForgeExtension::Gitlab(GitlabLabel { text_color: "#ffffff".into(), priority: None, is_project_label: true, archived: false }) }) }
}

// Typed offline records, not claims of live endpoints for the broader187reader.
fn named_resources(context: &ForgeCacheContext) -> Vec<ForgeResource> {
    let github = context.repository.id.provider() == ForgeKind::Github;
    let handle = |kind| {
        let resource = match (github, kind) {
            (true, ForgeResourceKind::Tag) => ForgeResourceId::GithubTag { name: "v1".into() },
            (false, ForgeResourceKind::Tag) => ForgeResourceId::GitlabTag { name: "v1".into() },
            (false, ForgeResourceKind::Release) => ForgeResourceId::GitlabRelease { tag_name: "v1".into() },
            (true, ForgeResourceKind::ReviewThread | ForgeResourceKind::ProjectItem) => ForgeResourceId::GithubNode { node_id: "native-node".into() },
            (false, ForgeResourceKind::ReviewThread) => ForgeResourceId::GitlabDiscussion { discussion_id: "native-discussion".into() },
            (false, ForgeResourceKind::ProjectItem) => ForgeResourceId::GitlabBoardItem { board_id: "5".into(), issue_id: "9007199254740997".into() },
            (_, kind) => {
                let id = if kind == ForgeResourceKind::Repository { context.repository.id.provider_id() } else { "9007199254740997" }.to_owned();
                let number = matches!(kind, ForgeResourceKind::Issue | ForgeResourceKind::Review | ForgeResourceKind::Milestone | ForgeResourceKind::WorkItem).then(|| "17".to_owned());
                if github { ForgeResourceId::Github { id, node_id: Some("native-node".into()), number } } else { ForgeResourceId::Gitlab { id, number } }
            },
        };
        let route = match kind {
            ForgeResourceKind::Repository => "",
            ForgeResourceKind::Issue => "issues/17",
            ForgeResourceKind::Comment => "issues/17#note_9007199254740997",
            ForgeResourceKind::Review | ForgeResourceKind::ReviewThread if github => "pull/17",
            ForgeResourceKind::Review | ForgeResourceKind::ReviewThread => "merge_requests/17",
            ForgeResourceKind::Pipeline => if github { "actions/runs/9007199254740997" } else { "pipelines/9007199254740997" },
            ForgeResourceKind::Job => if github { "actions/runs/9007199254740997/job/9007199254740997" } else { "jobs/9007199254740997" },
            ForgeResourceKind::Release => "releases/v1",
            ForgeResourceKind::Tag => "tags/v1",
            ForgeResourceKind::Milestone => "milestones/17",
            ForgeResourceKind::Label => "labels/9007199254740997",
            ForgeResourceKind::ProjectItem => "boards/5",
            ForgeResourceKind::WorkItem => "work_items/17",
        };
        let web_url = if route.is_empty() { format!("{}/group/project", context.repository.origin.0) }
            else { format!("{}/group/project/{}{route}", context.repository.origin.0, if github { "" } else { "-/" }) };
        ForgeResourceHandle { origin: context.repository.origin.clone(), account: context.account.clone(), repository: context.repository.id.clone(), kind, resource, web_url }
    };
    let data = vec![
        ForgeResourceData::Repository(RepositoryResource { path: "group/project".into(), description: None, default_branch: Some("main".into()), private: true, archived: false,
            extension: if github { ForgeExtension::Github(GithubRepository { node_id: "native-node".into(), is_fork: false, parent: None, visibility: "private".into() }) }
            else { ForgeExtension::Gitlab(GitlabRepository { namespace_id: "2".into(), visibility: "private".into(), forked_from: None, merge_requests_enabled: true }) } }),
        ForgeResourceData::Issue(IssueResource { title: "Offline issue".into(), body: None, author: None, assignees: vec![], labels: vec![handle(ForgeResourceKind::Label)], milestone: Some(handle(ForgeResourceKind::Milestone)), created_ms: 1000, updated_ms: 1000,
            extension: if github { ForgeExtension::Github(GithubIssue { state: GithubIssueState::Open, state_reason: None, locked: false, node_id: "native-node".into() }) }
            else { ForgeExtension::Gitlab(GitlabIssue { state: GitlabIssueState::Opened, confidential: true, discussion_locked: false, issue_type: "issue".into(), weight: Some(3), due_date: None }) } }),
        ForgeResourceData::Comment(CommentResource { parent: handle(ForgeResourceKind::Issue), body: "Private offline note".into(), author: ForgeUser { id: "9007199254740999".into(), login: "fixture".into(), display_name: None }, created_ms: 1000, updated_ms: 1000,
            extension: if github { ForgeExtension::Github(GithubComment { node_id: "native-node".into(), author_association: "MEMBER".into(), minimized_reason: None }) }
            else { ForgeExtension::Gitlab(GitlabComment { system: false, internal: true, noteable_type: "Issue".into(), discussion_id: Some("native-discussion".into()), resolvable: false, resolved: None }) } }),
        ForgeResourceData::Review(ReviewResource { title: "Offline review".into(), body: None, author: None, head_repository: None, head_ref: "topic".into(), head_sha: None, target_ref: "main".into(), draft: true, created_ms: 1000, updated_ms: 1000,
            extension: if github { ForgeExtension::Github(GithubReview { node_id: "native-node".into(), state: GithubReviewState::Open, merged: false, merge_commit_sha: None, mergeable: None, review_decision: None, auto_merge: None, merged_ms: None, closed_ms: None }) }
            else { ForgeExtension::Gitlab(GitlabReview { state: GitlabReviewState::Locked, detailed_merge_status: "checking".into(), merge_commit_sha: None, squash_commit_sha: None, blocking_discussions_resolved: false, remove_source_branch: Some(false), merge_when_pipeline_succeeds: false, merged_ms: None, closed_ms: None }) } }),
        ForgeResourceData::ReviewThread(ReviewThreadResource { review: handle(ForgeResourceKind::Review), comments: vec![handle(ForgeResourceKind::Comment)],
            extension: if github { ForgeExtension::Github(GithubReviewThread { node_id: "native-node".into(), resolved: false, outdated: true, path: "src/lib.rs".into(), line: Some(7), start_line: None, diff_side: GithubDiffSide::Right }) }
            else { ForgeExtension::Gitlab(GitlabReviewThread { discussion_id: "native-discussion".into(), individual_note: false, resolvable: true, resolved: false, position: Some(GitlabDiffPosition { base_sha: "base".into(), start_sha: "start".into(), head_sha: "head".into(), old_path: "old.rs".into(), new_path: "new.rs".into(), old_line: None, new_line: Some(7), position_type: "text".into() }) }) } }),
        ForgeResourceData::Pipeline(PipelineResource { name: None, sha: "head".into(), git_ref: "topic".into(), created_ms: 1000, updated_ms: 1000,
            extension: if github { ForgeExtension::Github(GithubRun { workflow_id: "9007199254740999".into(), run_number: "9007199254740998".into(), run_attempt: 2, event: "pull_request".into(), status: GithubRunStatus::Waiting, conclusion: None, head_branch: Some("topic".into()), check_suite_id: None }) }
            else { ForgeExtension::Gitlab(GitlabPipeline { status: GitlabJobStatus::WaitingForResource, source: "merge_request_event".into(), parent: None, downstream: vec![], before_sha: None, yaml_errors: Some("native YAML error".into()) }) } }),
        ForgeResourceData::Job(JobResource { pipeline: handle(ForgeResourceKind::Pipeline), name: "test".into(), started_ms: None, finished_ms: None,
            extension: if github { ForgeExtension::Github(GithubJob { run_attempt: 2, status: GithubRunStatus::Pending, conclusion: None, runner_id: None, steps: vec![] }) }
            else { ForgeExtension::Gitlab(GitlabJob { status: GitlabJobStatus::Manual, stage: "test".into(), allow_failure: true, retried: true, runner_id: None, failure_reason: None, environment: None, artifacts_expire_ms: None }) } }),
        ForgeResourceData::Release(ReleaseResource { tag_name: "v1".into(), name: None, body: None, created_ms: 1000, published_ms: None, assets: vec![],
            extension: if github { ForgeExtension::Github(GithubRelease { draft: true, prerelease: true, target_commitish: "main".into(), immutable: false }) }
            else { ForgeExtension::Gitlab(GitlabRelease { upcoming: true, historical: false, commit_sha: "head".into(), milestones: vec![handle(ForgeResourceKind::Milestone)], evidence_sha: Some("evidence".into()) }) } }),
        ForgeResourceData::Tag(TagResource { name: "v1".into(), target_sha: "head".into(),
            extension: if github { ForgeExtension::Github(GithubTag { annotated_object_sha: Some("tag-object".into()), message: None, verification: Some(GithubTagVerification { verified: false, reason: "unsigned".into(), signature: None, payload: None }) }) }
            else { ForgeExtension::Gitlab(GitlabTag { protected: true, message: None, created_ms: Some(1000), release: Some(handle(ForgeResourceKind::Release)) }) } }),
        ForgeResourceData::Milestone(MilestoneResource { title: "Offline milestone".into(), description: "Native milestone".into(), due_date: None,
            extension: if github { ForgeExtension::Github(GithubMilestone { state: GithubIssueState::Open, number: "17".into(), node_id: "native-node".into(), open_issues: 1, closed_issues: 2 }) }
            else { ForgeExtension::Gitlab(GitlabMilestone { state: GitlabMilestoneState::Active, start_date: None, group_id: None, project_id: Some(context.repository.id.provider_id().into()), iid: "17".into() }) } }),
        ForgeResourceData::Label(LabelResource { name: "Offline label".into(), description: None, color: "#123456".into(),
            extension: if github { ForgeExtension::Github(GithubLabel { node_id: "native-node".into(), default: false }) }
            else { ForgeExtension::Gitlab(GitlabLabel { text_color: "#ffffff".into(), priority: Some(2), is_project_label: true, archived: true }) } }),
        ForgeResourceData::ProjectItem(ProjectItemResource { content: Some(handle(ForgeResourceKind::Issue)),
            extension: if github { ForgeExtension::Github(GithubProjectItem { project_node_id: "project-node".into(), item_node_id: "native-node".into(), archived: false, draft_title: None, fields: vec![GithubProjectFieldValue::Number { field_id: "number-field".into(), value: "9007199254740997.25".into() }] }) }
            else { ForgeExtension::Gitlab(GitlabBoardItem { board_id: "5".into(), list: GitlabBoardList::Label { id: "4".into(), label: handle(ForgeResourceKind::Label) }, relative_position: Some("9007199254740998".into()) }) } }),
    ];
    data.into_iter().map(|data| ForgeResource { handle: handle(data.kind()), data }).collect()
}
fn creation() -> DecidedEvent {
    DecidedEvent::ThreadCreated { project_id: None, title: "Retained draft".into(), workspace: Workspace { kind: WorkspaceKind::Temporary, path: "/tmp/forge-cache-smoke-unused".into(), branch: None, base: None },
        settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AlwaysAsk, model: None, thinking: None, profile: None } }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let durable_path = directory.path().join("state.db");
    let core = Core::open(&durable_path)?;
    let draft = ThreadId::generate();
    core.apply(Some(&draft), &CommandId::generate(), vec![creation(), DecidedEvent::ChangeLinked { forge: ForgeKind::Gitlab,
        host: "git.example".into(), repository: "group/project".into(), number: 17, link: ChangeLinkSource::Manual,
        url: Some("https://git.example/group/project/-/merge_requests/17".into()) }], vec![])?;
    let worker = ThreadId::generate(); let binding = BindingId::generate();
    core.apply(Some(&worker), &CommandId::generate(), vec![creation(), DecidedEvent::BindingActivated { binding_id: binding.clone(),
        session: NativeSessionId::new("cache-smoke-session"), handle: ResumeHandle(serde_json::json!({"session":"cache-smoke-session"})), parent: None, branched_from: None }], vec![])?;
    let operation = NewOperation::new(binding, Operation::Status); let operation_id = operation.id.clone();
    core.apply(Some(&worker), &CommandId::generate(), vec![], vec![operation])?;
    let before_draft = core.thread(&draft)?;
    assert_eq!(before_draft.state, ThreadState::Draft);
    let before_links = core.change_links(&draft)?;
    let before_events = core.thread_events(&draft)?;
    let before_operation = core.operation(&operation_id)?;
    let before_head = core.head()?;
    let cache = ForgeResourceCache::open(directory.path())?;
    let repository = ForgeRepositoryRef { origin: ForgeOriginId("https://git.example".into()), id: StableRepositoryId::Gitlab { project_id: "9007199254740993".into() } };
    let mut a = ForgeCacheContext { repository, account: ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()), authorization_generation: 1,
        binding_generation: Some(1), origin_revision: 1, ca_policy: None };
    let mut b = a.clone(); b.account = ForgeAccountId("019a12a0-0000-7000-8000-000000000002".into());
    cache.reauthorize(&a.account, 1)?; cache.reauthorize(&b.account, 1)?;
    let ra = resource(&a); let rb = resource(&b);
    let validators = ForgeValidators { etag: Some("\"version1\"".into()), last_modified: Some("Sun, 11 Oct 2026 10:00:00 GMT".into()) };
    cache.store_200(&a, ra.clone(), 1000, validators.clone())?;
    assert!(cache.read(&b, &rb.handle, true)?.is_none());
    cache.store_200(&b, rb.clone(), 1001, validators.clone())?;
    println!("partition: two real SQLite actor partitions; no cross-account body");
    let offline = cache.read(&a, &ra.handle, true)?.ok_or("missing cached resource")?;
    assert_eq!(offline.fetched_ms, 1000);
    assert_eq!(offline.freshness, ForgeFreshness::Stale { checked_ms: 1000, reason: ForgeStaleReason::Offline });
    println!("offline: stale fetched_ms=1000 checked_ms=1000");
    let ticket = cache.conditional(&a, &ra.handle)?.ok_or("missing conditional validator")?;
    assert_eq!(ticket.validators(), &validators);
    let fresh = cache.confirm_304(&a, &ra.handle, ticket, 1100)?;
    assert_eq!(fresh.fetched_ms, 1000);
    assert_eq!(fresh.freshness, ForgeFreshness::Fresh { checked_ms: 1100 });
    let mut changed = a.clone(); changed.binding_generation = Some(2);
    assert!(cache.conditional(&changed, &ra.handle)?.is_none());
    changed = a.clone(); changed.origin_revision = 2;
    assert!(cache.conditional(&changed, &ra.handle)?.is_none());
    changed = a.clone(); changed.ca_policy = Some(ForgeCaPolicyRef("new-trust-identity".into()));
    assert!(cache.conditional(&changed, &ra.handle)?.is_none());
    let ticket = cache.conditional(&a, &ra.handle)?.ok_or("missing conditional ticket")?;
    assert!(cache.confirm_304(&b, &rb.handle, ticket, 1200).is_err());
    println!("validators: exact actor/context304; fetched_ms remains1000; binding/origin/CA mismatch rejected");
    let mut renamed = ra.handle.clone(); renamed.web_url = "https://git.example/group/renamed/-/labels/9007199254740997".into();
    assert!(renamed.same_resource(&ra.handle)); assert!(cache.read(&a, &renamed, true)?.is_some());
    let mut github = a.clone();
    github.account = ForgeAccountId("019a12a0-0000-7000-8000-000000000003".into());
    github.repository = ForgeRepositoryRef { origin: ForgeOriginId("https://github.example".into()), id: StableRepositoryId::Github { repository_id: "9007199254740993".into(), node_id: "native-node".into() } };
    cache.reauthorize(&github.account, 1)?;
    for context in [&a, &github] {
        let resources = named_resources(context);
        assert_eq!(resources.len(), 12);
        for resource in resources {
            cache.store_200(context, resource.clone(), 1000, validators.clone())?;
            let snapshot = cache.read(context, &resource.handle, true)?.ok_or("missing typed offline record")?;
            assert_eq!(snapshot.resource, resource);
            assert_eq!(snapshot.fetched_ms, 1000);
            assert_eq!(snapshot.freshness, ForgeFreshness::Stale { checked_ms: 1000, reason: ForgeStaleReason::Offline });
            let wire = serde_json::to_vec(&snapshot)?;
            assert_eq!(serde_json::from_slice::<ForgeResourceSnapshot>(&wire)?, snapshot);
        }
    }
    println!("offline DTOs:12named kinds × GitHub/GitLab =24typed SQLite and protocol roundtrips; every read stale with fetched/checked1000; numeric IDs preserved as strings");
    let late = cache.conditional(&a, &ra.handle)?.ok_or("missing late-write ticket")?;
    assert_eq!(cache.purge_account(&a.account)?, 12);
    assert!(cache.read(&a, &ra.handle, true).is_err());
    assert!(cache.store_200(&a, ra.clone(), 1200, validators.clone()).is_err());
    assert!(cache.confirm_304(&a, &ra.handle, late, 1200).is_err());
    assert!(cache.read(&b, &rb.handle, true)?.is_some());
    assert!(cache.reauthorize(&a.account, 1).is_err());
    let inspection = rusqlite::Connection::open(directory.path().join(CACHE_FILE_NAME))?;
    let rows: i64 = inspection.query_row("SELECT count(*) FROM resources WHERE account=?1", [&a.account.0], |r| r.get(0))?;
    assert_eq!(rows, 0); drop(inspection);
    println!("purge: actorA physically0rows; late200/304 and same-generation reconnect denied; actorB retained");
    drop(cache); drop(core);
    std::fs::remove_file(directory.path().join(CACHE_FILE_NAME))?;
    let rebuilt = ForgeResourceCache::open(directory.path())?;
    a.authorization_generation = 2; rebuilt.reauthorize(&a.account, 2)?;
    assert!(rebuilt.read(&a, &ra.handle, true)?.is_none());
    let core = Core::open(&durable_path)?;
    assert_eq!(core.thread(&draft)?, before_draft);
    assert_eq!(core.change_links(&draft)?, before_links);
    assert_eq!(core.thread_events(&draft)?, before_events);
    assert_eq!(core.operation(&operation_id)?, before_operation);
    assert_eq!(core.head()?, before_head);
    println!("rebuild: empty cache; actual Core draft, manual review association, event history, persisted operation and journal head unchanged after reopen");
    println!("FORGE_CACHE_RUNTIME_OK");
    Ok(())
}
