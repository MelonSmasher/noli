//! CI action metadata and human-only nonsecret input policy. Sends use forge.approvals.
use std::sync::Arc;
use noli_forge::{ForgeError, ci_actions};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

const CI_TRIGGER_LIFETIME: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Machine-local, bounded transient human input. Neither the map nor the token is
/// serializable or replicated. Restart, disconnect, expiry and explicit revoke deny use.
#[derive(Default)]
pub(crate) struct CiTriggerSelections {
    entries: parking_lot::Mutex<std::collections::BTreeMap<String,Arc<CiTriggerSelection>>>,
}
struct CiTriggerSelection {
    context: ForgeCacheContext,
    subject: ForgeApprovalSubject,
    git_ref: String,
    sha: String,
    trigger_id: String,
    token: zeroize::Zeroizing<String>,
    session_id: String,
    lifetime: CancellationToken,
    controller: crate::forge_login::ForgeLoginController,
    revoked: std::sync::atomic::AtomicBool,
    created: std::time::Instant,
}
fn private_trigger_denied() -> ForgeError { ForgeError::PermissionDenied("Private CI trigger selection expired, was revoked, or belongs to another authority.".into()) }
fn trigger_selection_id(identity: &ForgeMutationIdentity) -> Option<&str> {
    match &identity.payload {
        ForgeMutationPayload::Ci {action:ForgeCiAction::TriggerPipeline {trigger:ForgeCiPipelineTrigger::PrivateToken {selection_id},..}} => Some(selection_id),
        _ => None,
    }
}
impl CiTriggerSelection {
    fn live(&self) -> bool { !self.revoked.load(std::sync::atomic::Ordering::Acquire) && self.created.elapsed() < CI_TRIGGER_LIFETIME && !self.lifetime.is_cancelled() && self.controller.is_current() }
    fn matches(&self, identity: &ForgeMutationIdentity) -> bool {
        self.live() && self.context == identity.context && self.subject == identity.subject
            && matches!(&identity.payload,ForgeMutationPayload::Ci {action:ForgeCiAction::TriggerPipeline {git_ref,sha,..}} if *git_ref == self.git_ref && *sha == self.sha)
    }
}
impl CiTriggerSelections {
    fn selection(&self, identity: &ForgeMutationIdentity) -> std::result::Result<Arc<CiTriggerSelection>,ForgeError> {
        let entries = self.entries.lock();
        let selected = trigger_selection_id(identity).and_then(|id| entries.get(id)).filter(|selected| selected.matches(identity)).ok_or_else(private_trigger_denied)?;
        Ok(selected.clone())
    }
    /// Snapshot before waiting for Core; the final transaction fence reads only
    /// cancellation state. Revocation never waits for database acquisition or fsync.
    pub(crate) fn claim_fence(&self, identity: &ForgeMutationIdentity) -> std::result::Result<impl FnOnce() -> bool + use<>,ForgeError> {
        let selection = trigger_selection_id(identity).map(|_| self.selection(identity)).transpose()?;
        Ok(move || selection.as_ref().is_none_or(|selection| selection.live()))
    }
}


impl Runtime {
    pub(super) fn prepare_owned_forge_mutation<'a>(&'a self, client: &'a super::forge_mutations::ScopedClient<'_>, identity: &'a ForgeMutationIdentity, cancel: &'a CancellationToken)
        -> std::pin::Pin<Box<impl Future<Output = Result<noli_forge::transport::ApiRequest>> + Send + 'a>> {
        // Both initial preparation and final-send revalidation poll deep provider
        // reads. Keep their state out of the dispatch and transport caller frames.
        Box::pin(async move {
            match &identity.payload {
                ForgeMutationPayload::Ci { .. } => {
                    let policy = self.forge_ci_input_policy(&identity.context)?;
                    if trigger_selection_id(identity).is_some() {
                        let service = self.forge_accounts();
                        let selection = service.ci_triggers.selection(identity).map_err(Failure::forge)?;
                        let prepared = noli_forge::mutations::prepare_ci_private(client,identity,&policy,&selection.trigger_id,&selection.token,cancel).await.map_err(Failure::forge)?;
                        service.ci_triggers.selection(identity).map_err(Failure::forge)?;
                        Ok(prepared.into_request())
                    } else {
                        noli_forge::mutations::prepare_ci(client,identity,&policy,cancel).await.map(|prepared| prepared.into_request()).map_err(Failure::forge)
                    }
                },
                ForgeMutationPayload::Release { .. } => self.prepare_release_request(client,identity,cancel).await,
                ForgeMutationPayload::Variables { .. } => self.prepare_variable_request(client,identity,cancel).await,
                ForgeMutationPayload::Distribution { .. } => self.prepare_distribution_request(client,identity,cancel).await,
                ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::UploadAttachment {..}} => self.prepare_issue_attachment_request(client,identity,cancel).await,
                _ => noli_forge::mutations::prepare(client,identity,cancel).await.map(|prepared| prepared.into_request()).map_err(Failure::forge),
            }
        })
    }
    /// Core is only a projection. Adopted native restrictions apply even if projection failed.
    pub(crate) fn forge_ci_input_policy(&self, context: &ForgeCacheContext) -> Result<ForgeCiInputPolicy> {
        self.native_settings.ci_input_policy(&context.repository, &context.account)
            .map_err(|message| Failure::conflict("forge_ci_policy_unavailable", message))
    }

    pub(crate) async fn forge_ci_actions_request(self: &Arc<Self>, owner: &ForgeReadOwner, caller: &crate::rpc::Caller, request: ForgeCiActionsRequest, cancel: &CancellationToken) -> Result<ForgeCiActionsResponse> {
        if caller.session_id.is_empty() || !caller.scopes.contains(&Scope::Read) { return Err(Failure::forge(ForgeError::PermissionDenied("This session cannot inspect CI actions.".into()))); }
        self.forge_ci_action_options_request(owner, request, cancel).await
    }

    /// Native agent reads already carry their authenticated session and repository lease.
    pub(super) fn forge_ci_action_options_request<'a>(self: &'a Arc<Self>, owner: &'a ForgeReadOwner, request: ForgeCiActionsRequest, cancel: &'a CancellationToken)
        -> std::pin::Pin<Box<impl Future<Output = Result<ForgeCiActionsResponse>> + Send + 'a>> {
        Box::pin(async move {
        let authority = self.forge_read_authority(owner).await?;
        let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let policy = self.forge_ci_input_policy(&context)?;
        let response = match request {
            request @ (ForgeCiActionsRequest::Schedules { .. } | ForgeCiActionsRequest::Schedule { .. } | ForgeCiActionsRequest::SchedulePipelines { .. }) => noli_forge::ci_schedules::read(&client,&context,&request,policy.clone(),cancel).await.map_err(Failure::forge)?,
            ForgeCiActionsRequest::Inspect { selection,workflow_id } => ci_actions::action_options(&client,&context,&selection,workflow_id.as_deref(),policy.clone(),cancel).await.map_err(Failure::forge)?,
            ForgeCiActionsRequest::Config {git_ref,sha,mode} => {
                let mut response = ci_actions::action_options(&client,&context,&ForgeCiSelection::default(),None,policy.clone(),cancel).await.map_err(Failure::forge)?;
                response.config = Some(ci_actions::config(&client,&context,&git_ref,&sha,mode,cancel).await.map_err(Failure::forge)?);
                response
            },
        };
        self.ensure_forge_read_authority(owner,&authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("CI action inspection cancelled.".into()))); }
        if self.forge_ci_input_policy(&context)? != policy { return Err(Failure::conflict("forge_ci_policy_changed","CI input settings changed during inspection.")); }
        Ok(response)
        })
    }

    pub(crate) fn forge_ci_trigger_request<'a>(self: &'a Arc<Self>, caller: &'a crate::rpc::Caller, request: ForgeAccountsRequest, cancel: &'a CancellationToken)
        -> std::pin::Pin<Box<impl Future<Output = Result<ForgeAccountsResponse>> + Send + 'a>> {
        Box::pin(async move {
        if caller.session_id.is_empty() || caller.mesh_peer.is_some() || !caller.forge_controller.as_ref().is_some_and(|controller| self.forge_logins.controller_current(controller).is_ok())
            || !caller.scopes.contains(&Scope::Admin) || caller.connection_lifetime().is_none() {
            return Err(Failure::forge(ForgeError::PermissionDenied("Private CI trigger tokens require a live authenticated local human administrator.".into())));
        }
        let service = self.forge_accounts();
        match request {
            ForgeAccountsRequest::SelectCiTrigger {repository,subject,git_ref,sha,trigger_id,token} => {
                let token = zeroize::Zeroizing::new(token.0);
                let client = service.client_for_repository(&repository).await.map_err(Failure::forge)?;
                let context = client.cache_context(&repository).await.map_err(Failure::forge)?;
                let owner = match &subject {
                    ForgeApprovalSubject::Thread {thread_id} => ForgeReadOwner::Thread {thread_id:thread_id.clone()},
                    ForgeApprovalSubject::RepositoryHuman {repository:selected} if *selected == repository => ForgeReadOwner::Repository {repository:repository.clone(),account:context.account.clone()},
                    _ => return Err(Failure::forge(private_trigger_denied())),
                };
                let authority = self.forge_read_authority(&owner).await?;
                if authority.repository != repository { return Err(Failure::forge(private_trigger_denied())); }
                let policy = self.forge_ci_input_policy(&context)?;
                let options = ci_actions::action_options(&client,&context,&ForgeCiSelection::default(),None,policy.clone(),cancel).await.map_err(Failure::forge)?;
                let selection_id = uuid::Uuid::new_v4().to_string();
                let action = ForgeCiAction::TriggerPipeline {git_ref:git_ref.clone(),sha:sha.clone(),variables:Default::default(),inputs:Default::default(),trigger:ForgeCiPipelineTrigger::PrivateToken {selection_id:selection_id.clone()}};
                // Preflight reads verify account ownership, ref and native trigger. Never send here.
                ci_actions::prepare_private_trigger(&client,&context,&options.target,&action,&policy,&trigger_id,&client.acting_identity().user_id,&token,cancel).await.map_err(Failure::forge)?;
                self.ensure_forge_read_authority(&owner,&authority).await?;
                client.ensure_current().await.map_err(Failure::forge)?;
                if cancel.is_cancelled() || caller.connection_lifetime().is_none() || !caller.forge_controller.as_ref().is_some_and(|controller| self.forge_logins.controller_current(controller).is_ok()) { return Err(Failure::forge(private_trigger_denied())); }
                let mut entries = service.ci_triggers.entries.lock();
                entries.retain(|_,selection| selection.live());
                if entries.len() >= 16 { return Err(Failure::input("forge_ci_selection_full","Revoke an existing private CI token selection before selecting another.")); }
                entries.insert(selection_id.clone(),Arc::new(CiTriggerSelection {context,subject,git_ref,sha,trigger_id,token,session_id:caller.session_id.clone(),lifetime:caller.connection_lifetime().ok_or_else(||Failure::forge(private_trigger_denied()))?.clone(),controller:caller.forge_controller.clone().ok_or_else(||Failure::forge(private_trigger_denied()))?,revoked:std::sync::atomic::AtomicBool::new(false),created:std::time::Instant::now()}));
                Ok(ForgeAccountsResponse::SelectCiTrigger {selection_id,expires_ms:crate::reactor::now_ms() + CI_TRIGGER_LIFETIME.as_millis() as i64})
            },
            ForgeAccountsRequest::RevokeCiTrigger {selection_id} => {
                let mut entries = service.ci_triggers.entries.lock();
                if entries.get(&selection_id).is_some_and(|selection| selection.session_id != caller.session_id) { return Err(Failure::forge(private_trigger_denied())); }
                if let Some(selection) = entries.remove(&selection_id) { selection.revoked.store(true,std::sync::atomic::Ordering::Release); }
                Ok(ForgeAccountsResponse::RevokeCiTrigger)
            },
            _ => Err(Failure::input("forge_ci_selection_request","Select a private CI trigger token operation.")),
        }
        })
    }
}

#[cfg(test)]
#[path = "../../noli-forge/tests/ci_native.rs"]
mod ci_provider;

#[cfg(test)]
#[path = "forge_native_write_tests.rs"]
mod native_write_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::{collections::BTreeMap, sync::atomic::Ordering, time::Duration};
    use noli_core::CommandId;
    use crate::{native_settings::NativeSettingsStore, runtime::{RuntimeConfig, ServerIdentity}};

    fn policy() -> ForgeCiInputPolicy {
        ForgeCiInputPolicy { workflow_inputs: BTreeMap::new(), pipeline_variables: BTreeMap::from([("MODE".into(), vec!["safe".into()])]) }
    }

    async fn change(store: &NativeSettingsStore, key: &PreferenceKey, scope: PreferenceScope,
        change: PreferenceChange) -> PreferencesApply {
        PreferencesApply { expected: store.preferences_snapshot().await.unwrap().revision, scope,
            edits: vec![PreferenceEdit { key: key.clone(), change }] }
    }

    async fn prepare(runtime: &Arc<Runtime>, caller: &crate::rpc::Caller, target: &ForgeResourceHandle) -> Result<ForgeApprovalView> {
        let response = Box::pin(runtime.forge_approvals_request(
            ForgeApprovalSubject::RepositoryHuman { repository: target.repository_ref() }, caller, Some(&CommandId::generate()),
            ForgeApprovalsRequest::Prepare { proposal: ForgeWriteProposal { target: target.clone(),
                payload: ForgeMutationPayload::Ci { action: ForgeCiAction::TriggerPipeline { git_ref: "topic".into(), sha: ci_provider::SHA.into(), variables: BTreeMap::from([("MODE".into(), "safe".into())]), inputs: Default::default(), trigger: Default::default() } }, precondition: ForgeMutationPrecondition::Ci } }, &CancellationToken::new())).await?;
        let ForgeApprovalsResponse::Approval(view) = response else { panic!("missing actual approval"); };
        Ok(view)
    }

    async fn approve(runtime: &Arc<Runtime>, caller: &crate::rpc::Caller, view: &ForgeApprovalView) -> Result<ForgeApprovalsResponse> {
        Box::pin(runtime.forge_approvals_request(
            ForgeApprovalSubject::RepositoryHuman { repository: view.operation.identity.context.repository.clone() },
            caller, Some(&CommandId::generate()), ForgeApprovalsRequest::Decide { answer: ForgeApprovalAnswer {
                operation_id: view.operation.identity.operation_id.clone(), digest: view.approval.binding.digest.clone(),
                decision: ForgeApprovalDecision::Approve { destructive_confirmation: None },
            } }, &CancellationToken::new())).await
    }

    async fn select_private(runtime: &Arc<Runtime>, caller: &crate::rpc::Caller, target: &ForgeResourceHandle) -> Result<String> {
        let response = runtime.forge_ci_trigger_request(caller,ForgeAccountsRequest::SelectCiTrigger {
            repository:target.repository_ref(),subject:ForgeApprovalSubject::RepositoryHuman {repository:target.repository_ref()},
            git_ref:"topic".into(),sha:ci_provider::SHA.into(),trigger_id:"88".into(),token:ForgeTokenInput(ci_provider::actions::PRIVATE_TRIGGER_TOKEN.into()),
        },&CancellationToken::new()).await?;
        let ForgeAccountsResponse::SelectCiTrigger {selection_id,..} = response else { panic!("missing private selection") };
        Ok(selection_id)
    }
    async fn prepare_private(runtime: &Arc<Runtime>, caller: &crate::rpc::Caller, target: &ForgeResourceHandle, selection_id: &str) -> Result<ForgeApprovalView> {
        let response = Box::pin(runtime.forge_approvals_request(ForgeApprovalSubject::RepositoryHuman {repository:target.repository_ref()},caller,Some(&CommandId::generate()),
            ForgeApprovalsRequest::Prepare {proposal:ForgeWriteProposal {target:target.clone(),precondition:ForgeMutationPrecondition::Ci,
                payload:ForgeMutationPayload::Ci {action:ForgeCiAction::TriggerPipeline {git_ref:"topic".into(),sha:ci_provider::SHA.into(),variables:BTreeMap::from([("MODE".into(),"safe".into())]),inputs:Default::default(),trigger:ForgeCiPipelineTrigger::PrivateToken {selection_id:selection_id.into()}}}}},&CancellationToken::new())).await?;
        let ForgeApprovalsResponse::Approval(view) = response else { panic!("missing private approval") };
        Ok(view)
    }

    fn still_unclaimed(runtime: &Runtime, view: &ForgeApprovalView, expected:ForgeMutationState) {
        let record = runtime.core().forge_mutation(&view.operation.identity.operation_id).unwrap().unwrap();
        assert_eq!(record.state, expected, "unsent mutation: {:?}", record.detail);
        assert_eq!(runtime.core().forge_approval(&view.operation.identity.operation_id).unwrap().unwrap().state, ForgeApprovalState::Approved);
    }

    /// Run the actual Runtime/transport/provider with private state and no inherited credentials.
    #[tokio::test]
    async fn adopted_ci_restrictions_block_preparation_and_final_send() {
        const ROOT: &str = "NOLI_CI_AUTHORITY_TEST_ROOT";
        let Some(root) = std::env::var_os(ROOT).map(std::path::PathBuf::from) else {
            let directory = tempfile::tempdir().unwrap();
            let name = format!("{}::adopted_ci_restrictions_block_preparation_and_final_send", module_path!().split_once("::").unwrap().1);
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            crate::test_support::isolated_env(&mut child, directory.path());
            child.args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"]).env(ROOT, directory.path()).kill_on_drop(true);
            let output = tokio::time::timeout(Duration::from_secs(360), child.output()).await.expect("isolated CI regression timed out").unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            assert!(String::from_utf8_lossy(&output.stdout).contains("CI_NATIVE_AUTHORITY_REGRESSION_OK"), "child must run actual scenario");
            return;
        };
        let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
        ci_provider::actions::enable(&provider);
        let runtime = Runtime::new(Arc::new(noli_core::Core::open(&root.join("core.sqlite")).unwrap()), RuntimeConfig {
            identity: ServerIdentity { server_id: "ci-authority-test".into(), server_version: "test".into(), started_ms: 0 },
            data_dir: root.clone(), host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: Some("/nonexistent/ci-test-agent".into()), path: None }),
            omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(root.join("secrets.json"))), live: Arc::new(|_, _| {}),
        }).unwrap();
        runtime.register_forge_ca_policy(provider.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&provider.origin).unwrap();
        let cancel = CancellationToken::new();
        let account = runtime.forge_accounts().connect_token(&provider.origin.id, zeroize::Zeroizing::new(ci_provider::TOKEN.into()), ForgeCredentialScope::ThisMachine, &cancel).await.unwrap();
        let repository = provider.context().repository;
        let target = ForgeResourceHandle { origin: repository.origin.clone(), account: account.id.clone(), repository: repository.id.clone(),
            kind: ForgeResourceKind::Repository, resource: ForgeResourceId::Gitlab { id: "71".into(), number: None }, web_url: format!("{}/group/repo", provider.origin.web_base) };
        runtime.core().put_forge_repository(&ForgeRepository { repository: repository.clone(), path: "group/repo".into(),
            web_url: target.web_url.clone(), default_branch: Some("topic".into()), upstream: None, fetched_ms: 1 }, None, provider.origin.revision).unwrap();
        runtime.forge_accounts().bind_repository(&repository, &account.id).unwrap();
        let project_path = root.join("project");
        std::fs::create_dir(&project_path).unwrap();
        let remote = format!("{}/group/repo.git", provider.origin.web_base);
        let mut identity = noli_forge::identity_from_url("origin", &remote, std::slice::from_ref(&provider.origin)).unwrap();
        identity.stable = Some(repository.id.clone());
        let project = noli_core::ProjectId::new("ci-authority-project");
        runtime.core().apply(None, &CommandId::generate(), vec![
            noli_core::DecidedEvent::ProjectAdded { project_id: project.clone(), name: "CI authority fixture".into(),
                path: project_path.display().to_string(), is_git: true, default_branch: Some("topic".into()) },
            noli_core::DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(identity.clone()) },
        ], vec![]).unwrap();
        runtime.core().bind_forge_remote(&noli_core::ForgeRemoteBinding { project_id: project,
            remote: identity.remote.clone(), direction: noli_core::ForgeRemoteDirection::Fetch,
            locator_key: identity.key.clone(), origin: repository.origin.clone(), stable: Some(repository.id.clone()) }).unwrap();
        let tokens = Arc::new(crate::auth::NoTokens);
        let auth = crate::auth::Authenticator::new(noli_platform::user::UserId::current().unwrap(), tokens.clone());
        let grant = auth.authenticate(&crate::listener::PeerIdentity { transport: crate::listener::Transport::UnixSocket,
            user: Some(noli_platform::user::UserId::current().unwrap()), description: "isolated CI controller".into() }, None, 100).unwrap();
        let sessions = crate::rpc::Sessions::new(tokens);
        let session = sessions.open(&grant, "CI authority".into(), 100);
        let forge_session = runtime.forge_logins.open_session(&session.revoked).unwrap();
        let caller = crate::rpc::Caller { session_id: session.id.clone(), scopes: grant.scopes, mesh_peer: None,
            lifetime: Some(session.revoked.clone()), forge_controller: Some(forge_session.controller()) };
        let key = PreferenceKey::CiInputPolicy { repository: repository.clone(), account: account.id.clone() };
        let allow = PreferenceChange::Set(PreferenceValue::CiInputPolicy(policy()));
        let deny = PreferenceChange::Set(PreferenceValue::CiInputPolicy(ForgeCiInputPolicy::default()));
        runtime.apply_preferences(change(&runtime.native_settings, &key, PreferenceScope::ThisMachine, allow.clone()).await).await.unwrap();
        let old = prepare(&runtime, &caller, &target).await.unwrap();
        let context = old.operation.identity.context.clone();
        let request = change(&runtime.native_settings, &key, PreferenceScope::ThisMachine, deny.clone()).await;
        runtime.native_settings.persist_fault.store(2, Ordering::SeqCst);
        assert!(runtime.apply_preferences(request).await.is_err(), "durably adopted deny must report its real post-persist error");
        assert!(runtime.core().settings().unwrap().0.ci_input_policies.iter().any(|binding| binding.repository == repository && binding.account == account.id && binding.policy == policy()), "Core must still contain the obsolete allow");
        assert!(runtime.native_settings.preferences_snapshot().await.unwrap().pending);
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), ForgeCiInputPolicy::default());
        let inspected = runtime.forge_ci_actions_request(&ForgeReadOwner::Repository { repository: repository.clone(), account: account.id.clone() }, &caller,
            ForgeCiActionsRequest::Inspect { selection: ForgeCiSelection { git_ref: Some("topic".into()), sha: Some(ci_provider::SHA.into()), ..Default::default() }, workflow_id: None }, &cancel).await.unwrap();
        assert_eq!(inspected.policy, ForgeCiInputPolicy::default());
        assert!(prepare(&runtime, &caller, &target).await.is_err(), "new preparation must reject an adopted restriction");
        assert!(approve(&runtime, &caller, &old).await.is_err(), "preexisting approval must not use stale Core policy");
        still_unclaimed(&runtime, &old,ForgeMutationState::Failed);
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
        assert!(provider.actions.writes.lock().is_empty());
        runtime.reconcile_preferences().await.unwrap();
        assert!(!runtime.native_settings.preferences_snapshot().await.unwrap().pending);
        assert!(prepare(&runtime, &caller, &target).await.is_err(), "repair must retain the deny");

        // Establish one signed peer baseline. These are actual native envelopes, not injected Core rows.
        let peer = NativeSettingsStore::open(&root.join("peer"), "ci-peer".into()).unwrap();
        peer.preferences_migrate(None).await.unwrap();
        runtime.native_settings.authorize("mesh-peer".into(), peer.identity().await.unwrap(), "fleet".into(), "Peer".into(), true).await.unwrap();
        peer.authorize("mesh-runtime".into(), runtime.native_settings.identity().await.unwrap(), "fleet".into(), "Runtime".into(), true).await.unwrap();
        peer.preferences_apply(change(&peer, &key, PreferenceScope::Fleet, allow.clone()).await).await.unwrap();
        runtime.native_settings.merge_from("mesh-peer", peer.encode_for("mesh-runtime").await.unwrap()).await.unwrap();

        for received in [false, true] {
            let local = if received { PreferenceChange::Inherit } else { allow.clone() };
            runtime.apply_preferences(change(&runtime.native_settings, &key, PreferenceScope::ThisMachine, local).await).await.unwrap();
            let view = prepare(&runtime, &caller, &target).await.unwrap();
            let initial = provider.pause("/repository/commits/topic");
            let send = { let runtime = runtime.clone(); let caller = caller.clone(); let view = view.clone();
                tokio::spawn(async move { approve(&runtime, &caller, &view).await }) };
            tokio::time::timeout(Duration::from_secs(30), initial.entered.notified()).await.unwrap();
            // Pause the SECOND ref read: transport's final preparation, after admission.
            let final_read = provider.pause("/repository/commits/topic");
            initial.release.notify_one();
            tokio::time::timeout(Duration::from_secs(30), final_read.entered.notified()).await.unwrap();
            if received {
                peer.preferences_apply(change(&peer, &key, PreferenceScope::Fleet, deny.clone()).await).await.unwrap();
                runtime.native_settings.merge_from("mesh-peer", peer.encode_for("mesh-runtime").await.unwrap()).await.unwrap();
            } else {
                let request = change(&runtime.native_settings, &key, PreferenceScope::ThisMachine, deny.clone()).await;
                runtime.native_settings.persist_fault.store(2, Ordering::SeqCst);
                assert!(runtime.apply_preferences(request).await.is_err());
            }
            assert!(runtime.core().settings().unwrap().0.ci_input_policies.iter().any(|binding| binding.repository == repository && binding.account == account.id && binding.policy == policy()), "held send must face actual projection lag");
            assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), ForgeCiInputPolicy::default());
            final_read.release.notify_one();
            let error = tokio::time::timeout(Duration::from_secs(30), send).await.unwrap().unwrap().unwrap_err();
            assert!(error.to_string().contains("CI input permission changed after approval admission"), "must reach final synchronous policy comparison: {error}");
            still_unclaimed(&runtime, &view,ForgeMutationState::Conflict);
            assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
            assert!(provider.actions.writes.lock().is_empty());
            runtime.reconcile_preferences().await.unwrap();
        }

        // Restoring permission must allow one actual provider effect, not merely preparation.
        runtime.apply_preferences(change(&runtime.native_settings, &key, PreferenceScope::ThisMachine, allow).await).await.unwrap();
        let recovered = prepare(&runtime, &caller, &target).await.unwrap();
        assert!(matches!(approve(&runtime, &caller, &recovered).await.unwrap(), ForgeApprovalsResponse::Decision(approval) if approval.state == ForgeApprovalState::Consumed));
        assert_eq!(runtime.core().forge_mutation(&recovered.operation.identity.operation_id).unwrap().unwrap().state, ForgeMutationState::Acknowledged);
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 1);
        let writes = provider.actions.writes.lock();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].1, serde_json::json!({"ref":"topic","variables":[{"key":"MODE","value":"safe","variable_type":"env_var"}]}));
        drop(writes);

        // A peer/controller and the generic Runtime route cannot introduce token material.
        let mut remote = caller.clone(); remote.mesh_peer = Some("paired-controller".into());
        assert!(select_private(&runtime,&remote,&target).await.is_err());
        assert!(runtime.forge_accounts_request(ForgeAccountsRequest::SelectCiTrigger {repository:repository.clone(),subject:ForgeApprovalSubject::RepositoryHuman {repository:repository.clone()},git_ref:"topic".into(),sha:ci_provider::SHA.into(),trigger_id:"88".into(),token:ForgeTokenInput(ci_provider::actions::PRIVATE_TRIGGER_TOKEN.into())}).await.is_err());

        // Revoke is local and completes while native preflight is gated. The final
        // dispatch fence must not consume approval or send with the captured token.
        let selection = select_private(&runtime,&caller,&target).await.unwrap();
        let view = prepare_private(&runtime,&caller,&target,&selection).await.unwrap();
        let secret = ci_provider::actions::PRIVATE_TRIGGER_TOKEN;
        assert!(!serde_json::to_string(&view).unwrap().contains(secret));
        assert!(!format!("{view:?}").contains(secret));
        let initial = provider.pause("/triggers/88");
        let mut pending = {let runtime=runtime.clone();let caller=caller.clone();let view=view.clone();tokio::spawn(async move {approve(&runtime,&caller,&view).await})};
        tokio::time::timeout(Duration::from_secs(30),initial.entered.notified()).await.unwrap();
        let final_read = provider.pause("/triggers/88"); initial.release.notify_one();
        // Admission keeps the real 60-request/minute actor budget. This larger
        // scenario may cross its window before the final preflight starts.
        tokio::select! {
            result = &mut pending => panic!("Private dispatch ended before final token revalidation: {result:?}"),
            result = tokio::time::timeout(noli_forge::transport::TransportConfig::default().request_timeout,final_read.entered.notified()) => result.unwrap(),
        }
        tokio::time::timeout(Duration::from_secs(1),runtime.forge_ci_trigger_request(&caller,ForgeAccountsRequest::RevokeCiTrigger {selection_id:selection.clone()},&cancel)).await.unwrap().unwrap();
        final_read.release.notify_one();
        assert!(tokio::time::timeout(Duration::from_secs(30),pending).await.unwrap().unwrap().is_err());
        // Revocation may be seen by token lookup or by the final claim fence.
        // Both must durably close the unsent operation without consuming approval.
        let revoked = runtime.core().forge_approval_view(&view.operation.identity.operation_id).unwrap();
        assert!(matches!(revoked.operation.state, ForgeMutationState::Failed | ForgeMutationState::Conflict),
            "revoked token must not leave a prepared or dispatched write: {:?}", revoked.operation);
        assert_eq!(revoked.approval.state, ForgeApprovalState::Approved);
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst),1);
        assert!(prepare_private(&runtime,&caller,&target,&selection).await.is_err());

        // Gate the actual SQLite writer after snapshotting the selection fence.
        // Concurrent revocation must never wait for Core acquisition or fsync.
        let selection = select_private(&runtime,&caller,&target).await.unwrap();
        let view = prepare_private(&runtime,&caller,&target,&selection).await.unwrap();
        let service = runtime.forge_accounts();
        let fence = service.ci_triggers.claim_fence(&view.operation.identity).unwrap();
        let authority = runtime.user_subject_approval_authority(view.operation.identity.subject.clone(),&caller,&cancel).await.unwrap();
        runtime.decide_forge_approval(&authority,&ForgeApprovalAnswer {operation_id:view.operation.identity.operation_id.clone(),digest:view.approval.binding.digest.clone(),decision:ForgeApprovalDecision::Approve {destructive_confirmation:None}}).await.unwrap();
        let writer = rusqlite::Connection::open(root.join("core.sqlite")).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (entered, waiting) = std::sync::mpsc::sync_channel(1);
        let (completed, completion) = std::sync::mpsc::sync_channel(1);
        let claimed = { let runtime=runtime.clone(); let view=view.clone(); std::thread::spawn(move || {
            entered.send(()).unwrap();
            let result = runtime.core().forge_approval_claim(&view.operation,authority.owner(),&ForgeDispatchAuthorization::Approval,crate::reactor::now_ms,fence);
            completed.send(result).unwrap();
        }) };
        waiting.recv_timeout(Duration::from_secs(1)).unwrap();
        let revoked = tokio::time::timeout(Duration::from_secs(1),runtime.forge_ci_trigger_request(&caller,ForgeAccountsRequest::RevokeCiTrigger {selection_id:selection.clone()},&cancel)).await;
        let still_waiting = completion.try_recv().is_err();
        // Always release the gated writer before reporting a failed assertion.
        writer.execute_batch("ROLLBACK").unwrap();
        assert!(revoked.unwrap().is_ok(),"Revocation must not wait for Core durability");
        assert!(still_waiting,"The claim must wait behind the real SQLite writer");
        assert!(completion.recv_timeout(Duration::from_secs(5)).unwrap().is_err(),"Revocation must reject the in-transaction fence");
        claimed.join().unwrap();
        still_unclaimed(&runtime,&view,ForgeMutationState::Prepared);
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst),1);

        // Disconnect and changed exact refs cannot reuse a private capability.
        let mut disconnected = caller.clone(); disconnected.lifetime = Some(CancellationToken::new());
        let disconnected_selection = select_private(&runtime,&disconnected,&target).await.unwrap();
        disconnected.lifetime.as_ref().unwrap().cancel();
        assert!(prepare_private(&runtime,&caller,&target,&disconnected_selection).await.is_err());
        let selection = select_private(&runtime,&caller,&target).await.unwrap();
        let view = prepare_private(&runtime,&caller,&target,&selection).await.unwrap();
        let service = runtime.forge_accounts();
        let mut wrong = view.operation.identity.clone();
        if let ForgeMutationPayload::Ci {action:ForgeCiAction::TriggerPipeline {sha,..}} = &mut wrong.payload { *sha = "2".repeat(40); }
        assert!(service.ci_triggers.selection(&wrong).is_err());
        let mut wrong = view.operation.identity.clone(); wrong.context.authorization_generation += 1;
        assert!(service.ci_triggers.selection(&wrong).is_err());
        assert!(matches!(approve(&runtime,&caller,&view).await.unwrap(),ForgeApprovalsResponse::Decision(approval) if approval.state == ForgeApprovalState::Consumed));
        let stored = runtime.core().forge_mutation(&view.operation.identity.operation_id).unwrap().unwrap();
        assert_eq!(stored.state,ForgeMutationState::Acknowledged);
        assert!(!serde_json::to_string(&stored).unwrap().contains(secret));
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst),2);
        {
            let mut entries = service.ci_triggers.entries.lock();
            let selected = Arc::get_mut(entries.get_mut(&selection).unwrap()).unwrap();
            selected.created = std::time::Instant::now() - CI_TRIGGER_LIFETIME;
        }
        assert!(service.ci_triggers.selection(&view.operation.identity).is_err(),"Expired private capabilities must not authorize another claim");
        let live_selection = select_private(&runtime,&caller,&target).await.unwrap();
        let live_view = prepare_private(&runtime,&caller,&target,&live_selection).await.unwrap();
        drop(forge_session);
        assert!(service.ci_triggers.selection(&live_view.operation.identity).is_err(),"Retaining a cloned controller must not retain its real human connection authority");
        assert!(select_private(&runtime,&caller,&target).await.is_err());
        runtime.shutdown().await;
        println!("CI_NATIVE_AUTHORITY_REGRESSION_OK");
    }
}
