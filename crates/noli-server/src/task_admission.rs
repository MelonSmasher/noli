//! Attempts share the native supervisor lock with prompt dispatch and stopping.
use super::*;
use ui::{TaskAdmission, TaskAdmissionState, TaskAttemptId, TaskAttemptStatus};

impl Runtime {
    pub(super) fn ensure_task_dispatch(&self, thread: &str) -> Result<()> {
        if let Some(admission) = self.core.task_admission_for_thread(thread)?
            && admission.state != TaskAdmissionState::Active {
            return Err(Failure::conflict("task_attempt_inactive", "This task attempt is stopped or awaiting recovery. Continue in a new linked attempt instead of restarting its writer."));
        }
        Ok(())
    }

    pub(crate) fn task_attempt_status(&self, id: &TaskAttemptId) -> Result<TaskAttemptStatus> {
        let attempt = self.core.task_attempt(id)?.ok_or_else(|| Failure::input("task_attempt_missing", "This task attempt does not exist on this machine."))?;
        if attempt.association.machine_id != self.identity.server_id { return Err(Failure::conflict("task_attempt_owner", "Read this attempt on its owning machine.")); }
        let admission = self.core.task_admission(id)?.ok_or_else(|| Failure::conflict("task_admission_missing", "This attempt has no durable admission."))?;
        Ok(TaskAttemptStatus { endpoint: ui::TaskAttemptEndpoint { server_id: self.identity.server_id.clone(), association: attempt.association }, admission })
    }

    pub(crate) async fn task_attempt_history(self: &Arc<Self>, request: ui::TaskAttemptListRequest) -> Result<ui::TaskAttemptPage> {
        // Provider read authority is captured for this exact account and repository.
        // Cached issue text is not authority to expose retained task history.
        let owner = ui::ForgeReadOwner::Repository { repository: request.issue.repository_ref(), account: request.issue.account.clone() };
        let authority = self.forge_read_authority(&owner).await?;
        let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        request.issue.validate_for(&context).map_err(|message| Failure::input("task_issue_identity", message))?;
        let page = self.core.task_attempt_history_page(&request)?;
        self.ensure_forge_read_authority(&owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        Ok(page)
    }

    pub(crate) async fn task_attempt_stop(self: &Arc<Self>, request: ui::TaskAttemptStopRequest) -> Result<TaskAdmission> {
        let status = self.task_attempt_status(&request.attempt_id)?;
        let thread = status.endpoint.association.thread_id;
        let sup = self.thread_supervisor(&thread)?;
        // Durable intent first. Seed dispatch and every native admission re-check
        // this admission, so nothing new is dispatched after this commit.
        let stopping = self.core.task_admission_begin_stop(&request.attempt_id, request.expected_revision, crate::reactor::now_ms())?;
        self.core.touch_thread(&ThreadId::new(&thread))?;
        sup.state.lock().input_epoch += 1;
        // Stop preempts like `Runtime::stop`: a cold launch (seed dispatch holds the
        // action lock across it) is cancelled and pending effects wait, never the reverse.
        let preemption = StopPreemption::begin(&sup);
        // The accepted Stop runs to completion even if this caller goes away, so
        // held effects and the launch token are always released.
        let runtime = self.clone();
        let stop = tokio::spawn(async move {
            let stopped = runtime.task_attempt_stop_native(&thread, &sup).await;
            drop(preemption);
            stopped?;
            let stopped = runtime.core.task_admission_confirm_stop(&stopping, crate::reactor::now_ms())?;
            runtime.core.touch_thread(&ThreadId::new(&thread))?;
            Ok::<_, Failure>(stopped)
        });
        stop.await.map_err(|_| Failure::internal("task_stop", "Task Stop ended unexpectedly. The writer reservation is still held."))?
    }

    /// Confirms the native process exited. A live process is stopped without
    /// waiting for the action lock; the lock is then taken so no launch escapes.
    async fn task_attempt_stop_native(&self, thread: &str, sup: &Supervisor) -> Result<()> {
        let action = sup.action.clone().try_lock_owned().ok();
        if action.is_none() && sup.state.lock().live.process == ui::ProcessState::Live {
            self.queue_action(thread, sup, Operation::Stop, true, Vec::new()).await?;
        }
        let _action = match action { Some(action) => action, None => sup.action.clone().lock_owned().await };
        let process = sup.state.lock().live.process;
        match process {
            ui::ProcessState::Live => { self.queue_action(thread, sup, Operation::Stop, true, Vec::new()).await?; },
            // Left by the cancelled launch; no adapter process was published.
            ui::ProcessState::Starting => self.stop_unpublished_launch(thread, sup).await?,
            _ => {},
        }
        if matches!(sup.state.lock().live.process, ui::ProcessState::Starting | ui::ProcessState::Live) {
            return Err(Failure::conflict("task_stop_unconfirmed", "The native process has not confirmed its exit. The writer reservation is still held."));
        }
        Ok(())
    }

    async fn task_peer_status(&self, peer: &str, id: &TaskAttemptId) -> Result<TaskAttemptStatus> {
        let response = self.gateway.replica()?.peer_call(peer, ui::UiCommand::TaskAttemptStatus { attempt_id: id.clone() }, &self.omp_setup.shutdown).await?;
        let ui::UiCommandResult::TaskAttemptStatus(status) = response else { return Err(Failure::conflict("task_peer_response", "The peer did not return an attempt status.")); };
        if &status.endpoint.association.attempt_id != id || status.admission.attempt_id != *id { return Err(Failure::conflict("task_peer_identity", "The peer returned a different attempt.")); }
        Ok(status)
    }

    pub(crate) async fn task_handoff(self: &Arc<Self>, request: ui::TaskHandoffRequest) -> Result<ui::TaskHandoffDelivery> {
        let destination = self.task_attempt_status(&request.destination_attempt_id)?;
        let local_source = request.source_machine_id == self.identity.server_id;
        let source = if local_source { self.task_attempt_status(&request.source_attempt_id)? } else { self.task_peer_status(&request.source_machine_id, &request.source_attempt_id).await? };
        let handoff = if let Some(prior) = self.core.task_handoff(&request.handoff_id)? {
            if prior.peer_machine_id != request.source_machine_id || !prior.handoff.source.association.same_attempt(&source.endpoint.association) || !prior.handoff.destination.association.same_attempt(&destination.endpoint.association) || prior.handoff.context != request.context { return Err(Failure::conflict("task_handoff_identity", "This handoff ID already identifies a different continuation.")); }
            prior.handoff
        } else {
            ui::TaskHandoff { handoff_id: request.handoff_id, source: source.endpoint, destination: destination.endpoint, context: request.context, source_stop_revision: (source.admission.state == TaskAdmissionState::Stopped).then_some(source.admission.revision), created_ms: crate::reactor::now_ms() }
        };
        if let ui::TaskHandoffContext::Reference { reference_id } = &handoff.context {
            let status = self.reference_status(&handoff.destination.association.thread_id, reference_id).await?;
            if status.state != ui::ReferenceState::Active { return Err(Failure::conflict("task_handoff_reference", "Submit this scoped thread reference before linking it as handoff context.")); }
        }
        self.core.task_handoff_record(&request.destination_attempt_id, &handoff, &request.source_machine_id, false)?;
        self.core.touch_thread(&ThreadId::new(&handoff.destination.association.thread_id))?;
        if local_source {
            self.core.task_handoff_record(&request.source_attempt_id, &handoff, &request.source_machine_id, true)?;
            self.core.touch_thread(&ThreadId::new(&handoff.source.association.thread_id))?;
        } else {
            let local_peer = self.reference_mesh_status().await?.instance_id;
            let response = self.gateway.replica()?.peer_call(&request.source_machine_id, ui::UiCommand::TaskHandoffRecord { handoff: handoff.clone(), destination_machine_id: local_peer }, &self.omp_setup.shutdown).await?;
            if !matches!(response, ui::UiCommandResult::TaskHandoffRecord) { return Err(Failure::conflict("task_handoff_pending", "The source has not confirmed the handoff. Retry the link when both machines are connected.")); }
        }
        self.core.task_handoff_acknowledge(&handoff.handoff_id, &request.source_machine_id)?;
        self.core.task_handoff(&handoff.handoff_id)?.ok_or_else(|| Failure::conflict("task_handoff_missing", "The handoff record is missing."))
    }

    pub(crate) async fn task_handoff_receive(self: &Arc<Self>, handoff: ui::TaskHandoff, destination_machine_id: &str) -> Result<()> {
        let source = self.task_attempt_status(&handoff.source.association.attempt_id)?;
        let destination = self.task_peer_status(destination_machine_id, &handoff.destination.association.attempt_id).await?;
        if source.endpoint.server_id != handoff.source.server_id || destination.endpoint.server_id != handoff.destination.server_id || !source.endpoint.association.same_attempt(&handoff.source.association) || !destination.endpoint.association.same_attempt(&handoff.destination.association) { return Err(Failure::conflict("task_handoff_identity", "The linked histories do not match their owning machines.")); }
        self.core.task_handoff_record(&handoff.source.association.attempt_id, &handoff, destination_machine_id, true)?;
        self.core.touch_thread(&ThreadId::new(&handoff.source.association.thread_id))?;
        Ok(())
    }

    pub(crate) async fn task_continue(self: &Arc<Self>, request: ui::TaskContinueRequest) -> Result<ui::TaskContinueResult> {
        let attempt = if let Some(attempt) = self.core.task_continue_attempt(&request)? {
            let admission = self.core.task_admission(&attempt.association.attempt_id)?.ok_or_else(|| Failure::conflict("task_admission_missing", "The continuation has no durable admission."))?;
            if !matches!(admission.state, TaskAdmissionState::Reserved | TaskAdmissionState::Active)
                || matches!(attempt.phase, ui::TaskSagaPhase::Compensating | ui::TaskSagaPhase::Compensated) {
                return Err(Failure::conflict("task_attempt_inactive", "This continuation is stopped, uncertain or compensated. Its link can be retried separately; it cannot be restarted."));
            }
            self.task_resume(&attempt.association.project_id, &attempt.association.attempt_id).await?
        } else {
            let source = if request.source_machine_id == self.identity.server_id { self.task_attempt_status(&request.source_attempt_id)? } else { self.task_peer_status(&request.source_machine_id, &request.source_attempt_id).await? };
            let server_id = self.identity.server_id.clone();
            let handoff_id = request.handoff_id.clone();
            let peer = request.source_machine_id.clone();
            let source_stop_revision = (source.admission.state == TaskAdmissionState::Stopped).then_some(source.admission.revision);
            let identity = request.clone();
            self.task_start_continue(&request, move |tx, attempt| {
                let handoff = ui::TaskHandoff { handoff_id, source: source.endpoint, destination: ui::TaskAttemptEndpoint { server_id, association: attempt.association.clone() }, context: ui::TaskHandoffContext::IdentityOnly, source_stop_revision, created_ms: attempt.created_ms };
                noli_core::task_admission::record_handoff_in(tx, &attempt.association.attempt_id, &handoff, &peer, false)?;
                noli_core::task_admission::record_continue_in(tx, &identity, &attempt.association.attempt_id)
            }).await?
        };
        let saved = self.core.task_handoff(&request.handoff_id)?.ok_or_else(|| Failure::conflict("task_writer_exists", "An existing attempt already owns this role. Stop it before creating a continuation."))?;
        let delivered = self.task_handoff(ui::TaskHandoffRequest { handoff_id: request.handoff_id.clone(), source_machine_id: request.source_machine_id, source_attempt_id: request.source_attempt_id, destination_attempt_id: attempt.association.attempt_id.clone(), context: saved.handoff.context.clone() }).await;
        let (handoff, peer_error) = match delivered {
            Ok(handoff) => (handoff, None),
            Err(error) => (saved, Some(error.to_string())),
        };
        Ok(ui::TaskContinueResult { attempt, handoff, peer_error })
    }

    /// The request selects a native review, never supplies acceptance evidence.
    pub(crate) async fn task_acceptance_observe(self: &Arc<Self>, request: ui::TaskAcceptanceRequest) -> Result<ui::TaskAcceptanceProvenance> {
        self.task_acceptance_observe_with_priority(request, noli_forge::transport::Priority::Interactive).await
    }
    pub(crate) async fn task_acceptance_observe_background(self: &Arc<Self>, request: ui::TaskAcceptanceRequest) -> Result<ui::TaskAcceptanceProvenance> {
        self.task_acceptance_observe_with_priority(request, noli_forge::transport::Priority::Watcher).await
    }
    async fn task_acceptance_observe_with_priority(self: &Arc<Self>, request: ui::TaskAcceptanceRequest,
        priority: noli_forge::transport::Priority) -> Result<ui::TaskAcceptanceProvenance> {
        let status = self.task_attempt_status(&request.attempt_id)?;
        let association = &status.endpoint.association;
        let thread = &association.thread_id;
        let sup = self.thread_supervisor(thread)?;
        let _action = sup.action.lock().await;
        self.core.task_admission_assert_active(&request.attempt_id, status.admission.revision)?;
        let attempt = self.core.task_attempt(&request.attempt_id)?.ok_or_else(|| Failure::conflict("task_attempt_missing", "The attempt is missing."))?;
        let summary = self.summary(thread)?;
        let git = self.workspace_git_state(thread).await?;
        if git.branch.as_deref() != Some(attempt.branch.as_str()) || summary.workspace.path != attempt.workspace_path { return Err(Failure::conflict("task_acceptance_workspace", "The attempt no longer owns its recorded branch and worktree.")); }
        let output = workspace::git_checked(&self.host, &summary.workspace.path, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
        let head = String::from_utf8(output.stdout).map_err(|_| Failure::input("task_acceptance_head", "Git returned an invalid commit."))?.trim().to_owned();
        let cancel = &self.omp_setup.shutdown;
        let owner = ui::ForgeReadOwner::Thread { thread_id: thread.clone() };
        let authority = self.forge_read_authority_with_priority(&owner, priority, cancel).await?;
        let client = self.forge_accounts().client_for_repository_with_priority(&authority.repository, priority, cancel).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        if context.repository != association.issue.repository_ref() || context.account != association.issue.account { return Err(Failure::conflict("task_acceptance_owner", "The acting account or native review target differs from this attempt.")); }
        request.review.validate_for(&context).map_err(|message| Failure::input("task_acceptance_review", message))?;
        let observed = self.forge_resources_request_with_priority(thread, ui::ForgeResourcesRequest::Read { handle: request.review, offline: false }, priority, cancel).await?;
        let ui::ForgeResourceData::Review(review) = &observed.snapshot.resource.data else { return Err(Failure::input("task_acceptance_review", "Choose a native review.")); };
        if !matches!(observed.snapshot.freshness, ui::ForgeFreshness::Fresh { .. }) || review.head_sha.as_deref() != Some(head.as_str()) { return Err(Failure::conflict("task_acceptance_head", "The native review head does not match this attempt's current commit.")); }
        let review_handle = observed.snapshot.resource.handle;
        let ci = self.forge_ci_request_with_priority(&owner, ui::ForgeCiRequest { selection: ui::ForgeCiSelection { review: Some(review_handle.clone()), ..Default::default() }, include_retried: false, offline: false }, priority, cancel).await?;
        let observation = &ci.observation;
        if ci.context != context || !matches!(ci.freshness, ui::ForgeFreshness::Fresh { .. }) || !observation.complete || !observation.requirements.complete || observation.summary != Some(ui::ChecksState::Passing) || observation.review_head_sha.as_deref() != Some(head.as_str()) { return Err(Failure::conflict("task_acceptance_ci", "Acceptance needs a fresh, complete passing CI observation for the current review head.")); }
        let run = observation.selected_run.as_ref().ok_or_else(|| Failure::conflict("task_acceptance_run", "The provider has not identified a CI run for this review."))?;
        let conclusion = run.conclusion.as_deref().unwrap_or(&run.status);
        if !matches!(conclusion, "success" | "passed") || run.attempt.zip(run.latest_attempt).is_some_and(|(selected, latest)| selected != latest) { return Err(Failure::conflict("task_acceptance_run", "The selected CI run is not the current successful attempt.")); }
        let reader=crate::runtime::forge_reads::PriorityRequester::new(&client,priority);
        let repository = noli_forge::origins::resolve_repository(&reader, noli_forge::origins::RepositorySelector::Stable(context.repository.id.clone()), cancel).await.map_err(Failure::forge)?;
        let path = match context.repository.id.provider() { ui::ForgeKind::Github => "commit", ui::ForgeKind::Gitlab => "-/commit" };
        let observed_ms = crate::reactor::now_ms();
        let evidence = ui::TaskAcceptanceProvenance {
            attempt_id: request.attempt_id, admission_revision: status.admission.revision,
            commits: vec![ui::ForgeIssueCommitRef { repository: context.repository.clone(), sha: head.clone(), web_url: format!("{}/{path}/{head}", repository.repository.web_url.trim_end_matches('/')) }],
            review: review_handle,
            ci_runs: vec![ui::TaskCiAcceptance { run: run.handle.clone(), head_sha: head.clone(), run_sha: run.sha.clone(), attempt: run.attempt, conclusion: conclusion.into(), observed_ms: ci.fetched_ms }],
            observed_ms,
        };
        let current = workspace::git_checked(&self.host, &summary.workspace.path, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
        if current.stdout != format!("{head}\n").as_bytes() { return Err(Failure::conflict("task_acceptance_head", "The local commit changed during evidence collection.")); }
        self.ensure_forge_read_authority_with_priority(&owner, &authority, priority, cancel).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if cancel.is_cancelled() { return Err(Failure::unavailable("task_acceptance_cancelled")); }
        self.core.task_acceptance_record(&evidence)?;
        self.core.touch_thread(&ThreadId::new(thread))?;
        self.task_progress_changed(thread)?;
        Ok(evidence)
    }
}

/// Holds pending effects and cancels in-flight launches until dropped, on every
/// exit path, including a panic in the Stop that owns it.
struct StopPreemption(Arc<Supervisor>);
impl StopPreemption {
    fn begin(sup: &Arc<Supervisor>) -> Self {
        sup.stop_pending.fetch_add(1, Ordering::SeqCst);
        sup.launch_cancel.lock().cancel();
        Self(sup.clone())
    }
}
impl Drop for StopPreemption {
    fn drop(&mut self) {
        *self.0.launch_cancel.lock() = tokio_util::sync::CancellationToken::new();
        self.0.stop_pending.fetch_sub(1, Ordering::SeqCst);
        self.0.stop_finished.notify_waiters();
    }
}
