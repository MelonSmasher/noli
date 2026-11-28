//! Disposable Core-only approval exercise. This is not native/provider/UI qualification.
use noli_core::{BindingId, CommandId, Core, DecidedEvent, OperationId, ThreadId};
use noli_protocol::{NativeSessionId, ResumeHandle};
use noli_ui_api::{forge_approvals::*, *};
use sha2::{Digest, Sha256};
type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

pub struct Scenario {
    pub owner: ForgeApprovalOwner,
    pub user: ForgeApprovalOwner,
    pub identity: ForgeMutationIdentity,
    pub binding: BindingId,
}
pub fn setup(core: &Core, native: bool) -> Result<Scenario> {
    let thread = ThreadId::generate();
    let binding = BindingId::generate();
    core.apply(Some(&thread), &CommandId::generate(), vec![DecidedEvent::ThreadCreated {
        project_id: None, title: "Approval exercise".into(),
        workspace: Workspace { kind: WorkspaceKind::Temporary, path: "/tmp/forge-approval-exercise".into(), branch: None, base: None },
        settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None },
    }, DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new(binding.as_str()), handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    }], vec![])?;
    let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId("https://approval.example.test".into()), provider: ForgeKind::Gitlab,
        web_base: "https://approval.example.test".into(), rest_base: "https://approval.example.test/api/v4/".into(),
        graphql_base: None, ca_policy: None, revision: 1 };
    core.put_forge_origin(&origin)?;
    let account = NativeForgeAccount { id: ForgeAccountId(OperationId::generate().to_string()), origin: origin.id.clone(), user_id: "19".into(), login: "actor".into(),
        method: ForgeAuthMethod::ScopedToken, scopes: vec![], installations: vec![], verified_ms: 1, scope: ForgeCredentialScope::ThisMachine,
        state: ForgeAccountState::Ready, source_machine: None, authorization_generation: 1, installation_access: Vec::new(), app_install_url: None };
    assert!(core.compare_exchange_forge_account(None, &account)?);
    let repository = ForgeRepositoryRef { origin: origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "172".into() } };
    let actor_binding = core.bind_forge_actor(&repository, &account.id)?;
    let user = ForgeApprovalOwner { server_id: "server-172".into(), machine_id: "local:server-172".into(), subject: noli_ui_api::ForgeApprovalSubject::Thread { thread_id: thread.to_string() }, controller: None,
        principal: ForgeMutationOwner::Rpc { session_id: "authenticated-rpc-user".into() } };
    let mut owner = user.clone();
    if native { owner.principal = ForgeMutationOwner::Native { binding_id: binding.to_string(), native_session_id: binding.to_string(), process_generation: 0, requester: None }; }
    let payload = ForgeMutationPayload::Comment { body: "Exact proposed text\nwith whitespace".into() };
    let identity = ForgeMutationIdentity { operation_id: OperationId::generate().to_string(), command_id: CommandId::generate().to_string(), subject: noli_ui_api::ForgeApprovalSubject::Thread { thread_id: thread.to_string() }, owner: owner.principal.clone(),
    actor: ForgeActingIdentity { origin: origin.id.clone(), account: account.id.clone(), user_id: account.user_id, login: account.login,
        authorization_generation: 1, binding_generation: Some(actor_binding.generation) },
    context: ForgeCacheContext { repository: repository.clone(), account: account.id.clone(), authorization_generation: 1,
        binding_generation: Some(actor_binding.generation), origin_revision: 1, ca_policy: None },
    target: ForgeResourceHandle { origin: origin.id, account: account.id, repository: repository.id, kind: ForgeResourceKind::Issue,
        resource: ForgeResourceId::Gitlab { id: "170".into(), number: Some("17".into()) }, web_url: "https://approval.example.test/group/repo/-/issues/17".into() },
    payload_digest: format!("{:x}", Sha256::digest(serde_json::to_vec(&payload)?)), payload,
    precondition: ForgeMutationPrecondition::UpdatedAt { value: "2026-10-12T00:00:00Z".into() }, };
    Ok(Scenario { owner, user, identity, binding })
}
pub fn answer(view: &ForgeApprovalView, approve: bool) -> ForgeApprovalAnswer {
    ForgeApprovalAnswer { operation_id: view.operation.identity.operation_id.clone(), digest: view.approval.binding.digest.clone(),
        decision: if approve { ForgeApprovalDecision::Approve { destructive_confirmation: None } } else { ForgeApprovalDecision::Deny } }
}
pub fn issue_grant(core: &Core, scenario: &Scenario, count: u32, expires_ms: i64) -> Result<ForgeWriteGrant> {
    let view = core.forge_approval_prepare(&scenario.identity, &scenario.owner, 1000, || 100, || true)?;
    let request = ForgeWriteGrantRequest { operation_id: view.operation.identity.operation_id,
        digest: view.approval.binding.digest, max_operations: count, expires_ms };
    Ok(core.forge_write_grant_issue(&OperationId::generate().to_string(), &scenario.user, &request, || 100, || true)?.grant)
}
pub fn grant_request(grant: &ForgeWriteGrant) -> ForgeWriteGrantRequest {
    ForgeWriteGrantRequest { operation_id: grant.source_operation_id.clone(), digest: grant.source_digest.clone(),
        max_operations: grant.max_operations, expires_ms: grant.expires_ms }
}
pub fn next(scenario: &Scenario) -> ForgeMutationIdentity {
    let mut identity = scenario.identity.clone();
    identity.operation_id = OperationId::generate().to_string();
    identity.command_id = CommandId::generate().to_string();
    identity
}
pub fn qualify() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("approvals.db");
    let core = Core::open(&path)?;
    let scenario = setup(&core, true)?;
    let view = core.forge_approval_prepare(&scenario.identity, &scenario.owner, 1000, || 100, || true)?;
    let decision = answer(&view, true);
    core.forge_approval_decide(&scenario.user, &decision, || 101, || true)?;
    assert!(core.forge_mutation_transition(&view.operation, ForgeMutationState::Dispatched, None, None, 102).is_err());
    drop(core);
    let core = Core::open(&path)?;
    assert_eq!(core.forge_approval(&scenario.identity.operation_id)?.ok_or("approval missing")?.receipt.ok_or("receipt missing")?.answer, decision);
    // A reopened database does not establish a live native owner. The false live fence
    // cannot consume authority; the actual Runtime must establish ownership again.
    assert!(core.forge_approval_claim(&view.operation, &scenario.owner, &ForgeDispatchAuthorization::Approval, || 102, || false).is_err());
    let dispatched = core.forge_approval_claim(&view.operation, &scenario.owner, &ForgeDispatchAuthorization::Approval, || 103, || true)?;
    assert!(core.forge_approval_claim(&view.operation, &scenario.owner, &ForgeDispatchAuthorization::Approval, || 104, || true).is_err());
    let unknown = core.forge_mutation_transition(&dispatched, ForgeMutationState::Unknown, None, Some("Uncertain native send; do not replay."), 105)?;
    assert_eq!(core.forge_mutations_pending(None)?.operations, vec![unknown.clone()]);
    assert!(core.forge_approval_claim(&unknown, &scenario.owner, &ForgeDispatchAuthorization::Approval, || 106, || true).is_err());
    let evidence = ForgeMutationEvidence::Text { native_id: "900".into(), author_id: scenario.identity.actor.user_id.clone(),
        marker: format!("<!-- noli-op:{}:{} -->", scenario.identity.operation_id, scenario.identity.payload_digest), result: None };
    core.forge_mutation_transition(&unknown, ForgeMutationState::Acknowledged, Some(&evidence), None, 107)?;
    println!("FORGE_APPROVALS_CORE_OK durable exact decision; native live fence; atomic one-shot claim; unknown never replays; typed receipt");
    Ok(())
}
fn main() -> Result<()> { qualify() }
