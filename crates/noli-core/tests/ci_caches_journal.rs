//! Exact cache selections use the existing destructive approval owner.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "../examples/forge_approvals_smoke.rs"]
mod smoke;
use noli_core::{Core, OperationId};
use noli_ui_api::*;
use sha2::{Digest, Sha256};

fn setup(core: &Core) -> (smoke::Scenario, ForgeCiCache, ForgeMutationIdentity) {
    let scenario = smoke::setup(core, false).unwrap();
    let origin = ForgeOrigin { id:ForgeOriginId("https://cache-approval.example.test".into()), provider:ForgeKind::Github,
        web_base:"https://cache-approval.example.test".into(), rest_base:"https://cache-approval.example.test/api/v3".into(), graphql_base:None, artifact_registry_base:None, ca_policy:None, revision:1 };
    core.put_forge_origin(&origin).unwrap();
    let account = NativeForgeAccount { id:ForgeAccountId(OperationId::generate().to_string()), origin:origin.id.clone(), user_id:"19".into(), login:"actor".into(),
        method:ForgeAuthMethod::ScopedToken, scopes:vec![], installations:vec![], verified_ms:1, scope:ForgeCredentialScope::ThisMachine,
        state:ForgeAccountState::Ready, source_machine:None, authorization_generation:1, installation_access:vec![], app_install_url:None };
    assert!(core.compare_exchange_forge_account(None, &account).unwrap());
    let repository = ForgeRepositoryRef { origin:origin.id.clone(), id:StableRepositoryId::Github { repository_id:"172".into(), node_id:"repo-node".into() } };
    let binding = core.bind_forge_actor(&repository, &account.id).unwrap();
    let mut identity = smoke::next(&scenario);
    identity.actor.origin = origin.id.clone(); identity.actor.account = account.id.clone(); identity.actor.binding_generation = Some(binding.generation);
    identity.context = ForgeCacheContext { repository:repository.clone(), account:account.id.clone(), authorization_generation:1,
        binding_generation:Some(binding.generation), origin_revision:1, ca_policy:None };
    identity.target = ForgeResourceHandle { origin:origin.id, account:account.id, repository:repository.id, kind:ForgeResourceKind::Repository,
        resource:ForgeResourceId::Github { id:"172".into(), node_id:Some("repo-node".into()), number:None }, web_url:"https://cache-approval.example.test/group/repo".into() };
    let cache = ForgeCiCache { repository:identity.target.clone(), id:"91".into(), key:"build".into(), git_ref:"refs/heads/main".into(),
        version:"v1".into(), created_at:"2026-01-01T00:00:00Z".into(), size_in_bytes:1024 };
    identity.payload = ForgeMutationPayload::Ci { action:ForgeCiAction::DeleteCache { cache:cache.clone() } };
    identity.payload_digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&identity.payload).unwrap()));
    identity.precondition = ForgeMutationPrecondition::Ci;
    (scenario, cache, identity)
}

#[test]
fn cache_delete_requires_bound_destructive_confirmation_and_exact_receipt() {
    let core = Core::open_in_memory().unwrap();
    let (scenario, cache, identity) = setup(&core);
    let view = core.forge_approval_prepare(&identity, &scenario.owner, 1000, ||100, ||true).unwrap();
    assert_eq!(view.approval.binding.tier, ForgeApprovalTier::Destructive);
    assert!(core.forge_approval_claim(&view.operation, &scenario.owner, &ForgeDispatchAuthorization::Approval, ||101, ||true).is_err());
    assert!(core.forge_approval_decide(&scenario.user, &smoke::answer(&view, true), ||101, ||true).is_err());
    let mut answer = smoke::answer(&view, true);
    answer.decision = ForgeApprovalDecision::Approve { destructive_confirmation:Some(ForgeDestructiveConfirmation {
        operation_id:identity.operation_id.clone(), digest:view.approval.binding.digest.clone() }) };
    core.forge_approval_decide(&scenario.user, &answer, ||102, ||true).unwrap();
    let sent = core.forge_approval_claim(&view.operation, &scenario.owner, &ForgeDispatchAuthorization::Approval, ||103, ||true).unwrap();
    let unknown = core.forge_mutation_transition(&sent, ForgeMutationState::Unknown, None, Some("Lost native receipt"), 104).unwrap();
    assert!(core.forge_approval_claim(&unknown, &scenario.owner, &ForgeDispatchAuthorization::Approval, ||105, ||true).is_err());
    let mut wrong = cache.clone(); wrong.id = "92".into();
    assert!(core.forge_mutation_transition(&unknown, ForgeMutationState::Acknowledged,
        Some(&ForgeMutationEvidence::Ci { evidence:ForgeCiActionEvidence::CacheDeleted { cache:wrong } }), None, 106).is_err());
    let acknowledged = core.forge_mutation_transition(&unknown, ForgeMutationState::Acknowledged,
        Some(&ForgeMutationEvidence::Ci { evidence:ForgeCiActionEvidence::CacheDeleted { cache } }), None, 106).unwrap();
    assert_eq!(acknowledged.state, ForgeMutationState::Acknowledged);
}

#[test]
fn denied_cache_delete_never_claims_send() {
    let core = Core::open_in_memory().unwrap();
    let (scenario, _, identity) = setup(&core);
    let view = core.forge_approval_prepare(&identity, &scenario.owner, 1000, ||100, ||true).unwrap();
    core.forge_approval_decide(&scenario.user, &smoke::answer(&view, false), ||101, ||true).unwrap();
    assert!(core.forge_approval_claim(&view.operation, &scenario.owner, &ForgeDispatchAuthorization::Approval, ||102, ||true).is_err());
    assert_eq!(core.forge_mutation(&identity.operation_id).unwrap().unwrap().state, ForgeMutationState::Prepared);
}
