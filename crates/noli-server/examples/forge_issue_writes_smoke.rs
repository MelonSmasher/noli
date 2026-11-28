//! Final-integration scenario: real RPC, durable Core, selected account and native TLS provider.
//! Run only in the scheduled final window with immutable runtime inputs used by171's harness.
#[path = "forge_mutations_smoke.rs"]
#[allow(dead_code)]
mod harness;
use std::sync::{Arc, atomic::Ordering};
use noli_core::Core;
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
async fn call(connection: &noli_client::ServerConnection, command: UiCommand) -> Result<UiCommandResult> {
    connection.call(command,None).await.map_err(|error|format!("Native issue RPC: {error:?}").into())
}
async fn approvals(connection: &noli_client::ServerConnection, subject: &ForgeApprovalSubject, request: ForgeApprovalsRequest) -> Result<ForgeApprovalsResponse> {
    let result=call(connection,UiCommand::ForgeApprovals {subject:subject.clone(),request}).await?;
    let UiCommandResult::ForgeApprovals(result)=result else {return Err("Wrong native approval response".into());};
    Ok(result)
}
async fn drafts(connection: &noli_client::ServerConnection, owner: &ForgeReadOwner, request: ForgeIssueDraftRequest) -> Result<ForgeIssueDraftResponse> {
    let result=call(connection,UiCommand::ForgeIssueDrafts {owner:owner.clone(),request}).await?;
    let UiCommandResult::ForgeIssueDrafts(result)=result else {return Err("Wrong native draft response".into());};
    Ok(result)
}

async fn scenario(provider: ForgeKind, boundary: u8) -> Result<()> {
    let fixture=harness::native::Fixture::start(provider).await?;
    let directory=tempfile::Builder::new().prefix("noli-issue-writes-").tempdir()?;
    let database=directory.path().join("noli.db");
    let core=Arc::new(Core::open(&database)?);
    core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().ok_or("Missing fixture trust")?,fixture.pem.as_bytes())?;
    core.put_forge_origin(&fixture.origin)?;
    let (_,repository)=harness::thread(&core,directory.path(),&fixture)?;
    let paths=noli_server::paths::ServerPaths::new(directory.path().into(),directory.path().into());
    let initial=harness::runtime(&paths,core.clone())?;
    let service=initial.forge_accounts();
    let account=service.connect_token(&fixture.origin.id,Zeroizing::new(harness::native::TOKEN.into()),ForgeCredentialScope::ThisMachine,&CancellationToken::new()).await?;
    service.bind_repository(&repository,&account.id)?;
    let mut target=fixture.identity(0)?.target;
    target.account=account.id.clone(); target.kind=ForgeResourceKind::Issue;
    target.web_url=format!("{}/group/repo/{}issues/17",fixture.origin.web_base,if provider==ForgeKind::Gitlab {"-/"} else {""});
    let owner=ForgeReadOwner::Repository {repository:repository.clone(),account:account.id};
    let subject=ForgeApprovalSubject::RepositoryHuman {repository};
    drop(service); drop(initial);
    harness::seed_runtime(directory.path()).await?;
    let running=harness::start_server(&paths).await?;
    let connection=harness::connect(&paths);
    let UiCommandResult::ForgeIssueWriteRead(observation)=call(&connection,UiCommand::ForgeIssueWriteRead {owner:owner.clone(),target:target.clone(),comments:false}).await? else {return Err("Missing issue observation".into());};

    // Offline saves use no credential refresh, membership probe, provider read or write.
    fixture.state.lock().offline=true;
    let reads=fixture.state.lock().reads;
    let draft_id=uuid::Uuid::now_v7().to_string();
    let content=ForgeIssueDraftContent {target:target.clone(),mutation:ForgeIssueMutation::Comment {body:"Offline comment with <script>untrusted text</script>".into()},base:Some(observation.snapshot)};
    let ForgeIssueDraftResponse::Saved(saved)=drafts(&connection,&owner,ForgeIssueDraftRequest::Save {id:draft_id.clone(),expected_revision:None,content:content.clone()}).await? else {return Err("Draft was not saved".into());};
    assert_eq!(fixture.state.lock().reads,reads);
    assert_eq!(fixture.state.lock().effects,0);
    connection.shutdown().await; running.shutdown(); running.wait().await?;
    assert_eq!(fixture.state.lock().effects,0);
    let running=harness::start_server(&paths).await?;
    let connection=harness::connect(&paths);
    let ForgeIssueDraftResponse::List(page)=drafts(&connection,&owner,ForgeIssueDraftRequest::List {after:None}).await? else {return Err("Draft list missing after restart".into());};
    assert_eq!(page.drafts.len(),1); assert_eq!(page.drafts[0].content,content);
    assert_eq!(fixture.state.lock().effects,0);
    fixture.state.lock().offline=false;
    fixture.state.lock().title=Some("External title after offline save".into());
    let ForgeIssueDraftResponse::Rebased(rebased)=drafts(&connection,&owner,ForgeIssueDraftRequest::Rebase {id:draft_id.clone(),expected_revision:saved.revision}).await? else {return Err("No rebase comparison".into());};
    assert!(rebased.changed_upstream.iter().any(|field|field=="title"));
    assert_eq!(fixture.state.lock().effects,0,"Rebase must never auto-send");
    let current=rebased.current.ok_or("Missing current upstream")?;
    let proposal=ForgeWriteProposal {target:target.clone(),payload:ForgeMutationPayload::Issue {mutation:rebased.mutation},precondition:ForgeMutationPrecondition::UpdatedAt {value:current.updated_at}};
    let ForgeApprovalsResponse::Approval(view)=approvals(&connection,&subject,ForgeApprovalsRequest::Prepare {proposal}).await? else {return Err("No actual approval request".into());};
    assert_eq!(fixture.state.lock().effects,0);
    assert_eq!(view.operation.identity.subject,subject);
    assert_eq!(view.approval.state,ForgeApprovalState::Pending);
    assert!(approvals(&connection,&subject,ForgeApprovalsRequest::Dispatch {operation_id:view.operation.identity.operation_id.clone(),authorization:ForgeDispatchAuthorization::Approval}).await.is_err(),"Prepared is not permission to dispatch");
    let sql=rusqlite::Connection::open(&database)?;
    if boundary==1 {sql.execute_batch("CREATE TRIGGER issue_before_send BEFORE UPDATE ON forge_mutations WHEN NEW.state='dispatched' BEGIN SELECT RAISE(ABORT,'injected before send'); END;")?;}
    if boundary==2 {fixture.drop_response.store(true,Ordering::SeqCst);}
    if boundary==3 {sql.execute_batch("CREATE TRIGGER issue_after_send BEFORE UPDATE ON forge_mutations WHEN NEW.state='acknowledged' BEGIN SELECT RAISE(ABORT,'injected after send'); END;")?;}
    if boundary>0 {
        let answer=ForgeApprovalAnswer {operation_id:view.operation.identity.operation_id.clone(),digest:view.approval.binding.digest.clone(),decision:ForgeApprovalDecision::Approve {destructive_confirmation:None}};
        let outcome=approvals(&connection,&subject,ForgeApprovalsRequest::Decide {answer}).await;
        if boundary==1 || boundary==3 {assert!(outcome.is_err());}
    }
    if boundary==1 {sql.execute_batch("DROP TRIGGER issue_before_send;")?;}
    if boundary==3 {sql.execute_batch("DROP TRIGGER issue_after_send;")?;}
    drop(sql);
    let expected=usize::from(boundary>=2);
    assert_eq!(fixture.state.lock().effects,expected);
    connection.shutdown().await; running.shutdown(); running.wait().await?;
    let running=harness::start_server(&paths).await?;
    let connection=harness::connect(&paths);
    for _ in 0..3 {
        let result=approvals(&connection,&subject,ForgeApprovalsRequest::Reconcile {operation_id:view.operation.identity.operation_id.clone()}).await?;
        let ForgeApprovalsResponse::Operation(operation)=result else {return Err("No actual reconciled journal record".into());};
        if expected==1 {assert_eq!(operation.state,ForgeMutationState::Acknowledged);}
        assert_eq!(fixture.state.lock().effects,expected,"Recovery must not replay the comment");
        assert_eq!(fixture.state.lock().comments.len(),expected);
    }
    drafts(&connection,&owner,ForgeIssueDraftRequest::Delete {id:draft_id,expected_revision:saved.revision}).await?;
    connection.shutdown().await; running.shutdown(); running.wait().await?;
    println!("issue_native_scenario provider={provider:?} boundary={boundary} provider_effects={expected}");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] { for boundary in 0..4 {scenario(provider,boundary).await?;} }
    println!("ISSUE_WRITES_SMOKE_OK");
    Ok(())
}
