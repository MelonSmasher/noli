//! Explicit Mesh delegation. The owner alone constructs an authenticated forge client.
use std::{collections::HashMap, sync::{Arc, Weak}};
use noli_core::Core;
use noli_forge::{ForgeError, transport::{ApiRequest, ApiResponse, ForgeRequester}};
use noli_ui_api::*;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;
use crate::{forge_accounts::AuthorizedForgeClient, rpc::Caller, runtime::{Failure, Result, Runtime}};

fn denied() -> Failure { Failure::other(ErrorClass::Auth, "forge_proxy_denied", "This live peer, caller and operation are not authorized by the forge proxy grant.") }
fn now() -> i64 { crate::rpc::now_ms() }
fn native_tool_principal(caller: &ForgeApprovalOwner) -> Result<()> {
    if matches!(caller.principal, ForgeMutationOwner::Native { .. }) { return Ok(()); }
    Err(Failure::other(ErrorClass::Auth, "forge_proxy_tool_principal", "Only a native session can propose a host-tool forge write."))
}

type ActiveCalls = HashMap<String, HashMap<uuid::Uuid, CancellationToken>>;

/// Backstop for proxied-call source inputs with no local change signal: mesh
/// controller status and thread deletion. Budget:
/// at most one authority check and route read per in-flight call per period;
/// Mesh peer calls time out within this period, so most calls do none.
const PROXY_SOURCE_BACKSTOP: std::time::Duration = std::time::Duration::from_secs(30);

/// Resolves when `still_current` fails. A cancelled token resolves at once
/// without a check; a route change, a native owner change or the backstop runs
/// one check. Receivers are subscribed before the caller's initial validation.
async fn until_source_changed<F, Fut>(tokens: &[&CancellationToken], mut routes: tokio::sync::watch::Receiver<u64>,
    mut owners: Vec<tokio::sync::watch::Receiver<u64>>, backstop: std::time::Duration, mut still_current: F)
where F: FnMut() -> Fut, Fut: Future<Output = bool> {
    assert!(!tokens.is_empty(), "a proxied call always has its own authority token");
    let mut cancelled = futures::future::select_all(tokens.iter().map(|token| Box::pin(token.cancelled())));
    let mut routes_open = true;
    loop {
        tokio::select! {
            _ = &mut cancelled => return,
            changed = routes.changed(), if routes_open => { routes_open = changed.is_ok(); },
            () = any_owner_changed(&mut owners) => {},
            () = tokio::time::sleep(backstop) => {},
        }
        if !still_current().await { return; }
    }
}

/// A closed receiver (owner dropped) counts as one change and is then removed.
async fn any_owner_changed(owners: &mut Vec<tokio::sync::watch::Receiver<u64>>) {
    if owners.is_empty() { return std::future::pending().await; }
    let (result, index, rest) = futures::future::select_all(owners.iter_mut().map(|owner| Box::pin(owner.changed()))).await;
    drop(rest);
    if result.is_err() { owners.swap_remove(index); }
}

pub(crate) struct ForgeProxyState {
    active: Arc<Mutex<ActiveCalls>>,
    /// Bumped by every local route change; in-flight proxied calls recheck on it.
    routes: tokio::sync::watch::Sender<u64>,
}
impl Default for ForgeProxyState {
    fn default() -> Self { Self { active: Default::default(), routes: tokio::sync::watch::channel(0).0 } }
}

pub(crate) struct ForgeProxyReadGuard {
    runtime: Weak<Runtime>,
    authority: super::forge_approvals::ForgeApprovalAuthority,
    route: ForgeProxyRouteRecord,
    remote: Option<(ForgeProxyGrant, ForgeCacheContext)>,
}

impl ForgeProxyReadGuard {
    pub(crate) fn context(&self) -> Option<&ForgeCacheContext> {
        self.remote.as_ref().map(|(_, context)| context)
    }

    pub(crate) async fn ensure(&self, offline: bool, cancel: &CancellationToken) -> Result<()> {
        if cancel.is_cancelled() { return Err(denied()); }
        check_proxy_read_mode(&self.route, offline)?;
        let runtime = self.runtime.upgrade().ok_or_else(denied)?;
        runtime.check_proxy_source(&self.authority, &self.route).await?;
        let Some((grant, context)) = &self.remote else { return Ok(()); };
        let route = self.route.route.as_ref().ok_or_else(denied)?;
        if grant.owner_machine != route.owner_machine || grant.grant_id != route.grant_id
            || grant.scope.peer != self.authority.owner().machine_id
            || context.repository != route.repository || context.account != grant.scope.account
            || context.authorization_generation != grant.authorization_generation
            || context.origin_revision != grant.origin_revision { return Err(denied()); }
        let ForgeProxyResponse::Grant(current) = runtime.proxy_peer_request(&route.owner_machine,
            ForgeProxyRequest::InspectGrant { grant_id: route.grant_id.clone() }, cancel).await? else { return Err(denied()); };
        if current.revoked_ms.is_some() || current.grant != *grant { return Err(denied()); }
        runtime.check_proxy_source(&self.authority, &self.route).await
    }
}

fn check_proxy_read_mode(route: &ForgeProxyRouteRecord, offline: bool) -> Result<()> {
    if offline && route.route.is_some() {
        return Err(Failure::other(ErrorClass::Unavailable, "forge_proxy_offline", "This thread's forge proxy requires an online read; offline mode cannot use a local account instead."));
    }
    Ok(())
}

/// Not serializable and constructed only from an authenticated Mesh caller.
/// The common approval engine must hold this lease through final transport admission.
pub(crate) struct ForgeProxyLease {
    core: Arc<Core>,
    pub(crate) grant: ForgeProxyGrant,
    pub(crate) repository: ForgeRepositoryRef,
    pub(crate) operation: ForgeProxyOperation,
    pub(crate) caller: ForgeApprovalOwner,
    lifetime: CancellationToken,
    cancellation: CancellationToken,
    active: Arc<Mutex<ActiveCalls>>,
    id: uuid::Uuid,
}
impl ForgeProxyLease {
    /// Safe inside the common Core transaction; never reacquires its connection lock.
    pub(crate) fn is_live(&self) -> bool {
        !self.lifetime.is_cancelled() && !self.cancellation.is_cancelled()
    }
    pub(crate) fn ensure_current(&self) -> Result<()> {
        if !self.is_live() { return Err(denied()); }
        self.core.forge_proxy_authorize(&self.grant, &self.caller.machine_id, &self.repository, &self.operation, now())?;
        Ok(())
    }
    pub(crate) fn cancellation(&self) -> &CancellationToken { &self.cancellation }
    pub(crate) async fn cancelled(&self) {
        tokio::select! { _=self.lifetime.cancelled()=>{}, _=self.cancellation.cancelled()=>{} }
    }
}
impl Drop for ForgeProxyLease {
    fn drop(&mut self) {
        self.cancellation.cancel();
        let mut active = self.active.lock();
        if let Some(calls) = active.get_mut(&self.grant.grant_id) {
            calls.remove(&self.id);
            if calls.is_empty() { active.remove(&self.grant.grant_id); }
        }
    }
}

struct ProxyReadClient<'a> { lease: &'a ForgeProxyLease, client: AuthorizedForgeClient }
impl ForgeRequester for ProxyReadClient<'_> {
    fn origin(&self) -> &ForgeOrigin { self.client.origin() }
    fn native_account_evidence(&self, context: &ForgeCacheContext) -> std::result::Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>, ForgeError> {
        self.lease.ensure_current().map_err(|_| ForgeError::PermissionDenied("Forge proxy authority changed.".into()))?;
        self.client.native_account_evidence(context)
    }
    async fn request(&self, request: ApiRequest, cancel: &CancellationToken) -> std::result::Result<ApiResponse, ForgeError> {
        if request.is_mutation() { return Err(ForgeError::PermissionDenied("A read proxy cannot dispatch writes.".into())); }
        self.lease.ensure_current().map_err(|_| ForgeError::PermissionDenied("Forge proxy authority changed.".into()))?;
        let response = self.client.request(request, cancel).await?;
        self.lease.ensure_current().map_err(|_| ForgeError::PermissionDenied("Forge proxy authority changed before response adoption.".into()))?;
        Ok(response)
    }
}

impl Runtime {
    fn forge_proxy_admin(&self, caller: &Caller) -> Result<()> {
        if caller.mesh_peer.is_some() || caller.session_id.is_empty() || !caller.scopes.contains(&Scope::Admin)
            || caller.connection_lifetime().is_none() { return Err(denied()); }
        Ok(())
    }

    pub(crate) async fn forge_proxy_grant_create(&self, caller: &Caller, scope: ForgeProxyGrantRequest) -> Result<ForgeProxyGrantRecord> {
        self.forge_proxy_admin(caller)?;
        let status = self.reference_mesh_status().await?;
        let controller = status.controllers.iter().find(|controller| controller.controller_id == scope.peer
            && !controller.generation.is_empty()).ok_or_else(denied)?;
        if status.state != "online" { return Err(denied()); }
        let client = self.forge_accounts().client_for_origin(&scope.origin, &scope.account).await.map_err(Failure::forge)?;
        for repository in &scope.repositories {
            client.cache_context(repository).await.map_err(Failure::forge)?;
        }
        self.forge_proxy_admin(caller)?;
        client.ensure_current().await.map_err(Failure::forge)?;
        self.core().forge_proxy_issue(&ForgeProxyGrant {
            grant_id: uuid::Uuid::now_v7().to_string(), owner_server: self.identity.server_id.clone(),
            controller_generation: controller.generation.clone(),
            owner_machine: status.instance_id, scope, origin_revision: client.origin().revision,
            authorization_generation: client.authorization_generation(), created_ms: now(),
        }).map_err(Into::into)
    }

    pub(crate) fn forge_proxy_grant_revoke(&self, caller: &Caller, grant_id: &str) -> Result<ForgeProxyGrantRecord> {
        self.forge_proxy_admin(caller)?;
        // Registration and revocation take this lock in the same order before reading Core.
        let mut active = self.forge_proxy.active.lock();
        let record = self.core().forge_proxy_revoke(grant_id, now())?;
        if let Some(calls) = active.remove(grant_id) { for token in calls.into_values() { token.cancel(); } }
        Ok(record)
    }

    pub(crate) async fn forge_proxy_lease(&self, caller: &Caller, call: &ForgeProxyCall,
        source: &ForgeApprovalOwner, operation: ForgeProxyOperation, cancel: &CancellationToken) -> Result<ForgeProxyLease> {
        let peer = caller.mesh_peer.as_deref().ok_or_else(denied)?;
        let lifetime = caller.connection_lifetime().ok_or_else(denied)?.clone();
        if source.machine_id != peer || !caller.scopes.contains(&Scope::Read) || cancel.is_cancelled()
            || source.server_id.is_empty() || source.subject.thread_id().is_none_or(str::is_empty)
            || (source != &call.caller && call.original.as_ref() != Some(source)) { return Err(denied()); }
        if matches!(operation, ForgeProxyOperation::Write { .. }) && !caller.scopes.contains(&Scope::Operate) { return Err(denied()); }
        let status = self.reference_mesh_status().await?;
        let generation = status.controllers.iter().find(|controller| controller.controller_id == peer
            && !controller.generation.is_empty()).map(|controller| controller.generation.as_str()).ok_or_else(denied)?;
        if status.state != "online" || lifetime.is_cancelled() { return Err(denied()); }
        let mut active = self.forge_proxy.active.lock();
        if active.values().map(HashMap::len).sum::<usize>() >= 256
            || active.get(&call.grant_id).is_some_and(|calls| calls.len() >= 32) {
            return Err(Failure::unavailable("forge_proxy_busy"));
        }
        let grant = self.core().forge_proxy_grant(&call.grant_id)?.ok_or_else(denied)?.grant;
        if grant.owner_server != self.identity.server_id || grant.owner_machine != status.instance_id
            || grant.controller_generation != generation { return Err(denied()); }
        self.core().forge_proxy_authorize(&grant, peer, &call.repository, &operation, now())?;
        let cancellation = cancel.child_token();
        let id = uuid::Uuid::now_v7();
        active.entry(call.grant_id.clone()).or_default().insert(id, cancellation.clone());
        Ok(ForgeProxyLease { core: self.core().clone(), grant, repository: call.repository.clone(), operation,
            caller: source.clone(), lifetime, cancellation, active: self.forge_proxy.active.clone(), id })
    }

    pub(crate) async fn forge_proxy_operation(&self, caller: &Caller, call: &ForgeProxyCall,
        operation_id: &str, cancel: &CancellationToken) -> Result<ForgeMutationRecord> {
        let (grant_id, owner) = self.core().forge_proxy_provenance(operation_id)?.ok_or_else(denied)?;
        let source_human = matches!(&call.caller.principal, ForgeMutationOwner::Rpc { .. })
            && owner.server_id == call.caller.server_id && owner.machine_id == call.caller.machine_id
            && owner.subject == call.caller.subject;
        if grant_id != call.grant_id || (owner != call.caller && !source_human) { return Err(denied()); }
        let record = self.core().forge_mutation(operation_id)?.ok_or_else(denied)?;
        let operation = ForgeProxyOperation::Write { class: ForgeWriteClass::of(&record.identity.payload) };
        let lease = self.forge_proxy_lease(caller, call, &call.caller, operation, cancel).await?;
        if record.identity.context.repository != lease.repository || record.identity.actor.account != lease.grant.scope.account {
            return Err(denied());
        }
        lease.ensure_current()?;
        Ok(record)
    }

    pub(crate) async fn forge_proxy_read(&self, lease: &ForgeProxyLease, read: &ForgeIssueRead) -> Result<ForgeProxyIssues> {
        lease.ensure_current()?;
        let cancel = lease.cancellation();
        let work = async {
            let client = self.forge_accounts().client_for_origin(&lease.grant.scope.origin, &lease.grant.scope.account).await.map_err(Failure::forge)?;
            let context = client.cache_context(&lease.repository).await.map_err(Failure::forge)?;
            let client = ProxyReadClient { lease, client };
            let data = noli_forge::forge_issues::read(&client, &context, read, cancel).await.map_err(Failure::forge)?;
            lease.ensure_current()?;
            Ok(ForgeProxyIssues { grant: lease.grant.clone(), context, data })
        };
        let expiry = std::time::Duration::from_millis(lease.grant.scope.expires_ms.saturating_sub(now()).max(0) as u64);
        tokio::select! { biased;
            _ = lease.lifetime.cancelled() => { cancel.cancel(); Err(denied()) },
            _ = cancel.cancelled() => Err(denied()),
            _ = tokio::time::sleep(expiry) => { cancel.cancel(); Err(denied()) },
            result = work => result,
        }
    }

    pub(crate) async fn forge_proxy_inspect(&self, caller: &Caller, grant_id: &str) -> Result<ForgeProxyGrantRecord> {
        let peer = caller.mesh_peer.as_deref().ok_or_else(denied)?;
        caller.connection_lifetime().ok_or_else(denied)?;
        let record = self.core().forge_proxy_grant(grant_id)?.ok_or_else(denied)?;
        let status = self.reference_mesh_status().await?;
        if status.state != "online" || status.instance_id != record.grant.owner_machine
            || !status.controllers.iter().any(|controller| controller.controller_id == peer
                && controller.generation == record.grant.controller_generation) { return Err(denied()); }
        caller.connection_lifetime().ok_or_else(denied)?;
        let repository = record.grant.scope.repositories.first().ok_or_else(denied)?;
        let operation = record.grant.scope.operations.first().ok_or_else(denied)?;
        self.core().forge_proxy_authorize(&record.grant, peer, repository, operation, now())?;
        Ok(record)
    }

    async fn proxy_peer_request(&self, machine: &str, request: ForgeProxyRequest, cancel: &CancellationToken) -> Result<ForgeProxyResponse> {
        let response = self.gateway.replica()?.peer_call(machine, UiCommand::ForgeProxy { request }, cancel).await?;
        match response { UiCommandResult::ForgeProxy(response) => Ok(response), _ => Err(denied()) }
    }

    pub(crate) async fn set_forge_proxy_route(&self, caller: &Caller, thread: &str, route: Option<ForgeProxyRoute>,
        cancel: &CancellationToken) -> Result<ForgeProxyRouteRecord> {
        self.forge_proxy_admin(caller)?;
        self.summary(thread)?;
        if let Some(route) = &route {
            let ForgeProxyResponse::Grant(record) = self.proxy_peer_request(&route.owner_machine,
                ForgeProxyRequest::InspectGrant { grant_id: route.grant_id.clone() }, cancel).await? else { return Err(denied()); };
            if record.grant.owner_machine != route.owner_machine || !record.grant.scope.repositories.contains(&route.repository) {
                return Err(denied());
            }
        }
        self.forge_proxy_admin(caller)?;
        if cancel.is_cancelled() { return Err(denied()); }
        let record = self.core().forge_proxy_set_route(thread, route.as_ref())?;
        self.forge_proxy.routes.send_modify(|revision| *revision = revision.wrapping_add(1));
        Ok(record)
    }

    async fn check_proxy_source(&self, authority: &super::forge_approvals::ForgeApprovalAuthority,
        route: &ForgeProxyRouteRecord) -> Result<()> {
        self.check_forge_approval_authority(authority).await?;
        if authority.owner().subject.thread_id() != Some(route.thread_id.as_str())
            || self.core().forge_proxy_route(&route.thread_id)? != *route { return Err(denied()); }
        Ok(())
    }

    pub(super) async fn validate_remote_forge_approval(&self, source: &super::forge_approvals::ForgeApprovalAuthority,
        captured: &ForgeProxyRouteRecord, view: &ForgeApprovalView) -> Result<()> {
        self.check_proxy_source(source, captured).await?;
        let route = captured.route.as_ref().ok_or_else(denied)?;
        let ForgeApprovalSubject::Remote { grant, caller, repository } = &view.operation.identity.subject else { return Err(denied()); };
        let identity = &view.operation.identity;
        if caller.as_ref() != source.owner() || repository != &route.repository
            || grant.owner_machine != route.owner_machine || grant.grant_id != route.grant_id
            || grant.scope.peer != caller.machine_id || identity.actor.account != grant.scope.account
            || identity.context.repository != *repository || identity.context.account != grant.scope.account
            || identity.context.authorization_generation != grant.authorization_generation
            || identity.context.origin_revision != grant.origin_revision || identity.context.binding_generation.is_some()
            || view.approval.binding.owner.server_id != grant.owner_server
            || view.approval.binding.owner.machine_id != grant.owner_machine
            || view.approval.binding.owner.subject != identity.subject
            || view.approval.binding.owner.principal != caller.principal
            || identity.owner != caller.principal
            || !grant.scope.operations.contains(&ForgeProxyOperation::Write { class: ForgeWriteClass::of(&identity.payload) }) {
            return Err(denied());
        }
        let ForgeProxyResponse::Grant(current) = self.proxy_peer_request(&route.owner_machine,
            ForgeProxyRequest::InspectGrant { grant_id: route.grant_id.clone() }, source.cancellation()).await? else { return Err(denied()); };
        if current.revoked_ms.is_some() || current.grant != **grant { return Err(denied()); }
        self.check_proxy_source(source, captured).await
    }

    async fn invoke_proxy_source(&self, authority: &super::forge_approvals::ForgeApprovalAuthority,
        original: Option<&super::forge_approvals::ForgeApprovalAuthority>, route_record: &ForgeProxyRouteRecord,
        action: ForgeProxyAction, cancel: &CancellationToken) -> Result<ForgeProxyResponse> {
        // Subscribe before validating so a change during validation still wakes.
        let routes = self.forge_proxy.routes.subscribe();
        let owners = std::iter::once(authority).chain(original).filter_map(|authority| authority.native_owner_changes()).collect::<Vec<_>>();
        self.check_proxy_source(authority, route_record).await?;
        if let Some(original) = original { self.check_proxy_source(original, route_record).await?; }
        let route = route_record.route.as_ref().ok_or_else(denied)?;
        let cancellation = cancel.child_token();
        let _drop_cancel = cancellation.clone().drop_guard();
        let call = ForgeProxyCall { grant_id: route.grant_id.clone(), caller: authority.owner().clone(),
            original: original.map(|authority| authority.owner().clone()), repository: route.repository.clone(), request: action };
        // The connection or native call ending wakes at once, and a local route
        // change rechecks at once. Inputs without a local signal use the backstop;
        // the result is re-verified after the call anyway.
        let tokens: Vec<&CancellationToken> = std::iter::once(authority.cancellation()).chain(original.map(|original| original.cancellation())).collect();
        let changed = until_source_changed(&tokens, routes, owners, PROXY_SOURCE_BACKSTOP, || async {
            self.check_proxy_source(authority, route_record).await.is_ok()
                && match original { Some(original) => self.check_proxy_source(original, route_record).await.is_ok(), None => true }
        });
        let result = tokio::select! { biased;
            _ = changed => { cancellation.cancel(); return Err(denied()); },
            result = self.proxy_peer_request(&route.owner_machine, ForgeProxyRequest::Call { call }, &cancellation) => result?,
        };
        self.check_proxy_source(authority, route_record).await?;
        if let Some(original) = original { self.check_proxy_source(original, route_record).await?; }
        Ok(result)
    }

    pub(crate) async fn invoke_user_forge_proxy(self: &Arc<Self>, caller: &Caller, thread: &str,
        action: ForgeProxyAction, cancel: &CancellationToken) -> Result<ForgeProxyResponse> {
        let scope = match action {
            ForgeProxyAction::ReadIssues { .. } | ForgeProxyAction::Operation { .. } | ForgeProxyAction::Approval { .. } | ForgeProxyAction::WriteStatus { .. } => Scope::Read,
            _ => Scope::Operate,
        };
        // Host-tool intents come only from an authenticated native session.
        if !caller.scopes.contains(&scope) || matches!(action, ForgeProxyAction::ProposeTool { .. }) { return Err(denied()); }
        let authority = self.user_forge_approval_authority(thread, caller, cancel).await?;
        let route = self.core().forge_proxy_route(thread)?;
        let operation_id = match &action {
            ForgeProxyAction::Decide { answer } => Some(answer.operation_id.as_str()),
            ForgeProxyAction::Dispatch { operation_id, .. } | ForgeProxyAction::Reconcile { operation_id } => Some(operation_id.as_str()),
            _ => None,
        };
        let original = if let Some(operation_id) = operation_id {
            let response = self.invoke_proxy_source(&authority, None, &route,
                ForgeProxyAction::Operation { operation_id: operation_id.to_owned() }, cancel).await?;
            let ForgeProxyResponse::Operation(record) = response else { return Err(denied()); };
            if record.identity.operation_id != operation_id { return Err(denied()); }
            match &record.identity.owner {
                ForgeMutationOwner::Native { native_session_id, requester, .. } => {
                    let session = noli_protocol::NativeSessionId::new(native_session_id.clone());
                    let original = self.native_forge_approval_authority_as(thread, self.thread_supervisor(thread)?, &session, requester.clone(), cancel).await?;
                    if original.owner().principal != record.identity.owner { return Err(denied()); }
                    Some(original)
                },
                ForgeMutationOwner::Rpc { .. } => {
                    if authority.owner().principal != record.identity.owner { return Err(denied()); }
                    None
                },
            }
        } else { None };
        self.invoke_proxy_source(&authority, original.as_ref(), &route, action, cancel).await
    }

    pub(crate) fn forge_proxy_grant_list(&self, caller: &Caller, after: Option<&str>) -> Result<ForgeProxyResponse> {
        self.forge_proxy_admin(caller)?;
        let (grants, next) = self.core().forge_proxy_grants(after)?;
        Ok(ForgeProxyResponse::Grants { grants, next })
    }

    pub(crate) async fn forge_proxy_route_read(self: &Arc<Self>, caller: &Caller, thread: &str,
        cancel: &CancellationToken) -> Result<ForgeProxyRouteRecord> {
        if !caller.scopes.contains(&Scope::Read) { return Err(denied()); }
        let authority = self.user_forge_approval_authority(thread, caller, cancel).await?;
        let route = self.core().forge_proxy_route(thread)?;
        self.check_proxy_source(&authority, &route).await?;
        Ok(route)
    }

    pub(crate) async fn read_proxy_issues(self: &Arc<Self>, thread: &str, supervisor: Arc<super::Supervisor>,
        session: &noli_protocol::NativeSessionId, read: &ForgeIssueRead, offline: bool, cancel: &CancellationToken)
        -> Result<(ForgeProxyReadGuard, Option<ForgeIssueData>)> {
        let route = self.core().forge_proxy_route(thread)?;
        check_proxy_read_mode(&route, offline)?;
        let authority = self.native_forge_approval_authority(thread, supervisor, session, cancel).await?;
        let (remote, data) = if route.route.is_some() {
            let response = self.invoke_proxy_source(&authority, None, &route, ForgeProxyAction::ReadIssues { read: read.clone() }, cancel).await?;
            let ForgeProxyResponse::Issues(result) = response else { return Err(denied()); };
            (Some((result.grant, result.context)), Some(result.data))
        } else { (None, None) };
        let guard = ForgeProxyReadGuard { runtime: Arc::downgrade(self), authority, route, remote };
        guard.ensure(offline, cancel).await?;
        Ok((guard, data))
    }
}

#[cfg(test)]
#[path = "forge_proxy_tests.rs"]
mod tests;

impl Runtime {
    pub(crate) async fn forge_proxy_request(self: &Arc<Self>, caller: &Caller, request: ForgeProxyRequest,
        cancel: &CancellationToken) -> Result<ForgeProxyResponse> {
        match request {
            ForgeProxyRequest::Grant { scope } => Ok(ForgeProxyResponse::Grant(self.forge_proxy_grant_create(caller, scope).await?)),
            ForgeProxyRequest::Revoke { grant_id } => Ok(ForgeProxyResponse::Grant(self.forge_proxy_grant_revoke(caller, &grant_id)?)),
            ForgeProxyRequest::Grants { after } => self.forge_proxy_grant_list(caller, after.as_deref()),
            ForgeProxyRequest::SetRoute { thread_id, route } => Ok(ForgeProxyResponse::Route(self.set_forge_proxy_route(caller, &thread_id, route, cancel).await?)),
            ForgeProxyRequest::Route { thread_id } => Ok(ForgeProxyResponse::Route(self.forge_proxy_route_read(caller, &thread_id, cancel).await?)),
            ForgeProxyRequest::Invoke { thread_id, request } => self.invoke_user_forge_proxy(caller, &thread_id, request, cancel).await,
            ForgeProxyRequest::InspectGrant { grant_id } => Ok(ForgeProxyResponse::Grant(self.forge_proxy_inspect(caller, &grant_id).await?)),
            ForgeProxyRequest::Call { call } => self.accept_forge_proxy_call(caller, call, cancel).await,
        }
    }

    pub(crate) async fn invoke_native_forge_proxy(self: &Arc<Self>, authority: &super::forge_approvals::ForgeApprovalAuthority,
        action: ForgeProxyAction, cancel: &CancellationToken) -> Result<Option<ForgeProxyResponse>> {
        if !matches!(authority.owner().principal, ForgeMutationOwner::Native { .. })
            || !matches!(action, ForgeProxyAction::ProposeTool { .. } | ForgeProxyAction::Operation { .. } | ForgeProxyAction::Approval { .. } | ForgeProxyAction::WriteStatus { .. }) {
            return Err(denied());
        }
        let thread = authority.owner().subject.thread_id().ok_or_else(denied)?;
        let route = self.core().forge_proxy_route(thread)?;
        if route.route.is_none() { return Ok(None); }
        Ok(Some(self.invoke_proxy_source(authority, None, &route, action, cancel).await?))
    }

    async fn accept_forge_proxy_call(self: &Arc<Self>, caller: &Caller, call: ForgeProxyCall,
        cancel: &CancellationToken) -> Result<ForgeProxyResponse> {
        // A host-tool intent comes only from a native session; refuse it before any lease,
        // resolution or journal work.
        if matches!(call.request, ForgeProxyAction::ProposeTool { .. }) { native_tool_principal(&call.caller)?; }
        if let ForgeProxyAction::ReadIssues { read } = &call.request {
            if call.original.is_some() { return Err(denied()); }
            let lease = self.forge_proxy_lease(caller, &call, &call.caller, ForgeProxyOperation::ReadIssues, cancel).await?;
            return Ok(ForgeProxyResponse::Issues(self.forge_proxy_read(&lease, read).await?));
        }
        let record = match &call.request {
            ForgeProxyAction::Operation { operation_id } => {
                return Ok(ForgeProxyResponse::Operation(self.forge_proxy_operation(caller, &call, operation_id, cancel).await?));
            },
            ForgeProxyAction::Approval { operation_id } => {
                self.forge_proxy_operation(caller, &call, operation_id, cancel).await?;
                return Ok(ForgeProxyResponse::Approval(self.core().forge_approval_view(operation_id)?));
            },
            ForgeProxyAction::WriteStatus { operation_id } => {
                self.forge_proxy_operation(caller, &call, operation_id, cancel).await?;
                let status = self.project_forge_write_status(operation_id)?;
                self.forge_proxy_operation(caller, &call, operation_id, cancel).await?;
                return Ok(ForgeProxyResponse::WriteStatus(status));
            },
            ForgeProxyAction::Decide { answer } => Some(self.forge_proxy_operation(caller, &call, &answer.operation_id, cancel).await?),
            ForgeProxyAction::Dispatch { operation_id, .. } | ForgeProxyAction::Reconcile { operation_id } => {
                Some(self.forge_proxy_operation(caller, &call, operation_id, cancel).await?)
            },
            ForgeProxyAction::Propose { .. } | ForgeProxyAction::ProposeTool { .. } => None,
            ForgeProxyAction::ReadIssues { .. } => return Err(denied()),
        };
        let class = match (&call.request, &record) {
            (ForgeProxyAction::Propose { proposal, .. }, None) => ForgeWriteClass::of(&proposal.payload),
            // Owner-side resolution re-checks the class of the resolved payload.
            (ForgeProxyAction::ProposeTool { proposal, .. }, None) => proposal.class(),
            (_, Some(record)) => ForgeWriteClass::of(&record.identity.payload),
            _ => return Err(denied()),
        };
        let operation = ForgeProxyOperation::Write { class };
        let lease = Arc::new(self.forge_proxy_lease(caller, &call, &call.caller, operation, cancel).await?);
        let runtime = self.clone();
        let caller = caller.clone();
        // Dropping the RPC cancels native transport, not the service's journal finalization.
        let _cancel_on_drop = lease.cancellation.clone().drop_guard();
        tokio::spawn(async move {
            let expiry = std::time::Duration::from_millis(lease.grant.scope.expires_ms.saturating_sub(now()).max(0) as u64);
            let work = runtime.execute_forge_proxy_write(&caller, call, lease.clone(), record);
            tokio::pin!(work);
            tokio::select! { biased;
                _ = lease.lifetime.cancelled() => { lease.cancellation.cancel(); work.await },
                _ = lease.cancellation.cancelled() => work.await,
                _ = tokio::time::sleep(expiry) => { lease.cancellation.cancel(); work.await },
                result = &mut work => result,
            }
        }).await.map_err(|_| Failure::internal("forge_proxy_worker_ended", "The proxy outcome worker ended; read the durable operation before taking further action."))?
    }

    async fn execute_forge_proxy_write(self: &Arc<Self>, caller: &Caller, call: ForgeProxyCall,
        user_lease: Arc<ForgeProxyLease>, record: Option<ForgeMutationRecord>) -> Result<ForgeProxyResponse> {
        let original_lease = if let Some(record) = &record {
            let (grant_id, original) = self.core().forge_proxy_provenance(&record.identity.operation_id)?.ok_or_else(denied)?;
            if grant_id != call.grant_id { return Err(denied()); }
            if original == call.caller {
                if call.original.is_some() { return Err(denied()); }
                user_lease.clone()
            } else {
                if call.original.as_ref() != Some(&original)
                    || !matches!(original.principal, ForgeMutationOwner::Native { .. })
                    || !matches!(call.caller.principal, ForgeMutationOwner::Rpc { .. }) { return Err(denied()); }
                // This identity came from the live source authority in the authenticated Mesh
                // envelope. Journal provenance is only a comparison, never an authority factory.
                let captured = call.original.as_ref().ok_or_else(denied)?;
                Arc::new(self.forge_proxy_lease(caller, &call, captured, user_lease.operation.clone(), user_lease.cancellation()).await?)
            }
        } else {
            if call.original.is_some() { return Err(denied()); }
            user_lease.clone()
        };
        let client = self.forge_accounts().client_for_origin(&original_lease.grant.scope.origin,
            &original_lease.grant.scope.account).await.map_err(Failure::forge)?;
        let authority = self.proxy_forge_approval_authority(original_lease, client).await?;
        match call.request {
            ForgeProxyAction::Propose { command_id, proposal, expires_ms } => {
                Ok(ForgeProxyResponse::Approval(self.prepare_forge_approval(&authority,
                    &noli_core::CommandId::new(command_id), proposal, expires_ms).await?))
            },
            ForgeProxyAction::ProposeTool { command_id, proposal, expires_ms } => {
                native_tool_principal(&call.caller)?;
                Ok(ForgeProxyResponse::Approval(self.prepare_tool_forge_approval(&authority,
                    &noli_core::CommandId::new(command_id), proposal, expires_ms).await?))
            },
            ForgeProxyAction::Decide { answer } => {
                let user = self.proxy_user_forge_approval_authority(&authority, user_lease.clone()).await?;
                let decision = self.decide_forge_approval(&user, &answer).await?;
                if decision.state == ForgeApprovalState::Approved {
                    let dispatch = self.proxy_dispatch_forge_approval_authority(&authority, user_lease.clone()).await?;
                    self.dispatch_forge_mutation(&dispatch, &record.ok_or_else(denied)?,
                        &ForgeDispatchAuthorization::Approval, user_lease.cancellation()).await?;
                }
                Ok(ForgeProxyResponse::Decision(self.core().forge_approval(&answer.operation_id)?.ok_or_else(denied)?))
            },
            ForgeProxyAction::Dispatch { authorization, .. } => {
                let dispatch = self.proxy_dispatch_forge_approval_authority(&authority, user_lease.clone()).await?;
                Ok(ForgeProxyResponse::Operation(self.dispatch_forge_mutation(&dispatch, &record.ok_or_else(denied)?,
                    &authorization, user_lease.cancellation()).await?))
            },
            ForgeProxyAction::Reconcile { .. } => {
                let dispatch = self.proxy_dispatch_forge_approval_authority(&authority, user_lease.clone()).await?;
                let client = self.approval_mutation_client(&dispatch, None, user_lease.cancellation()).await?;
                Ok(ForgeProxyResponse::Operation(self.reconcile_owned_forge_mutation(&dispatch, &client,
                    record.ok_or_else(denied)?, user_lease.cancellation()).await?))
            },
            ForgeProxyAction::ReadIssues { .. } | ForgeProxyAction::Operation { .. } | ForgeProxyAction::Approval { .. } | ForgeProxyAction::WriteStatus { .. } => Err(denied()),
        }
    }
}
