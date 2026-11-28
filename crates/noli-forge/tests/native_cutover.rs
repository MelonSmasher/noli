//! Native review consumer regressions. Runtime/process qualification is separate.
use std::collections::VecDeque;
use parking_lot::Mutex;
use noli_forge::{ChangeKey, ForgeError, discover_changes, discover_changes_with_context, fetch_change,
    transport::{ApiRequest, ApiResponse, ForgeRequester, Validators}};
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct Provider { origin: ForgeOrigin, replies: Mutex<VecDeque<(Value, Option<String>)>>, calls: Mutex<usize> }
impl ForgeRequester for Provider {
    fn origin(&self) -> &ForgeOrigin { &self.origin }
    async fn request(&self, _: ApiRequest, cancel: &CancellationToken) -> Result<ApiResponse, ForgeError> {
        if cancel.is_cancelled() { return Err(ForgeError::Cancelled("cancelled".into())); }
        *self.calls.lock() += 1;
        let (value, next) = self.replies.lock().pop_front().expect("unexpected native request");
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(next) = next { headers.insert("x-next-page", next.parse().unwrap()); }
        Ok(ApiResponse { status: 200, headers, body: noli_forge::transport::ApiBody::Bytes(serde_json::to_vec(&value).unwrap()), validators: Validators::default(), truncation: None })
    }
}
fn fixture(github: bool, replies: Vec<(Value, Option<String>)>) -> (Provider, ForgeCacheContext, RepositoryIdentity) {
    let forge = if github { ForgeKind::Github } else { ForgeKind::Gitlab };
    let web = "https://forge.example/deployment";
    let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(web.into()), provider: forge, web_base: web.into(),
        rest_base: format!("{web}/api/{}", if github {"v3"} else {"v4"}), graphql_base: None, ca_policy: None, revision: 1 };
    let stable = if github { StableRepositoryId::Github { repository_id: "71".into(), node_id: "R71".into() } }
        else { StableRepositoryId::Gitlab { project_id: "71".into() } };
    let context = ForgeCacheContext { repository: ForgeRepositoryRef { origin: origin.id.clone(), id: stable.clone() }, account: ForgeAccountId("019a5f00-0000-7000-8000-000000000173".into()),
        authorization_generation: 3, binding_generation: Some(2), origin_revision: 1, ca_policy: None };
    let identity = RepositoryIdentity { origin: Some(origin.id.clone()), stable: Some(stable), forge: Some(forge), host: "forge.example".into(),
        path: "group/repo".into(), remote: "origin".into(), key: "forge.example/group/repo".into(), web_url: Some(format!("{web}/group/repo")) };
    (Provider { origin, replies: Mutex::new(replies.into()), calls: Mutex::new(0) }, context, identity)
}
fn review(github: bool, number: u64, source: u64, merged: bool) -> Value {
    let web = "https://forge.example/deployment/group/repo";
    if github { json!({"number":number,"title":"Review","html_url":format!("{web}/pull/{number}"),"state":if merged {"closed"} else {"open"},"draft":false,
        "head":{"ref":"topic","repo":{"id":source,"node_id":format!("R{source}")}}, "base":{"ref":"main","repo":{"id":71,"node_id":"R71"}},
        "merged_at":if merged {Some("2026-10-01T03:43:57Z")} else {None},"closed_at":null}) }
    else { json!({"iid":number,"title":"Review","web_url":format!("{web}/-/merge_requests/{number}"),"state":if merged {"merged"} else {"opened"},"draft":false,
        "source_branch":"topic","target_branch":"main","source_project_id":source,"target_project_id":71,
        "merged_at":if merged {Some("2026-10-01T03:43:57Z")} else {None},"closed_at":null}) }
}
#[tokio::test]
async fn paged_exact_head_discovery_keeps_all_open_and_checks_remain_native_ci_owned() {
    for github in [true, false] {
        let (client, context, identity) = fixture(github, vec![
            (json!([review(github, 1, 71, true), review(github, 2, 99, false)]), Some("2".into())),
            (json!([review(github, 3, 71, false), review(github, 4, 71, false)]), None)]);
        let changes = discover_changes(&client, &context, &identity, "topic", 900, &CancellationToken::new()).await.unwrap();
        assert_eq!(changes.iter().map(|change| change.number).collect::<Vec<_>>(), [4, 3]);
        assert!(changes.iter().all(|change| change.checks.is_none() && change.synced_ms == 900));
        assert_eq!(*client.calls.lock(), 2);
    }
}
#[tokio::test]
async fn fork_head_and_merged_fallback_preserve_exact_native_identity() {
    for github in [true, false] {
        let (client, context, identity) = fixture(github, vec![(json!([review(github, 2, 71, false), review(github, 4, 99, true)]), None)]);
        let mut head = identity.clone();
        head.path = "fork/repo".into();
        head.stable = Some(if github {StableRepositoryId::Github {repository_id:"99".into(),node_id:"R99".into()}} else {StableRepositoryId::Gitlab {project_id:"99".into()}});
        let changes = discover_changes_with_context(&client, &context, &identity, &head, "topic", 900, &CancellationToken::new()).await.unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].number, 4);
        assert_eq!(changes[0].state, ChangeRequestState::Merged);
    }
}
#[tokio::test]
async fn wrong_stable_target_and_unknown_states_cannot_be_settlement_proof() {
    for github in [true, false] {
        for wrong_identity in [true, false] {
            let mut value = review(github, 1, 71, false);
            if wrong_identity { if github { value["base"]["repo"]["id"] = json!(99); } else {value["target_project_id"] = json!(99);} }
            else { value["state"] = json!("unknown"); }
            let (client, context, identity) = fixture(github, vec![(json!([value]), None)]);
            assert!(discover_changes(&client, &context, &identity, "topic", 900, &CancellationToken::new()).await.is_err());
        }
    }
}
#[tokio::test]
async fn truncated_discovery_and_disconnected_identity_fail_closed() {
    let replies = (1..=20).map(|page| (json!([]), Some((page + 1).to_string()))).collect();
    let (client, context, mut identity) = fixture(false, replies);
    assert!(discover_changes(&client, &context, &identity, "topic", 900, &CancellationToken::new()).await.is_err());
    assert_eq!(*client.calls.lock(), 20);
    identity.stable = None;
    assert!(discover_changes(&client, &context, &identity, "topic", 900, &CancellationToken::new()).await.is_err());
    assert_eq!(*client.calls.lock(), 20);
}
#[tokio::test]
async fn detail_keeps_manual_link_and_rejects_cross_deployment_url_before_io() {
    for github in [true, false] {
        let value = review(github, 7, 71, true);
        let (client, context, identity) = fixture(github, vec![(value, None)]);
        let key = ChangeKey { forge: client.origin.provider, host: identity.host.clone(), repository: identity.path.clone(), number: 7 };
        assert!(fetch_change(&client, &context, &identity, &key, ChangeLinkSource::Manual, 900, Some("https://evil.example/group/repo/pull/7"), &CancellationToken::new()).await.is_err());
        assert_eq!(*client.calls.lock(), 0);
        let change = fetch_change(&client, &context, &identity, &key, ChangeLinkSource::Manual, 900, None, &CancellationToken::new()).await.unwrap();
        assert_eq!(change.link, ChangeLinkSource::Manual);
        assert_eq!(change.state, ChangeRequestState::Merged);
    }
}

#[tokio::test]
async fn acknowledged_creation_uses_native_id_not_display_number_and_rejects_unacknowledged_evidence() {
    for github in [true, false] {
        let mut value = review(github, 7, 71, false);
        value["id"] = json!(9001);
        if github { value["node_id"] = json!("PR9001"); value["user"] = json!({"id":19}); value["body"] = json!("body <!-- noli-op:operation -->"); }
        else { value["author"] = json!({"id":19}); value["description"] = json!("body <!-- noli-op:operation -->"); }
        let (client, context, identity) = fixture(github, vec![(json!([value.clone()]), None)]);
        let target = noli_forge::resources::resource_handle(&client.origin,&context.account,&context.repository.id,ForgeResourceKind::Repository,
            if github {ForgeResourceId::Github {id:"71".into(),node_id:Some("R71".into()),number:None}} else {ForgeResourceId::Gitlab {id:"71".into(),number:None}},
            identity.web_url.clone().unwrap()).unwrap();
        let mut record = ForgeMutationRecord {
            identity:ForgeMutationIdentity {operation_id:"operation".into(),command_id:"command".into(),
                subject:ForgeApprovalSubject::Thread {thread_id:"thread".into()},owner:ForgeMutationOwner::Rpc {session_id:"session".into()},
                actor:ForgeActingIdentity {origin:client.origin.id.clone(),account:context.account.clone(),user_id:"19".into(),login:"actor".into(),authorization_generation:3,binding_generation:Some(2)},
                context:context.clone(),target,payload:ForgeMutationPayload::CreateReview {title:"Review".into(),body:"body".into(),head_repository:context.repository.id.clone(),head_ref:"topic".into(),base_ref:"main".into(),draft:false},
                payload_digest:"fixture-reader-only".into(),precondition:ForgeMutationPrecondition::Create},
            state:ForgeMutationState::Prepared,revision:1,created_ms:1,updated_ms:1,
            evidence:Some(ForgeMutationEvidence::Text {native_id:"9001".into(),author_id:"19".into(),marker:"<!-- noli-op:operation -->".into(),result:None}),detail:None,
        };
        assert!(noli_forge::fetch_created_change(&client,&context,&identity,&identity,&record,900,&CancellationToken::new()).await.is_err());
        assert_eq!(*client.calls.lock(),0,"pending intent cannot publish a review");
        record.state=ForgeMutationState::Acknowledged;
        let (change,handle)=noli_forge::fetch_created_change(&client,&context,&identity,&identity,&record,900,&CancellationToken::new()).await.unwrap();
        assert_eq!(change.number,7,"provider global object ID is not the PR/MR display number");
        assert_eq!(change.link,ChangeLinkSource::Manual);
        assert_eq!(handle.repository_ref(),context.repository);
        assert_eq!(handle.account,context.account);
        assert_eq!(handle.kind,ForgeResourceKind::Review);
        assert_eq!(handle.web_url,change.url);
        assert_eq!(handle.resource,if github {ForgeResourceId::Github {id:"9001".into(),node_id:Some("PR9001".into()),number:Some("7".into())}}
            else {ForgeResourceId::Gitlab {id:"9001".into(),number:Some("7".into())}});
        if github {
            let mut missing_node=value.clone(); missing_node["node_id"]=Value::Null;
            client.replies.lock().push_back((json!([missing_node]),None));
            assert!(noli_forge::fetch_created_change(&client,&context,&identity,&identity,&record,900,&CancellationToken::new()).await.is_err(),
                "a created GitHub review requires its provider-returned node identity");
        }
        if github {value["user"]["id"]=json!(20);} else {value["author"]["id"]=json!(20);}
        client.replies.lock().push_back((json!([value]),None));
        assert!(noli_forge::fetch_created_change(&client,&context,&identity,&identity,&record,900,&CancellationToken::new()).await.is_err(),"changed author cannot adopt acknowledgement");
    }
}
