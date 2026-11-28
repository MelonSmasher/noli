//! Native decomposition preparation and reconciliation. No HTTP mutation is sent here.
//! The common approved producer supplies the final-send callback for every step.
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, issue_writes, mutations, origins::{resolve_repository, RepositorySelector}, resources::resource_handle, transport::ForgeRequester};

type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn conflict(message: &str) -> ForgeError { ForgeError::Conflict(message.into()) }

/// Read before presenting the single batch approval. Unsupported hierarchy is an
/// explicit refusal, not a successful batch of unlinked standalone issues.
pub async fn inspect(client: &(impl ForgeRequester + ?Sized), parent: &ForgeMutationIdentity,
    cancel: &CancellationToken) -> Result<()> {
    let ForgeMutationPayload::Decompose { batch } = &parent.payload else { return Err(conflict("Not a decomposition payload.")); };
    batch.validate().map_err(|message| ForgeError::Input(message.into()))?;
    let current = issue_writes::observe(client, &parent.context, &parent.target, cancel).await?;
    if !matches!(&parent.precondition, ForgeMutationPrecondition::UpdatedAt { value } if crate::changes::same_timestamp(value, &current.updated_at)) {
        return Err(conflict("The parent issue changed before batch approval."));
    }
    let data = crate::forge_issues::read(client, &parent.context,
        &ForgeIssueRead::Relations { handle: parent.target.clone(), kind: ForgeIssueRelationKind::Children, page: 1 }, cancel).await?;
    let ForgeIssueData::Relations(relations) = data else { return Err(conflict("No native hierarchy observation was returned.")); };
    if !matches!(relations.support, ForgeFeatureSupport::Supported) || !matches!(relations.permission, ForgeAccountPermission::Allowed) {
        return Err(ForgeError::Unsupported("This deployment/account has not confirmed native sub-issue support.".into()));
    }
    Ok(())
}

/// `slot` and `created` come from the durable step journal, never model arguments.
/// Persist this exact identity through the common batch authority before calling
/// `mutations::prepare`, so a pre-send provider rejection has a durable step outcome.
pub async fn prepare_step_identity(client: &(impl ForgeRequester + ?Sized), parent: &ForgeMutationRecord,
    slot: &ForgeDecompositionStepRecord, created: Option<&ForgeMutationRecord>, cancel: &CancellationToken) -> Result<ForgeMutationIdentity> {
    let ForgeMutationPayload::Decompose { batch } = &parent.identity.payload else { return Err(conflict("Not a decomposition payload.")); };
    batch.validate().map_err(|message| ForgeError::Input(message.into()))?;
    let item = batch.items.get(slot.ordinal).filter(|item| item.item_id == slot.item_id)
        .ok_or_else(|| conflict("The step is not in the approved ordered batch."))?;
    if slot.operation.as_ref().is_some_and(|operation| operation.state != ForgeMutationState::Prepared) {
        return Err(conflict("A sent or unknown step must reconcile; it cannot be prepared for another send."));
    }
    let context = &parent.identity.context;
    let (target, precondition, mutation) = match slot.step {
        ForgeDecompositionStep::Create => {
            let resolved = resolve_repository(client, RepositorySelector::Stable(context.repository.id.clone()), cancel).await?;
            if resolved.repository.repository != context.repository { return Err(conflict("The approved repository changed.")); }
            let resource = match &context.repository.id {
                StableRepositoryId::Github { repository_id, node_id } => ForgeResourceId::Github { id: repository_id.clone(), node_id: Some(node_id.clone()), number: None },
                StableRepositoryId::Gitlab { project_id } => ForgeResourceId::Gitlab { id: project_id.clone(), number: None },
            };
            let target = resource_handle(client.origin(), &context.account, &context.repository.id,
                ForgeResourceKind::Repository, resource, resolved.repository.web_url)?;
            (target, ForgeMutationPrecondition::Create, ForgeIssueMutation::Create { title: item.title.clone(), body: item.body.clone() })
        },
        ForgeDecompositionStep::Link => {
            let created = created.filter(|record| record.state == ForgeMutationState::Acknowledged)
                .ok_or_else(|| conflict("Linkage requires an acknowledged child creation."))?;
            let Some(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::Text { result, .. } }) = &created.evidence else {
                return Err(conflict("The child creation has no retained native result handle."));
            };
            if created.identity.command_id != format!("decomposition:{}:{}:create", parent.identity.operation_id, slot.ordinal)
                || result.kind != ForgeResourceKind::Issue || result.same_resource(&parent.identity.target) {
                return Err(conflict("The creation receipt does not belong to this approved child."));
            }
            result.validate_for(&parent.identity.context).map_err(|message| ForgeError::Input(message.into()))?;
            let current = issue_writes::observe(client, context, &parent.identity.target, cancel).await?;
            (parent.identity.target.clone(), ForgeMutationPrecondition::UpdatedAt { value: current.updated_at },
                ForgeIssueMutation::AddSubIssue { child: result.clone() })
        },
    };
    let payload = ForgeMutationPayload::Issue { mutation };
    let identity = ForgeMutationIdentity {
        operation_id: slot.operation_id.clone(),
        command_id: format!("decomposition:{}:{}:{}", parent.identity.operation_id, slot.ordinal, slot.step.as_str()),
        subject: parent.identity.subject.clone(), owner: parent.identity.owner.clone(),
        actor: parent.identity.actor.clone(), context: context.clone(), target, precondition,
        payload_digest: mutations::payload_digest(&payload)?, payload,
    };
    // A previously prepared step is immutable, even after a parent timestamp changes.
    if let Some(prior) = &slot.operation {
        if prior.identity != identity { return Err(conflict("A prepared step changed; obtain a new batch approval rather than rebasing it silently.")); }
    }
    Ok(identity)
}
