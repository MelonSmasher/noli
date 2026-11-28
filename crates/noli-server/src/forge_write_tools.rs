//! Feature status projection over the common authenticated native write producer.
use std::sync::Arc;
use noli_ui_api::*;
use noli_forge::{decomposition, mutations, ForgeError};
use tokio_util::sync::CancellationToken;
use super::{forge_approvals::ForgeApprovalAuthority, Failure, Result, Runtime};

fn result_handle(operation: &ForgeMutationRecord) -> Option<ForgeResourceHandle> {
    if operation.state != ForgeMutationState::Acknowledged { return None; }
    match operation.evidence.as_ref()? {
        ForgeMutationEvidence::Text { result, .. } => result.clone(),
        ForgeMutationEvidence::Issue { evidence } => match evidence {
            ForgeIssueWriteEvidence::Text { result, .. } => Some(result.clone()),
            ForgeIssueWriteEvidence::CommentEdit { comment, .. } => Some(comment.clone()),
            ForgeIssueWriteEvidence::SubIssue { child } => Some(child.clone()),
            ForgeIssueWriteEvidence::Lifecycle { evidence: ForgeIssueLifecycleEvidence::Transferred { result } } => Some(result.clone()),
            ForgeIssueWriteEvidence::Gitlab {evidence:ForgeGitlabIssueEvidence::Created {result,..}} => Some(result.clone()),
            _ => Some(operation.identity.target.clone()),
        },
        ForgeMutationEvidence::WorkItem { evidence: ForgeWorkItemEvidence::Present {item,..} } => Some(item.handle.clone()),
        ForgeMutationEvidence::Review { .. } | ForgeMutationEvidence::ExactMerge { .. }
            | ForgeMutationEvidence::Board { .. } => Some(operation.identity.target.clone()),
        ForgeMutationEvidence::Ci { evidence } => Some(match evidence {
            ForgeCiActionEvidence::SchedulePlayAccepted { .. } => return None,
            ForgeCiActionEvidence::Cancelled { run, job, .. } | ForgeCiActionEvidence::ForceCancelled { run, job, .. } => job.as_ref().unwrap_or(run),
            ForgeCiActionEvidence::Retried { run, new_job, .. } => new_job.as_ref().unwrap_or(run),
            ForgeCiActionEvidence::Triggered { run, .. } | ForgeCiActionEvidence::EnvironmentApproved { run, .. } | ForgeCiActionEvidence::Deleted { run, .. } => run,
            ForgeCiActionEvidence::Played { job, .. } => job,
            ForgeCiActionEvidence::WorkflowEnabled { .. } => &operation.identity.target,
            ForgeCiActionEvidence::CacheDeleted { cache } => &cache.repository,
        }.clone()),
        ForgeMutationEvidence::ReleaseOperation(evidence) => evidence.result.clone(),
        ForgeMutationEvidence::RepositoryAdmin { evidence } => evidence.result.clone(),
        ForgeMutationEvidence::Labels { .. }
        | ForgeMutationEvidence::Assignees { .. }
        | ForgeMutationEvidence::Fields { .. } => Some(operation.identity.target.clone()),
        // A provider ID is not enough to invent a canonical result URL.
        _ => None,
    }
}

fn step_status(slot: &ForgeDecompositionStepRecord) -> ForgeWriteStepStatus {
    ForgeWriteStepStatus {
        operation_id: slot.operation_id.clone(),
        status: slot.operation.as_ref().map_or(ForgeWriteStatus::Pending, |operation| operation.state.into()),
        journal_state: slot.operation.as_ref().map(|operation| operation.state),
        result: slot.operation.as_ref().and_then(result_handle),
        detail: slot.operation.as_ref().and_then(|operation| operation.detail.clone()),
    }
}

fn project(view: ForgeApprovalView, steps: Vec<ForgeDecompositionStepRecord>, now_ms: i64) -> Result<ForgeWriteStatusResponse> {
    let operation = view.operation;
    let mut status = ForgeWriteStatus::from(operation.state);
    let denied = matches!(view.approval.state, ForgeApprovalState::Denied | ForgeApprovalState::Cancelled | ForgeApprovalState::Revoked);
    let mut detail = operation.detail.clone();
    if operation.state == ForgeMutationState::Acknowledged && matches!(operation.evidence, Some(ForgeMutationEvidence::Ci { evidence: ForgeCiActionEvidence::SchedulePlayAccepted { .. } })) {
        detail = Some("GitLab accepted the schedule play request. Pipeline creation is asynchronous; no created pipeline identity was returned. Read schedule-associated pipelines and watch an exact observed run without assuming this request caused it.".into());
    }
    if denied && operation.state == ForgeMutationState::Prepared {
        status = ForgeWriteStatus::Conflict;
        detail = Some("The approval was denied, cancelled or revoked. This operation cannot dispatch.".into());
    }
    let mut results = result_handle(&operation).into_iter().collect::<Vec<_>>();
    let mut items = Vec::with_capacity(steps.len() / 2);
    if let ForgeMutationPayload::Decompose { batch } = &operation.identity.payload {
        if steps.len() != batch.items.len() * 2 { return Err(Failure::conflict("forge_batch_history", "The durable batch step history is incomplete.")); }
        for (ordinal, pair) in steps.chunks_exact(2).enumerate() {
            let [create, link] = pair else { return Err(Failure::conflict("forge_batch_history", "The durable batch step pair is incomplete.")); };
            if create.ordinal != ordinal || link.ordinal != ordinal || create.step != ForgeDecompositionStep::Create
                || link.step != ForgeDecompositionStep::Link || create.item_id != batch.items[ordinal].item_id || link.item_id != create.item_id {
                return Err(Failure::conflict("forge_batch_history", "The durable batch item identity changed."));
            }
            let mut create = step_status(create);
            let mut link = step_status(link);
            if denied || operation.state.terminal() || now_ms >= view.approval.binding.expires_ms {
                for step in [&mut create, &mut link] {
                    if step.status == ForgeWriteStatus::Pending {
                        step.status = ForgeWriteStatus::Conflict;
                        step.detail = Some("This step was not sent before its batch stopped or approval expired.".into());
                    }
                }
            }
            if link.journal_state.is_none() && matches!(create.journal_state, Some(ForgeMutationState::Failed | ForgeMutationState::Conflict)) {
                link.status = ForgeWriteStatus::Conflict;
                link.detail = Some("Parent linkage was not attempted because child creation failed.".into());
            }
            if let Some(result) = &create.result { results.push(result.clone()); }
            items.push(ForgeWriteItemStatus { item_id: batch.items[ordinal].item_id.clone(), create, link });
        }
        // A partial failure must not disappear behind the parent admission state.
        if items.iter().any(|item| item.create.status == ForgeWriteStatus::Unknown || item.link.status == ForgeWriteStatus::Unknown) {
            status = ForgeWriteStatus::Unknown;
        } else if items.iter().any(|item| item.create.status == ForgeWriteStatus::Conflict || item.link.status == ForgeWriteStatus::Conflict) {
            status = ForgeWriteStatus::Conflict;
        }
    } else if !steps.is_empty() {
        return Err(Failure::conflict("forge_batch_history", "A non-batch operation has unexpected child steps."));
    }
    let files=match operation.evidence.as_ref() {
        Some(ForgeMutationEvidence::Distribution {evidence}) if operation.state==ForgeMutationState::Acknowledged=>evidence.file.clone().into_iter().collect(),
        _=>Vec::new(),
    };
    let attachment = if operation.state == ForgeMutationState::Acknowledged {
        match &operation.evidence {Some(ForgeMutationEvidence::Issue {evidence:ForgeIssueWriteEvidence::AttachmentUploaded {attachment,..}}) => Some(attachment.clone()),_=>None}
    } else {None};
    Ok(ForgeWriteStatusResponse {
        operation_id: operation.identity.operation_id, status, journal_state: operation.state,
        approval_state: view.approval.state, revision: operation.revision, updated_ms: operation.updated_ms,
        target: operation.identity.target, results, detail, items, attachment, files,
    })
}

impl Runtime {
    pub(crate) fn project_forge_write_status(&self, operation_id: &str) -> Result<ForgeWriteStatusResponse> {
        let (view, steps) = self.core().forge_write_status_snapshot(operation_id)?;
        project(view, steps, crate::rpc::now_ms())
    }
    /// One approved batch, with a durable exact claim before each individual send.
    /// A failed item does not erase successful siblings or cause an uncertain replay.
    pub(crate) async fn dispatch_forge_decomposition(self: &Arc<Self>, authority: &ForgeApprovalAuthority,
        parent: &ForgeMutationRecord, cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        authority.permits_dispatch()?;
        self.check_forge_approval_authority(authority).await?;
        let client = self.approval_mutation_client(authority, None, cancel).await?;
        self.ensure_mutation_identity(&client, parent, cancel).await?;
        let mut slots = self.core().forge_decomposition_steps(&parent.identity.operation_id)?;
        let ForgeMutationPayload::Decompose { batch } = &parent.identity.payload else {
            return Err(Failure::input("forge_batch_required", "The operation is not a decomposition."));
        };
        if slots.len() != batch.items.len() * 2 {
            return Err(Failure::conflict("forge_batch_history", "The approved batch step history is incomplete."));
        }
        for pair in slots.chunks_mut(2) {
            let create_id = pair[0].operation_id.clone();
            for slot in pair {
                self.check_forge_approval_authority(authority).await?;
                self.ensure_mutation_identity(&client, parent, cancel).await?;
                slot.operation = self.core().forge_mutation(&slot.operation_id)?;
                let created = if slot.step == ForgeDecompositionStep::Link {
                    let created = self.core().forge_mutation(&create_id)?;
                    if created.as_ref().is_none_or(|record| record.state != ForgeMutationState::Acknowledged) { continue; }
                    created
                } else { None };
                let child = if let Some(record) = slot.operation.take() {
                    if matches!(record.state, ForgeMutationState::Dispatched | ForgeMutationState::Unknown) {
                        self.reconcile_owned_forge_mutation(authority, &client, record, cancel).await?;
                        continue;
                    }
                    if record.state.terminal() { continue; }
                    record
                } else {
                    let identity = decomposition::prepare_step_identity(&client, parent, slot, created.as_ref(), cancel).await.map_err(Failure::forge)?;
                    self.check_forge_approval_authority(authority).await?;
                    self.ensure_mutation_identity(&client, parent, cancel).await?;
                    self.prepare_forge_decomposition_step(authority, parent, slot.ordinal, slot.step, &identity)?
                };
                // Another caller may have finished the exact idempotent preparation.
                if child.state != ForgeMutationState::Prepared { continue; }
                let prepared = mutations::prepare(&client, &child.identity, cancel).await;
                let request = match prepared {
                    Ok(prepared) => prepared.into_request(),
                    Err(error) => {
                        self.check_forge_approval_authority(authority).await?;
                        self.ensure_mutation_identity(&client, &child, cancel).await?;
                        let state = if matches!(error, ForgeError::Conflict(_)) { ForgeMutationState::Conflict } else { ForgeMutationState::Failed };
                        let detail = error.to_string();
                        let detail = &detail[..detail.floor_char_boundary(detail.len().min(4096))];
                        self.transition_owned_forge_mutation(authority, &child, state, None, Some(detail))?;
                        continue;
                    },
                };
                let fingerprint = request.write_fingerprint().map_err(Failure::forge)?;
                let mut dispatched = None;
                let result = client.client.request_with_before_send(request, cancel, || async {
                    let current_parent = self.core().forge_mutation(&parent.identity.operation_id)
                        .map_err(|_| ForgeError::Conflict("The batch journal could not be read.".into()))?
                        .ok_or_else(|| ForgeError::Conflict("The approved batch disappeared.".into()))?;
                    if current_parent.state == ForgeMutationState::Prepared {
                        decomposition::inspect(&client, &parent.identity, cancel).await?;
                    }
                    let current = mutations::prepare(&client, &child.identity, cancel).await?.into_request();
                    if current.write_fingerprint()? != fingerprint {
                        return Err(ForgeError::Conflict("The exact child request changed after transport admission.".into()));
                    }
                    self.ensure_mutation_identity(&client, &child, cancel).await
                        .map_err(|_| ForgeError::Conflict("The batch actor or repository changed.".into()))?;
                    self.check_forge_approval_authority(authority).await
                        .map_err(|_| ForgeError::PermissionDenied("The authentic batch owner ended.".into()))?;
                    dispatched = Some(self.claim_forge_decomposition_step(authority, parent, slot.ordinal, slot.step, &child)
                        .map_err(|_| ForgeError::PermissionDenied("The exact batch approval or child claim is no longer valid.".into()))?);
                    Ok(())
                }).await;
                if let Some(dispatched) = dispatched {
                    if let Err(error) = result {
                        let detail = format!("Uncertain child outcome; reconcile without replay. {error}");
                        let detail = &detail[..detail.floor_char_boundary(detail.len().min(4096))];
                        self.transition_owned_forge_mutation(authority, &dispatched, ForgeMutationState::Unknown, None, Some(detail))?;
                    } else {
                        self.reconcile_owned_forge_mutation(authority, &client, dispatched, cancel).await?;
                    }
                } else {
                    // No claim means no mutation escaped this producer. Retain a per-item
                    // failure only while the same owner/account are still authorized.
                    self.check_forge_approval_authority(authority).await?;
                    self.ensure_mutation_identity(&client, &child, cancel).await?;
                    let error = result.err().unwrap_or_else(|| ForgeError::Failed("The transport did not claim the child request.".into()));
                    let state = if matches!(error, ForgeError::Conflict(_)) { ForgeMutationState::Conflict } else { ForgeMutationState::Failed };
                    let detail = error.to_string();
                    let detail = &detail[..detail.floor_char_boundary(detail.len().min(4096))];
                    self.transition_owned_forge_mutation(authority, &child, state, None, Some(detail))?;
                }
            }
        }
        self.check_forge_approval_authority(authority).await?;
        self.ensure_mutation_identity(&client, parent, cancel).await?;
        self.settle_forge_decomposition(authority, parent)
    }

    /// Native inspection and live dispatch retain the original owner through evidence adoption.
    pub(super) async fn reconcile_owned_decomposition_children(&self, authority: &ForgeApprovalAuthority,
        client: &super::forge_mutations::ScopedClient<'_>, parent: &ForgeMutationRecord,
        cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        self.check_forge_approval_authority(authority).await?;
        self.ensure_mutation_identity(client, parent, cancel).await?;
        for slot in self.core().forge_decomposition_steps(&parent.identity.operation_id)? {
            if let Some(child) = slot.operation {
                if matches!(child.state, ForgeMutationState::Dispatched | ForgeMutationState::Unknown) {
                    self.reconcile_single_mutation_with(Some(authority), client, child, cancel).await?;
                }
            }
        }
        self.check_forge_approval_authority(authority).await?;
        self.ensure_mutation_identity(client, parent, cancel).await?;
        self.core().forge_mutation(&parent.identity.operation_id)?
            .ok_or_else(|| Failure::input("forge_batch_missing", "The batch disappeared during reconciliation."))
    }

    /// Recovery is GET-only. It never prepares a new child or resumes unsent steps.
    pub(super) async fn reconcile_decomposition_children(&self, client: &super::forge_mutations::ScopedClient<'_>,
        parent: &ForgeMutationRecord, cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        self.ensure_mutation_identity(client, parent, cancel).await?;
        for slot in self.core().forge_decomposition_steps(&parent.identity.operation_id)? {
            if let Some(child) = slot.operation {
                if matches!(child.state, ForgeMutationState::Dispatched | ForgeMutationState::Unknown) {
                    self.reconcile_single_mutation_with(None, client, child, cancel).await?;
                }
            }
        }
        self.ensure_mutation_identity(client, parent, cancel).await?;
        self.core().forge_mutation(&parent.identity.operation_id)?
            .ok_or_else(|| Failure::input("forge_batch_missing", "The batch disappeared during reconciliation."))
    }

    pub(crate) async fn reconcile_forge_decomposition(self: &Arc<Self>, authority: &ForgeApprovalAuthority,
        parent: ForgeMutationRecord, cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        self.check_forge_approval_authority(authority).await?;
        let client = self.approval_mutation_client(authority, None, cancel).await?;
        let parent = self.reconcile_owned_decomposition_children(authority, &client, &parent, cancel).await?;
        self.check_forge_approval_authority(authority).await?;
        self.settle_forge_decomposition(authority, &parent)
    }

    /// Caller identity is captured by the same main-only producer as proposal admission.
    /// Inspect is read-only. Reconciliation belongs to the native journal, never replay.
    pub(crate) async fn native_forge_write_status(self: &Arc<Self>, authority: &ForgeApprovalAuthority,
        request: ForgeWriteStatusRequest) -> Result<ForgeWriteStatusResponse> {
        request.validate().map_err(|message| Failure::input("forge_operation_id", message))?;
        let route = self.core().forge_proxy_route(authority.owner().subject.thread_id()
            .ok_or_else(|| Failure::input("forge_proxy_subject", "Native status requires the captured thread."))?)?;
        if let Some(response) = self.invoke_native_forge_proxy(authority,
            ForgeProxyAction::WriteStatus { operation_id: request.operation_id.clone() }, authority.cancellation()).await? {
            let ForgeProxyResponse::WriteStatus(status) = response else {
                return Err(Failure::conflict("forge_proxy_status", "The owner returned a different response to status inspection."));
            };
            if status.operation_id != request.operation_id { return Err(Failure::conflict("forge_proxy_status", "The owner returned a different operation.")); }
            let response = self.invoke_native_forge_proxy(authority,
                ForgeProxyAction::Approval { operation_id: request.operation_id.clone() }, authority.cancellation()).await?
                .ok_or_else(|| Failure::conflict("forge_proxy_route", "The remote route changed while reading status."))?;
            let ForgeProxyResponse::Approval(view) = response else {
                return Err(Failure::conflict("forge_proxy_status", "The owner returned a different approval response."));
            };
            self.project_remote_forge_approval(authority, &route, view).await?;
            return Ok(status);
        }
        let mut view = self.inspect_native_forge_write(authority, &request.operation_id).await?;
        if matches!(view.operation.identity.payload, ForgeMutationPayload::Decompose { .. }) {
            self.settle_forge_decomposition(authority, &view.operation)?;
            view = self.core().forge_approval_view(&request.operation_id)?;
        }
        let steps = self.core().forge_decomposition_steps(&request.operation_id)?;
        let current = self.inspect_native_forge_write(authority, &request.operation_id).await?;
        if current != view { return Err(Failure::conflict("forge_status_changed", "The operation changed while reading status. Read the same operation ID again; do not propose another write.")); }
        project(current, steps, crate::rpc::now_ms())
    }
}

#[cfg(test)]
#[path = "forge_write_tools_tests.rs"]
mod tests;
