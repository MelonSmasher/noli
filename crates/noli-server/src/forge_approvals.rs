//! Server-owned approval service, registered as a Runtime child during shared integration.
//!
//! The adapter/plugin admits only its authenticated session-scoped forge-write capability;
//! a subagent's proposal carries its adapter-verified agent ID in the native principal.
//! That consumer captures `native_forge_approval_authority` before parsing model arguments.
//! RPC consumers capture `user_forge_approval_authority` from the real Caller and the actual
//! connection lifetime. Neither constructor accepts a model role, account or controller.
//!
//! Dispatch integration must call `claim_forge_approval` from the existing native transport's
//! synchronous final-send hook, AFTER credential renewal, scheduler/rate admission and all
//! provider precondition reads. There must be no intervening await before starting the send.
//! Keep the owner lock through that hook. A hook rejection sends nothing. Once claimed, any
//! send uncertainty uses the existing journal Unknown/reconcile path, never a second claim.
//! This module does not register native inputs or create another pending-input queue.
use std::sync::Arc;
use noli_core::CommandId;
use noli_forge::{mutations, transport::ForgeRequester};
use noli_ui_api::{forge_approvals::*, *};
use tokio_util::sync::CancellationToken;
use super::{Failure, Result, Runtime, Supervisor};

/// Exact proposals come from Noli surfaces. A host-tool intent may name its target
/// by number or branch; the account owner resolves it before approval.
enum ForgeWriteInput { Exact(ForgeWriteProposal), Tool(ForgeWriteToolProposal) }

/// Not serializable or Clone. Trusted consumers capture this from actual live ownership.
/// A cloned cancellation token observes the connection; it does not own its lifetime.
pub(crate) struct ForgeApprovalAuthority {
    owner: ForgeApprovalOwner,
    cancellation: CancellationToken,
    source: AuthoritySource,
    selection: Option<ForgeReviewSelection>,
    dispatch_lifetime: Option<CancellationToken>,
}
enum AuthoritySource {
    User { lifetime: CancellationToken, scopes: Vec<Scope> },
    Native { supervisor: std::sync::Weak<Supervisor> },
    Proxy { lease: Arc<crate::runtime::forge_proxy::ForgeProxyLease>, client: crate::forge_accounts::AuthorizedForgeClient,
        user_lease: Option<Arc<crate::runtime::forge_proxy::ForgeProxyLease>> },
}
impl ForgeApprovalAuthority {
    pub(crate) fn owner(&self) -> &ForgeApprovalOwner { &self.owner }
    pub(super) fn cancellation(&self) -> &CancellationToken { &self.cancellation }
    /// Changes when a native owner's binding is replaced or invalidated, or
    /// its process launches or exits.
    pub(super) fn native_owner_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        match &self.source { AuthoritySource::Native { supervisor } => supervisor.upgrade().map(|supervisor| supervisor.ownership()), _ => None }
    }
    pub(super) fn permits_dispatch(&self) -> Result<()> {
        match &self.source {
            AuthoritySource::User { .. } => self.user(Scope::Operate),
            AuthoritySource::Native { .. } => self.uncancelled(),
            AuthoritySource::Proxy { .. } => self.uncancelled(),
        }
    }
    fn user(&self, scope: Scope) -> Result<()> {
        match &self.source {
            AuthoritySource::User { lifetime, scopes } if !lifetime.is_cancelled() && scopes.contains(&scope) => self.uncancelled(),
            AuthoritySource::Proxy { lease, user_lease, .. } if matches!(scope, Scope::Read | Scope::Operate)
                && matches!(user_lease.as_ref().unwrap_or(lease).caller.principal, ForgeMutationOwner::Rpc { .. }) => self.uncancelled(),
            _ => Err(denied()),
        }
    }
    fn uncancelled(&self) -> Result<()> {
        if self.dispatch_lifetime.as_ref().is_some_and(CancellationToken::is_cancelled) { return Err(changed()); }
        if let AuthoritySource::Proxy { lease, user_lease, .. } = &self.source {
            if !lease.is_live() || user_lease.as_ref().is_some_and(|lease| !lease.is_live()) { return Err(changed()); }
        }
        if self.cancellation.is_cancelled() || matches!(&self.source, AuthoritySource::User { lifetime, .. } if lifetime.is_cancelled()) {
            return Err(Failure::conflict("forge_approval_cancelled", "The requesting connection or native call ended."));
        }
        Ok(())
    }
    /// A private download observes both its native owner and the approving
    /// connection, not merely the shared server shutdown token.
    pub(super) async fn private_fetch_cancelled(&self) {
        let source=async {
            match &self.source {
                AuthoritySource::User {lifetime,..}=>lifetime.cancelled().await,
                AuthoritySource::Proxy {lease,user_lease,..}=>tokio::select! {
                    _=lease.cancelled()=>{},
                    _=async {if let Some(lease)=user_lease {lease.cancelled().await}else{std::future::pending::<()>().await}}=>{},
                },
                AuthoritySource::Native {supervisor}=>{
                    let Some(supervisor)=supervisor.upgrade() else{return;};
                    let ForgeMutationOwner::Native {binding_id,process_generation,..}=&self.owner.principal else{return;};
                    let mut changes=supervisor.ownership();
                    loop {
                        let live={let state=supervisor.state.lock();state.generation==*process_generation && state.binding.as_ref().is_some_and(|binding|binding.as_str()==binding_id) && state.live.process==ProcessState::Live && !state.starting && !state.branching};
                        if !live || changes.changed().await.is_err() {return;}
                    }
                },
            }
        };
        tokio::select! {biased;
            _=self.cancellation.cancelled()=>{},
            _=async {if let Some(lifetime)=&self.dispatch_lifetime {lifetime.cancelled().await}else{std::future::pending::<()>().await}}=>{},
            _=source=>{},
        }
    }
}
fn denied() -> Failure {
    Failure::other(ErrorClass::Auth, "forge_approval_user_required", "Only an authenticated authorized user can decide or expand forge write authority.")
}
fn status_denied() -> Failure {
    Failure::other(ErrorClass::Auth, "forge_write_status_owner_required", "Native write status requires the exact original binding, session, process generation and requester. Ask an authenticated authorized user to use Check outcome; do not propose or replay the write.")
}
fn changed() -> Failure {
    Failure::conflict("forge_approval_owner_changed", "The captured forge write owner is no longer current.")
}
fn now() -> i64 { crate::rpc::now_ms() }

/// Registers a blocked native proposal as the dispatcher of its own approval.
struct ForgeWriteWaiter<'a> { runtime: &'a Runtime, operation_id: String }
impl<'a> ForgeWriteWaiter<'a> {
    fn register(runtime: &'a Runtime, operation_id: &str) -> Self {
        runtime.forge_write_waiters.lock().insert(operation_id.to_owned());
        Self { runtime, operation_id: operation_id.to_owned() }
    }
}
impl Drop for ForgeWriteWaiter<'_> {
    fn drop(&mut self) { self.runtime.forge_write_waiters.lock().remove(&self.operation_id); }
}

impl Runtime {
    pub(crate) async fn proxy_forge_approval_authority(&self, lease: Arc<crate::runtime::forge_proxy::ForgeProxyLease>,
        client: crate::forge_accounts::AuthorizedForgeClient) -> Result<ForgeApprovalAuthority> {
        lease.ensure_current()?;
        if !matches!(lease.caller.subject, ForgeApprovalSubject::Thread { .. })
            || !matches!(lease.operation, ForgeProxyOperation::Write { .. })
            || client.account_id() != &lease.grant.scope.account || client.origin().id != lease.grant.scope.origin
            || client.authorization_generation() != lease.grant.authorization_generation
            || client.origin().revision != lease.grant.origin_revision || client.binding_generation().is_some() {
            return Err(changed());
        }
        let authority = ForgeApprovalAuthority {
            owner: ForgeApprovalOwner { server_id: lease.grant.owner_server.clone(), machine_id: lease.grant.owner_machine.clone(),
                subject: ForgeApprovalSubject::Remote { grant: Box::new(lease.grant.clone()), caller: Box::new(lease.caller.clone()), repository: lease.repository.clone() },
                controller: Some(ForgeApprovalController { controller_id: lease.grant.scope.peer.clone(), generation: lease.grant.controller_generation.clone() }),
                principal: lease.caller.principal.clone() },
            cancellation: lease.cancellation().clone(), source: AuthoritySource::Proxy { lease, client, user_lease: None },
            selection: None, dispatch_lifetime: None,
        };
        self.check_forge_approval_authority(&authority).await?;
        Ok(authority)
    }

    pub(crate) async fn proxy_user_forge_approval_authority(&self, original: &ForgeApprovalAuthority,
        user_lease: Arc<crate::runtime::forge_proxy::ForgeProxyLease>) -> Result<ForgeApprovalAuthority> {
        let AuthoritySource::Proxy { lease, client, .. } = &original.source else { return Err(denied()); };
        if user_lease.grant != lease.grant || user_lease.repository != lease.repository || user_lease.operation != lease.operation
            || user_lease.caller.server_id != lease.caller.server_id || user_lease.caller.machine_id != lease.caller.machine_id
            || user_lease.caller.subject != lease.caller.subject || !matches!(user_lease.caller.principal, ForgeMutationOwner::Rpc { .. })
            || (matches!(lease.caller.principal, ForgeMutationOwner::Rpc { .. }) && user_lease.caller != lease.caller) {
            return Err(denied());
        }
        let mut owner = original.owner.clone();
        owner.principal = user_lease.caller.principal.clone();
        let authority = ForgeApprovalAuthority { owner, cancellation: original.cancellation.clone(),
            source: AuthoritySource::Proxy { lease: lease.clone(), client: client.clone(), user_lease: Some(user_lease) },
            selection: None, dispatch_lifetime: None };
        self.check_forge_approval_authority(&authority).await?;
        Ok(authority)
    }

    pub(crate) async fn proxy_dispatch_forge_approval_authority(&self, original: &ForgeApprovalAuthority,
        user_lease: Arc<crate::runtime::forge_proxy::ForgeProxyLease>) -> Result<ForgeApprovalAuthority> {
        let mut authority = self.proxy_user_forge_approval_authority(original, user_lease).await?;
        authority.owner = original.owner.clone();
        Ok(authority)
    }

    pub(super) async fn approval_mutation_client<'a>(&'a self, authority: &'a ForgeApprovalAuthority,
        selection: Option<&ForgeReviewSelection>, cancel: &CancellationToken) -> Result<super::forge_mutations::ScopedClient<'a>> {
        match &authority.source {
            AuthoritySource::Proxy { lease, client, .. } => self.mutation_proxy_client(lease.clone(), client.clone(), cancel).await,
            _ => self.mutation_subject_client(&authority.owner.subject, selection, cancel).await,
        }
    }
    /// Requires the actual RPC connection's closed/revoked lifetime. Synthetic Callers
    /// have no lifetime and fail closed; observing clones cannot retain the connection.
    pub(crate) async fn user_forge_approval_authority(self: &Arc<Self>, thread: &str, caller: &crate::rpc::Caller,
        cancellation: &CancellationToken) -> Result<ForgeApprovalAuthority> {
        self.user_subject_approval_authority(ForgeApprovalSubject::Thread { thread_id: thread.into() }, caller, cancellation).await
    }

    pub(super) async fn user_subject_approval_authority(self: &Arc<Self>, subject: ForgeApprovalSubject,
        caller: &crate::rpc::Caller, cancellation: &CancellationToken) -> Result<ForgeApprovalAuthority> {
        if matches!(subject, ForgeApprovalSubject::Remote { .. }) { return Err(denied()); }
        let connection_lifetime = caller.connection_lifetime().ok_or_else(denied)?;
        if caller.session_id.is_empty() || caller.scopes.is_empty()
            || connection_lifetime.is_cancelled() || cancellation.is_cancelled() { return Err(denied()); }
        if let Some(thread) = subject.thread_id() { self.summary(thread)?; }
        let machine_id = self.reference_machine().await;
        let controller = match &caller.mesh_peer {
            None => None,
            Some(peer) => {
                let status = self.reference_mesh_status().await?;
                let entry = status.controllers.into_iter().find(|entry| &entry.controller_id == peer).ok_or_else(denied)?;
                if status.state != "online" || entry.generation.is_empty() { return Err(denied()); }
                Some(ForgeApprovalController { controller_id: peer.clone(), generation: entry.generation })
            },
        };
        let authority = ForgeApprovalAuthority {
            owner: ForgeApprovalOwner { server_id: self.identity().server_id.clone(), machine_id, subject, controller,
                principal: ForgeMutationOwner::Rpc { session_id: caller.session_id.clone() } },
            cancellation: cancellation.clone(),
            source: AuthoritySource::User { lifetime: connection_lifetime.clone(), scopes: caller.scopes.clone() },
            selection: None,
            dispatch_lifetime: None,
        };
        self.check_forge_approval_authority(&authority).await?;
        Ok(authority)
    }

    pub(crate) async fn prepare_human_review(self: &Arc<Self>, thread: &str, caller: &crate::rpc::Caller,
        command: &CommandId, selected: &noli_forge::ReviewContext, title: String, body: String,
        base_ref: String, draft: bool, cancel: &CancellationToken) -> Result<ForgeApprovalView> {
        let mut authority = self.user_forge_approval_authority(thread, caller, cancel).await?;
        authority.user(Scope::Operate)?;
        let summary = self.summary(thread)?;
        let mut selection = ForgeReviewSelection {
            project_id: summary.project_id, workspace_path: summary.workspace.path, branch: selected.branch.clone(),
            target: selected.target.clone(), head: selected.head.clone(), publish_remote: selected.publish_remote.clone(),
        };
        self.ensure_review_selection(thread, &selection, cancel).await?;
        let repository = selection.target.repository_ref().ok_or_else(|| Failure::input("forge_target_missing", "Connect the selected review target and choose its acting account."))?;
        let client = self.forge_accounts().client_for_repository(&repository).await.map_err(Failure::forge)?;
        if selection.head.origin.as_ref() != Some(&repository.origin) || selection.branch.is_empty() || base_ref.is_empty() {
            return Err(Failure::input("forge_review_target", "Review head and target must use the same origin and explicit branches."));
        }
        let target = noli_forge::origins::resolve_repository(&client, noli_forge::origins::RepositorySelector::Stable(repository.id.clone()), cancel).await.map_err(Failure::forge)?.repository;
        let head_selector = match &selection.head.stable {
            Some(stable) => noli_forge::origins::RepositorySelector::Stable(stable.clone()),
            None => noli_forge::origins::RepositorySelector::Path(selection.head.path.clone()),
        };
        let head = noli_forge::origins::resolve_repository(&client, head_selector, cancel).await.map_err(Failure::forge)?.repository;
        if target.repository != repository || head.repository.origin != repository.origin { return Err(changed()); }
        selection.target.stable = Some(target.repository.id.clone());
        selection.head.stable = Some(head.repository.id.clone());
        self.ensure_review_selection(thread, &selection, cancel).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        self.check_forge_approval_authority(&authority).await?;
        let resource = match &target.repository.id {
            StableRepositoryId::Github { repository_id, node_id } => ForgeResourceId::Github { id: repository_id.clone(), node_id: Some(node_id.clone()), number: None },
            StableRepositoryId::Gitlab { project_id } => ForgeResourceId::Gitlab { id: project_id.clone(), number: None },
        };
        let target = noli_forge::resources::resource_handle(client.origin(), client.account_id(), &target.repository.id,
            ForgeResourceKind::Repository, resource, target.web_url).map_err(Failure::forge)?;
        authority.selection = Some(selection.clone());
        let proposal = ForgeWriteProposal {
            target, payload: ForgeMutationPayload::CreateReview { title, body, head_repository: head.repository.id,
                head_ref: selected.branch.clone(), base_ref, draft },
            precondition: ForgeMutationPrecondition::ReviewCreation { selection },
        };
        self.prepare_forge_approval(&authority, command, proposal, now().saturating_add(60 * 60 * 1000)).await
    }

    /// An explicit human file handover captures the current main binding, never a client-supplied owner.
    pub(crate) async fn capture_native_forge_file_authority(self: &Arc<Self>, thread: &str,
        caller: &crate::rpc::Caller, cancel: &CancellationToken) -> Result<ForgeApprovalAuthority> {
        let user = self.user_forge_approval_authority(thread, caller, cancel).await?;
        user.user(Scope::Operate)?;
        let binding = self.core().active_binding(&noli_core::ThreadId::new(thread))?.ok_or_else(changed)?;
        let mut authority = self.native_forge_approval_authority(thread, self.supervisor(thread), &binding.session, cancel).await?;
        authority.dispatch_lifetime = caller.connection_lifetime().cloned();
        if authority.dispatch_lifetime.is_none() { return Err(denied()); }
        self.check_forge_approval_authority(&user).await?;
        self.check_forge_approval_authority(&authority).await?;
        authority.cancellation = caller.connection_lifetime().ok_or_else(denied)?.clone();
        Ok(authority)
    }

    /// Synchronous bounded storage work under native state and durable account fences.
    /// The callback must not call Core, await, or access a model-supplied filesystem path.
    pub(crate) async fn with_native_forge_file_owner<T>(&self, authority: &ForgeApprovalAuthority,
        expected: &ForgeCacheContext, action: impl FnOnce(&ForgeMutationOwner) -> Result<T>) -> Result<T> {
        let AuthoritySource::Native { supervisor } = &authority.source else { return Err(denied()); };
        self.check_forge_approval_authority(authority).await?;
        let supervisor = supervisor.upgrade().ok_or_else(changed)?;
        let client = self.approval_mutation_client(authority, None, &authority.cancellation).await?;
        if client.client.cache_context(&client.authority.repository).await.map_err(Failure::forge)? != *expected { return Err(changed()); }
        client.ensure_current(&authority.cancellation).await?;
        self.check_forge_approval_authority(authority).await?;
        let ForgeMutationOwner::Native { binding_id, process_generation, .. } = &authority.owner.principal else { return Err(denied()); };
        let state = supervisor.state.lock();
        self.core().forge_native_owner_action(&authority.owner, &client.client.acting_identity(), expected, || {
            authority.uncancelled().is_ok() && state.generation == *process_generation
                && state.binding.as_ref().is_some_and(|binding| binding.as_str() == binding_id)
                && state.live.process == ProcessState::Live && !state.starting && !state.branching
        }, || action(&authority.owner.principal))?
    }

    /// Called only by the registered main-only host-tool consumer, never an RPC route.
    /// `thread` is the event-stream owner, and `session` comes from the adapter envelope.
    pub(crate) async fn native_forge_approval_authority(self: &Arc<Self>, thread: &str, supervisor: Arc<Supervisor>,
        session: &noli_protocol::NativeSessionId, cancellation: &CancellationToken) -> Result<ForgeApprovalAuthority> {
        self.native_forge_approval_authority_as(thread, supervisor, session, None, cancellation).await
    }

    /// The same native owner, attributed to the adapter-verified subagent of `session`
    /// that proposed it. The subagent shares the session's authority and lifetime:
    /// replacing the binding or process invalidates its approvals and grants too.
    pub(crate) async fn native_forge_approval_authority_as(self: &Arc<Self>, thread: &str, supervisor: Arc<Supervisor>,
        session: &noli_protocol::NativeSessionId, requester: Option<String>, cancellation: &CancellationToken) -> Result<ForgeApprovalAuthority> {
        let (binding, generation) = self.attachment_owner(thread, &supervisor, session)?;
        let machine_id = self.reference_machine().await;
        let authority = ForgeApprovalAuthority {
            owner: ForgeApprovalOwner { server_id: self.identity().server_id.clone(), machine_id, subject: noli_ui_api::ForgeApprovalSubject::Thread { thread_id: thread.into() }, controller: None,
                principal: ForgeMutationOwner::Native { binding_id: binding.to_string(), native_session_id: session.to_string(), process_generation: generation, requester } },
            cancellation: cancellation.clone(), source: AuthoritySource::Native { supervisor: Arc::downgrade(&supervisor) },
            selection: None,
            dispatch_lifetime: None,
        };
        self.check_forge_approval_authority(&authority).await?;
        Ok(authority)
    }

    async fn check_forge_approval_owner(&self, owner: &ForgeApprovalOwner) -> Result<()> {
        if owner.server_id != self.identity().server_id || !self.matches_local_machine(&owner.machine_id, &owner.server_id).await { return Err(changed()); }
        if let Some(thread) = owner.subject.thread_id() { self.summary(thread)?; }
        if let Some(controller) = &owner.controller {
            let status = self.reference_mesh_status().await?;
            if status.state != "online" {
                return Err(Failure::other(ErrorClass::Unavailable, "forge_controller_offline", "Reconnect the approving controller before changing forge write authority."));
            }
            if !status.controllers.iter().any(|entry| entry.controller_id == controller.controller_id && entry.generation == controller.generation) {
                self.core().forge_approval_revoke_controller(controller)?;
                return Err(changed());
            }
        }
        Ok(())
    }
    pub(crate) async fn check_forge_approval_authority(&self, authority: &ForgeApprovalAuthority) -> Result<()> {
        authority.uncancelled()?;
        if let AuthoritySource::Proxy { lease, client, user_lease } = &authority.source {
            lease.ensure_current()?;
            if let Some(user) = user_lease { user.ensure_current()?; }
            client.ensure_current().await.map_err(Failure::forge)?;
        }
        self.check_forge_approval_owner(&authority.owner).await?;
        if let AuthoritySource::Native { supervisor } = &authority.source {
            let supervisor = supervisor.upgrade().ok_or_else(changed)?;
            let ForgeMutationOwner::Native { binding_id, native_session_id, process_generation, .. } = &authority.owner.principal else { return Err(changed()); };
            let actual = self.attachment_owner(authority.owner.subject.thread_id().ok_or_else(changed)?, &supervisor, &noli_protocol::NativeSessionId::new(native_session_id))?;
            if actual.0.as_str() != binding_id || actual.1 != *process_generation { return Err(changed()); }
        }
        authority.uncancelled()
    }

    /// Captures actor and context from the owning thread's existing authorized client.
    pub(crate) async fn prepare_forge_approval(self: &Arc<Self>, authority: &ForgeApprovalAuthority, command: &CommandId,
        proposal: ForgeWriteProposal, expires_ms: i64) -> Result<ForgeApprovalView> {
        let view = self.prepare_forge_approval_record(authority, command, ForgeWriteInput::Exact(proposal), expires_ms).await?;
        self.publish_prepared_forge_approval(&view)?;
        Ok(view)
    }

    /// A proxied native host-tool intent, resolved here on the owner before approval.
    pub(crate) async fn prepare_tool_forge_approval(self: &Arc<Self>, authority: &ForgeApprovalAuthority, command: &CommandId,
        proposal: ForgeWriteToolProposal, expires_ms: i64) -> Result<ForgeApprovalView> {
        let view = self.prepare_forge_approval_record(authority, command, ForgeWriteInput::Tool(proposal), expires_ms).await?;
        self.publish_prepared_forge_approval(&view)?;
        Ok(view)
    }

    /// Durable preparation without publishing its pending input, so an approval
    /// mode can decide first and a human never sees a prompt that needs no answer.
    async fn prepare_forge_approval_record(self: &Arc<Self>, authority: &ForgeApprovalAuthority, command: &CommandId,
        input: ForgeWriteInput, expires_ms: i64) -> Result<ForgeApprovalView> {
        if matches!(authority.source, AuthoritySource::User { .. }) { authority.user(Scope::Operate)?; }
        super::forge_write_producer::forge_write_phase(super::forge_write_producer::ForgeWritePhase::Preparing);
        self.check_forge_approval_authority(authority).await?;
        let client = self.approval_mutation_client(authority, authority.selection.as_ref(), &authority.cancellation).await?;
        let context = client.client.cache_context(&client.authority.repository).await.map_err(Failure::forge)?;
        let proposal = match input {
            ForgeWriteInput::Exact(proposal) => proposal,
            // Numbers and branches resolve in the selected repository; the approval, its
            // digest and the journal carry only the resolved exact target and payload.
            ForgeWriteInput::Tool(proposal) => noli_forge::write_tools::resolve(&client, &context, proposal, &authority.cancellation).await.map_err(Failure::forge)?,
        };
        if let ForgeMutationPrecondition::ReviewCreation { selection } = &proposal.precondition {
            if authority.selection.as_ref() != Some(selection) { return Err(denied()); }
        }
        noli_forge::resources::validate_handle(client.origin(), &context, &proposal.target).map_err(Failure::forge)?;
        let payload = mutations::canonical_payload(proposal.payload).map_err(Failure::forge)?;
        if let AuthoritySource::Proxy { lease, .. } = &authority.source {
            if lease.operation != (ForgeProxyOperation::Write { class: ForgeWriteClass::of(&payload) }) { return Err(denied()); }
        }
        let payload = match payload {
            // Approval, send and reconciliation all use the native milestone ID.
            ForgeMutationPayload::Issue { mutation } => ForgeMutationPayload::Issue {
                mutation: noli_forge::issue_writes::resolve_milestone(&client, &context, mutation, &authority.cancellation).await.map_err(Failure::forge)?,
            },
            payload => payload,
        };
        let merge_captured=matches!(&payload,ForgeMutationPayload::Merge{..}) && !matches!(authority.source,AuthoritySource::User{..});
        let precondition = match &payload {
            ForgeMutationPayload::RepositoryAdmin { operation } => ForgeMutationPrecondition::RepositoryAdmin {
                snapshot: noli_forge::repository_admin::capture(&client, &context, operation, &authority.cancellation).await.map_err(Failure::forge)?,
            },
            // Agents cannot observe exact protection evidence. The owner captures it
            // here from the selected account; the agent's precondition is discarded.
            ForgeMutationPayload::Merge { action } if !matches!(authority.source, AuthoritySource::User { .. }) => {
                let preview = noli_forge::merge::inspect(&client, &context, &proposal.target, action, &authority.cancellation).await.map_err(Failure::forge)?;
                if !preview.blockers.is_empty() {
                    return Err(Failure::conflict("forge_merge_blocked", format!("The merge is blocked: {}", preview.blockers.join("; "))));
                }
                ForgeMutationPrecondition::ExactMerge { snapshot: preview.snapshot }
            },
            ForgeMutationPayload::Release { operation: ForgeReleaseWrite::LocalTag { .. } | ForgeReleaseWrite::PushTag { .. } } =>
                Box::pin(self.capture_local_release_precondition(&client, &authority.owner.subject, proposal.precondition, &authority.cancellation)).await?,
            ForgeMutationPayload::Distribution { .. } => ForgeMutationPrecondition::Distribution,
            _ => proposal.precondition,
        };
        let identity = ForgeMutationIdentity { operation_id: noli_core::OperationId::generate().to_string(), command_id: command.to_string(), subject: authority.owner.subject.clone(), owner: authority.owner.principal.clone(),
        actor: client.client.acting_identity(), context, target: proposal.target,
        payload_digest: mutations::payload_digest(&payload).map_err(Failure::forge)?, payload, precondition, };
        // Read-only validation before presenting an approval. Dispatch repeats these reads
        // after the user delay, comparing the same captured head/target/CI inputs.
        if matches!(&identity.payload, ForgeMutationPayload::Decompose { .. }) {
            noli_forge::decomposition::inspect(&client, &identity, &authority.cancellation).await.map_err(Failure::forge)?;
        } else if matches!(&identity.payload, ForgeMutationPayload::Release { operation: ForgeReleaseWrite::LocalTag { .. } | ForgeReleaseWrite::PushTag { .. } }) {
            let _validated = self.prepare_local_release(&client, &identity, &authority.cancellation).await?;
        } else if let ForgeMutationPayload::Distribution {operation:operation @ (ForgeDistributionWrite::FetchPackage {package,version,..} | ForgeDistributionWrite::FetchArtifactPackage {package,version,..})}=&identity.payload {
            mutations::validate_distribution_identity(&client,&identity).map_err(Failure::forge)?;
            let _registry=client.client.validate_private_package_fetch(&identity.context,package,version,matches!(operation,ForgeDistributionWrite::FetchArtifactPackage {..}),&authority.cancellation).await.map_err(Failure::forge)?;
        } else if !merge_captured {
            // A freshly captured merge inspection already validated all protection
            // and CI evidence. Repeating it here burns another full actor budget.
            let _validated = self.prepare_owned_forge_mutation(&client, &identity, &authority.cancellation).await?;
        }
        client.ensure_current(&authority.cancellation).await?;
        self.check_forge_approval_authority(authority).await?;
        let view = match &authority.source {
            AuthoritySource::Proxy { .. } => self.core().forge_approval_prepare(&identity, &authority.owner, expires_ms,
                now, || authority.uncancelled().is_ok())?,
            AuthoritySource::User { .. } => self.core().forge_approval_prepare(&identity, &authority.owner, expires_ms,
                now, || authority.user(Scope::Operate).is_ok())?,
            AuthoritySource::Native { supervisor } => {
                let supervisor = supervisor.upgrade().ok_or_else(changed)?;
                let ForgeMutationOwner::Native { binding_id, process_generation, .. } = &authority.owner.principal else { return Err(changed()); };
                // Same supervisor -> Core order as final claim; all async checks finished.
                let state = supervisor.state.lock();
                self.core().forge_approval_prepare(&identity, &authority.owner, expires_ms, now, || {
                    authority.uncancelled().is_ok() && state.generation == *process_generation
                        && state.binding.as_ref().is_some_and(|binding| binding.as_str() == binding_id)
                        && state.live.process == ProcessState::Live && !state.starting && !state.branching
                })?
            },
        };
        Ok(view)
    }

    fn publish_prepared_forge_approval(self: &Arc<Self>, view: &ForgeApprovalView) -> Result<()> {
        self.publish_forge_approval_operation(&view.operation.identity.operation_id)?;
        let runtime = Arc::downgrade(self);
        let operation_id = view.operation.identity.operation_id.clone();
        let expires = view.approval.binding.expires_ms;
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(expires.saturating_sub(now()).max(0) as u64)).await;
            if let Some(runtime) = runtime.upgrade() {
                if let Err(error) = runtime.publish_forge_approval_operation(&operation_id) { tracing::warn!(%error, "approval expiry projection failed"); }
            }
        });
        Ok(())
    }

    pub(super) async fn project_remote_forge_approval(self: &Arc<Self>, authority: &ForgeApprovalAuthority,
        route: &ForgeProxyRouteRecord, view: ForgeApprovalView) -> Result<()> {
        self.validate_remote_forge_approval(authority, route, &view).await?;
        match &authority.source {
            AuthoritySource::Native { supervisor } => {
                let supervisor = supervisor.upgrade().ok_or_else(changed)?;
                let ForgeMutationOwner::Native { binding_id, process_generation, .. } = &authority.owner.principal else { return Err(denied()); };
                let state = supervisor.state.lock();
                self.core().forge_proxy_project_approval(&authority.owner, route, view, now(), ||
                    authority.uncancelled().is_ok() && state.generation == *process_generation
                        && state.binding.as_ref().is_some_and(|binding| binding.as_str() == binding_id)
                        && state.live.process == ProcessState::Live && !state.starting && !state.branching)?;
            },
            AuthoritySource::User { .. } => {
                self.core().forge_proxy_project_approval(&authority.owner, route, view, now(), || authority.user(Scope::Read).is_ok())?;
            },
            AuthoritySource::Proxy { .. } => return Err(denied()),
        }
        self.publish_forge_approvals()
    }

    /// Local proposals block until the thread's approval mode or a human decides, then
    /// dispatch under the still-live native owner. Remote routes keep owner-side dispatch.
    /// Either way the account owner resolves the tool intent before approval.
    pub(crate) async fn propose_native_forge_write(self: &Arc<Self>, authority: &ForgeApprovalAuthority, command: &CommandId,
        proposal: ForgeWriteToolProposal, expires_ms: i64) -> Result<ForgeApprovalAdmission> {
        if !matches!(authority.source, AuthoritySource::Native { .. }) { return Err(denied()); }
        let thread = authority.owner.subject.thread_id().ok_or_else(denied)?.to_owned();
        let route = self.core().forge_proxy_route(&thread)?;
        if route.route.is_none() {
            let view = self.prepare_forge_approval_record(authority, command, ForgeWriteInput::Tool(proposal), expires_ms).await?;
            let operation_id = view.operation.identity.operation_id.clone();
            // Local tag writes change Git state, which requires an idle thread. The
            // proposing turn is still running, so they cannot send from this call.
            let deferred = matches!(&view.operation.identity.payload, ForgeMutationPayload::Release {
                operation: ForgeReleaseWrite::LocalTag { .. } | ForgeReleaseWrite::PushTag { .. } });
            let _waiter = (!deferred).then(|| ForgeWriteWaiter::register(self, &operation_id));
            let approved = match self.native_forge_write_operation_policy(&thread, &view.operation.identity.payload).await {
                Some(policy) if !matches!(&view.operation.identity.payload, ForgeMutationPayload::RepositoryAdmin { .. } | ForgeMutationPayload::Distribution { .. }) => self.policy_approve_native_forge_write(authority, &view, policy).map(|()| true),
                _ => Ok(false),
            };
            if deferred && matches!(approved, Ok(true)) {
                self.deferred_forge_writes.lock().entry(thread.clone()).or_default().push(operation_id.clone());
            }
            // Publish even when the policy decision failed: the human prompt is the fallback.
            self.publish_prepared_forge_approval(&view)?;
            if !matches!(approved, Ok(true)) {
                super::forge_write_producer::forge_write_phase(super::forge_write_producer::ForgeWritePhase::Approval);
            }
            if let Err(error) = approved { tracing::warn!(%error, %operation_id, "approval mode could not decide forge write"); }
            if deferred { return Ok(ForgeApprovalAdmission::PendingApproval { operation_id }); }
            return self.await_native_forge_write(authority, &operation_id, view.approval.binding.expires_ms).await;
        }
        let response = self.invoke_native_forge_proxy(authority, ForgeProxyAction::ProposeTool {
            command_id: command.to_string(), proposal, expires_ms,
        }, &authority.cancellation).await?.ok_or_else(denied)?;
        let ForgeProxyResponse::Approval(view) = response else { return Err(denied()); };
        self.project_remote_forge_approval(authority, &route, view.clone()).await?;
        if !matches!(view.approval.state, ForgeApprovalState::Pending | ForgeApprovalState::Approved) {
            return Err(Failure::conflict("forge_approval_resolved", "This operation already has a durable outcome or terminal approval decision. Read its receipt; do not replay it."));
        }
        if now() >= view.approval.binding.expires_ms {
            return Err(Failure::conflict("forge_approval_expired", "This operation's approval deadline passed. Prepare a new operation."));
        }
        Ok(ForgeApprovalAdmission::PendingApproval { operation_id: view.operation.identity.operation_id })
    }
    /// Variable values never bypass the dock, even when the thread uses Yolo.
    async fn native_forge_write_operation_policy(self: &Arc<Self>, thread: &str, payload: &ForgeMutationPayload) -> Option<ForgeApprovalPolicy> {
        if matches!(payload, ForgeMutationPayload::Variables { .. }) { return None; }
        self.native_forge_write_policy(thread).await
    }


    /// The thread's effective approval mode for writes that permit automatic approval.
    /// An unresolvable inherited default fails closed to a human prompt.
    pub(crate) async fn native_forge_write_policy(self: &Arc<Self>, thread: &str) -> Option<ForgeApprovalPolicy> {
        // Core reads take its connection lock; keep them off async workers.
        let core = self.core().clone();
        let id = noli_core::ThreadId::new(thread);
        let (summary, settings) = tokio::task::spawn_blocking(move || {
            let summary = core.thread(&id).ok()?;
            let settings = (summary.settings.approval == ApprovalMode::AgentDefault).then(|| core.settings().ok()).flatten();
            Some((summary, settings))
        }).await.ok()??;
        let yolo = match summary.settings.approval {
            ApprovalMode::Never => true,
            ApprovalMode::AlwaysAsk | ApprovalMode::WritesOnly => false,
            // Resolve exactly as the session launch does: the thread's profile, its
            // configured overlays, and the workspace for project configuration.
            ApprovalMode::AgentDefault => {
                let omp = settings?.0.omp;
                let profile = summary.settings.profile.unwrap_or_else(|| omp.default_profile.clone());
                let config_files = omp.profile(Some(&profile))?.config_files.clone();
                // The settings snapshot read on the blocking pool above; no Core read here.
                let mut target = self.native_target_from(&omp, &profile).await.ok()?;
                target.cwd = std::path::PathBuf::from(&summary.workspace.path);
                let read = crate::native_settings::run_native_with_config_files(&target, "read", Vec::new(), &config_files).await.ok()?;
                let definitions: Vec<crate::native_schema::NativeDefinition> = serde_json::from_value(read).ok()?;
                definitions.iter().find(|definition| definition.key == "tools.approvalMode").is_some_and(|definition|
                    definition.effective.as_ref().or(definition.default.as_ref()).and_then(serde_json::Value::as_str) == Some("yolo"))
            },
        };
        yolo.then_some(ForgeApprovalPolicy::Yolo)
    }

    /// Sends policy-approved local tag writes once their proposing thread is idle.
    /// A busy repository is retried by one bounded-backoff worker, not on every
    /// native event. Dispatch takes the normal Git mutation/action locks.
    pub(super) fn wake_deferred_forge_writes(self: &Arc<Self>) {
        self.scan_deferred_forge_writes();
    }

    fn scan_deferred_forge_writes(self: &Arc<Self>) {
        let threads: Vec<String> = self.deferred_forge_writes.lock().keys().cloned().collect();
        for thread in threads {
            let Some(supervisor) = self.sessions.lock().get(&thread).cloned() else { continue; };
            {
                let state = supervisor.state.lock();
                if state.busy() || state.live.process != ProcessState::Live || state.starting || state.branching { continue; }
            }
            let Some(operations) = self.deferred_forge_writes.lock().remove(&thread) else { continue; };
            let runtime = self.clone();
            tokio::spawn(async move {
                let mut pending = operations;
                let mut delay = std::time::Duration::from_millis(100);
                loop {
                    let mut retry = Vec::new();
                    for operation_id in pending {
                        match runtime.dispatch_deferred_forge_write(&thread, &operation_id).await {
                            Ok(()) => {},
                            // Admission has not consumed the approval; leave its exact claim intact.
                            Err(Failure::Other { code: "repository_busy" | "thread_busy" | "checkout_busy", .. }) => retry.push(operation_id),
                            Err(error) => tracing::warn!(%error, %operation_id, "policy-approved local tag write could not be sent"),
                        }
                    }
                    if retry.is_empty() { break; }
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(std::time::Duration::from_secs(5));
                    pending = retry;
                }
            });
        }
    }

    async fn dispatch_deferred_forge_write(self: &Arc<Self>, thread: &str, operation_id: &str) -> Result<()> {
        let view = self.core().forge_approval_view(operation_id)?;
        if view.approval.state != ForgeApprovalState::Approved || view.operation.state != ForgeMutationState::Prepared
            || now() >= view.approval.binding.expires_ms { return Ok(()); }
        let ForgeMutationOwner::Native { native_session_id, requester, .. } = &view.operation.identity.owner else { return Err(changed()); };
        let cancel = CancellationToken::new();
        let authority = self.native_forge_approval_authority_as(thread, self.thread_supervisor(thread)?,
            &noli_protocol::NativeSessionId::new(native_session_id), requester.clone(), &cancel).await?;
        if authority.owner != view.approval.binding.owner { return Err(changed()); }
        let result = self.dispatch_forge_mutation(&authority, &view.operation, &ForgeDispatchAuthorization::Approval, &cancel).await;
        self.publish_forge_approval_operation(operation_id)?;
        result.map(|_| ())
    }

    fn policy_approve_native_forge_write(&self, authority: &ForgeApprovalAuthority, view: &ForgeApprovalView, policy: ForgeApprovalPolicy) -> Result<()> {
        let AuthoritySource::Native { supervisor } = &authority.source else { return Err(denied()); };
        let supervisor = supervisor.upgrade().ok_or_else(changed)?;
        let ForgeMutationOwner::Native { binding_id, process_generation, .. } = &authority.owner.principal else { return Err(changed()); };
        let state = supervisor.state.lock();
        self.core().forge_approval_policy_approve(&authority.owner, &view.approval.binding.operation_id, &view.approval.binding.digest, policy, now, || {
            authority.uncancelled().is_ok() && state.generation == *process_generation
                && state.binding.as_ref().is_some_and(|binding| binding.as_str() == binding_id)
                && state.live.process == ProcessState::Live && !state.starting && !state.branching
        })?;
        Ok(())
    }

    /// Waits for a decision, then dispatches an approval under the proposing owner.
    /// Denial, expiry and failed sends are errors so the agent sees them directly.
    async fn await_native_forge_write(self: &Arc<Self>, authority: &ForgeApprovalAuthority, operation_id: &str,
        expires_ms: i64) -> Result<ForgeApprovalAdmission> {
        let admitted = || Ok(ForgeApprovalAdmission::PendingApproval { operation_id: operation_id.to_owned() });
        let mut changes = self.forge_approval_changes.subscribe();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(expires_ms.saturating_sub(now()).max(0) as u64);
        loop {
            changes.borrow_and_update();
            let view = self.core().forge_approval_view(operation_id)?;
            // Another authorized path (for example a bounded grant) already sent it.
            if matches!(view.operation.state,ForgeMutationState::Failed|ForgeMutationState::Conflict) {
                return Err(Failure::conflict("forge_write_failed",view.operation.detail.unwrap_or_else(||"The forge rejected this operation before sending.".into())));
            }
            if view.operation.state != ForgeMutationState::Prepared { return admitted(); }
            match view.approval.state {
                ForgeApprovalState::Pending if now() >= expires_ms =>
                    return Err(Failure::conflict("forge_approval_expired", "Nobody approved this operation before its deadline. Nothing was sent.")),
                ForgeApprovalState::Pending => {},
                ForgeApprovalState::Approved => {
                    let result = self.dispatch_forge_mutation(authority, &view.operation, &ForgeDispatchAuthorization::Approval, &authority.cancellation).await;
                    self.publish_forge_approval_operation(operation_id)?;
                    return match result {
                        Ok(record) if matches!(record.state, ForgeMutationState::Failed | ForgeMutationState::Conflict) =>
                            Err(Failure::conflict("forge_write_failed", record.detail.unwrap_or_else(|| "The forge rejected this approved operation.".into()))),
                        Ok(_) => admitted(),
                        Err(_) if self.core().forge_mutation(operation_id)?.is_some_and(|record| matches!(record.state,ForgeMutationState::Dispatched|ForgeMutationState::Acknowledged|ForgeMutationState::Unknown)) => admitted(),
                        Err(error) => Err(error),
                    };
                },
                ForgeApprovalState::Consumed => return admitted(),
                ForgeApprovalState::Denied => return Err(Failure::conflict("forge_approval_denied", "The user denied this operation. Nothing was sent; do not propose it again unless the user asks.")),
                ForgeApprovalState::Cancelled | ForgeApprovalState::Revoked => return Err(Failure::conflict("forge_approval_revoked", "This operation's approval was cancelled or revoked. Nothing was sent.")),
            }
            tokio::select! {
                signal = changes.changed() => if signal.is_err() { return Err(changed()); },
                () = authority.cancellation.cancelled() => return Err(Failure::conflict("forge_approval_cancelled", "The requesting native call ended before a decision.")),
                () = tokio::time::sleep_until(deadline) => {},
            }
        }
    }

    /// A human decision leaves dispatch to the blocked proposal call when one is waiting.
    fn forge_write_waiting(&self, operation_id: &str) -> bool {
        self.forge_write_waiters.lock().contains(operation_id)
    }

    pub(crate) async fn decide_forge_approval(&self, user: &ForgeApprovalAuthority, answer: &ForgeApprovalAnswer) -> Result<ForgeApprovalRecord> {
        user.user(Scope::Operate)?;
        self.check_forge_approval_authority(user).await?;
        let approval = self.core().forge_approval(&answer.operation_id)?.ok_or_else(changed)?;
        self.check_forge_approval_owner(&approval.binding.owner).await?;
        user.user(Scope::Operate)?;
        Ok(self.core().forge_approval_decide(&user.owner, answer, now, || user.user(Scope::Operate).is_ok())?)
    }

    pub(crate) async fn read_forge_approval(&self, user: &ForgeApprovalAuthority, operation_id: &str) -> Result<ForgeApprovalView> {
        user.user(Scope::Read)?;
        self.check_forge_approval_authority(user).await?;
        let view = self.core().forge_approval_view(operation_id)?;
        if view.operation.identity.subject != user.owner.subject { return Err(denied()); }
        user.user(Scope::Read)?;
        Ok(view)
    }

    pub(crate) async fn list_forge_write_grants(&self, user: &ForgeApprovalAuthority, after: Option<&str>) -> Result<ForgeWriteGrantPage> {
        user.user(Scope::Read)?;
        self.check_forge_approval_authority(user).await?;
        user.user(Scope::Read)?;
        Ok(self.core().forge_write_grants_for_subject(&user.owner.subject, after)?)
    }

    /// Durable command ID supplies idempotent grant identity. Retrying cannot refill a budget.
    pub(crate) async fn issue_forge_write_grant(&self, user: &ForgeApprovalAuthority, command: &CommandId,
        request: &ForgeWriteGrantRequest) -> Result<ForgeWriteGrantRecord> {
        user.user(Scope::Admin)?;
        self.check_forge_approval_authority(user).await?;
        let grant_id = command.to_string();
        let approval = self.core().forge_approval(&request.operation_id)?.ok_or_else(changed)?;
        self.check_forge_approval_owner(&approval.binding.owner).await?;
        // Only Core's writer transaction decides source eligibility and derives scope.
        // This read supplies controller/machine observations, never mint authorization.
        Ok(self.core().forge_write_grant_issue(&grant_id, &user.owner, request, now, || user.user(Scope::Admin).is_ok())?)
    }

    pub(crate) async fn revoke_forge_write_grant(&self, user: &ForgeApprovalAuthority, grant_id: &str) -> Result<()> {
        user.user(Scope::Operate)?;
        self.check_forge_approval_authority(user).await?;
        user.user(Scope::Operate)?;
        Ok(self.core().forge_write_grant_revoke(&user.owner, grant_id, || user.user(Scope::Operate).is_ok())?)
    }

    pub(crate) async fn revoke_forge_approval(&self, user: &ForgeApprovalAuthority, operation_id: &str) -> Result<ForgeApprovalRecord> {
        user.user(Scope::Operate)?;
        self.check_forge_approval_authority(user).await?;
        user.user(Scope::Operate)?;
        Ok(self.core().forge_approval_revoke(&user.owner, operation_id, || user.user(Scope::Operate).is_ok())?)
    }

    /// Invoke only within the existing transport's final synchronous send hook. Native state
    /// is held through Core's atomic consume+claim; RPC lifetime is checked inside that commit.
    /// `expected` is the immutable record used to build the actual PreparedMutation.
    pub(crate) fn claim_forge_approval(&self, authority: &ForgeApprovalAuthority, expected: &ForgeMutationRecord,
        authorization: &ForgeDispatchAuthorization) -> Result<ForgeMutationRecord> {
        let consent = std::cell::RefCell::new(None);
        let ci_selection = self.forge_accounts().ci_triggers.claim_fence(&expected.identity).map_err(Failure::forge)?;
        self.with_live_forge_owner(authority, Scope::Operate, |current| {
            self.core().forge_approval_claim(expected, &authority.owner, authorization, now, || {
                if !current() || !ci_selection() { return false; }
                match self.release_file_consent_guard(&expected.identity) {
                    Ok(guard) => { *consent.borrow_mut() = Some(guard); true },
                    Err(_) => false,
                }
            })
        })
    }

    pub(crate) fn transition_owned_forge_mutation(&self, authority: &ForgeApprovalAuthority,
        expected: &ForgeMutationRecord, next: ForgeMutationState, evidence: Option<&ForgeMutationEvidence>,
        detail: Option<&str>) -> Result<ForgeMutationRecord> {
        self.with_live_forge_owner(authority, Scope::Read, |current|
            self.core().forge_approval_transition(&authority.owner, expected, next, evidence, detail, now(), current))
    }

    fn with_live_forge_owner(&self, authority: &ForgeApprovalAuthority, scope: Scope,
        action: impl FnOnce(&dyn Fn() -> bool) -> noli_core::Result<ForgeMutationRecord>) -> Result<ForgeMutationRecord> {
        authority.uncancelled()?;
        if authority.owner.server_id != self.identity().server_id { return Err(changed()); }
        match &authority.source {
            AuthoritySource::Proxy { .. } => Ok(action(&|| authority.uncancelled().is_ok())?),
            AuthoritySource::User { .. } => {
                authority.user(scope)?;
                Ok(action(&|| authority.user(scope).is_ok())?)
            },
            AuthoritySource::Native { supervisor } => {
                let supervisor = supervisor.upgrade().ok_or_else(changed)?;
                let ForgeMutationOwner::Native { binding_id, process_generation, .. } = &authority.owner.principal else { return Err(changed()); };
                let state = supervisor.state.lock();
                Ok(action(&|| authority.uncancelled().is_ok() && state.generation == *process_generation
                    && state.binding.as_ref().is_some_and(|binding| binding.as_str() == binding_id)
                    && state.live.process == ProcessState::Live && !state.starting && !state.branching)?)
            },
        }
    }

    pub(crate) fn prepare_forge_decomposition_step(&self, authority: &ForgeApprovalAuthority,
        parent: &ForgeMutationRecord, ordinal: usize, step: ForgeDecompositionStep,
        proposed: &ForgeMutationIdentity) -> Result<ForgeMutationRecord> {
        self.with_live_forge_owner(authority, Scope::Operate, |current|
            self.core().forge_decomposition_prepare_step(parent, &authority.owner, ordinal, step, proposed, now, current))
    }

    pub(crate) fn claim_forge_decomposition_step(&self, authority: &ForgeApprovalAuthority,
        parent: &ForgeMutationRecord, ordinal: usize, step: ForgeDecompositionStep,
        expected: &ForgeMutationRecord) -> Result<ForgeMutationRecord> {
        self.with_live_forge_owner(authority, Scope::Operate, |current|
            self.core().forge_decomposition_claim_step(parent, &authority.owner, ordinal, step, expected, now, current))
    }

    pub(crate) fn settle_forge_decomposition(&self, authority: &ForgeApprovalAuthority,
        parent: &ForgeMutationRecord) -> Result<ForgeMutationRecord> {
        self.with_live_forge_owner(authority, Scope::Read, |current|
            self.core().forge_decomposition_settle(parent, &authority.owner, now, current))
    }

    pub(crate) async fn inspect_native_forge_write(self: &Arc<Self>, authority: &ForgeApprovalAuthority,
        operation_id: &str) -> Result<ForgeApprovalView> {
        if !matches!(authority.source, AuthoritySource::Native { .. }) { return Err(status_denied()); }
        self.check_forge_approval_authority(authority).await?;
        let view = self.core().forge_approval_view(operation_id)?;
        if view.approval.binding.owner != authority.owner { return Err(status_denied()); }
        let selection = match &view.operation.identity.precondition { ForgeMutationPrecondition::ReviewCreation { selection } => Some(selection), _ => None };
        let client = self.approval_mutation_client(authority, selection, &authority.cancellation).await?;
        self.reconcile_owned_forge_mutation(authority, &client, view.operation.clone(), &authority.cancellation).await?;
        self.check_forge_approval_authority(authority).await?;
        self.task_progress_operation_changed(operation_id)?;
        self.core().forge_approval_view(operation_id).map_err(Into::into)
    }

    pub(crate) fn publish_forge_approval_operation(self: &Arc<Self>, operation_id: &str) -> Result<()> {
        let view = self.core().forge_approval_view(operation_id)?;
        self.task_progress_operation_changed(operation_id)?;
        let input = noli_core::forge_approvals::approval_input(view, now());
        if let Some(thread) = input.subject.thread_id() {
            let thread = noli_core::ThreadId::new(thread);
            self.core().decide(&thread, &[noli_core::DecidedEvent::ForgeApprovalProjected { input }])?;
        }
        self.publish_forge_approvals()
    }

    async fn dispatch_decided_forge_write(self: &Arc<Self>, user: &ForgeApprovalAuthority, caller: &crate::rpc::Caller,
        operation_id: &str, authorization: &ForgeDispatchAuthorization, cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        user.user(Scope::Operate)?;
        let view = self.read_forge_approval(user, operation_id).await?;
        if view.operation.state != ForgeMutationState::Prepared { return Ok(view.operation); }
        let result = match &view.operation.identity.owner {
            ForgeMutationOwner::Rpc { .. } => self.dispatch_forge_mutation(user, &view.operation, authorization, cancel).await,
            ForgeMutationOwner::Native { native_session_id, requester, .. } => {
                let thread = view.operation.identity.subject.thread_id().ok_or_else(changed)?;
                let mut native = self.native_forge_approval_authority_as(thread, self.supervisor(thread), &noli_protocol::NativeSessionId::new(native_session_id), requester.clone(), cancel).await?;
                native.dispatch_lifetime = caller.connection_lifetime().cloned();
                if native.dispatch_lifetime.is_none() || native.owner != view.approval.binding.owner { return Err(changed()); }
                self.dispatch_forge_mutation(&native, &view.operation, authorization, cancel).await
            },
        };
        self.publish_forge_approval_operation(operation_id)?;
        result
    }

    pub(crate) async fn answer_forge_approval(self: &Arc<Self>, thread: &str, request_id: &str,
        answer: ForgeApprovalAnswer, caller: &crate::rpc::Caller, cancel: &CancellationToken) -> Result<()> {
        if request_id != format!("forge-approval:{}", answer.operation_id) { return Err(denied()); }
        let route = self.core().forge_proxy_route(thread)?;
        if route.route.is_some() {
            let operation_id = answer.operation_id.clone();
            let response = self.invoke_user_forge_proxy(caller, thread, ForgeProxyAction::Decide { answer }, cancel).await?;
            if !matches!(response, ForgeProxyResponse::Decision(_)) { return Err(denied()); }
            let response = self.invoke_user_forge_proxy(caller, thread, ForgeProxyAction::Approval { operation_id }, cancel).await?;
            let ForgeProxyResponse::Approval(view) = response else { return Err(denied()); };
            let authority = self.user_forge_approval_authority(thread, caller, cancel).await?;
            let ForgeApprovalSubject::Remote { caller: original, .. } = &view.operation.identity.subject else { return Err(denied()); };
            match &original.principal {
                ForgeMutationOwner::Native { native_session_id, requester, .. } => {
                    let native = self.native_forge_approval_authority_as(thread, self.thread_supervisor(thread)?,
                        &noli_protocol::NativeSessionId::new(native_session_id), requester.clone(), cancel).await?;
                    self.check_forge_approval_authority(&authority).await?;
                    self.project_remote_forge_approval(&native, &route, view).await?;
                },
                ForgeMutationOwner::Rpc { .. } => self.project_remote_forge_approval(&authority, &route, view).await?,
            }
            return Ok(());
        }
        let user = self.user_forge_approval_authority(thread, caller, cancel).await?;
        let record = self.decide_forge_approval(&user, &answer).await?;
        self.publish_forge_approval_operation(&answer.operation_id)?;
        if matches!(record.state, ForgeApprovalState::Approved) && !self.forge_write_waiting(&answer.operation_id) {
            self.dispatch_decided_forge_write(&user, caller, &answer.operation_id, &ForgeDispatchAuthorization::Approval, cancel).await?;
        }
        Ok(())
    }

    pub(crate) async fn forge_approvals_request(self: &Arc<Self>, subject: ForgeApprovalSubject, caller: &crate::rpc::Caller,
        command: Option<&CommandId>, request: ForgeApprovalsRequest, cancel: &CancellationToken) -> Result<ForgeApprovalsResponse> {
        let user = self.user_subject_approval_authority(subject, caller, cancel).await?;
        let command = || command.ok_or_else(|| Failure::input("forge_command_missing", "This approval action requires its durable command ID."));
        match request {
            ForgeApprovalsRequest::Prepare { proposal } => Ok(ForgeApprovalsResponse::Approval(self.prepare_forge_approval(&user, command()?, proposal, now().saturating_add(60 * 60 * 1000)).await?)),
            ForgeApprovalsRequest::Read { operation_id } => Ok(ForgeApprovalsResponse::Approval(self.read_forge_approval(&user, &operation_id).await?)),
            ForgeApprovalsRequest::History { cursor } => {
                user.user(Scope::Read)?;
                Ok(ForgeApprovalsResponse::History(self.core().forge_approval_inputs(Some(&user.owner.subject), cursor.as_ref(), false, now())?))
            },
            ForgeApprovalsRequest::Decide { answer } => {
                let record = self.decide_forge_approval(&user, &answer).await?;
                self.publish_forge_approval_operation(&answer.operation_id)?;
                if record.state == ForgeApprovalState::Approved && !self.forge_write_waiting(&answer.operation_id) {
                    self.dispatch_decided_forge_write(&user, caller, &answer.operation_id, &ForgeDispatchAuthorization::Approval, cancel).await?;
                }
                Ok(ForgeApprovalsResponse::Decision(self.core().forge_approval(&answer.operation_id)?.ok_or_else(changed)?))
            },
            ForgeApprovalsRequest::ListGrants { after } => Ok(ForgeApprovalsResponse::Grants(self.list_forge_write_grants(&user, after.as_deref()).await?)),
            ForgeApprovalsRequest::IssueGrant { request } => {
                let grant = self.issue_forge_write_grant(&user, command()?, &request).await?;
                self.publish_forge_approval_operation(&request.operation_id)?;
                Ok(ForgeApprovalsResponse::Grant(grant))
            },
            ForgeApprovalsRequest::RevokeGrant { grant_id } => { self.revoke_forge_write_grant(&user, &grant_id).await?; self.publish_forge_approvals()?; Ok(ForgeApprovalsResponse::Revoked) },
            ForgeApprovalsRequest::Revoke { operation_id } => {
                let record = self.revoke_forge_approval(&user, &operation_id).await?;
                self.publish_forge_approval_operation(&operation_id)?;
                Ok(ForgeApprovalsResponse::Decision(record))
            },
            ForgeApprovalsRequest::Reconcile { operation_id } => {
                let view = self.read_forge_approval(&user, &operation_id).await?;
                let selection = match &view.operation.identity.precondition { ForgeMutationPrecondition::ReviewCreation { selection } => Some(selection), _ => None };
                let client = self.mutation_subject_client(&view.operation.identity.subject, selection, cancel).await?;
                let operation = self.reconcile_owned_forge_mutation(&user, &client, view.operation.clone(), cancel).await?;
                self.check_forge_approval_authority(&user).await?;
                // Reads of an unchanged Prepared/terminal operation must not replace
                // the consumer's source publication. Decisions and expiry publish separately.
                if operation != view.operation { self.publish_forge_approval_operation(&operation_id)?; }
                Ok(ForgeApprovalsResponse::Operation(operation))
            },
            ForgeApprovalsRequest::Dispatch { operation_id, authorization } =>
                Ok(ForgeApprovalsResponse::Operation(self.dispatch_decided_forge_write(&user, caller, &operation_id, &authorization, cancel).await?)),
        }
    }
}

#[cfg(test)]
#[path = "forge_approvals_tests.rs"]
mod tests;
