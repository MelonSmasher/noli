//! Disposable Core journal qualification. Never opens a user profile.
use noli_core::{Core, OperationId};
use noli_ui_api::*;
#[path = "forge_approvals_smoke.rs"]
mod approvals;
type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;
pub fn identity(core: &Core) -> ForgeMutationIdentity {
    approvals::setup(core, false).expect("real approval fixture").identity
}

pub fn approved_claim(core: &Core, record: &ForgeMutationRecord, at: i64) -> noli_core::Result<ForgeMutationRecord> {
    let owner = ForgeApprovalOwner { server_id: "server-172".into(), machine_id: "local:server-172".into(),
        subject: record.identity.subject.clone(), principal: record.identity.owner.clone(), controller: None };
    let approval = core.forge_approval_request(record, &owner, 1_000_000, || at, || true)?;
    let answer = ForgeApprovalAnswer { operation_id: record.identity.operation_id.clone(), digest: approval.binding.digest,
        decision: ForgeApprovalDecision::Approve { destructive_confirmation: None } };
    core.forge_approval_decide(&owner, &answer, || at, || true)?;
    core.forge_approval_claim(record, &owner, &ForgeDispatchAuthorization::Approval, || at, || true)
}
pub fn qualify() -> Result<()> {
    let dir=tempfile::tempdir()?; let path=dir.path().join("state.db");
    let core=Core::open(&path)?; let identity=identity(&core);
    let prepared=core.forge_mutation_prepare(&identity,1)?;
    assert_eq!(prepared.state,ForgeMutationState::Prepared); assert!(prepared.evidence.is_none());
    let mut replay=identity.clone(); replay.operation_id=OperationId::generate().to_string();
    assert_eq!(core.forge_mutation_prepare(&replay,2)?,prepared);
    let mut invalid=identity.clone(); invalid.actor.authorization_generation+=1; invalid.context.authorization_generation+=1;
    assert!(core.forge_mutation_prepare(&invalid,3).is_err());
    invalid=identity.clone(); invalid.precondition=ForgeMutationPrecondition::Create;
    assert!(core.forge_mutation_prepare(&invalid,3).is_err());
    invalid=identity.clone(); invalid.payload=ForgeMutationPayload::Comment {body:"changed".into()};
    assert!(core.forge_mutation_prepare(&invalid,3).is_err());
    let evidence=ForgeMutationEvidence::Text {native_id:"999".into(),author_id:identity.actor.user_id.clone(),marker:format!("<!-- noli-op:{}:{} -->",identity.operation_id,identity.payload_digest),result:None};
    assert!(core.forge_mutation_transition(&prepared,ForgeMutationState::Acknowledged,Some(&evidence),None,4).is_err());
    let dispatched=approved_claim(&core,&prepared,4)?;
    assert!(core.forge_mutation_transition(&prepared,ForgeMutationState::Dispatched,None,None,5).is_err());
    let raw=rusqlite::Connection::open(&path)?;
    assert!(raw.execute("UPDATE forge_mutations SET identity_json='{}'",[]).is_err());
    assert!(raw.execute("UPDATE forge_mutations SET state='acknowledged'",[]).is_err());
    drop(raw); drop(core);
    let core=Core::open(&path)?;
    assert_eq!(core.forge_mutations_pending(None)?.operations,vec![dispatched.clone()]);
    let unknown=core.forge_mutation_transition(&dispatched,ForgeMutationState::Unknown,None,Some("Lost response"),6)?;
    assert!(core.forge_mutation_transition(&unknown,ForgeMutationState::Dispatched,None,None,7).is_err());
    let wrong=ForgeMutationEvidence::Labels {values:vec![]};
    assert!(core.forge_mutation_transition(&unknown,ForgeMutationState::Acknowledged,Some(&wrong),None,7).is_err());
    let acknowledged=core.forge_mutation_transition(&unknown,ForgeMutationState::Acknowledged,Some(&evidence),None,8)?;
    assert_eq!(acknowledged.identity,identity); assert_eq!(acknowledged.evidence,Some(evidence));
    assert!(core.forge_mutation_transition(&unknown,ForgeMutationState::Unknown,None,None,9).is_err());
    assert!(core.forge_mutations_pending(None)?.operations.is_empty());
    drop(core);
    let core=Core::open(&path)?;
    assert_eq!(core.forge_mutations_for_thread(identity.subject.thread_id().ok_or("fixture thread missing")?,None,None)?.operations,vec![acknowledged]);
    println!("FORGE_MUTATIONS_CORE_OK immutable identity/digest/precondition; one dispatch CAS; restart; unknown never retries; typed evidence; SQLite guards");
    Ok(())
}
fn main() -> Result<()> {qualify()}
