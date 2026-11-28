//! Durable native mutation coordination. Local Git and model approval remain separate.
use std::sync::Arc;
use noli_core::{CommandId, OperationId};
use noli_forge::{ForgeError, mutations::{self, Reconciliation}, transport::{ApiRequest, ApiResponse, ForgeRequester}};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::{forge_accounts::AuthorizedForgeClient, runtime::{Failure, Result, Runtime}};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Authority { project: Option<String>, path: Option<String>, branch: Option<String>, selection: Option<ForgeReviewSelection>, pub(super) repository: ForgeRepositoryRef }
pub(super) struct ScopedClient<'a> { runtime: &'a Runtime, thread: Option<&'a str>, proxy: Option<Arc<super::forge_proxy::ForgeProxyLease>>, pub(super) authority: Authority, pub(super) client: AuthorizedForgeClient }
impl ScopedClient<'_> {
    pub(super) async fn ensure_current(&self, cancel: &CancellationToken) -> Result<()> {
        if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Forge operation cancelled.".into()))); }
        if let Some(lease) = &self.proxy { lease.ensure_current()?; }
        self.client.ensure_current().await.map_err(Failure::forge)?;
        if let Some(thread) = self.thread {
            if let Some(selection) = &self.authority.selection {
                self.runtime.ensure_review_selection(thread, selection, cancel).await?;
            } else if self.runtime.mutation_authority(thread, cancel).await? != self.authority {
                return Err(Failure::conflict("forge_context_changed", "The owning thread's native target changed."));
            }
        }
        self.client.ensure_current().await.map_err(Failure::forge)?;
        if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Forge operation cancelled.".into()))); }
        Ok(())
    }
    async fn current_request(&self, request: ApiRequest, cancel: &CancellationToken) -> std::result::Result<ApiResponse, ForgeError> {
        self.ensure_current(cancel).await.map_err(|error| context_error(error, "The caller or owning thread is no longer current.", false))?;
        let mutation = request.is_mutation();
        let response = self.client.request(request, cancel).await?;
        self.ensure_current(cancel).await.map_err(|error| {
            let message = if mutation { "The write returned after its caller or thread context changed." }
                else { "The read returned after its caller or thread context changed." };
            context_error(error, message, mutation)
        })?;
        Ok(response)
    }
}

/// Retain the authority failure, not just the request's read/write outcome.
/// Both returned diagnostics and repeated warnings are bounded.
fn context_error(error: Failure, message: &'static str, mutation: bool) -> ForgeError {
    let mut cause = error.to_string();
    cause.truncate(cause.floor_char_boundary(2048));
    let detail = format!("{message} Cause: {cause}");
    crate::native_control::warn_limited("forge.context_changed", &detail, "native forge authority check failed");
    if mutation { ForgeError::UnknownOutcome(detail) } else { ForgeError::Conflict(detail) }
}
impl ForgeRequester for ScopedClient<'_> {
    fn origin(&self) -> &ForgeOrigin { self.client.origin() }
    fn native_account_evidence(&self, context: &noli_ui_api::ForgeCacheContext) -> std::result::Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>, ForgeError> {
        self.client.native_account_evidence(context)
    }
    /// Pinned: provider reads generic over this client hold a pointer per request
    /// instead of copies of the transport and Git authority state in their frames.
    fn request(&self, request: ApiRequest, cancel: &CancellationToken) -> impl Future<Output = std::result::Result<ApiResponse, ForgeError>> + Send {
        Box::pin(self.current_request(request, cancel))
    }
}
fn now() -> i64 { crate::rpc::now_ms() }
impl Runtime {
    async fn mutation_authority(&self, thread: &str, cancel: &CancellationToken) -> Result<Authority> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Failure::forge(ForgeError::Cancelled("Forge authority observation cancelled.".into()))),
            result = async {
                let before = self.summary(thread)?;
                let branch = crate::workspace::current_branch(&self.host, &before.workspace.path).await?;
                let name = branch.as_deref().ok_or_else(|| Failure::conflict("forge_context_changed", "The owning thread needs an attached branch."))?;
                let context = self.discover_current_forge_context(before.project_id.as_deref(), &before.workspace.path, name).await?;
                let after = self.summary(thread)?;
                if before.project_id != after.project_id || before.workspace.path != after.workspace.path {
                    return Err(Failure::conflict("forge_context_changed", "The owning thread changed during authorization."));
                }
                let repository = context.target.repository_ref()
                    .ok_or_else(|| Failure::forge(ForgeError::Auth("Connect this thread's native target and select its acting account.".into())))?;
                Ok(Authority { project: after.project_id, path: Some(after.workspace.path), branch, selection: None, repository })
            } => result,
        }
    }
    pub(super) async fn mutation_client<'a>(&'a self, thread: &'a str, cancel: &CancellationToken) -> Result<ScopedClient<'a>> {
        let authority = self.mutation_authority(thread, cancel).await?;
        let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let scoped = ScopedClient { runtime:self, thread: Some(thread), proxy: None, authority, client };
        scoped.ensure_current(cancel).await?;
        Ok(scoped)
    }
    pub(super) async fn mutation_subject_client<'a>(&'a self, subject: &'a ForgeApprovalSubject,
        selection: Option<&ForgeReviewSelection>, cancel: &CancellationToken) -> Result<ScopedClient<'a>> {
        let (thread, authority) = match subject {
            ForgeApprovalSubject::Thread { thread_id } => {
                let Some(selection) = selection else { return self.mutation_client(thread_id, cancel).await; };
                self.ensure_review_selection(thread_id, selection, cancel).await?;
                let repository = selection.target.repository_ref().ok_or_else(|| Failure::input("forge_target_missing", "The selected target has no native identity."))?;
                (Some(thread_id.as_str()), Authority { project: selection.project_id.clone(), path: Some(selection.workspace_path.clone()), branch: Some(selection.branch.clone()), selection: Some(selection.clone()), repository })
            },
            ForgeApprovalSubject::RepositoryHuman { repository } => {
                if selection.is_some() { return Err(Failure::input("forge_thread_required", "A local review selection requires its actual thread.")); }
                (None, Authority { project: None, path: None, branch: None, selection: None, repository: repository.clone() })
            },
            ForgeApprovalSubject::Remote { .. } => return Err(Failure::other(ErrorClass::Auth, "forge_proxy_lease_required", "Reconnect the original source owner through its live proxy grant.")),
        };
        let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let scoped = ScopedClient { runtime: self, thread, proxy: None, authority, client };
        scoped.ensure_current(cancel).await?;
        Ok(scoped)
    }

    pub(super) async fn mutation_proxy_client(&self, lease: Arc<super::forge_proxy::ForgeProxyLease>,
        client: AuthorizedForgeClient, cancel: &CancellationToken) -> Result<ScopedClient<'_>> {
        lease.ensure_current()?;
        let authority = Authority { project: None, path: None, branch: None, selection: None, repository: lease.repository.clone() };
        let scoped = ScopedClient { runtime: self, thread: None, proxy: Some(lease), authority, client };
        scoped.ensure_current(cancel).await?;
        Ok(scoped)
    }

    pub(crate) async fn ensure_review_selection(&self, thread: &str, selection: &ForgeReviewSelection, cancel: &CancellationToken) -> Result<()> {
        if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Review selection cancelled.".into()))); }
        let before = self.summary(thread)?;
        if before.project_id != selection.project_id || before.workspace.path != selection.workspace_path
            || crate::workspace::current_branch(&self.host, &before.workspace.path).await?.as_deref() != Some(selection.branch.as_str()) {
            return Err(Failure::conflict("forge_context_changed", "The selected review workspace or branch changed."));
        }
        let observed = self.discover_forge_context(before.project_id.as_deref(), &before.workspace.path, &selection.branch,
            Some(&selection.target.remote), Some(&selection.head.remote)).await?;
        let same = |actual: &RepositoryIdentity, expected: &RepositoryIdentity| {
            actual.key == expected.key && actual.remote == expected.remote && actual.origin == expected.origin
                && actual.stable.as_ref().is_none_or(|stable| Some(stable) == expected.stable.as_ref())
        };
        let after = self.summary(thread)?;
        if !same(&observed.target, &selection.target) || !same(&observed.head, &selection.head)
            || observed.branch != selection.branch || observed.publish_remote != selection.publish_remote
            || after.project_id != before.project_id || after.workspace.path != before.workspace.path
            || crate::workspace::current_branch(&self.host, &after.workspace.path).await?.as_deref() != Some(selection.branch.as_str())
            || cancel.is_cancelled() {
            return Err(Failure::conflict("forge_context_changed", "The exact selected review remotes or branch changed."));
        }
        Ok(())
    }
    pub(super) async fn ensure_mutation_identity(&self, client: &ScopedClient<'_>, record: &ForgeMutationRecord, cancel: &CancellationToken) -> Result<()> {
        client.ensure_current(cancel).await?;
        let context = client.client.cache_context(&client.authority.repository).await.map_err(Failure::forge)?;
        if record.identity.subject.thread_id() != client.thread || record.identity.actor != client.client.acting_identity() || record.identity.context != context {
            return Err(Failure::conflict("forge_operation_authority", "This operation belongs to a different actor, authorization generation or repository context."));
        }
        Ok(())
    }
    /// Explicit authenticated user route only. Models need the separate payload-bound approval path.
    pub(crate) async fn forge_mutations_request(self: &Arc<Self>, thread: &str, caller: &crate::rpc::Caller,
        command_id: Option<&CommandId>, request: ForgeMutationsRequest, cancel: &CancellationToken) -> Result<ForgeMutationsResponse> {
        let scope = if matches!(&request,ForgeMutationsRequest::List {..}) {Scope::Read} else {Scope::Admin};
        if !caller.scopes.contains(&scope) || caller.session_id.is_empty() {
            return Err(Failure::forge(ForgeError::PermissionDenied("This session cannot manage native forge operations.".into())));
        }
        match request {
            ForgeMutationsRequest::List {target,cursor} => {
                self.summary(thread)?;
                if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Journal read cancelled.".into()))); }
                Ok(ForgeMutationsResponse::List(self.core().forge_mutations_for_thread(thread, target.as_ref(), cursor.as_ref())?))
            },
            ForgeMutationsRequest::Prepare {target,payload,precondition} => {
                let authority = self.user_forge_approval_authority(thread, caller, cancel).await?;
                let command_id = command_id.ok_or_else(|| Failure::input("forge_command_missing", "Preparing an operation requires its durable command ID."))?;
                let view = self.prepare_forge_approval(&authority, command_id, ForgeWriteProposal { target, payload, precondition }, now().saturating_add(60 * 60 * 1000)).await?;
                let record = view.operation;
                #[cfg(any(test, feature = "snapshot-profile"))]
                if let Some(capture) = self.forge_mutation_capture.lock().as_mut() {
                    if let ProfileAction::Caller(slot) = &mut capture.action {
                        if slot.is_none() { *slot = Some((caller.clone(), record.identity.operation_id.clone())); }
                    }
                }
                Ok(ForgeMutationsResponse::Operation(record))
            },
            ForgeMutationsRequest::Reconcile {operation_id} => {
                let client = self.mutation_client(thread,cancel).await?;
                let record=self.core().forge_mutation(&operation_id)?.ok_or_else(|| Failure::input("forge_operation_missing","Unknown forge operation."))?;
                self.ensure_mutation_identity(&client,&record,cancel).await?;
                if matches!(record.identity.payload, ForgeMutationPayload::Decompose { .. }) {
                    let authority = self.user_forge_approval_authority(thread, caller, cancel).await?;
                    return Ok(ForgeMutationsResponse::Operation(self.reconcile_forge_decomposition(&authority, record, cancel).await?));
                }
                Ok(ForgeMutationsResponse::Operation(self.reconcile_mutation_with(&client,record,cancel).await?))
            },
        }
    }
    pub(super) fn mutation_transition(&self, expected: &ForgeMutationRecord, next: ForgeMutationState,
        evidence: Option<&ForgeMutationEvidence>, detail: Option<&str>, at: i64) -> Result<ForgeMutationRecord> {
        let record = self.core().forge_mutation_transition(expected, next, evidence, detail, at)?;
        // Keyed by the current revision, so an unchanged re-observation replays an
        // already-applied command (no write) but restores attention lost to a crash
        // between the journal commit and this command.
        if matches!(next, ForgeMutationState::Unknown | ForgeMutationState::Conflict) {
            let Some(thread_id) = record.identity.subject.thread_id() else { return Ok(record); };
            let thread = noli_core::ThreadId::new(thread_id);
            // Attention does not change running/idle state or clear another operation's input.
            if self.core().thread(&thread).is_ok() {
                self.core().apply(Some(&thread), &CommandId::new(format!("forge-attention:{}:{}", record.identity.operation_id, record.revision)),
                    vec![noli_core::DecidedEvent::AttentionRaised {
                        reason: if next == ForgeMutationState::Unknown { noli_core::AttentionReason::OperationOutcomeUnknown } else { noli_core::AttentionReason::OperationAbandoned },
                        operation_id: Some(OperationId::new(&record.identity.operation_id)),
                        detail: record.detail.clone(),
                    }], vec![])?;
            }
        }
        Ok(record)
    }
    /// Only this route hands a claimed operation to the existing account transport.
    pub(crate) fn dispatch_forge_mutation<'a>(self: &'a Arc<Self>, authority: &'a super::forge_approvals::ForgeApprovalAuthority,
        approved: &'a ForgeMutationRecord, authorization: &'a ForgeDispatchAuthorization, cancel: &'a CancellationToken)
        -> std::pin::Pin<Box<impl std::future::Future<Output = Result<ForgeMutationRecord>> + Send + 'a>> {
        // Isolate the shared dispatch state from its approval/proxy caller; the
        // combined native poll frames otherwise exhaust the default worker stack.
        Box::pin(async move {
            let result = self.dispatch_forge_mutation_once(authority, approved, authorization, cancel).await;
            self.task_progress_operation_changed(&approved.identity.operation_id)?;
            result
        })
    }

    /// Finalizes only the exact preparing owner's definite no-send outcome. Cancellation
    /// ends send/evidence authority, not this cleanup: Prepared has no dispatch claim.
    /// The journal CAS cannot overwrite a concurrent sender's claim or terminal result.
    /// Always returns the original error, never retained data or a cleanup error.
    async fn fail_unsent_forge_mutation(&self, authority: &super::forge_approvals::ForgeApprovalAuthority,
        record: ForgeMutationRecord, error: Failure) -> Failure {
        if record.state != ForgeMutationState::Prepared || record.identity.owner != authority.owner().principal
            || record.identity.subject != authority.owner().subject { return error; }
        let state = if matches!(error, Failure::Other { class: ErrorClass::Conflict, .. }) { ForgeMutationState::Conflict } else { ForgeMutationState::Failed };
        let core = self.core().clone();
        let owner = authority.owner().clone();
        let operation_id = record.identity.operation_id.clone();
        let detail = error.to_string();
        let finalized = tokio::task::spawn_blocking(move || -> noli_core::Result<()> {
            let approval = core.forge_approval(&record.identity.operation_id)?;
            if !approval.is_some_and(|approval| approval.binding.owner == owner) {
                return Err(noli_core::CoreError::Conflict { code: "forge_approval_changed", message: "The exact preparing owner is required for no-send finalization.".into() });
            }
            core.forge_mutation_transition(&record, state, None, Some(&detail), now())?;
            Ok(())
        }).await;
        if !matches!(finalized, Ok(Ok(()))) {
            tracing::warn!(operation=%operation_id, "Unsent forge operation outcome could not be recorded");
        }
        error
    }

    async fn dispatch_forge_mutation_once(self: &Arc<Self>, authority: &super::forge_approvals::ForgeApprovalAuthority,
        approved: &ForgeMutationRecord, authorization: &ForgeDispatchAuthorization, cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        super::forge_write_producer::forge_write_phase(super::forge_write_producer::ForgeWritePhase::Preparing);
        if let Err(error) = authority.permits_dispatch() {
            return Err(if cancel.is_cancelled() || authority.cancellation().is_cancelled() {
                self.fail_unsent_forge_mutation(authority, approved.clone(), error).await
            } else { error });
        }
        if let Err(error) = self.check_forge_approval_authority(authority).await {
            return Err(if cancel.is_cancelled() || authority.cancellation().is_cancelled() {
                self.fail_unsent_forge_mutation(authority, approved.clone(), error).await
            } else { error });
        }
        if matches!(approved.identity.payload, ForgeMutationPayload::Decompose { .. }) {
            if !matches!(authorization, ForgeDispatchAuthorization::Approval) {
                return Err(Failure::other(ErrorClass::Auth, "forge_batch_approval", "Decomposition requires its exact parent approval, never a reusable grant."));
            }
            return Box::pin(self.dispatch_forge_decomposition(authority, approved, cancel)).await;
        }
        let record = self.core().forge_mutation(&approved.identity.operation_id)?
            .ok_or_else(|| Failure::input("forge_operation_missing", "Unknown forge operation."))?;
        if record != *approved || record.state != ForgeMutationState::Prepared || record.identity.owner != authority.owner().principal
            || record.identity.subject != authority.owner().subject {
            return Err(Failure::other(ErrorClass::Auth, "forge_approval_changed", "The exact preparing owner and operation are required."));
        }
        // From here the owner and record are exact: every failure before the
        // atomic claim, including the account client and its actor budget, is durable.
        let selection = match &approved.identity.precondition { ForgeMutationPrecondition::ReviewCreation { selection } => Some(selection), _ => None };
        let client = match self.approval_mutation_client(authority, selection, cancel).await {
            Ok(client) => client,
            Err(error) => return Err(self.fail_unsent_forge_mutation(authority, record, error).await),
        };
        if let Err(error) = self.ensure_mutation_identity(&client, &record, cancel).await {
            return Err(self.fail_unsent_forge_mutation(authority, record, error).await);
        }
        if let ForgeMutationPayload::Distribution {operation:operation @ (ForgeDistributionWrite::FetchPackage {package,version,..} | ForgeDistributionWrite::FetchArtifactPackage {package,version,..})}=&record.identity.payload {
            let dispatched=self.claim_forge_approval(authority,&record,authorization)?;
            let fetch_cancel=cancel.child_token();
            let work=async {
                let admission=self.release_storage.admit_download(&fetch_cancel).await?;
                let storage=self.release_storage.clone();
                let file=storage.stage().await?;
                let prepared=client.client.prepare_private_package_fetch(&record.identity.context,package,version,matches!(operation,ForgeDistributionWrite::FetchArtifactPackage {..}),&fetch_cancel).await?;
                let file=prepared.download(file,&fetch_cancel).await?;
                Ok::<_,ForgeError>((admission,file))
            };
            tokio::pin!(work);
            let result=tokio::select! {biased;
                _=authority.private_fetch_cancelled()=>{fetch_cancel.cancel();let _=work.await;Err(ForgeError::Cancelled("The approving connection or native owner ended during package retrieval.".into()))},
                result=&mut work=>result,
            };
            let (_admission,file)=match result {Ok(value)=>value,Err(error)=>return self.mutation_transition(&dispatched,ForgeMutationState::Unknown,None,Some(&error.to_string()),now())};
            self.ensure_mutation_identity(&client,&dispatched,cancel).await?;
            self.check_forge_approval_authority(authority).await?;
            let storage=self.release_storage.clone();let context=record.identity.context.clone();let owner=record.identity.owner.clone();
            let name=format!("{}-{version}.tgz",package.trim_start_matches('@').replace('/',"-"));
            let selected=tokio::task::spawn_blocking(move ||storage.install_readonly_file(file.into_inner(),&context,&owner,name)).await
                .map_err(|_|Failure::forge(ForgeError::Failed("Native package storage worker stopped.".into())))?.map_err(Failure::forge)?;
            let evidence=ForgeMutationEvidence::Distribution {evidence:ForgeDistributionEvidence {operation:match &record.identity.payload {ForgeMutationPayload::Distribution {operation}=>operation.clone(),_=>unreachable!()},native_id:None,deleted:false,file:Some(selected)}};
            return self.transition_owned_forge_mutation(authority,&dispatched,ForgeMutationState::Acknowledged,Some(&evidence),None);
        }
        if matches!(&record.identity.payload,ForgeMutationPayload::Release {operation:ForgeReleaseWrite::LocalTag {..}|ForgeReleaseWrite::PushTag {..}}) {
            let thread=record.identity.subject.thread_id().ok_or_else(||Failure::input("forge_release_workspace","A local tag requires its original thread."))?;
            let _git=self.git_mutation(thread).await?;
            let prepared=self.prepare_local_release(&client,&record.identity,cancel).await?;
            self.ensure_mutation_identity(&client,&record,cancel).await?;
            self.check_forge_approval_authority(authority).await?;
            let runner=self.runner();
            let mut dispatched=None;
            let result=runner.run_approved(prepared.into_command(),cancel,|| {
                if cancel.is_cancelled() {return Err(noli_host::HostError::Failed("Local tag cancelled before spawn.".into()));}
                dispatched=Some(self.claim_forge_approval(authority,&record,authorization).map_err(|_|noli_host::HostError::Failed("The exact local tag approval expired or changed.".into()))?);
                Ok(())
            }).await;
            let Some(dispatched)=dispatched else {return Err(Failure::forge(ForgeError::PermissionDenied("Local tag operation did not claim its live approval.".into())));};
            if !result.is_ok_and(|output|output.success()) {return self.mutation_transition(&dispatched,ForgeMutationState::Unknown,None,Some("Local signing or push was interrupted. Reconcile without replay."),now());}
            return self.reconcile_owned_forge_mutation(authority,&client,dispatched,cancel).await;
        }
        let ci_policy = matches!(&record.identity.payload, ForgeMutationPayload::Ci { .. })
            .then(|| self.forge_ci_input_policy(&record.identity.context)).transpose()?;
        let prepared=match (&record.identity.payload,&record.identity.precondition) {
            (ForgeMutationPayload::Merge{action},ForgeMutationPrecondition::ExactMerge{snapshot})=>
                noli_forge::merge::admission_intent(&client,&record.identity.context,&record.identity.target,action,snapshot,cancel).await.map_err(Failure::forge),
            _=>self.prepare_owned_forge_mutation(&client,&record.identity,cancel).await,
        };
        let request=match prepared {
            Ok(request)=>request,
            Err(error) => return Err(self.fail_unsent_forge_mutation(authority, record, error).await),
        };
        let fingerprint = request.write_fingerprint().map_err(Failure::forge)?;
        super::forge_write_producer::forge_write_phase(super::forge_write_producer::ForgeWritePhase::Admission);
        let mut dispatched = None;
        // Own the full final-send read/authority future once, not in each nested
        // HTTP frame. This is separate from the outer dispatch state boundary.
        let result = client.client.request_with_before_send(request, cancel, || Box::pin(async {
            super::forge_write_producer::forge_write_phase(super::forge_write_producer::ForgeWritePhase::Validating);
            if let ForgeMutationPayload::Variables { operation } = &record.identity.payload {
                // Sealed-box encryption is randomized. Revalidate the exact typed intent and
                // immutable selection, rather than generating a second ciphertext fingerprint.
                noli_forge::variables::preflight(&client, &record.identity.context, operation, cancel).await?;
                self.ensure_variable_selection(&record.identity).await
                    .map_err(|_| ForgeError::PermissionDenied("The selected value handover is no longer current.".into()))?;
            } else {
                let revalidated = self.prepare_owned_forge_mutation(&client, &record.identity, cancel).await
                    .map_err(crate::native_cutover::forge_error)?;
                if revalidated.write_fingerprint()? != fingerprint {
                    return Err(ForgeError::Conflict("The native send intent changed after transport admission.".into()));
                }
            }
            self.ensure_mutation_identity(&client, &record, cancel).await.map_err(|_| ForgeError::Conflict("The acting account or selected repository changed.".into()))?;
            self.check_forge_approval_authority(authority).await.map_err(|_| ForgeError::PermissionDenied("The live preparing owner ended.".into()))?;
            let claim = || self.claim_forge_approval(authority, &record, authorization)
                .map_err(|_| ForgeError::PermissionDenied("The exact approval or bounded grant is no longer valid.".into()));
            // Keep native desired state stable through Core's synchronous consume+claim.
            // try_lock fails closed; the guard is released before any transport await.
            dispatched = Some(if let Some(expected) = &ci_policy {
                self.native_settings.with_ci_input_policy(&record.identity.context.repository,
                    &record.identity.context.account, |current| {
                        if current != *expected {
                            return Err(ForgeError::Conflict("CI input permission changed after approval admission.".into()));
                        }
                        claim()
                    }).map_err(|_| ForgeError::Conflict("CI input policy could not be revalidated.".into()))??
            } else {
                claim()?
            });
            super::forge_write_producer::forge_write_phase(super::forge_write_producer::ForgeWritePhase::Sending);
            Ok(())
        })).await;
        super::forge_write_producer::forge_write_phase(super::forge_write_producer::ForgeWritePhase::Receipt);
        // Native APIs can echo submitted values in errors. Preserve only the typed class.
        let result = if matches!(&record.identity.payload, ForgeMutationPayload::Variables { .. }) {
            result.map_err(noli_forge::variables::sanitize_error)
        } else { result };
        let Some(dispatched) = dispatched else {
            let error=Failure::forge(result.err().unwrap_or_else(|| ForgeError::Failed("The transport did not claim this write.".into())));
            return Err(self.fail_unsent_forge_mutation(authority, record, error).await);
        };
        if let Err(error) = &result {
            let state = match error {
                ForgeError::Conflict(_) => ForgeMutationState::Conflict,
                // Unavailable after the claim is a connection that never opened: nothing was sent.
                ForgeError::Auth(_) | ForgeError::PermissionDenied(_) | ForgeError::NotFound(_) | ForgeError::Input(_) | ForgeError::Unavailable(_) => ForgeMutationState::Failed,
                _ => ForgeMutationState::Unknown,
            };
            return self.mutation_transition(&dispatched,state,None,Some(&error.to_string()),now());
        }
        if let Ok(response) = &result {
            let receipt = match &dispatched.identity.payload {
                ForgeMutationPayload::Merge { action } => Some(noli_forge::merge::acknowledge(response,&dispatched.identity.target,action).map(|receipt|Some(ForgeMutationEvidence::ExactMerge {receipt}))),
                ForgeMutationPayload::Ci { action } => Some(noli_forge::ci_actions::decode_action_receipt(client.origin(),&dispatched.identity.context,action,response).map(|evidence|evidence.map(|evidence|ForgeMutationEvidence::Ci {evidence}))),
                ForgeMutationPayload::Variables { operation } => Some(noli_forge::variables::receipt(operation,response).map(Some)),
                ForgeMutationPayload::RepositoryAdmin { .. } => Some(noli_forge::repository_admin::acknowledge(&client,&dispatched.identity,response)),
                ForgeMutationPayload::Distribution { operation } => Some(noli_forge::distribution::acknowledge(operation,response).map(|evidence|Some(ForgeMutationEvidence::Distribution {evidence}))),
                ForgeMutationPayload::Issue { mutation: ForgeIssueMutation::Lifecycle { operation } } => Some(noli_forge::issue_lifecycle::acknowledge(client.origin(),&dispatched.identity,operation,response)),
                ForgeMutationPayload::WorkItem { .. } => Some(noli_forge::work_items::acknowledge(&dispatched.identity,response)),
                ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::UploadAttachment {..}} => Some(noli_forge::issue_attachments::receipt(client.origin(),&dispatched.identity,response)),
                ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Gitlab {mutation:ForgeGitlabIssueMutation::TimeTracking {..}}} => Some(noli_forge::gitlab_issues::time_receipt(&dispatched.identity,response)),
                ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Gitlab {mutation:ForgeGitlabIssueMutation::DeleteIncident {..}}} => Some(noli_forge::gitlab_issues::incident_delete_receipt(&dispatched.identity,response)),
                _ => None,
            };
            if let Some(receipt) = receipt {
                self.ensure_mutation_identity(&client,&dispatched,cancel).await?;
                self.check_forge_approval_authority(authority).await?;
                match receipt {
                    Ok(Some(evidence)) => return self.transition_owned_forge_mutation(authority,&dispatched,ForgeMutationState::Acknowledged,Some(&evidence),None),
                    Err(error) => return self.transition_owned_forge_mutation(authority,&dispatched,ForgeMutationState::Unknown,None,Some(&error.to_string())),
                    Ok(None) => {},
                }
            }
        }
        self.reconcile_owned_forge_mutation(authority, &client, dispatched, cancel).await
    }
    async fn adopt_acknowledged_review(&self, record: &ForgeMutationRecord) {
        if record.state != ForgeMutationState::Acknowledged
            || !matches!(&record.identity.payload, ForgeMutationPayload::CreateReview { .. })
            || !matches!(&record.identity.precondition, ForgeMutationPrecondition::ReviewCreation { .. }) { return; }
        let Some(thread) = record.identity.subject.thread_id() else { return; };
        if let Err(error) = self.record_created_review(thread, record).await {
            tracing::warn!(operation_id = %record.identity.operation_id, %error,
                "acknowledged review could not be adopted locally; provider write will not be replayed");
        }
    }

    pub(super) async fn reconcile_mutation_with(&self,client:&ScopedClient<'_>,record:ForgeMutationRecord,cancel:&CancellationToken)->Result<ForgeMutationRecord> {
        if matches!(record.identity.payload, ForgeMutationPayload::Decompose { .. }) {
            return self.reconcile_decomposition_children(client, &record, cancel).await;
        }
        self.reconcile_single_mutation_with(None, client, record, cancel).await
    }

    pub(super) async fn reconcile_owned_forge_mutation(&self, authority: &super::forge_approvals::ForgeApprovalAuthority,
        client: &ScopedClient<'_>, record: ForgeMutationRecord, cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        self.check_forge_approval_authority(authority).await?;
        if matches!(record.identity.payload, ForgeMutationPayload::Decompose { .. }) {
            return self.reconcile_owned_decomposition_children(authority, client, &record, cancel).await;
        }
        self.reconcile_single_mutation_with(Some(authority), client, record, cancel).await
    }

    /// Returns pinned so dispatch, startup and decomposition callers hold a pointer to
    /// the reconciliation reads instead of copies of their state in each poll frame (#216).
    pub(super) fn reconcile_single_mutation_with<'a>(&'a self, authority: Option<&'a super::forge_approvals::ForgeApprovalAuthority>,
        client: &'a ScopedClient<'_>, record: ForgeMutationRecord, cancel: &'a CancellationToken)
        -> std::pin::Pin<Box<impl Future<Output = Result<ForgeMutationRecord>> + 'a>> {
        Box::pin(self.reconcile_single_mutation(authority, client, record, cancel))
    }

    async fn reconcile_single_mutation(&self, authority: Option<&super::forge_approvals::ForgeApprovalAuthority>,
        client: &ScopedClient<'_>, record: ForgeMutationRecord, cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        self.ensure_mutation_identity(client,&record,cancel).await?;
        // Prepared has no durable send claim. Check outcome returns it unchanged;
        // it neither invents a receipt nor resumes an original owner's unsent work.
        if !matches!(record.state,ForgeMutationState::Dispatched|ForgeMutationState::Unknown) {
            self.adopt_acknowledged_review(&record).await;
            return Ok(record);
        }
        let observed = if let ForgeMutationPayload::Ci { action } = &record.identity.payload {
            let claimed = self.core().forge_approval(&record.identity.operation_id)?.and_then(|approval|approval.consumed_ms)
                .ok_or_else(||Failure::conflict("forge_ci_claim","CI reconciliation requires its original durable claim time."))?;
            noli_forge::ci_actions::reconcile_action(client,&record.identity.context,action,&record.identity.actor.user_id,claimed,cancel).await
                .map(|evidence|match evidence {Some(evidence)=>Reconciliation::Acknowledged(ForgeMutationEvidence::Ci {evidence}),None=>Reconciliation::Unknown("Exact CI outcome has not been observed. No write was retried.".into())})
        } else if let ForgeMutationPayload::Release { operation } = &record.identity.payload
            && matches!(operation,ForgeReleaseWrite::LocalTag {..}|ForgeReleaseWrite::PushTag {..}) {
            match &record.identity.precondition {
                ForgeMutationPrecondition::ReleaseLocal {workspace_path,..} if record.identity.subject.thread_id().and_then(|thread|self.summary(thread).ok()).is_some_and(|summary|summary.workspace.path==*workspace_path) => {
                    noli_forge::release_tags::reconcile(&self.runner(),workspace_path,operation,cancel).await
                        .map(|evidence|match evidence {Some(evidence)=>Reconciliation::Acknowledged(ForgeMutationEvidence::ReleaseOperation(evidence)),None=>Reconciliation::Unknown("Exact local tag outcome has not been observed. No command was retried.".into())})
                },
                _=>Err(ForgeError::Conflict("Original tag workspace is no longer current.".into())),
            }
        } else { mutations::reconcile(client,&record.identity,cancel).await };
        // No evidence may be adopted after cancellation, actor revocation or target replacement.
        if self.ensure_mutation_identity(client,&record,cancel).await.is_err() {
            return self.mutation_transition(&record,ForgeMutationState::Unknown,None,Some("Authority changed before evidence adoption; reconcile under the original current authority."),now());
        }
        let (state,evidence,detail)=match observed {
            Ok(Reconciliation::Acknowledged(evidence))=>(ForgeMutationState::Acknowledged,Some(evidence),None),
            Ok(Reconciliation::Conflict(detail))=>(ForgeMutationState::Conflict,None,Some(detail)),
            Ok(Reconciliation::Unknown(detail))=>(ForgeMutationState::Unknown,None,Some(detail)),
            Err(_)=>(ForgeMutationState::Unknown,None,Some("Native reconciliation could not establish an exact outcome.".into())),
        };
        let record = match authority {
            Some(authority) => {
                self.check_forge_approval_authority(authority).await?;
                self.transition_owned_forge_mutation(authority, &record, state, evidence.as_ref(), detail.as_deref())?
            },
            None => self.mutation_transition(&record, state, evidence.as_ref(), detail.as_deref(), now())?,
        };
        self.adopt_acknowledged_review(&record).await;
        Ok(record)
    }
    /// Startup uses original immutable identities and only GETs. Prepared operations are not resumed.
    pub async fn resume_forge_mutations(self:&Arc<Self>,cancel:&CancellationToken)->Result<usize> {
        let mut resumed = 0;
        let mut cursor = None;
        loop {
            if cancel.is_cancelled() { return Ok(resumed); }
            let page = self.core().forge_mutations_pending(cursor.as_ref())?;
            for record in page.operations {
                if cancel.is_cancelled() { return Ok(resumed); }
                let subject = record.identity.subject.clone();
                let selection = match &record.identity.precondition { ForgeMutationPrecondition::ReviewCreation { selection } => Some(selection.clone()), _ => None };
                let outcome = async {
                    let client = match self.mutation_subject_client(&subject, selection.as_ref(), cancel).await {
                        Ok(client) => client,
                        Err(Failure::Core(error)) => return Err(Failure::Core(error)),
                        Err(_) => return self.mutation_transition(&record,ForgeMutationState::Unknown,None,Some("Reconnect the original actor and thread target to reconcile this operation."),now()),
                    };
                    if self.ensure_mutation_identity(&client,&record,cancel).await.is_err() {
                        self.mutation_transition(&record,ForgeMutationState::Unknown,None,Some("The captured authorization no longer matches. No provider write was retried."),now())
                    } else {
                        self.reconcile_mutation_with(&client,record,cancel).await
                    }
                }.await;
                match outcome {
                    Ok(_) => {},
                    Err(Failure::Core(noli_core::CoreError::Conflict { code: "forge_operation_changed", .. })) => continue,
                    Err(error) => return Err(error),
                }
                resumed += 1;
            }
            let Some(next) = page.next else { return Ok(resumed); };
            cursor = Some(next);
        }
    }
}

#[cfg(any(test, feature = "snapshot-profile"))]
pub(crate) struct ProfileCaptureState {
    token: String,
    action: ProfileAction,
}

#[cfg(any(test, feature = "snapshot-profile"))]
enum ProfileAction {
    Caller(Option<(crate::rpc::Caller, String)>),
    Authority { skip: usize, pause: Option<Arc<ProfileAuthorityPause>> },
}

#[cfg(any(test, feature = "snapshot-profile"))]
#[derive(Default)]
struct ProfileAuthorityPause { entered: tokio::sync::Notify, release: tokio::sync::Notify }

#[cfg(any(test, feature = "snapshot-profile"))]
pub struct ProfileForgeAuthorityGate { _capture: ProfileForgeCapture, pause: Arc<ProfileAuthorityPause> }

#[cfg(any(test, feature = "snapshot-profile"))]
impl ProfileForgeAuthorityGate {
    pub async fn entered(&self) { self.pause.entered.notified().await; }
    pub fn release(self) {}
}

#[cfg(any(test, feature = "snapshot-profile"))]
impl Drop for ProfileForgeAuthorityGate {
    fn drop(&mut self) { self.pause.release.notify_one(); }
}

/// One explicitly armed capture of a real authenticated Prepare call.
#[cfg(any(test, feature = "snapshot-profile"))]
pub struct ProfileForgeCapture {
    runtime: std::sync::Weak<Runtime>,
    token: String,
}

#[cfg(any(test, feature = "snapshot-profile"))]
impl Drop for ProfileForgeCapture {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.upgrade() {
            let mut capture = runtime.forge_mutation_capture.lock();
            if capture.as_ref().is_some_and(|capture| capture.token == self.token) { *capture = None; }
        }
    }
}

/// Sealed to the original Runtime, authenticated Caller and prepared operation.
#[cfg(any(test, feature = "snapshot-profile"))]
pub struct ProfileForgeCaller {
    runtime: std::sync::Weak<Runtime>,
    caller: crate::rpc::Caller,
    operation_id: String,
}

#[cfg(any(test, feature = "snapshot-profile"))]
impl ProfileForgeCapture {
    pub fn take(self, operation_id: &str) -> Result<ProfileForgeCaller> {
        let runtime = self.runtime.upgrade().ok_or_else(|| Failure::input("profile_runtime_gone", "The captured Runtime has stopped."))?;
        let capture = runtime.forge_mutation_capture.lock().take()
            .filter(|capture| capture.token == self.token)
            .ok_or_else(|| Failure::input("profile_capture_missing", "No matching caller capture was armed."))?;
        let caller = match capture.action { ProfileAction::Caller(caller) => caller, ProfileAction::Authority { .. } => None };
        let (caller, captured_id) = caller.filter(|(_, id)| id == operation_id)
            .ok_or_else(|| Failure::input("profile_caller_missing", "The operation was not prepared through the captured authenticated call."))?;
        Ok(ProfileForgeCaller { runtime: Arc::downgrade(&runtime), caller, operation_id: captured_id })
    }
}

#[cfg(any(test, feature = "snapshot-profile"))]
impl Runtime {
    pub(crate) async fn profile_wait_forge_authority(&self) {
        let pause = {
            let mut capture = self.forge_mutation_capture.lock();
            capture.as_mut().and_then(|capture| match &mut capture.action {
                ProfileAction::Authority { skip, pause } => if *skip == 0 { pause.take() } else { *skip -= 1; None },
                ProfileAction::Caller(_) => None,
            })
        };
        if let Some(pause) = pause {
            pause.entered.notify_one();
            pause.release.notified().await;
        }
    }

    pub fn profile_capture_forge_caller(self: &Arc<Self>) -> Result<ProfileForgeCapture> {
        let mut capture = self.forge_mutation_capture.lock();
        if capture.is_some() { return Err(Failure::input("profile_capture_armed", "A caller capture is already armed for this Runtime.")); }
        let token = OperationId::generate().to_string();
        *capture = Some(ProfileCaptureState { token: token.clone(), action: ProfileAction::Caller(None) });
        Ok(ProfileForgeCapture { runtime: Arc::downgrade(self), token })
    }

    pub fn profile_pause_forge_authority(self: &Arc<Self>, skip: usize) -> Result<ProfileForgeAuthorityGate> {
        let mut capture = self.forge_mutation_capture.lock();
        if capture.is_some() { return Err(Failure::input("profile_capture_armed", "A profile capture or authority pause is already armed.")); }
        let token = OperationId::generate().to_string();
        let pause = Arc::new(ProfileAuthorityPause::default());
        *capture = Some(ProfileCaptureState { token: token.clone(), action: ProfileAction::Authority { skip, pause: Some(pause.clone()) } });
        Ok(ProfileForgeAuthorityGate { _capture: ProfileForgeCapture { runtime: Arc::downgrade(self), token }, pause })
    }

    /// Qualification uses an actual captured caller and an explicit exact user answer.
    pub async fn profile_decide_forge_mutation(self: &Arc<Self>, captured: &ProfileForgeCaller,
        answer: &ForgeApprovalAnswer, cancel: &CancellationToken) -> Result<ForgeApprovalRecord> {
        if !std::sync::Weak::ptr_eq(&captured.runtime, &Arc::downgrade(self)) || captured.operation_id != answer.operation_id {
            return Err(Failure::input("profile_caller_mismatch", "The sealed caller belongs to another Runtime or operation."));
        }
        let view = self.core().forge_approval_view(&answer.operation_id)?;
        let authority = self.user_subject_approval_authority(view.operation.identity.subject, &captured.caller, cancel).await?;
        self.decide_forge_approval(&authority, answer).await
    }

    pub async fn profile_dispatch_forge_mutation(self: &Arc<Self>, captured: &ProfileForgeCaller,
        approved: &ForgeMutationRecord, cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        if !std::sync::Weak::ptr_eq(&captured.runtime, &Arc::downgrade(self)) || captured.operation_id != approved.identity.operation_id {
            return Err(Failure::input("profile_caller_mismatch", "The sealed caller belongs to another Runtime or operation."));
        }
        let authority = self.user_subject_approval_authority(approved.identity.subject.clone(), &captured.caller, cancel).await?;
        self.dispatch_forge_mutation(&authority, approved, &ForgeDispatchAuthorization::Approval, cancel).await
    }

    /// Negative controls derived from the captured caller, never a production grant path.
    pub async fn profile_check_forge_mutation_denials(self: &Arc<Self>, captured: &ProfileForgeCaller,
        prepared: &ForgeMutationRecord) -> Result<()> {
        if !std::sync::Weak::ptr_eq(&captured.runtime, &Arc::downgrade(self)) || captured.operation_id != prepared.identity.operation_id {
            return Err(Failure::input("profile_caller_mismatch", "The sealed caller belongs to another Runtime or operation."));
        }
        for wrong_session in [true, false] {
            let mut caller = captured.caller.clone();
            if wrong_session { caller.session_id.push_str("-different"); }
            else { caller.scopes.retain(|scope| *scope != Scope::Operate); }
            let cancel = CancellationToken::new();
            let authority = self.user_subject_approval_authority(prepared.identity.subject.clone(), &caller, &cancel).await?;
            let result = self.dispatch_forge_mutation(&authority, prepared, &ForgeDispatchAuthorization::Approval, &cancel).await;
            if !matches!(result, Err(Failure::Other { class: ErrorClass::Auth, .. })) {
                return Err(Failure::internal("profile_denial_failed", "The coordinator did not reject the changed session or removed Operate scope."));
            }
            if self.core().forge_mutation(&prepared.identity.operation_id)?.as_ref() != Some(prepared) {
                return Err(Failure::internal("profile_denial_changed_record", "A denied caller changed the durable operation."));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod context_error_tests {
    use super::*;

    #[test]
    fn authority_failure_retains_the_cause_and_request_outcome() {
        for (message, mutation) in [
            ("The caller or owning thread is no longer current.", false),
            ("The read returned after its caller or thread context changed.", false),
            ("The write returned after its caller or thread context changed.", true),
        ] {
            let error = context_error(Failure::conflict("forge_context_changed", "The selected review workspace or branch changed."), message, mutation);
            assert_eq!(error.code(), if mutation { "forge_unknown_outcome" } else { "forge_conflict" });
            assert_eq!(error.to_string(), format!("{message} Cause: The selected review workspace or branch changed."));
        }
    }

    #[test]
    fn authority_failure_diagnostic_has_a_utf8_safe_bound() {
        let error = context_error(Failure::conflict("forge_context_changed", "界".repeat(2048)), "Context changed.", false);
        let detail = error.to_string();
        assert!(detail.starts_with("Context changed. Cause: "));
        assert_eq!(detail.len(), "Context changed. Cause: ".len() + 2046);
    }
}
