#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "native_mutations.rs"]
mod native;
use noli_forge::{ForgeError, issue_lifecycle, issue_writes, mutations::{self,Reconciliation}, transport::{ApiBody,ApiResponse,ForgeRequester,Validators}};
use noli_ui_api::*;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use std::sync::atomic::Ordering;
use ForgeIssueLifecycleMutation as M;
fn operation(fixture:&native::Fixture,operation:M)->native::Result<ForgeMutationIdentity> {
    let mut op=fixture.identity(0)?;
    op.target.kind=ForgeResourceKind::Issue;
    op.target.web_url=format!("{}/group/repo/{}issues/17",fixture.origin.web_base,if fixture.origin.provider==ForgeKind::Gitlab {"-/"} else {""});
    op.payload=ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Lifecycle {operation}};
    op.payload_digest=mutations::payload_digest(&op.payload)?;
    Ok(op)
}
fn destination(gh:bool)->StableRepositoryId {if gh {StableRepositoryId::Github {repository_id:"72".into(),node_id:"dest-node".into()}} else {StableRepositoryId::Gitlab {project_id:"72".into()}}}
fn lifecycle(op:&ForgeMutationIdentity)->&M {let ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Lifecycle {operation}}=&op.payload else {panic!("Lifecycle operation");};operation}
fn response(status:u16,value:serde_json::Value)->ApiResponse {ApiResponse {status,headers:Default::default(),body:ApiBody::Bytes(serde_json::to_vec(&value).unwrap()),validators:Validators::default(),truncation:None}}
async fn send(fixture:&native::Fixture,op:&ForgeMutationIdentity)->native::Result<Option<ForgeMutationEvidence>> {
    let client=fixture.client()?;let cancel=CancellationToken::new();
    let request=issue_writes::prepare(&client,op,&ForgeIssueMutation::Lifecycle {operation:lifecycle(op).clone()},&cancel).await?;
    let response=client.request(request,&cancel).await?;
    Ok(issue_lifecycle::acknowledge(&fixture.origin,op,lifecycle(op),&response)?)
}
#[tokio::test]
async fn native_delete_requires_successful_correlated_receipt_not_absence()->native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=native::Fixture::start(provider).await?;
        let op=operation(&fixture,M::Delete {confirmed:true})?;
        let evidence=send(&fixture,&op).await?.expect("Exact native deletion receipt");
        let ForgeMutationEvidence::Issue {evidence}=&evidence else {panic!("Issue receipt");};
        assert!(evidence.matches(&ForgeIssueMutation::Lifecycle {operation:lifecycle(&op).clone()},&op));
        assert!(fixture.state.lock().lifecycle.deleted);
        for _ in 0..3 {assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));}
        assert_eq!(fixture.state.lock().effects,1);
        assert!(issue_lifecycle::acknowledge(&fixture.origin,&op,lifecycle(&op),&response(404,json!({}))).is_err());
        if provider==ForgeKind::Github {
            assert!(issue_lifecycle::acknowledge(&fixture.origin,&op,lifecycle(&op),&response(200,json!({"data":{"deleteIssue":{"clientMutationId":"foreign","repository":{"id":"repo-node","databaseId":71}}}}))).is_err());
        }
        let fresh=native::Fixture::start(provider).await?;let op=operation(&fresh,M::Delete {confirmed:true})?;
        fresh.drop_response.store(true,Ordering::SeqCst);
        assert!(send(&fresh,&op).await.is_err());
        assert_eq!(fresh.state.lock().effects,1);
        assert!(matches!(mutations::reconcile(&fresh.client()?,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
    }
    Ok(())
}
#[tokio::test]
async fn transfer_uses_native_destination_identity_and_returns_moved_handle()->native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=native::Fixture::start(provider).await?;
        let repository=destination(provider==ForgeKind::Github);
        let op=operation(&fixture,M::Transfer {repository:repository.clone(),confirmed:true})?;
        let Some(ForgeMutationEvidence::Issue {evidence:ForgeIssueWriteEvidence::Lifecycle {evidence:ForgeIssueLifecycleEvidence::Transferred {result}}})=send(&fixture,&op).await? else {panic!("Moved issue receipt");};
        assert_eq!(result.repository,repository);assert!(result.web_url.contains("/destination/"));
        assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&CancellationToken::new()).await?,Reconciliation::Acknowledged(_)));
        assert_eq!(fixture.state.lock().effects,1);
        let fresh=native::Fixture::start(provider).await?;
        let same=operation(&fresh,M::Transfer {repository:op.target.repository.clone(),confirmed:true})?;
        assert!(matches!(mutations::prepare(&fresh.client()?,&same,&CancellationToken::new()).await,Err(ForgeError::Input(_))));
        let wrong=operation(&fresh,M::Transfer {repository:destination(provider!=ForgeKind::Github),confirmed:true})?;
        assert!(matches!(mutations::prepare(&fresh.client()?,&wrong,&CancellationToken::new()).await,Err(ForgeError::Input(_))));
        assert_eq!(fresh.state.lock().effects,0);
    }
    Ok(())
}
#[tokio::test]
async fn pin_and_duplicate_links_are_native_github_only_operations()->native::Result<()> {
    let fixture=native::Fixture::start(ForgeKind::Github).await?;let cancel=CancellationToken::new();
    for pinned in [true,false] {
        let op=operation(&fixture,M::Pin {pinned})?;assert!(send(&fixture,&op).await?.is_none());
        assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&cancel).await?,Reconciliation::Acknowledged(_)));
    }
    let base=operation(&fixture,M::Pin {pinned:true})?;
    let mut canonical=base.target.clone();canonical.resource=ForgeResourceId::Github {id:"180".into(),node_id:Some("child-node".into()),number:Some("18".into())};canonical.web_url=format!("{}/group/repo/issues/18",fixture.origin.web_base);
    fixture.state.lock().lifecycle.paginate=true;
    for marked in [true,false] {
        let op=operation(&fixture,M::Duplicate {canonical:canonical.clone(),marked})?;send(&fixture,&op).await?;
        assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&cancel).await?,Reconciliation::Acknowledged(_)));
        fixture.state.lock().lifecycle.incomplete=true;
        assert!(mutations::reconcile(&fixture.client()?,&op,&cancel).await.is_err());
        fixture.state.lock().lifecycle.incomplete=false;
    }
    assert_eq!(fixture.state.lock().effects,4);
    let gitlab=native::Fixture::start(ForgeKind::Gitlab).await?;
    for value in [M::Pin {pinned:true},M::Duplicate {canonical,marked:true}] {
        let op=operation(&gitlab,value)?;
        assert!(matches!(mutations::prepare(&gitlab.client()?,&op,&cancel).await,Err(ForgeError::Unsupported(_))));
    }
    Ok(())
}
#[tokio::test]
async fn development_branches_link_exact_issue_and_commit_without_adopting_existing_branch()->native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=native::Fixture::start(provider).await?;let cancel=CancellationToken::new();
        let op=operation(&fixture,M::CreateDevelopmentBranch {name:"17-native-development".into(),oid:native::SHA.into()})?;
        assert!(send(&fixture,&op).await?.is_none());
        fixture.state.lock().lifecycle.paginate=true;
        assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&cancel).await?,Reconciliation::Acknowledged(_)));
        assert!(matches!(mutations::prepare(&fixture.client()?,&op,&cancel).await,Err(ForgeError::Conflict(_))));
        assert_eq!(fixture.state.lock().effects,1);
        fixture.state.lock().lifecycle.branches.insert("17-native-development".into(),native::MERGED.into());
        assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&cancel).await?,Reconciliation::Unknown(_)));
        if provider==ForgeKind::Gitlab {
            let wrong=operation(&fixture,M::CreateDevelopmentBranch {name:"other-issue".into(),oid:native::SHA.into()})?;
            assert!(matches!(mutations::prepare(&fixture.client()?,&wrong,&cancel).await,Err(ForgeError::Input(_))));
        }
    }
    Ok(())
}
#[tokio::test]
async fn lifecycle_confirmation_conflict_permission_and_authority_fail_before_effect()->native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=native::Fixture::start(provider).await?;let client=fixture.client()?;let cancel=CancellationToken::new();
        for value in [M::Delete {confirmed:false},M::Transfer {repository:destination(provider==ForgeKind::Github),confirmed:false}] {
            let op=operation(&fixture,value)?;assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::Input(_))));
        }
        let mut cases=vec![M::Delete {confirmed:true},M::Transfer {repository:destination(provider==ForgeKind::Github),confirmed:true},M::CreateDevelopmentBranch {name:"17-dev".into(),oid:native::SHA.into()}];
        if provider==ForgeKind::Github {
            let mut canonical=operation(&fixture,M::Pin {pinned:true})?.target;
            canonical.resource=ForgeResourceId::Github {id:"180".into(),node_id:Some("child-node".into()),number:Some("18".into())};
            canonical.web_url=format!("{}/group/repo/issues/18",fixture.origin.web_base);
            cases.extend([M::Pin {pinned:true},M::Pin {pinned:false},M::Duplicate {canonical:canonical.clone(),marked:true},M::Duplicate {canonical,marked:false}]);
        }
        for value in cases {
            let graphql=provider==ForgeKind::Github && !matches!(&value,M::Duplicate {marked:true,..});
            let op=operation(&fixture,value)?;
            fixture.state.lock().updated_at=Some("2026-10-11T13:00:00Z".into());
            assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::Conflict(_))));
            fixture.state.lock().updated_at=None;
            let prepared=mutations::prepare(&client,&op,&cancel).await?;
            fixture.state.lock().deny_writes=true;
            let denied=mutations::dispatch(&client,prepared,&cancel).await;
            assert!(matches!(&denied,Err(ForgeError::UnknownOutcome(_))) && graphql || matches!(&denied,Err(ForgeError::PermissionDenied(_))) && !graphql,"GraphQL HTTP failures remain unknown; REST denial is definitive: {denied:?}");
            fixture.state.lock().deny_writes=false;
            let mut foreign=op.clone();foreign.target.account.0.push('x');
            assert!(mutations::prepare(&client,&foreign,&cancel).await.is_err());
        }
        if provider==ForgeKind::Github {
            let op=operation(&fixture,M::Delete {confirmed:true})?;fixture.state.lock().lifecycle.denied=true;
            assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::PermissionDenied(_))));
        }
        assert_eq!(fixture.state.lock().effects,0);
    }
    Ok(())
}
#[test]
fn lifecycle_intents_cannot_be_drafts_or_reusable_low_impact_grants() {
    for value in [M::Delete {confirmed:true},M::Pin {pinned:true},M::Transfer {repository:destination(true),confirmed:true},M::CreateDevelopmentBranch {name:"17-dev".into(),oid:native::SHA.into()}] {
        let expected=if matches!(&value,M::Delete {..}|M::Transfer {..}) {ForgeApprovalTier::Destructive} else {ForgeApprovalTier::Operation};
        let mutation=ForgeIssueMutation::Lifecycle {operation:value};
        assert!(!mutation.draftable());assert!(!mutation.low_impact());
        assert_eq!(ForgeWriteClass::of(&ForgeMutationPayload::Issue {mutation}).tier(),expected);
    }
    for name in ["../branch","bad name","refs/.hidden","17-dev.lock","-option","17-dev@{bad}"] {assert!(M::CreateDevelopmentBranch {name:name.into(),oid:native::SHA.into()}.validate().is_err());}
}
