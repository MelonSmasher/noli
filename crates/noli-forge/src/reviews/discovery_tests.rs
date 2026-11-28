#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use std::collections::VecDeque;
use parking_lot::Mutex;
use crate::transport::{ApiBody, ApiResponse, Validators};

const HEAD: &str = "1111111111111111111111111111111111111111";
const OTHER_HEAD: &str = "2222222222222222222222222222222222222222";
const WEB: &str = "https://forge.fixture.invalid/team/repo";

struct Fixture {
    origin: ForgeOrigin,
    responses: Mutex<VecDeque<Result<ApiResponse>>>,
    calls: Mutex<Vec<ApiRequest>>,
}
impl ForgeRequester for Fixture {
    fn origin(&self) -> &ForgeOrigin { &self.origin }
    async fn request(&self, request: ApiRequest, cancel: &CancellationToken) -> Result<ApiResponse> {
        if cancel.is_cancelled() { return Err(ForgeError::Cancelled("cancelled fixture".into())); }
        assert!(!request.is_mutation(), "Discovery must never send a mutation, including GraphQL POSTs");
        self.calls.lock().push(request);
        self.responses.lock().pop_front().expect("Unexpected request or per-review fanout")
    }
}
fn response(body: Value, next: Option<&str>) -> Result<ApiResponse> {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(next) = next { headers.insert("x-next-page", next.parse().unwrap()); }
    Ok(ApiResponse { status: 200, headers, body: ApiBody::Bytes(serde_json::to_vec(&body).unwrap()), validators: Validators::default(), truncation: None })
}
fn fixture(github: bool, responses: Vec<Result<ApiResponse>>) -> (Fixture, ForgeCacheContext) {
    let origin = crate::origins::default_origin(if github { ForgeKind::Github } else { ForgeKind::Gitlab }, "https://forge.fixture.invalid").unwrap();
    let context = ForgeCacheContext {
        repository: ForgeRepositoryRef { origin: origin.id.clone(), id: if github { StableRepositoryId::Github { repository_id: "71".into(), node_id: "R_71".into() } } else { StableRepositoryId::Gitlab { project_id: "71".into() } } },
        account: ForgeAccountId("019a12a0-0000-7000-8000-000000000181".into()), authorization_generation: 1, binding_generation: Some(1), origin_revision: origin.revision, ca_policy: None,
    };
    (Fixture { origin, responses: Mutex::new(responses.into()), calls: Mutex::new(Vec::new()) }, context)
}
fn repository(github: bool) -> Value {
    if github { json!({"id":71,"node_id":"R_71","full_name":"team/repo","html_url":WEB}) }
    else { json!({"id":71,"path_with_namespace":"team/repo","web_url":WEB}) }
}
fn item(github: bool, number: u64) -> Value {
    if github { json!({"id":format!("PR_{number}"),"databaseId":170+number,"number":number,"url":format!("{WEB}/pull/{number}"),"title":"Native <review>","state":"OPEN","isDraft":false,"updatedAt":"2026-10-17T01:00:00Z","headRefName":"topic/slash","headRefOid":HEAD,"baseRefName":"main","reviewDecision":"REVIEW_REQUIRED","author":{"databaseId":19,"login":"actor"},"repository":{"id":"R_71","databaseId":71},"headRepository":{"id":"R_72","databaseId":72},"commits":{"nodes":[{"commit":{"oid":HEAD,"statusCheckRollup":{"state":"SUCCESS"}}}]}}) }
    else { json!({"id":170+number,"iid":number,"target_project_id":71,"source_project_id":72,"web_url":format!("{WEB}/-/merge_requests/{number}"),"title":"Native <review>","state":"opened","draft":false,"updated_at":"2026-10-17T01:00:00Z","source_branch":"topic/slash","target_branch":"main","sha":HEAD,"author":{"id":19,"username":"actor"},"detailed_merge_status":"not_approved","head_pipeline":{"sha":HEAD,"status":"success"}}) }
}
fn github_page(items: Vec<Value>, next: Option<&str>, status: bool) -> Value {
    let count = items.len();
    let connection = json!({"nodes":items,"issueCount":count,"pageInfo":{"hasNextPage":next.is_some(),"endCursor":next}});
    if status { json!({"data":{"viewer":{"databaseId":19,"login":"actor"},"connection":connection}}) }
    else { json!({"data":{"node":{"id":"R_71","databaseId":71,"connection":connection}}}) }
}
fn gitlab_status(items: &[Value]) -> Value {
    json!({"data":{"project":{"id":"gid://gitlab/Project/71","mergeRequests":{"nodes":items.iter().map(|item|json!({"id":format!("gid://gitlab/MergeRequest/{}",item["id"]),"iid":item["iid"].as_u64().unwrap().to_string(),"diffHeadSha":item["sha"],"detailedMergeStatus":"NOT_APPROVED","headPipeline":{"sha":item["sha"],"status":"SUCCESS"}})).collect::<Vec<_>>(),"pageInfo":{"hasNextPage":false}}}}})
}
fn list_query(page: u32, cursor: Option<&str>) -> ForgeReviewDiscoveryRead {
    ForgeReviewDiscoveryRead::List { state: ForgeReviewDiscoveryState::Open, page, cursor: cursor.map(str::to_owned) }
}
fn page(data: &ForgeReviewDiscoveryData) -> &ForgeReviewPage<ForgeReviewSummary> {
    match data { ForgeReviewDiscoveryData::List(page) | ForgeReviewDiscoveryData::SourceBranch(page) | ForgeReviewDiscoveryData::Status { page, .. } => page }
}

#[tokio::test]
async fn both_providers_return_native_paginated_handles_without_item_fanout() {
    for github in [true, false] {
        let items: Vec<_> = (1..=50).map(|number| item(github, number)).collect();
        let first = if github { response(github_page(items.clone(), Some("cursor-2"), false), None) } else { response(json!(items), Some("2")) };
        let second = if github { response(github_page(vec![item(true, 51)], None, false), None) } else { response(json!([item(false, 51)]), None) };
        let (client, context) = fixture(github, vec![response(repository(github), None), first, response(repository(github), None), second]);
        let first_query = list_query(1, None);
        let data = read(&client, &context, &first_query, &CancellationToken::new()).await.unwrap();
        let first = page(&data);
        assert_eq!(first.items.len(), 50);
        assert_eq!(first.next_page, Some(2));
        assert_eq!(first.next_cursor.as_deref(), github.then_some("cursor-2"));
        assert_eq!(client.calls.lock().len(), 2, "Request count must not depend on page item count");
        for item in &first.items { assert_eq!(item.handle.account, context.account); assert_eq!(item.handle.repository, context.repository.id); item.handle.validate_for(&context).unwrap(); }
        validate_data(&context, &first_query, &data).unwrap();
        let second_query = list_query(2, github.then_some("cursor-2"));
        let data = read(&client, &context, &second_query, &CancellationToken::new()).await.unwrap();
        assert_eq!(page(&data).items.len(), 1);
        assert!(page(&data).next_page.is_none());
        assert_eq!(client.calls.lock().len(), 4);
        let calls = client.calls.lock();
        if github {
            let body: Value = serde_json::from_slice(calls[3].body().unwrap()).unwrap();
            assert_eq!(body["variables"]["after"], "cursor-2");
            assert_eq!(body["variables"]["id"], "R_71");
        } else {
            assert!(calls[3].query.contains(&("page".into(), "2".into())));
            assert!(calls[3].query.contains(&("per_page".into(), "50".into())));
        }
    }
}

#[tokio::test]
async fn status_preserves_each_native_actor_scope_and_batched_ci_review_state() {
    for github in [true, false] {
        for scope in [ForgeReviewStatusScope::Authored, ForgeReviewStatusScope::Assigned, ForgeReviewStatusScope::ReviewRequested] {
            let items: Vec<_> = (1..=50).map(|number| item(github, number)).collect();
            let mut replies = vec![response(repository(github), None)];
            if !github { replies.push(response(json!({"id":19,"username":"actor"}), None)); }
            replies.push(response(if github { github_page(items.clone(), None, true) } else { json!(items) }, None));
            if !github { replies.push(response(gitlab_status(&items), None)); }
            let (client, context) = fixture(github, replies);
            let query = ForgeReviewDiscoveryRead::Status { scope, state: ForgeReviewDiscoveryState::Open, page: 1, cursor: None };
            let data = read(&client, &context, &query, &CancellationToken::new()).await.unwrap();
            let ForgeReviewDiscoveryData::Status { actor, scope: returned, page } = &data else { panic!("status"); };
            assert_eq!(*returned, scope); assert_eq!(actor.id, "19");
            assert_eq!(page.items.len(), 50);
            assert!(page.items.iter().all(|item| item.ci_state.as_deref() == Some("SUCCESS")));
            assert!(page.items.iter().all(|item| item.review_state.as_deref() == Some(if github { "REVIEW_REQUIRED" } else { "NOT_APPROVED" })));
            validate_data(&context, &query, &data).unwrap();
            let calls = client.calls.lock();
            assert_eq!(calls.len(), if github { 2 } else { 4 });
            if github {
                let body: Value = serde_json::from_slice(calls[1].body().unwrap()).unwrap();
                let qualifier = match scope { ForgeReviewStatusScope::Authored => "author:@me", ForgeReviewStatusScope::Assigned => "assignee:@me", ForgeReviewStatusScope::ReviewRequested => "review-requested:@me" };
                assert!(body["variables"]["search"].as_str().unwrap().contains(qualifier));
                assert!(body["variables"]["search"].as_str().unwrap().contains("repo:team/repo"));
            } else {
                let key = match scope { ForgeReviewStatusScope::Authored => "author_id", ForgeReviewStatusScope::Assigned => "assignee_id", ForgeReviewStatusScope::ReviewRequested => "reviewer_id" };
                assert!(calls[2].query.contains(&(key.into(), "19".into())));
                let body: Value = serde_json::from_slice(calls[3].body().unwrap()).unwrap();
                assert_eq!(body["variables"]["iids"].as_array().unwrap().len(), 50);
            }
        }
    }
}

#[tokio::test]
async fn branch_lookup_never_substitutes_another_fork_and_retains_native_continuation() {
    for github in [true, false] {
        let mut wrong_fork = item(github, 2);
        if github { wrong_fork["headRepository"] = json!({"id":"R_73","databaseId":73}); }
        else { wrong_fork["source_project_id"] = json!(73); }
        let items = vec![item(github, 1), wrong_fork];
        let reply = if github { response(github_page(items, Some("cursor-2"), false), None) } else { response(json!(items), Some("2")) };
        let (client, context) = fixture(github, vec![response(repository(github), None), reply]);
        let query = ForgeReviewDiscoveryRead::SourceBranch { source_repository: if github { StableRepositoryId::Github { repository_id: "72".into(), node_id: "R_72".into() } } else { StableRepositoryId::Gitlab { project_id: "72".into() } }, branch: "topic/slash".into(), state: ForgeReviewDiscoveryState::Open, page: 1, cursor: None };
        let data = read(&client, &context, &query, &CancellationToken::new()).await.unwrap();
        assert_eq!(page(&data).items.len(), 1);
        assert_eq!(page(&data).next_page, Some(2));
        validate_data(&context, &query, &data).unwrap();
        let calls = client.calls.lock();
        if github { let body: Value = serde_json::from_slice(calls[1].body().unwrap()).unwrap(); assert_eq!(body["variables"]["branch"], "topic/slash"); }
        else { assert!(calls[1].query.contains(&("source_branch".into(), "topic/slash".into()))); }
    }
}

#[tokio::test]
async fn invalid_pages_contexts_and_provider_responses_fail_closed() {
    for github in [true, false] {
        for query in [list_query(0, None), list_query(21, None), list_query(1, Some(""))] {
            let (client, context) = fixture(github, vec![]);
            assert!(read(&client, &context, &query, &CancellationToken::new()).await.is_err());
            assert!(client.calls.lock().is_empty());
        }
        let (client, mut context) = fixture(github, vec![]);
        context.origin_revision += 1;
        assert!(read(&client, &context, &list_query(1, None), &CancellationToken::new()).await.is_err());
        assert!(client.calls.lock().is_empty());
        for fault in ["wrong-target", "wrong-url", "oversized", "duplicate"] {
            let mut value = item(github, 1);
            if fault == "wrong-target" { if github { value["repository"]["databaseId"] = json!(999); } else { value["target_project_id"] = json!(999); } }
            if fault == "wrong-url" { value[if github { "url" } else { "web_url" }] = json!("https://forge.fixture.invalid/another/repo/pull/1"); }
            let items = match fault { "oversized" => vec![value; 51], "duplicate" => vec![value; 2], _ => vec![value] };
            let reply = if github { github_page(items, None, false) } else { json!(items) };
            let (client, context) = fixture(github, vec![response(repository(github), None), response(reply, None)]);
            assert!(read(&client, &context, &list_query(1, None), &CancellationToken::new()).await.is_err(), "{fault}");
        }
    }
    let (client, context) = fixture(true, vec![response(repository(true), None), response(json!({"data":{"node":null},"errors":[{"message":"forbidden"}]}), None)]);
    assert!(read(&client, &context, &list_query(1, None), &CancellationToken::new()).await.is_err());
}

#[tokio::test]
async fn stale_check_heads_are_not_reported_as_current_and_status_batch_is_revision_fenced() {
    let mut github_item = item(true, 1);
    github_item["commits"]["nodes"][0]["commit"]["oid"] = json!(OTHER_HEAD);
    let (client, context) = fixture(true, vec![response(repository(true), None), response(github_page(vec![github_item], None, false), None)]);
    assert!(read(&client, &context, &list_query(1, None), &CancellationToken::new()).await.is_err());
    let mut gitlab_item = item(false, 1);
    gitlab_item["head_pipeline"]["sha"] = json!(OTHER_HEAD);
    let (client, context) = fixture(false, vec![response(repository(false), None), response(json!([gitlab_item]), None)]);
    let data = read(&client, &context, &list_query(1, None), &CancellationToken::new()).await.unwrap();
    assert!(page(&data).items[0].ci_state.is_none());
    let items = vec![item(false, 1)];
    let mut batch = gitlab_status(&items);
    batch["data"]["project"]["mergeRequests"]["nodes"][0]["diffHeadSha"] = json!(OTHER_HEAD);
    let (client, context) = fixture(false, vec![response(repository(false), None), response(json!({"id":19,"username":"actor"}), None), response(json!(items), None), response(batch, None)]);
    let query = ForgeReviewDiscoveryRead::Status { scope: ForgeReviewStatusScope::Authored, state: ForgeReviewDiscoveryState::Open, page: 1, cursor: None };
    assert!(matches!(read(&client, &context, &query, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
}

#[tokio::test]
async fn cache_rejects_wrong_account_repository_kind_scope_source_and_continuation() {
    for github in [true, false] {
        let reply = if github { github_page(vec![item(true, 1)], None, false) } else { json!([item(false, 1)]) };
        let (client, context) = fixture(github, vec![response(repository(github), None), response(reply, None)]);
        let query = list_query(1, None);
        let data = read(&client, &context, &query, &CancellationToken::new()).await.unwrap();
        for fault in ["account", "repository", "kind", "duplicate", "continuation", "state", "source"] {
            let mut changed = data.clone();
            let ForgeReviewDiscoveryData::List(page) = &mut changed else { panic!("list"); };
            match fault {
                "account" => page.items[0].handle.account = ForgeAccountId("019a12a0-0000-7000-8000-000000000182".into()),
                "repository" => page.items[0].handle.repository = if github { StableRepositoryId::Github { repository_id:"99".into(),node_id:"R_99".into() } } else { StableRepositoryId::Gitlab { project_id:"99".into() } },
                "kind" => page.items[0].handle.kind = ForgeResourceKind::Issue,
                "duplicate" => page.items.push(page.items[0].clone()),
                "continuation" => page.next_page = Some(3),
                "state" => page.items[0].state = ForgeReviewDiscoveryState::Closed,
                "source" => page.items[0].source_repository = Some(StableRepositoryId::Gitlab { project_id:"0".into() }),
                _ => unreachable!(),
            }
            assert!(validate_data(&context, &query, &changed).is_err(), "{fault}");
        }
        let wrong_scope = ForgeReviewDiscoveryData::Status { scope: ForgeReviewStatusScope::Assigned, actor: ForgeUser { id:"19".into(),login:"actor".into(),display_name:None }, page: page(&data).clone() };
        let query = ForgeReviewDiscoveryRead::Status { scope: ForgeReviewStatusScope::Authored, state: ForgeReviewDiscoveryState::Open, page:1, cursor:None };
        assert!(validate_data(&context, &query, &wrong_scope).is_err());
    }
}

#[tokio::test]
async fn native_page_cap_stays_explicit_and_repeated_cursors_are_rejected() {
    for github in [true, false] {
        let reply = if github { response(github_page(vec![item(true, 1)], Some("cursor-21"), false), None) } else { response(json!([item(false, 1)]), Some("21")) };
        let (client, context) = fixture(github, vec![response(repository(github), None), reply]);
        let data = read(&client, &context, &list_query(20, github.then_some("cursor-20")), &CancellationToken::new()).await.unwrap();
        assert!(page(&data).truncated); assert!(page(&data).next_page.is_none()); assert!(page(&data).next_cursor.is_none());
    }
    let (client, context) = fixture(true, vec![response(repository(true), None), response(github_page(vec![], Some("same-cursor"), false), None)]);
    assert!(read(&client, &context, &list_query(2, Some("same-cursor")), &CancellationToken::new()).await.is_err());
}

#[tokio::test]
async fn github_search_reports_its_thousand_result_ceiling_even_without_a_native_next_cursor() {
    let mut reply = github_page(vec![item(true, 1000)], None, true);
    reply["data"]["connection"]["issueCount"] = json!(1001);
    let (client, context) = fixture(true, vec![response(repository(true), None), response(reply, None)]);
    let query = ForgeReviewDiscoveryRead::Status { scope: ForgeReviewStatusScope::Authored, state: ForgeReviewDiscoveryState::Open, page:20, cursor:Some("cursor-20".into()) };
    let data = read(&client, &context, &query, &CancellationToken::new()).await.unwrap();
    assert!(page(&data).truncated);
    assert!(page(&data).next_page.is_none());
}
