//! Disposable native providers cover lifecycle admission and read-only recovery.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::{sync::Arc, time::Duration};
use noli_forge::{ForgeError, mutations::{self, Reconciliation}, transport::{ActorContext, BearerCredential, ForgeClient, NativeTransport, TransportConfig}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use tokio_util::sync::CancellationToken;
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const HEAD: &str = "1111111111111111111111111111111111111111";
const BASE: &str = "2222222222222222222222222222222222222222";
const UPDATED: &str = "2026-10-12T12:00:00Z";
const ACCOUNT: &str = "019a12a0-0000-7000-8000-000000000181";
#[derive(Default)]
struct State {
    closed: bool, locked: bool, reason: Value, subscribed: bool, deleted: bool, merged: bool,
    labels: Vec<String>, assignees: Vec<String>, milestone: Option<u64>, options: Value,
    todo_pending: bool, todo_done: bool, wrong_todo: bool, duplicate_todo: bool,
    reverts: Vec<Value>, effects: usize, requests: Vec<(String, String, Value)>,
    deny: bool, owner: bool, actor: u64, moved: bool, branch_moved: bool,
    drop_reply: bool, omit_capability: bool, truncated: bool,
}
struct Fixture { origin: ForgeOrigin, state: Arc<Mutex<State>>, stop: CancellationToken }
impl Drop for Fixture { fn drop(&mut self) { self.stop.cancel(); } }
impl Fixture {
    async fn start(github: bool) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let origin = ForgeOrigin { id: ForgeOriginId(base.clone()), provider: if github { ForgeKind::Github } else { ForgeKind::Gitlab }, web_base: base.clone(), rest_base: format!("{base}/api/{}", if github { "v3" } else { "v4" }), graphql_base: github.then(|| format!("{base}/api/graphql")), artifact_registry_base: None, ca_policy: None, revision: 1 };
        let state = Arc::new(Mutex::new(State { actor: 19, owner: true, options: json!({"maintainer_can_modify":false,"squash":false,"should_remove_source_branch":false,"allow_collaboration":false,"merge_after":null}), ..State::default() }));
        let shared = state.clone(); let stop = CancellationToken::new(); let cancelled = stop.clone();
        tokio::spawn(async move { loop {
            let accepted = tokio::select! { _ = cancelled.cancelled() => return, result = listener.accept() => result };
            let Ok((mut socket, _)) = accepted else { return; }; let shared = shared.clone(); let base = base.clone();
            tokio::spawn(async move {
                let mut bytes = Vec::new(); let mut chunk = [0u8; 4096];
                let end = loop { let n = socket.read(&mut chunk).await.unwrap_or(0); if n == 0 || bytes.len() > 2 * 1024 * 1024 { return; } bytes.extend_from_slice(&chunk[..n]); if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") { break end + 4; } };
                let headers = String::from_utf8_lossy(&bytes[..end]).to_string();
                let mut first = headers.lines().next().unwrap().split_ascii_whitespace(); let method = first.next().unwrap(); let path = first.next().unwrap();
                let header = |key: &str| headers.lines().filter_map(|v| v.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.trim());
                assert_eq!(header("authorization"), Some("Bearer disposable-lifecycle-token"));
                let length = header("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
                if length > 1024 * 1024 { return; }
                while bytes.len() < end + length { let n = socket.read(&mut chunk).await.unwrap_or(0); if n == 0 { return; } bytes.extend_from_slice(&chunk[..n]); }
                let body: Value = if length == 0 { Value::Null } else { serde_json::from_slice(&bytes[end..end + length]).unwrap() };
                let (status, value, dropped, truncated) = { let mut s = shared.lock(); let before = s.effects; s.requests.push((method.into(), path.into(), body.clone())); let (status, value) = route(&mut s, github, method, path, &body, &base); let dropped = s.effects > before && s.drop_reply; if dropped { s.drop_reply = false; } (status, value, dropped, s.truncated && path.contains("/todos?")) };
                if dropped { return; }
                let body = serde_json::to_vec(&value).unwrap(); let pagination = if truncated { "X-Next-Page: 21\r\n" } else { "" };
                let header = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\n{pagination}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = socket.write_all(header.as_bytes()).await; let _ = socket.write_all(&body).await;
            });
        } });
        Ok(Self { origin, state, stop })
    }
    fn client(&self) -> Result<ForgeClient> {
        Ok(NativeTransport::new(TransportConfig { allow_loopback_http: true, mutation_spacing: Duration::ZERO, requests_per_window: 10000, max_read_retries: 0, ..TransportConfig::default() })?.client(self.origin.clone(), None, ActorContext::Account { id: ForgeAccountId(ACCOUNT.into()), credential: BearerCredential::new("disposable-lifecycle-token")? })?)
    }
    fn operation(&self, change: ForgeReviewLifecycleAction) -> Result<ForgeMutationIdentity> {
        let github = self.origin.provider == ForgeKind::Github;
        let account = ForgeAccountId(ACCOUNT.into());
        let repository = if github { StableRepositoryId::Github { repository_id: "71".into(), node_id: "repo-node".into() } } else { StableRepositoryId::Gitlab { project_id: "71".into() } };
        let target = ForgeResourceHandle { origin: self.origin.id.clone(), account: account.clone(), repository: repository.clone(), kind: ForgeResourceKind::Review, resource: if github { ForgeResourceId::Github { id: "170".into(), node_id: Some("review-node".into()), number: Some("17".into()) } } else { ForgeResourceId::Gitlab { id: "170".into(), number: Some("17".into()) } }, web_url: format!("{}/group/repo/{}", self.origin.web_base, if github { "pull/17" } else { "-/merge_requests/17" }) };
        let payload = mutations::canonical_payload(ForgeMutationPayload::Review { action: ForgeReviewAction::Lifecycle { change } })?;
        Ok(ForgeMutationIdentity { operation_id: ACCOUNT.into(), command_id: "lifecycle-command".into(), subject: ForgeApprovalSubject::Thread { thread_id: "disposable-thread".into() }, owner: ForgeMutationOwner::Rpc { session_id: "disposable-session".into() }, actor: ForgeActingIdentity { origin: self.origin.id.clone(), account: account.clone(), user_id: "19".into(), login: "actor".into(), authorization_generation: 1, binding_generation: Some(1) }, context: ForgeCacheContext { repository: ForgeRepositoryRef { origin: self.origin.id.clone(), id: repository }, account, authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None }, target, payload_digest: mutations::payload_digest(&payload)?, payload, precondition: ForgeMutationPrecondition::Review { head_sha: HEAD.into(), base_sha: BASE.into(), updated_at: UPDATED.into() } })
    }
}
fn todo(s: &State, done: bool) -> Value {
    json!({"id":301,"target_type":"MergeRequest","project":{"id":71},"target":{"id":if s.wrong_todo { 999 } else { 170 }},"state":if done { "done" } else { "pending" }})
}
fn review(s: &State, github: bool) -> Value {
    let head = if s.moved { BASE } else { HEAD };
    let assignees = s.assignees.iter().map(|v| if github { json!({"id":42,"login":v}) } else { json!({"id":v.parse::<u64>().unwrap(),"username":"assigned"}) }).collect::<Vec<_>>();
    let mut value = if github {
        json!({"id":170,"node_id":"review-node","number":17,"title":"Review","body":"Description","state":if s.closed || s.merged { "closed" } else { "open" },"merged":s.merged,"draft":false,"updated_at":UPDATED,"user":{"id":20,"login":"author"},"head":{"sha":head,"ref":"topic"},"base":{"sha":BASE,"ref":"main","repo":{"id":71}},"requested_reviewers":[],"locked":s.locked,"active_lock_reason":s.reason,"labels":s.labels.iter().map(|v|json!({"name":v})).collect::<Vec<_>>(),"assignees":assignees,"milestone":s.milestone.map(|v|json!({"id":v+100,"number":v}))})
    } else {
        json!({"id":170,"iid":17,"target_project_id":71,"source_project_id":71,"title":"Review","description":"Description","state":if s.merged { "merged" } else if s.closed { "closed" } else { "opened" },"draft":false,"updated_at":UPDATED,"author":{"id":20,"username":"author"},"sha":head,"diff_refs":{"head_sha":head,"base_sha":BASE,"start_sha":BASE},"source_branch":"topic","target_branch":"main","reviewers":[],"discussion_locked":s.locked,"subscribed":s.subscribed,"labels":s.labels,"assignees":assignees,"milestone":s.milestone.map(|v|json!({"id":v})),"merge_commit_sha":HEAD,"squash_commit_sha":null,"rebase_in_progress":false})
    };
    for (key, option) in s.options.as_object().unwrap() { value[key] = option.clone(); }
    value
}
fn route(s: &mut State, github: bool, method: &str, path_query: &str, body: &Value, base: &str) -> (u16, Value) {
    let path = path_query.split('?').next().unwrap();
    if path.ends_with("/user") { return (200, if github { json!({"id":s.actor,"login":"actor"}) } else { json!({"id":s.actor,"username":"actor","is_admin":false}) }); }
    if path.ends_with("/repositories/71") || path.ends_with("/repos/group/repo") || path.ends_with("/projects/71") {
        return (200, if github { json!({"id":71,"node_id":"repo-node","full_name":"group/repo","html_url":format!("{base}/group/repo"),"default_branch":"main","fork":false,"permissions":{"push":!s.deny,"triage":!s.deny}}) } else { json!({"id":71,"path_with_namespace":"group/repo","web_url":format!("{base}/group/repo"),"default_branch":"main","permissions":{"project_access":{"access_level":if s.deny { 10 } else if s.owner { 50 } else { 30 }}}}) });
    }
    if path.ends_with("/graphql") {
        let query = body["query"].as_str().unwrap(); let vars = &body["variables"];
        if query.starts_with("mutation") {
            if s.deny { return (403, json!({})); } s.effects += 1;
            if query.contains("updateSubscription") { assert_eq!(vars["id"], "review-node"); s.subscribed = vars["state"] == "SUBSCRIBED"; return (200, json!({"data":{"updateSubscription":{"subscribable":{"id":"review-node","viewerSubscription":vars["state"]}}}})); }
            assert!(query.contains("revertPullRequest")); assert_eq!(vars["input"]["pullRequestId"], "review-node"); assert_eq!(vars["input"]["clientMutationId"], ACCOUNT);
            s.reverts.push(json!({"id":300,"number":30,"title":vars["input"]["title"],"body":vars["input"]["body"],"draft":vars["input"]["draft"],"user":{"id":19,"login":"actor"},"base":{"ref":"main","repo":{"id":71}}}));
            return (200, json!({"data":{"revertPullRequest":{"pullRequest":{"id":"review-node"},"revertPullRequest":{"id":"revert-node","number":30},"clientMutationId":ACCOUNT}}}));
        }
        assert_eq!(vars["id"], "review-node");
        let mut node = json!({"id":"review-node","viewerCanUpdate":!s.deny,"viewerCanClose":!s.deny,"viewerCanReopen":!s.deny,"viewerCanLabel":!s.deny,"viewerCanAssign":!s.deny,"viewerCanSubscribe":!s.deny,"viewerCanUpdateBranch":!s.deny,"viewerSubscription":if s.subscribed { "SUBSCRIBED" } else { "UNSUBSCRIBED" }});
        if s.omit_capability { node = json!({"id":"review-node"}); }
        return (200, json!({"data":{"node":node}}));
    }
    if path.ends_with("/repository/branches/topic") || path.ends_with("/repository/branches/main") {
        return (200, json!({"name":if path.ends_with("/topic") { "topic" } else { "main" },"can_push":!s.deny,"commit":{"id":if s.branch_moved { BASE } else { HEAD }}}));
    }
    if path.ends_with("/pulls") { return (200, json!(s.reverts)); }
    if path.ends_with("/todos") {
        let done = path_query.contains("state=done");
        let mut values = if if done { s.todo_done } else { s.todo_pending } { vec![todo(s, done)] } else { vec![] };
        if s.duplicate_todo && !done { values.push(todo(s, false)); }
        return (200, json!(values));
    }
    if path.ends_with("/approvals") { return (200, json!({"user_can_approve":false,"user_has_approved":false,"approved_by":[]})); }
    let review_path = if github { "/pulls/17" } else { "/merge_requests/17" };
    if path.ends_with(review_path) && method == "GET" { return if s.deleted { (404, json!({"message":"not found"})) } else { (200, review(s, github)) }; }
    if method == "GET" { return (404, json!({"message":"unknown fixture read"})); }
    if s.deny { return (403, json!({"message":"forbidden"})); }
    if path.ends_with(review_path) && method == "DELETE" { assert!(!github && s.owner); s.effects += 1; s.deleted = true; return (204, Value::Null); }
    if path.ends_with("/lock") {
        assert!(github); assert!(matches!(method, "PUT" | "DELETE")); s.effects += 1; s.locked = method == "PUT"; s.reason = body["lock_reason"].clone(); return (204, Value::Null);
    }
    if path.ends_with("/update-branch") || path.ends_with("/rebase") {
        assert_eq!(method, "PUT"); if github { assert_eq!(body["expected_head_sha"], HEAD); } else { assert_eq!(body["skip_ci"], false); } s.effects += 1; s.moved = true; return (202, json!({"message":"queued","rebase_in_progress":true}));
    }
    if path.ends_with("/revert") { assert!(!github && s.merged); assert!(path.contains(HEAD)); assert_eq!(body, &json!({"branch":"main","dry_run":false})); s.effects += 1; return (201, json!({"id":BASE,"message":"Revert"})); }
    if path.ends_with("/subscribe") || path.ends_with("/unsubscribe") { assert_eq!(method, "POST"); s.effects += 1; s.subscribed = path.ends_with("/subscribe"); return (201, review(s, false)); }
    if path.ends_with("/todo") { assert_eq!(method, "POST"); assert!(!s.todo_pending); s.effects += 1; s.todo_pending = true; return (201, todo(s, false)); }
    if path.ends_with("/todos/301/mark_as_done") { assert_eq!(method, "POST"); assert!(s.todo_pending && !s.wrong_todo); s.effects += 1; s.todo_pending = false; s.todo_done = true; return (200, todo(s, true)); }
    if path.ends_with(review_path) || path.ends_with("/issues/17") || path.ends_with("/issues/17/labels") {
        assert!(matches!(method, "PUT" | "PATCH")); s.effects += 1;
        if let Some(state) = body[if github { "state" } else { "state_event" }].as_str() { s.closed = matches!(state, "closed" | "close"); }
        if let Some(value) = body["discussion_locked"].as_bool() { s.locked = value; }
        if let Some(labels) = body["labels"].as_array() { assert!(github); s.labels = labels.iter().map(|v|v.as_str().unwrap().into()).collect(); }
        if let Some(labels) = body["labels"].as_str() { assert!(!github); s.labels = if labels.is_empty() { vec![] } else { labels.split(',').map(str::to_owned).collect() }; }
        if let Some(users) = body["assignees"].as_array() { assert!(github); s.assignees = users.iter().map(|v|v.as_str().unwrap().into()).collect(); }
        if let Some(users) = body["assignee_ids"].as_array() { assert!(!github); s.assignees = users.iter().filter_map(|v|v.as_u64().filter(|v|*v > 0).map(|v|v.to_string())).collect(); }
        let milestone = if github { "milestone" } else { "milestone_id" };
        if body.get(milestone).is_some() { s.milestone = body[milestone].as_u64().filter(|v|*v > 0); }
        for key in ["maintainer_can_modify", "squash", "remove_source_branch", "allow_collaboration", "merge_after"] { if let Some(value) = body.get(key) { s.options[if key == "remove_source_branch" { "should_remove_source_branch" } else { key }] = value.clone(); } }
        return (200, review(s, github));
    }
    (404, json!({"message":"unknown fixture mutation"}))
}

#[tokio::test]
async fn every_lifecycle_write_uses_native_transport_and_lost_ack_never_replays() -> Result<()> {
    for github in [true, false] {
        let fixture = Fixture::start(github).await?;
        let mut actions = vec![
            ForgeReviewLifecycleAction::SetState { closed: true }, ForgeReviewLifecycleAction::SetState { closed: false },
            ForgeReviewLifecycleAction::SetLocked { locked: true, reason: github.then_some(ForgeReviewLockReason::Resolved) }, ForgeReviewLifecycleAction::SetLocked { locked: false, reason: None },
            ForgeReviewLifecycleAction::SetSubscription { subscribed: true }, ForgeReviewLifecycleAction::SetSubscription { subscribed: false },
            ForgeReviewLifecycleAction::SetLabels { labels: vec!["bug".into(), "reviewed".into()] }, ForgeReviewLifecycleAction::SetLabels { labels: vec![] },
            ForgeReviewLifecycleAction::SetAssignees { users: vec![if github { "reviewer" } else { "42" }.into()] }, ForgeReviewLifecycleAction::SetAssignees { users: vec![] },
            ForgeReviewLifecycleAction::SetMilestone { milestone: Some("7".into()) }, ForgeReviewLifecycleAction::SetMilestone { milestone: None },
            ForgeReviewLifecycleAction::SetMergeOptions { options: if github { ForgeReviewMergeOptions::Github { maintainer_can_modify: true } } else { ForgeReviewMergeOptions::Gitlab { squash: Some(true), remove_source_branch: Some(true), allow_collaboration: Some(true), merge_after: Some(ForgeReviewMergeAfter::At { timestamp: "2026-11-01T00:00:00Z".into() }) } } },
        ];
        if !github { actions.extend([
            ForgeReviewLifecycleAction::SetMergeOptions { options: ForgeReviewMergeOptions::Gitlab { squash: None, remove_source_branch: None, allow_collaboration: None, merge_after: Some(ForgeReviewMergeAfter::Clear) } },
            ForgeReviewLifecycleAction::SetTodo { pending: true, todo_id: None }, ForgeReviewLifecycleAction::SetTodo { pending: false, todo_id: Some("301".into()) },
        ]); }
        for action in actions {
            let op = fixture.operation(action)?; let before = fixture.state.lock().effects; fixture.state.lock().drop_reply = true;
            let prepared = mutations::prepare(&fixture.client()?, &op, &CancellationToken::new()).await?;
            assert!(mutations::dispatch(&fixture.client()?, prepared, &CancellationToken::new()).await.is_err());
            assert_eq!(fixture.state.lock().effects, before + 1);
            let captured: ForgeMutationIdentity = serde_json::from_slice(&serde_json::to_vec(&op)?)?;
            for _ in 0..2 { assert!(matches!(mutations::reconcile(&fixture.client()?, &captured, &CancellationToken::new()).await?, Reconciliation::Acknowledged(ForgeMutationEvidence::Review { .. }))); assert_eq!(fixture.state.lock().effects, before + 1); }
        }
    }
    Ok(())
}
#[tokio::test]
async fn branch_rebase_revert_and_delete_recovery_preserve_ambiguity_without_resend() -> Result<()> {
    for github in [true, false] {
        for change in [ForgeReviewLifecycleAction::UpdateBranch, if github { ForgeReviewLifecycleAction::GithubRevert { title: "Revert review".into(), body: "Explicit revert".into(), draft: true } } else { ForgeReviewLifecycleAction::GitlabRevert { branch: "main".into(), expected_target_sha: HEAD.into() } }] {
            let fixture = Fixture::start(github).await?;
            let is_revert = !matches!(change, ForgeReviewLifecycleAction::UpdateBranch); fixture.state.lock().merged = is_revert;
            let op = fixture.operation(change)?; fixture.state.lock().drop_reply = true;
            let prepared = mutations::prepare(&fixture.client()?, &op, &CancellationToken::new()).await?;
            assert!(mutations::dispatch(&fixture.client()?, prepared, &CancellationToken::new()).await.is_err());
            for _ in 0..2 {
                let observed = mutations::reconcile(&fixture.client()?, &op, &CancellationToken::new()).await?;
                assert!(if github && is_revert { matches!(observed, Reconciliation::Acknowledged(_)) } else { matches!(observed, Reconciliation::Unknown(_)) });
                assert_eq!(fixture.state.lock().effects, 1);
            }
        }
    }
    let fixture = Fixture::start(false).await?; let op = fixture.operation(ForgeReviewLifecycleAction::Delete)?;
    fixture.state.lock().drop_reply = true;
    let prepared = mutations::prepare(&fixture.client()?, &op, &CancellationToken::new()).await?;
    assert!(mutations::dispatch(&fixture.client()?, prepared, &CancellationToken::new()).await.is_err());
    assert!(matches!(mutations::reconcile(&fixture.client()?, &op, &CancellationToken::new()).await?, Reconciliation::Unknown(_)));
    assert_eq!(fixture.state.lock().effects, 1);
    Ok(())
}
#[tokio::test]
async fn stale_actor_permissions_capabilities_and_todo_ownership_fail_before_send() -> Result<()> {
    for github in [true, false] {
        let fixture = Fixture::start(github).await?; let client = fixture.client()?;
        let op = fixture.operation(ForgeReviewLifecycleAction::SetLabels { labels: vec!["bug".into()] })?;
        fixture.state.lock().moved = true;
        assert!(matches!(mutations::prepare(&client, &op, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
        fixture.state.lock().moved = false; fixture.state.lock().actor = 999;
        assert!(matches!(mutations::prepare(&client, &op, &CancellationToken::new()).await, Err(ForgeError::PermissionDenied(_))));
        fixture.state.lock().actor = 19; fixture.state.lock().deny = true;
        assert!(matches!(mutations::prepare(&client, &op, &CancellationToken::new()).await, Err(ForgeError::PermissionDenied(_))));
        fixture.state.lock().deny = false;
        if github {
            fixture.state.lock().omit_capability = true;
            assert!(mutations::prepare(&client, &op, &CancellationToken::new()).await.is_err());
        } else {
            fixture.state.lock().owner = false;
            assert!(matches!(mutations::prepare(&client, &fixture.operation(ForgeReviewLifecycleAction::Delete)?, &CancellationToken::new()).await, Err(ForgeError::PermissionDenied(_))));
            fixture.state.lock().todo_pending = true; fixture.state.lock().wrong_todo = true;
            let todo = fixture.operation(ForgeReviewLifecycleAction::SetTodo { pending: false, todo_id: Some("301".into()) })?;
            assert!(matches!(mutations::prepare(&client, &todo, &CancellationToken::new()).await, Err(ForgeError::PermissionDenied(_))));
            fixture.state.lock().wrong_todo = false;
            let duplicate = fixture.operation(ForgeReviewLifecycleAction::SetTodo { pending: true, todo_id: None })?;
            assert!(matches!(mutations::prepare(&client, &duplicate, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
            fixture.state.lock().duplicate_todo = true;
            assert!(matches!(mutations::reconcile(&client, &duplicate, &CancellationToken::new()).await?, Reconciliation::Unknown(_)));
            fixture.state.lock().branch_moved = true;
            assert!(matches!(mutations::prepare(&client, &fixture.operation(ForgeReviewLifecycleAction::UpdateBranch)?, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
        }
        assert_eq!(fixture.state.lock().effects, 0);
    }
    Ok(())
}
#[tokio::test]
async fn provider_mismatches_and_merged_state_edits_never_send() -> Result<()> {
    for github in [true, false] {
        let fixture = Fixture::start(github).await?;
        let changes = if github { vec![ForgeReviewLifecycleAction::Delete, ForgeReviewLifecycleAction::SetTodo { pending: true, todo_id: None }, ForgeReviewLifecycleAction::GitlabRevert { branch: "main".into(), expected_target_sha: HEAD.into() }, ForgeReviewLifecycleAction::SetMergeOptions { options: ForgeReviewMergeOptions::Gitlab { squash: Some(true), remove_source_branch: None, allow_collaboration: None, merge_after: None } }] }
        else { vec![ForgeReviewLifecycleAction::GithubRevert { title: "Revert".into(), body: String::new(), draft: false }, ForgeReviewLifecycleAction::SetLocked { locked: true, reason: Some(ForgeReviewLockReason::Spam) }, ForgeReviewLifecycleAction::SetMergeOptions { options: ForgeReviewMergeOptions::Github { maintainer_can_modify: true } }] };
        for change in changes { let op = fixture.operation(change)?; assert!(matches!(mutations::prepare(&fixture.client()?, &op, &CancellationToken::new()).await, Err(ForgeError::Unsupported(_)))); }
        fixture.state.lock().merged = true;
        let op = fixture.operation(ForgeReviewLifecycleAction::SetState { closed: true })?;
        assert!(matches!(mutations::prepare(&fixture.client()?, &op, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
        assert_eq!(fixture.state.lock().effects, 0);
    }
    Ok(())
}
#[tokio::test]
async fn revert_recovery_requires_unique_unedited_marker_and_original_actor() -> Result<()> {
    let fixture = Fixture::start(true).await?; fixture.state.lock().merged = true;
    let op = fixture.operation(ForgeReviewLifecycleAction::GithubRevert { title: "Revert".into(), body: "Exact body".into(), draft: false })?;
    let prepared = mutations::prepare(&fixture.client()?, &op, &CancellationToken::new()).await?;
    mutations::dispatch(&fixture.client()?, prepared, &CancellationToken::new()).await?;
    let duplicate = fixture.state.lock().reverts[0].clone(); fixture.state.lock().reverts.push(duplicate);
    assert!(matches!(mutations::reconcile(&fixture.client()?, &op, &CancellationToken::new()).await?, Reconciliation::Unknown(_)));
    fixture.state.lock().reverts.pop(); fixture.state.lock().reverts[0]["user"]["id"] = json!(999);
    assert!(matches!(mutations::reconcile(&fixture.client()?, &op, &CancellationToken::new()).await?, Reconciliation::Unknown(_)));
    fixture.state.lock().reverts[0]["user"]["id"] = json!(19); fixture.state.lock().reverts[0]["body"] = json!("Edited");
    assert!(matches!(mutations::reconcile(&fixture.client()?, &op, &CancellationToken::new()).await?, Reconciliation::Unknown(_)));
    assert_eq!(fixture.state.lock().effects, 1);
    Ok(())
}
#[test]
fn lifecycle_contract_rejects_unknown_fields_and_invalid_local_inputs() -> Result<()> {
    assert!(serde_json::from_value::<ForgeReviewLifecycleAction>(json!({"action":"set_state","closed":true,"raw":{"path":"arbitrary"}})).is_err());
    let fixture_payload = |change| mutations::canonical_payload(ForgeMutationPayload::Review { action: ForgeReviewAction::Lifecycle { change } });
    for change in [
        ForgeReviewLifecycleAction::SetLocked { locked: false, reason: Some(ForgeReviewLockReason::Spam) },
        ForgeReviewLifecycleAction::SetTodo { pending: false, todo_id: None },
        ForgeReviewLifecycleAction::SetTodo { pending: true, todo_id: Some("301".into()) },
        ForgeReviewLifecycleAction::SetMilestone { milestone: Some("007".into()) },
        ForgeReviewLifecycleAction::GithubRevert { title: "Revert".into(), body: "<!-- noli-op:forged -->".into(), draft: false },
        ForgeReviewLifecycleAction::SetMergeOptions { options: ForgeReviewMergeOptions::Gitlab { squash: None, remove_source_branch: None, allow_collaboration: None, merge_after: None } },
    ] { assert!(fixture_payload(change).is_err()); }
    Ok(())
}

#[tokio::test]
async fn unchanged_metadata_and_stale_timestamps_do_not_send() -> Result<()> {
    for github in [true, false] {
        let fixture = Fixture::start(github).await?;
        let unchanged = vec![
            ForgeReviewLifecycleAction::SetState { closed: false },
            ForgeReviewLifecycleAction::SetLocked { locked: false, reason: None },
            ForgeReviewLifecycleAction::SetSubscription { subscribed: false },
            ForgeReviewLifecycleAction::SetLabels { labels: vec![] },
            ForgeReviewLifecycleAction::SetAssignees { users: vec![] },
            ForgeReviewLifecycleAction::SetMilestone { milestone: None },
            ForgeReviewLifecycleAction::SetMergeOptions { options: if github { ForgeReviewMergeOptions::Github { maintainer_can_modify: false } } else { ForgeReviewMergeOptions::Gitlab { squash: Some(false), remove_source_branch: None, allow_collaboration: None, merge_after: None } } },
        ];
        for change in unchanged {
            let op = fixture.operation(change)?;
            assert!(matches!(mutations::prepare(&fixture.client()?, &op, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
        }
        let mut stale = fixture.operation(ForgeReviewLifecycleAction::SetState { closed: true })?;
        let ForgeMutationPrecondition::Review { updated_at, .. } = &mut stale.precondition else { panic!("review precondition"); };
        *updated_at = "2026-10-11T00:00:00Z".into();
        assert!(matches!(mutations::prepare(&fixture.client()?, &stale, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
        assert_eq!(fixture.state.lock().effects, 0);
    }
    Ok(())
}

#[tokio::test]
async fn gitlab_revert_target_and_complete_todo_lookup_are_required() -> Result<()> {
    let fixture = Fixture::start(false).await?;
    fixture.state.lock().merged = true;
    let op = fixture.operation(ForgeReviewLifecycleAction::GitlabRevert { branch: "main".into(), expected_target_sha: BASE.into() })?;
    assert!(matches!(mutations::prepare(&fixture.client()?, &op, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
    fixture.state.lock().truncated = true;
    let todo = fixture.operation(ForgeReviewLifecycleAction::SetTodo { pending: true, todo_id: None })?;
    assert!(mutations::prepare(&fixture.client()?, &todo, &CancellationToken::new()).await.is_err());
    assert_eq!(fixture.state.lock().effects, 0);
    Ok(())
}

#[tokio::test]
async fn github_lock_reasons_use_native_spellings() -> Result<()> {
    for (reason, expected) in [(ForgeReviewLockReason::OffTopic, "off-topic"), (ForgeReviewLockReason::TooHeated, "too heated"), (ForgeReviewLockReason::Resolved, "resolved"), (ForgeReviewLockReason::Spam, "spam")] {
        let fixture = Fixture::start(true).await?;
        let op = fixture.operation(ForgeReviewLifecycleAction::SetLocked { locked: true, reason: Some(reason) })?;
        let prepared = mutations::prepare(&fixture.client()?, &op, &CancellationToken::new()).await?;
        mutations::dispatch(&fixture.client()?, prepared, &CancellationToken::new()).await?;
        assert_eq!(fixture.state.lock().reason, json!(expected));
        assert!(matches!(mutations::reconcile(&fixture.client()?, &op, &CancellationToken::new()).await?, Reconciliation::Acknowledged(_)));
        assert_eq!(fixture.state.lock().effects, 1);
    }
    Ok(())
}

#[tokio::test]
async fn lifecycle_read_exposes_only_selected_reviews_owned_pending_todos() -> Result<()> {
    for github in [true,false] {
        let fixture=Fixture::start(github).await?;
        let op=fixture.operation(ForgeReviewLifecycleAction::SetState{closed:true})?;
        {let mut state=fixture.state.lock();state.subscribed=true;state.todo_pending=true;}
        let client=fixture.client()?;let cancel=CancellationToken::new();
        let read=ForgeReviewRead::Lifecycle{handle:op.target.clone()};
        let data=noli_forge::reviews::read(&client,&op.context,&read,&cancel).await?;
        noli_forge::reviews::validate_data(&op.context,&read,&data)?;
        let ForgeReviewData::Lifecycle(state)=data else {panic!("lifecycle");};
        assert!(state.subscribed);
        assert_eq!(state.pending_todo_ids,if github{Vec::<String>::new()}else{vec!["301".to_owned()]});
        if !github {
            fixture.state.lock().wrong_todo=true;
            let ForgeReviewData::Lifecycle(state)=noli_forge::reviews::read(&client,&op.context,&read,&cancel).await? else {panic!("lifecycle");};
            assert!(state.pending_todo_ids.is_empty());
        }
        fixture.state.lock().moved=true;
        assert!(matches!(noli_forge::reviews::read(&client,&op.context,&read,&cancel).await?,ForgeReviewData::Lifecycle(_)),"lifecycle reads are independent of the displayed diff");
        assert_eq!(fixture.state.lock().effects,0);
    }
    Ok(())
}

#[test]
fn merge_request_deletion_uses_existing_destructive_approval_tier() {
    let payload=ForgeMutationPayload::Review{action:ForgeReviewAction::Lifecycle{change:ForgeReviewLifecycleAction::Delete}};
    assert_eq!(ForgeWriteClass::of(&payload).tier(),ForgeApprovalTier::Destructive);
}

#[tokio::test]
async fn lifecycle_reads_ignore_mr_activity_while_writes_reject_stale_instants()->Result<()> {
    for github in [true,false] {
        let fixture=Fixture::start(github).await?;
        let client=fixture.client()?;let cancel=CancellationToken::new();
        for (timestamp,equivalent) in [("2026-10-12T14:00:00+02:00",true),("2026-10-12T14:00:00.000000001+02:00",false)] {
            let mut op=fixture.operation(ForgeReviewLifecycleAction::SetState{closed:true})?;
            let ForgeMutationPrecondition::Review{updated_at,..}=&mut op.precondition else{panic!("review precondition");};
            *updated_at=timestamp.into();
            let read=ForgeReviewRead::Lifecycle{handle:op.target.clone()};
            let result=noli_forge::reviews::read(&client,&op.context,&read,&cancel).await;
            assert!(matches!(result?,ForgeReviewData::Lifecycle(_)));
            let result=mutations::prepare(&client,&op,&cancel).await;
            if equivalent{result?;}else{assert!(matches!(result,Err(ForgeError::Conflict(_))));}
        }
        assert_eq!(fixture.state.lock().effects,0);
    }
    Ok(())
}
