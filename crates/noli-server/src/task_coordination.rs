//! Named repository coordinator policy over the retained paired Mesh session.
use std::collections::BTreeMap;
use noli_ui_api as ui;
use tokio_util::sync::CancellationToken;
use crate::rpc::Caller;
use crate::runtime::{Failure, Result, Runtime};

fn conflict(message: &str) -> Failure { Failure::conflict("task.coordination", message) }
fn denied(message: &str) -> Failure { Failure::other(ui::ErrorClass::Auth, "task.coordination_authority", message) }
fn unavailable() -> Failure { Failure::other(ui::ErrorClass::Unavailable, "task.coordinator_unreachable", "The named coordinator is unreachable. No delegated default work was admitted.") }

impl Runtime {
    async fn coordination_controller_status(&self, expected: &ui::TaskCoordinatedAttempt, cancel: &CancellationToken) -> Result<ui::TaskAttemptStatus> {
        let status = if expected.controller_id == self.coordination_identity().await? {
            self.task_attempt_status(&expected.association.attempt_id)?
        } else {
            let response = self.gateway.replica()?.peer_call(&expected.controller_id,
                ui::UiCommand::TaskAttemptStatus { attempt_id: expected.association.attempt_id.clone() }, cancel).await?;
            let ui::UiCommandResult::TaskAttemptStatus(status) = response else { return Err(conflict("The owning controller did not return an attempt status.")); };
            status
        };
        if status.endpoint.server_id != expected.association.machine_id
            || !status.endpoint.association.same_attempt(&expected.association)
            || status.admission.attempt_id != expected.association.attempt_id {
            return Err(denied("The controller returned another attempt or runtime owner."));
        }
        Ok(status)
    }

    async fn coordination_reconcile_stop(&self, repository: &ui::ForgeRepositoryRef, selection: &ui::TaskCoordinatorSelection, id: &ui::TaskAttemptId, cancel: &CancellationToken) -> Result<ui::TaskCoordinationResponse> {
        if self.coordination_identity().await? != selection.coordinator_id {
            return self.coordinator_call(&selection.coordinator_id, ui::TaskCoordinationRequest::ReconcileStop { repository: repository.clone(), selection: selection.clone(), attempt_id: id.clone() }, cancel).await;
        }
        self.core().task_coordination_domain(repository, selection)?;
        let expected = self.core().task_coordination_attempt(id)?.ok_or_else(|| conflict("Unknown coordinated attempt."))?;
        if expected.domain_id != selection.domain_id || expected.coordinator_id != selection.coordinator_id {
            return Err(denied("The attempt belongs to another domain."));
        }
        let observed = self.coordination_controller_status(&expected, cancel).await?;
        if cancel.is_cancelled() { return Err(unavailable()); }
        self.core().task_coordination_confirm_stop(&expected, &observed.admission, &observed.endpoint.association, crate::reactor::now_ms())?;
        Ok(ui::TaskCoordinationResponse::Status(self.core().task_coordination_status(repository, selection)?))
    }

    async fn coordination_stop_writer(self: &std::sync::Arc<Self>, repository: &ui::ForgeRepositoryRef, selection: &ui::TaskCoordinatorSelection, id: &ui::TaskAttemptId, expected_revision: u64, cancel: &CancellationToken) -> Result<ui::TaskCoordinationResponse> {
        if self.coordination_identity().await? != selection.coordinator_id {
            return self.coordinator_call(&selection.coordinator_id, ui::TaskCoordinationRequest::StopWriter { repository: repository.clone(), selection: selection.clone(), attempt_id: id.clone(), expected_revision }, cancel).await;
        }
        self.core().task_coordination_domain(repository, selection)?;
        let expected = self.core().task_coordination_attempt(id)?.ok_or_else(|| conflict("Unknown coordinated attempt."))?;
        if expected.domain_id != selection.domain_id || expected.coordinator_id != selection.coordinator_id || expected.admission.revision != expected_revision {
            return Err(conflict("This domain's writer changed. Refresh before stopping it."));
        }
        let observed = self.coordination_controller_status(&expected, cancel).await?;
        if observed.admission.state.holds_slot() {
            if cancel.is_cancelled() { return Err(unavailable()); }
            let compensate = observed.admission.state == ui::TaskAdmissionState::Reserved;
            if expected.controller_id == self.coordination_identity().await? {
                if compensate { self.task_compensate(&observed.endpoint.association.project_id, id).await?; }
                else { self.task_attempt_stop(ui::TaskAttemptStopRequest { attempt_id: id.clone(), expected_revision: observed.admission.revision }).await?; }
            } else {
                let command = if compensate { ui::UiCommand::TasksCompensate { project_id: observed.endpoint.association.project_id.clone(), attempt_id: id.clone() } }
                    else { ui::UiCommand::TaskAttemptStop { request: ui::TaskAttemptStopRequest { attempt_id: id.clone(), expected_revision: observed.admission.revision } } };
                self.gateway.replica()?.peer_call(&expected.controller_id, command, cancel).await?;
            }
        }
        // A successful abort/Stop request is not itself evidence of process exit.
        self.coordination_reconcile_stop(repository, selection, id, cancel).await
    }

    async fn coordination_identity(&self) -> Result<String> {
        let mesh = self.native_mesh.lock().clone().ok_or_else(unavailable)?;
        let status = mesh.status().await.map_err(|_| unavailable())?;
        if status.instance_id.is_empty() { return Err(unavailable()); }
        Ok(status.instance_id)
    }

    async fn coordinator_preference(&self, repository: &ui::ForgeRepositoryRef) -> Result<ui::PreferenceEntry> {
        self.native_settings.task_coordinator_preference(repository).await
            .map_err(|message| Failure::input("task.coordinator_preference", message))
    }

    async fn coordinator_call(&self, peer: &str, request: ui::TaskCoordinationRequest, cancel: &CancellationToken) -> Result<ui::TaskCoordinationResponse> {
        let response = self.gateway.replica()?.peer_call(peer, ui::UiCommand::TaskCoordination { request }, cancel).await?;
        match response {
            ui::UiCommandResult::TaskCoordination(value) => Ok(value),
            _ => Err(Failure::internal("task.coordinator_response", "Unexpected coordinator response.")),
        }
    }

    async fn coordinator_status(&self, repository: &ui::ForgeRepositoryRef, selection: &ui::TaskCoordinatorSelection, cancel: &CancellationToken) -> Result<ui::TaskCoordinationStatus> {
        noli_core::task_coordination::validate_selection(selection)?;
        let status = if self.coordination_identity().await? == selection.coordinator_id {
            self.core().task_coordination_status(repository, selection)?
        } else {
            let request = ui::TaskCoordinationRequest::Status { repository: repository.clone(), selection: selection.clone() };
            let ui::TaskCoordinationResponse::Status(status) = self.coordinator_call(&selection.coordinator_id, request, cancel).await? else {
                return Err(conflict("The coordinator returned a different operation."));
            };
            status
        };
        if status.domain.selection != *selection
            || noli_core::task_coordination::repository_key(&status.domain.repository)? != noli_core::task_coordination::repository_key(repository)? {
            return Err(denied("Coordinator status does not match the requested repository and domain."));
        }
        self.core().task_coordination_observe(&status, crate::reactor::now_ms())?;
        Ok(status)
    }

    /// Shared by manual Start and dispatcher190. None permits179 local admission
    /// only when no named coordinator or unresolved earlier domain is known.
    /// A transport failure never falls back to local admission.
    pub async fn task_coordinate_default(&self, association: &ui::TaskAssociation, cancel: &CancellationToken) -> Result<Option<ui::TaskCoordinatedAttempt>> {
        let local = self.core().task_attempt(&association.attempt_id)?.ok_or_else(|| conflict("Reserve the canonical local attempt before coordinating it."))?;
        if local.role != ui::TaskAttemptRole::Writer || !local.association.same_attempt(association)
            || local.association.machine_id != self.identity().server_id {
            return Err(denied("Only this runtime's canonical default writer can request coordination."));
        }
        let repository = association.provenance.issue.repository_ref();
        let preference = self.coordinator_preference(&repository).await?;
        if preference.source == ui::PreferenceSource::Conflict { return Err(conflict("Resolve conflicting coordinator settings before starting default work.")); }
        let ui::PreferenceValue::TaskCoordinator(selection) = preference.effective else {
            return Err(conflict("Coordinator preference has an unexpected type."));
        };
        let Some(selection) = selection else {
            // Disabling a preference is not proof that an old coordinator stopped.
            let mut known: BTreeMap<String, ui::TaskCoordinatorSelection> = self.core().task_coordination_observations(&repository)?.into_iter()
                .map(|observation| (observation.status.domain.selection.domain_id.clone(), observation.status.domain.selection)).collect();
            for domain in self.core().task_coordination_domains(&repository)? { known.insert(domain.selection.domain_id.clone(), domain.selection); }
            for selection in self.core().task_coordination_bound_domains(&repository)? { known.insert(selection.domain_id.clone(), selection); }
            for selection in known.values() {
                let status = self.coordinator_status(&repository, selection, cancel).await?;
                if status.domain.stopped_ms.is_none() || status.writer.is_some() {
                    return Err(conflict("Stop the previous domain and its writer before switching to local admission, or explicitly create a separate domain."));
                }
            }
            return Ok(None);
        };
        let controller = self.coordination_identity().await?;
        let mut captured = association.clone();
        captured.issue = association.provenance.issue.clone();
        let binding = self.core().task_coordination_bind(&ui::TaskCoordinationBinding {
            selection: selection.clone(), controller_id: controller.clone(), association: captured,
        })?;
        let association = &binding.association;
        if cancel.is_cancelled() { return Err(unavailable()); }
        let admission = if selection.coordinator_id == controller {
            self.core().task_coordination_admit(&repository, &selection, association, &controller, crate::reactor::now_ms())?
        } else {
            let request = ui::TaskCoordinationRequest::Admit { repository: repository.clone(), selection: selection.clone(), association: association.clone() };
            let ui::TaskCoordinationResponse::Admission(admission) = self.coordinator_call(&selection.coordinator_id, request, cancel).await? else {
                return Err(conflict("The coordinator returned a different operation."));
            };
            admission
        };
        if !admission.association.same_attempt(association) || admission.domain_id != selection.domain_id
            || admission.coordinator_id != selection.coordinator_id || admission.controller_id != controller
            || !admission.admission.state.holds_slot() {
            return Err(denied("Coordinator admission does not match this attempt and controller."));
        }
        // Save observed provenance before any caller can perform workspace work.
        let status = self.coordinator_status(&repository, &selection, cancel).await?;
        if status.writer.as_ref().map(|writer| &writer.association.attempt_id) != Some(&association.attempt_id)
            || status.domain.stopped_ms.is_some() {
            return Err(conflict("Coordinator stopped or admission changed before work could start."));
        }
        let current = self.coordinator_preference(&repository).await?;
        if current.source == ui::PreferenceSource::Conflict
            || current.effective != ui::PreferenceValue::TaskCoordinator(Some(selection)) {
            return Err(conflict("Coordinator settings changed during admission. Reconcile the reserved attempt before continuing."));
        }
        Ok(Some(admission))
    }

    pub(crate) async fn task_coordinate_resume(&self, association: &ui::TaskAssociation, cancel: &CancellationToken) -> Result<()> {
        let repository = association.provenance.issue.repository_ref();
        let preference = self.coordinator_preference(&repository).await?;
        if preference.source == ui::PreferenceSource::Conflict { return Err(conflict("Resolve conflicting coordinator settings before resuming default work.")); }
        let binding = self.core().task_coordination_binding(&association.attempt_id)?;
        let Some(binding) = binding else {
            if preference.effective != ui::PreferenceValue::TaskCoordinator(None) { return Err(conflict("This existing writer has no admission in the selected domain. Stop it before starting coordinated work.")); }
            self.task_coordinate_default(association, cancel).await?;
            return Ok(());
        };
        if !binding.association.same_attempt(association) || binding.controller_id != self.coordination_identity().await?
            || preference.effective != ui::PreferenceValue::TaskCoordinator(Some(binding.selection.clone())) {
            return Err(denied("The retained coordinator admission or selection changed. Reconcile this same attempt before resuming."));
        }
        let status = self.coordinator_status(&repository, &binding.selection, cancel).await?;
        if cancel.is_cancelled() || status.domain.stopped_ms.is_some() || !status.writer.as_ref().is_some_and(|writer|
            writer.association.same_attempt(&binding.association) && writer.controller_id == binding.controller_id && writer.admission.state.holds_slot()) {
            return Err(conflict("The retained coordinator no longer admits this writer."));
        }
        Ok(())
    }

    async fn coordination_inspect(&self, repository: ui::ForgeRepositoryRef, cancel: &CancellationToken) -> Result<ui::TaskCoordinationSnapshot> {
        let preference = self.coordinator_preference(&repository).await?;
        let ui::PreferenceValue::TaskCoordinator(selected) = preference.effective else { return Err(conflict("Invalid coordinator preference.")); };
        let mut observations: BTreeMap<String, ui::TaskCoordinationObservation> = self.core().task_coordination_observations(&repository)?.into_iter()
            .map(|value| (value.status.domain.selection.domain_id.clone(), value)).collect();
        let mut selections: BTreeMap<String, ui::TaskCoordinatorSelection> = observations.values()
            .map(|value| (value.status.domain.selection.domain_id.clone(), value.status.domain.selection.clone())).collect();
        for domain in self.core().task_coordination_domains(&repository)? {
            if let Some(predecessor) = domain.predecessor { selections.insert(predecessor.domain_id.clone(), predecessor); }
            selections.insert(domain.selection.domain_id.clone(), domain.selection);
        }
        for selection in self.core().task_coordination_bound_domains(&repository)? { selections.insert(selection.domain_id.clone(), selection); }
        let predecessors: Vec<_> = observations.values().filter_map(|value| value.status.domain.predecessor.clone()).collect();
        for selection in predecessors { selections.insert(selection.domain_id.clone(), selection); }
        if let Some(selection) = &selected { selections.insert(selection.domain_id.clone(), selection.clone()); }
        // User-driven observation only. No timer, redial, settings polling or lease.
        let responses = futures::future::join_all(selections.values().map(|selection| self.coordinator_status(&repository, selection, cancel))).await;
        for status in responses.into_iter().flatten() {
            observations.insert(status.domain.selection.domain_id.clone(), ui::TaskCoordinationObservation { status, observed_ms: crate::reactor::now_ms(), reachable: true });
        }
        let unavailable_domains = selections.into_values().filter(|selection| !observations.get(&selection.domain_id).is_some_and(|observation| observation.reachable)).collect();
        Ok(ui::TaskCoordinationSnapshot { repository, selected, source: preference.source, conflict: preference.source == ui::PreferenceSource::Conflict, domains: observations.into_values().collect(), unavailable_domains })
    }

    pub(crate) async fn task_coordination_request(self: &std::sync::Arc<Self>, caller: &Caller, request: ui::TaskCoordinationRequest, cancel: &CancellationToken) -> Result<ui::TaskCoordinationResponse> {
        if !caller.scopes.contains(&request.meta().scope) || cancel.is_cancelled()
            || caller.lifetime.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(denied("This connection cannot manage repository coordination."));
        }
        match request {
            ui::TaskCoordinationRequest::Inspect { repository } => Ok(ui::TaskCoordinationResponse::Snapshot(self.coordination_inspect(repository, cancel).await?)),
            ui::TaskCoordinationRequest::Status { repository, selection } => {
                // A Mesh responder must be the owner, not a forwarding proxy.
                if self.coordination_identity().await? != selection.coordinator_id { return Err(denied("This machine does not own that domain.")); }
                Ok(ui::TaskCoordinationResponse::Status(self.core().task_coordination_status(&repository, &selection)?))
            },
            ui::TaskCoordinationRequest::Admit { repository, selection, association } => {
                let controller = caller.mesh_peer.as_deref().ok_or_else(|| denied("Delegated admission requires an authenticated paired machine."))?;
                if self.coordination_identity().await? != selection.coordinator_id { return Err(denied("This machine does not own that domain.")); }
                if cancel.is_cancelled() || caller.lifetime.as_ref().is_some_and(CancellationToken::is_cancelled) { return Err(unavailable()); }
                Ok(ui::TaskCoordinationResponse::Admission(self.core().task_coordination_admit(&repository, &selection, &association, controller, crate::reactor::now_ms())?))
            },
            ui::TaskCoordinationRequest::Create { repository, request_id, name, creation } => {
                let selection = ui::TaskCoordinatorSelection { domain_id: request_id, coordinator_id: self.coordination_identity().await?, name };
                noli_core::task_coordination::validate_selection(&selection)?;
                let captured = serde_json::to_string(&(&repository, &selection, &creation)).map_err(|_| conflict("Invalid domain request."))?;
                if let Some(domain) = self.core().task_coordination_replay(&selection, &captured)? {
                    return Ok(ui::TaskCoordinationResponse::Status(self.core().task_coordination_status(&domain.repository, &domain.selection)?));
                }
                let preference = self.coordinator_preference(&repository).await?;
                let ui::PreferenceValue::TaskCoordinator(current) = preference.effective else { return Err(conflict("Invalid coordinator preference.")); };
                if preference.source == ui::PreferenceSource::Conflict { return Err(conflict("Resolve conflicting coordinator settings before creating a domain.")); }
                let (predecessor, transition, verified) = match &creation {
                    ui::TaskDomainCreation::Initial => {
                        if current.is_some() || !self.core().task_coordination_domains(&repository)?.is_empty() || !self.core().task_coordination_observations(&repository)?.is_empty() {
                            return Err(conflict("An earlier domain is known. Choose verified takeover or explicitly create a separate domain."));
                        }
                        (None, ui::TaskDomainTransition::Initial, None)
                    },
                    ui::TaskDomainCreation::Takeover { predecessor } => {
                        if current.as_ref().is_some_and(|value| value != predecessor) { return Err(conflict("The selected coordinator changed.")); }
                        let status = self.coordinator_status(&repository, predecessor, cancel).await?;
                        if status.domain.stopped_ms.is_none() || status.writer.is_some() { return Err(conflict("Stop old admissions and verify its writer stopped before takeover.")); }
                        (Some(predecessor.clone()), ui::TaskDomainTransition::VerifiedStop, Some(status))
                    },
                    ui::TaskDomainCreation::Separate { predecessor, acknowledge_overlap } => {
                        if !acknowledge_overlap || current.as_ref().is_some_and(|value| value != predecessor) { return Err(conflict("Confirm that the separate domain can run concurrently with the old domain.")); }
                        (Some(predecessor.clone()), ui::TaskDomainTransition::Separate, None)
                    },
                };
                let domain = ui::TaskCoordinationDomain { repository: repository.clone(), selection: selection.clone(), predecessor, transition, revision: 1, created_ms: crate::reactor::now_ms(), stopped_ms: None };
                if cancel.is_cancelled() { return Err(unavailable()); }
                self.core().task_coordination_create(&domain, &captured, verified.as_ref())?;
                Ok(ui::TaskCoordinationResponse::Status(self.core().task_coordination_status(&repository, &selection)?))
            },
            ui::TaskCoordinationRequest::StopAdmissions { repository, selection, expected_revision } => {
                if self.coordination_identity().await? != selection.coordinator_id {
                    return self.coordinator_call(&selection.coordinator_id, ui::TaskCoordinationRequest::StopAdmissions { repository, selection: selection.clone(), expected_revision }, cancel).await;
                }
                self.core().task_coordination_stop(&repository, &selection, expected_revision, crate::reactor::now_ms())?;
                Ok(ui::TaskCoordinationResponse::Status(self.core().task_coordination_status(&repository, &selection)?))
            },
            ui::TaskCoordinationRequest::ReconcileStop { repository, selection, attempt_id } => {
                self.coordination_reconcile_stop(&repository, &selection, &attempt_id, cancel).await
            },
            ui::TaskCoordinationRequest::StopWriter { repository, selection, attempt_id, expected_revision } => {
                self.coordination_stop_writer(&repository, &selection, &attempt_id, expected_revision, cancel).await
            },
        }
    }
}
