use super::*;

fn setup() -> (tempfile::TempDir, Arc<Core>, ForgeProxyGrant, NativeForgeAccount) {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open(&dir.path().join("state.db")).unwrap());
    let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId("https://git.example".into()), provider: ForgeKind::Gitlab,
        web_base: "https://git.example".into(), rest_base: "https://git.example/api/v4".into(),
        graphql_base: None, ca_policy: None, revision: 1 };
    core.put_forge_origin(&origin).unwrap();
    let account = NativeForgeAccount { id: ForgeAccountId(uuid::Uuid::now_v7().to_string()), origin: origin.id.clone(),
        user_id: "17".into(), login: "owner-machine-only".into(), method: ForgeAuthMethod::ScopedToken,
        scopes: vec!["api".into()], installations: vec![], verified_ms: 1, scope: ForgeCredentialScope::ThisMachine,
        state: ForgeAccountState::Ready, source_machine: None, authorization_generation: 1, installation_access: Vec::new(), app_install_url: None };
    core.compare_exchange_forge_account(None, &account).unwrap();
    let repository = ForgeRepositoryRef { origin: origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "123".into() } };
    let grant = ForgeProxyGrant { grant_id: uuid::Uuid::now_v7().to_string(), owner_server: "owner-server".into(),
        controller_generation: "pairing-generation-1".into(),
        owner_machine: "a".repeat(64), scope: ForgeProxyGrantRequest { peer: "b".repeat(64), origin: origin.id,
            account: account.id.clone(), repositories: vec![repository], operations: vec![ForgeProxyOperation::ReadIssues,
                ForgeProxyOperation::Write { class: ForgeWriteClass::Comment }], expires_ms: now() + 60_000 },
        origin_revision: 1, authorization_generation: 1, created_ms: now() - 1 };
    core.forge_proxy_issue(&grant).unwrap();
    (dir, core, grant, account)
}
fn authorize(core: &Core, grant: &ForgeProxyGrant) -> noli_core::Result<()> {
    core.forge_proxy_authorize(grant, &grant.scope.peer, &grant.scope.repositories[0], &ForgeProxyOperation::ReadIssues, now())
}

#[test]
fn forge_proxy_exact_peer_repository_account_origin_and_class() {
    let (_dir, core, grant, _) = setup();
    authorize(&core, &grant).unwrap();
    assert!(core.forge_proxy_authorize(&grant, &"c".repeat(64), &grant.scope.repositories[0], &ForgeProxyOperation::ReadIssues, now()).is_err());
    let mut repository = grant.scope.repositories[0].clone();
    repository.id = StableRepositoryId::Gitlab { project_id: "124".into() };
    assert!(core.forge_proxy_authorize(&grant, &grant.scope.peer, &repository, &ForgeProxyOperation::ReadIssues, now()).is_err());
    for class in [ForgeWriteClass::Merge, ForgeWriteClass::Close, ForgeWriteClass::Release, ForgeWriteClass::Ci, ForgeWriteClass::Delete] {
        assert!(core.forge_proxy_authorize(&grant, &grant.scope.peer, &grant.scope.repositories[0], &ForgeProxyOperation::Write { class }, now()).is_err());
    }
    for mutate in [0, 1, 2, 3] {
        let mut altered = grant.clone();
        match mutate {
            0 => altered.scope.account = ForgeAccountId("other-account".into()),
            1 => altered.scope.origin = ForgeOriginId("https://other.example".into()),
            2 => altered.authorization_generation += 1,
            _ => altered.origin_revision += 1,
        }
        assert!(authorize(&core, &altered).is_err());
    }
}

#[test]
fn forge_proxy_revocation_survives_restart_and_cannot_be_reissued() {
    let (dir, core, grant, account) = setup();
    let first = core.forge_proxy_revoke(&grant.grant_id, now()).unwrap();
    assert_eq!(core.forge_proxy_revoke(&grant.grant_id, now() + 1).unwrap(), first);
    assert!(authorize(&core, &grant).is_err());
    assert!(core.forge_proxy_issue(&grant).is_err());
    drop(core);
    let reopened = Core::open(&dir.path().join("state.db")).unwrap();
    assert!(authorize(&reopened, &grant).is_err());
    assert_eq!(reopened.forge_account(&account.id).unwrap(), Some(account));
    assert_eq!(reopened.forge_proxy_grant(&grant.grant_id).unwrap(), Some(first));
}

#[test]
fn forge_proxy_expiry_and_credential_generation_fail_closed() {
    let (_dir, core, grant, account) = setup();
    for time in [grant.created_ms - 1, grant.scope.expires_ms, grant.scope.expires_ms + 1] {
        assert!(core.forge_proxy_authorize(&grant, &grant.scope.peer, &grant.scope.repositories[0], &ForgeProxyOperation::ReadIssues, time).is_err());
    }
    let mut replacement = account.clone(); replacement.authorization_generation += 1;
    core.compare_exchange_forge_account(Some(&account), &replacement).unwrap();
    assert!(authorize(&core, &grant).is_err());
    replacement.state = ForgeAccountState::Revoked;
    replacement.authorization_generation += 1;
    let current = core.forge_account(&account.id).unwrap().unwrap();
    core.compare_exchange_forge_account(Some(&current), &replacement).unwrap();
    assert!(authorize(&core, &grant).is_err());
}

#[test]
fn forge_proxy_origin_change_does_not_follow_new_endpoint() {
    let (_dir, core, grant, _) = setup();
    let mut origin = core.forge_origin(&grant.scope.origin).unwrap().unwrap();
    origin.revision += 1; origin.rest_base = "https://git.example/new-api".into();
    core.put_forge_origin(&origin).unwrap();
    assert!(authorize(&core, &grant).is_err());
}

#[test]
fn forge_proxy_peer_loss_and_queue_revocation_invalidate_captured_lease() {
    let (_dir, core, grant, _) = setup();
    let lifetime = CancellationToken::new();
    let cancellation = CancellationToken::new();
    let lease = ForgeProxyLease { core: core.clone(), repository: grant.scope.repositories[0].clone(),
        operation: ForgeProxyOperation::ReadIssues, caller: ForgeApprovalOwner { server_id: "caller-server".into(),
            machine_id: grant.scope.peer.clone(), subject: ForgeApprovalSubject::Thread { thread_id: "caller-thread".into() }, controller: None,
            principal: ForgeMutationOwner::Rpc { session_id: "actual-rpc-session".into() } },
        grant: grant.clone(), lifetime: lifetime.clone(), cancellation, active: Arc::default(), id: uuid::Uuid::now_v7() };
    lease.ensure_current().unwrap();
    lifetime.cancel();
    assert!(lease.ensure_current().is_err());
    core.forge_proxy_revoke(&grant.grant_id, now()).unwrap();
    assert!(authorize(&core, &grant).is_err());
}

#[test]
fn forge_proxy_dto_rejects_token_raw_url_and_caller_scope_injection() {
    let (_dir, _core, grant, _) = setup();
    let value = serde_json::to_value(&grant.scope).unwrap();
    for key in ["token", "credential", "headers", "url", "authorization", "caller"] {
        let mut injected = value.clone(); injected[key] = serde_json::json!("leak-canary");
        assert!(serde_json::from_value::<ForgeProxyGrantRequest>(injected).is_err());
    }
    assert!(!serde_json::to_string(&grant).unwrap().contains("leak-canary"));
    let caller_dir = tempfile::tempdir().unwrap();
    let caller = Core::open(&caller_dir.path().join("caller.db")).unwrap();
    assert!(caller.forge_accounts().unwrap().is_empty());
}

#[test]
fn forge_proxy_malformed_or_unbounded_grants_are_rejected() {
    let (_dir, core, grant, _) = setup();
    for case in 0..6 {
        let mut altered = grant.clone(); altered.grant_id = uuid::Uuid::now_v7().to_string();
        match case {
            0 => altered.scope.peer = "not-a-mesh-identity".into(),
            1 => altered.scope.repositories.clear(),
            2 => altered.scope.operations.clear(),
            3 => altered.scope.expires_ms = altered.created_ms,
            4 => altered.scope.repositories.push(altered.scope.repositories[0].clone()),
            _ => altered.scope.operations.push(altered.scope.operations[0].clone()),
        }
        assert!(core.forge_proxy_issue(&altered).is_err());
    }
}

#[test]
fn forge_proxy_route_clear_and_reselect_cannot_revive_old_context() {
    use noli_core::{CommandId, DecidedEvent, ThreadId};
    let (dir, core, grant, _) = setup();
    let thread = ThreadId::generate();
    core.apply(Some(&thread), &CommandId::generate(), vec![DecidedEvent::ThreadCreated {
        project_id: None, title: "Credentialless caller".into(),
        workspace: Workspace { kind: WorkspaceKind::Temporary, path: dir.path().to_str().unwrap().into(), branch: None, base: None },
        settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AlwaysAsk,
            model: None, thinking: None, profile: None },
    }], vec![]).unwrap();
    let absent = core.forge_proxy_route(thread.as_str()).unwrap();
    assert!(absent.route.is_none());
    assert!(check_proxy_read_mode(&absent, true).is_ok());
    let route = ForgeProxyRoute { owner_machine: grant.owner_machine.clone(), grant_id: grant.grant_id.clone(),
        repository: grant.scope.repositories[0].clone() };
    let selected = core.forge_proxy_set_route(thread.as_str(), Some(&route)).unwrap();
    assert_eq!(core.forge_proxy_set_route(thread.as_str(), Some(&route)).unwrap(), selected);
    assert!(check_proxy_read_mode(&selected, false).is_ok());
    assert!(check_proxy_read_mode(&selected, true).is_err());
    let cleared = core.forge_proxy_set_route(thread.as_str(), None).unwrap();
    assert!(cleared.revision > selected.revision);
    assert!(cleared.route.is_none());
    assert_ne!(cleared, absent, "A local cursor retains the absence epoch.");
    let restored = core.forge_proxy_set_route(thread.as_str(), Some(&route)).unwrap();
    assert!(restored.revision > cleared.revision);
    assert_ne!(restored, selected);
    let reopened = Core::open(&dir.path().join("state.db")).unwrap();
    assert_eq!(reopened.forge_proxy_route(thread.as_str()).unwrap(), restored);
}

#[test]
fn forge_proxy_public_records_never_copy_machine_secret_store() {
    use crate::secrets::{FileStore, SecretStore};
    let (owner_dir, core, grant, account) = setup();
    let caller_dir = tempfile::tempdir().unwrap();
    let owner_secrets = FileStore::new(owner_dir.path().join("owner-secrets.json"));
    let caller_secrets = FileStore::new(caller_dir.path().join("caller-secrets.json"));
    let key = crate::forge_accounts::secret_key(&account.id);
    let canary = "owner-only-proxy-token-canary";
    owner_secrets.set(&key, canary).unwrap();
    assert_eq!(owner_secrets.get(&key).unwrap().as_deref(), Some(canary));
    let records = core.forge_proxy_grants(None).unwrap().0;
    let encoded = serde_json::to_vec(&records).unwrap();
    assert!(!String::from_utf8(encoded).unwrap().contains(canary));
    assert!(caller_secrets.get(&key).unwrap().is_none());
    core.forge_proxy_revoke(&grant.grant_id, now()).unwrap();
    assert_eq!(owner_secrets.get(&key).unwrap().as_deref(), Some(canary), "Proxy revocation does not rewrite account sync policy or remove the owner's credential");
}

#[path = "../../noli-forge/tests/native_mutations.rs"]
mod native;

fn native_lease(fixture: &native::Fixture) -> (tempfile::TempDir, ForgeProxyLease) {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open(&dir.path().join("owner.db")).unwrap());
    core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().unwrap(), fixture.pem.as_bytes()).unwrap();
    core.put_forge_origin(&fixture.origin).unwrap();
    let identity = fixture.identity(0).unwrap();
    let account = NativeForgeAccount { id: identity.actor.account.clone(), origin: fixture.origin.id.clone(),
        user_id: identity.actor.user_id.clone(), login: identity.actor.login.clone(), method: ForgeAuthMethod::ScopedToken,
        scopes: vec!["api".into()], installations: vec![], verified_ms: 1, scope: ForgeCredentialScope::ThisMachine,
        state: ForgeAccountState::Ready, source_machine: None, authorization_generation: 1, installation_access: Vec::new(), app_install_url: None };
    core.compare_exchange_forge_account(None, &account).unwrap();
    let repository = identity.target.repository_ref();
    let operation = ForgeProxyOperation::Write { class: ForgeWriteClass::Comment };
    let grant = ForgeProxyGrant { grant_id: uuid::Uuid::now_v7().to_string(), owner_server: "owner-server".into(),
        owner_machine: "a".repeat(64), controller_generation: "pairing-generation-1".into(),
        scope: ForgeProxyGrantRequest { peer: "b".repeat(64), origin: fixture.origin.id.clone(), account: account.id,
            repositories: vec![repository.clone()], operations: vec![operation.clone()], expires_ms: now() + 60_000 },
        origin_revision: fixture.origin.revision, authorization_generation: 1, created_ms: now() - 1 };
    core.forge_proxy_issue(&grant).unwrap();
    let lease = ForgeProxyLease { core, grant, repository, operation,
        caller: ForgeApprovalOwner { server_id: "caller-server".into(), machine_id: "b".repeat(64),
            subject: ForgeApprovalSubject::Thread { thread_id: "caller-thread".into() }, controller: None,
            principal: ForgeMutationOwner::Rpc { session_id: "actual-fixture-rpc-session".into() } },
        lifetime: CancellationToken::new(), cancellation: CancellationToken::new(), active: Arc::default(), id: uuid::Uuid::now_v7() };
    (dir, lease)
}

fn native_comment() -> ApiRequest {
    ApiRequest::mutation(noli_forge::transport::MutationMethod::Post, "repos/group/repo/issues/17/comments",
        Some(serde_json::to_vec(&serde_json::json!({"body":"Exact delegated native test comment"})).unwrap()))
}

#[tokio::test]
async fn forge_proxy_revoke_and_peer_loss_after_transport_admission_send_nothing() {
    for peer_loss in [false, true] {
        let fixture = native::Fixture::start(ForgeKind::Github).await.unwrap();
        let (_dir, lease) = native_lease(&fixture);
        let client = fixture.client().unwrap();
        let entered = tokio::sync::Notify::new();
        let release = tokio::sync::Notify::new();
        let cancel = CancellationToken::new();
        let send = client.request_with_before_send(native_comment(), &cancel, || async {
            entered.notify_one();
            release.notified().await;
            lease.ensure_current().map_err(|_| ForgeError::PermissionDenied("Proxy authority changed before send.".into()))
        });
        let revoke = async {
            entered.notified().await;
            if peer_loss { lease.lifetime.cancel(); }
            else { lease.core.forge_proxy_revoke(&lease.grant.grant_id, now()).unwrap(); }
            release.notify_one();
        };
        let (sent, ()) = tokio::join!(send, revoke);
        assert!(matches!(sent, Err(ForgeError::PermissionDenied(_))));
        assert_eq!(fixture.state.lock().effects, 0);
        assert!(fixture.state.lock().comments.is_empty());
    }
}

#[tokio::test]
async fn forge_proxy_uncertain_native_send_is_not_retried_or_rolled_back_on_revoke() {
    let fixture = native::Fixture::start(ForgeKind::Github).await.unwrap();
    let (_dir, lease) = native_lease(&fixture);
    let client = fixture.client().unwrap();
    let cancel = CancellationToken::new();
    fixture.drop_response.store(true, std::sync::atomic::Ordering::SeqCst);
    let sent = client.request_with_before_send(native_comment(), &cancel, || async {
        lease.ensure_current().map_err(|_| ForgeError::PermissionDenied("Proxy authority changed before send.".into()))
    }).await;
    assert!(matches!(sent, Err(ForgeError::UnknownOutcome(_))));
    assert_eq!(fixture.state.lock().effects, 1);
    assert_eq!(fixture.state.lock().comments.len(), 1);
    lease.core.forge_proxy_revoke(&lease.grant.grant_id, now()).unwrap();
    let denied = client.request_with_before_send(native_comment(), &cancel, || async {
        lease.ensure_current().map_err(|_| ForgeError::PermissionDenied("Proxy authority changed before send.".into()))
    }).await;
    assert!(matches!(denied, Err(ForgeError::PermissionDenied(_))));
    assert_eq!(fixture.state.lock().effects, 1);
    assert_eq!(fixture.state.lock().comments.len(), 1);
}

#[test]
fn full_write_status_wire_is_read_scoped_and_requires_its_operation_id() {
    let request = ForgeProxyAction::WriteStatus { operation_id: "retained-operation".into() };
    let serialized = serde_json::to_value(&request).unwrap();
    assert_eq!(serialized, serde_json::json!({"action":"write_status","operation_id":"retained-operation"}));
    assert_eq!(serde_json::from_value::<ForgeProxyAction>(serialized).unwrap(), request);
    assert!(serde_json::from_value::<ForgeProxyAction>(serde_json::json!({"action":"write_status"})).is_err());
    let command = UiCommand::ForgeProxy { request: ForgeProxyRequest::Invoke { thread_id: "source-thread".into(), request } };
    assert_eq!(command.meta().scope, Scope::Read);
    assert_eq!(command.meta().effect, Effect::Ephemeral);
}

#[tokio::test(start_paused = true)]
async fn proxied_call_source_is_event_driven_with_a_sparse_backstop() {
    let checks = std::sync::atomic::AtomicUsize::new(0);
    let count = || checks.load(std::sync::atomic::Ordering::SeqCst);
    let check = || async { checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst); true };
    let (routes, _) = tokio::sync::watch::channel(0u64);
    let (owner, _) = tokio::sync::watch::channel(0u64);
    let (connection, original) = (CancellationToken::new(), CancellationToken::new());
    let tokens = [&connection, &original];
    let watching = until_source_changed(&tokens, routes.subscribe(), vec![owner.subscribe()], PROXY_SOURCE_BACKSTOP, check);
    tokio::pin!(watching);
    // Ten idle seconds of a held call: no authority check and no route read.
    assert!(tokio::time::timeout(std::time::Duration::from_secs(10), &mut watching).await.is_err());
    assert_eq!(count(), 0);
    // A local route change rechecks immediately, once.
    routes.send_modify(|revision| *revision += 1);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(1), &mut watching).await.is_err());
    assert_eq!(count(), 1);
    // The native owner stopping or being replaced rechecks immediately, once.
    owner.send_replace(1);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(1), &mut watching).await.is_err());
    assert_eq!(count(), 2);
    // Inputs without a signal are rechecked once per backstop period.
    assert!(tokio::time::timeout(PROXY_SOURCE_BACKSTOP, &mut watching).await.is_err());
    assert_eq!(count(), 3);
    // Dropping the owner wakes once; the closed receiver does not spin.
    drop(owner);
    assert!(tokio::time::timeout(std::time::Duration::from_secs(1), &mut watching).await.is_err());
    assert_eq!(count(), 4);
    // Cancellation resolves at once, without a check.
    let started = tokio::time::Instant::now();
    original.cancel();
    watching.await;
    assert_eq!(started.elapsed(), std::time::Duration::ZERO);
    assert_eq!(count(), 4);
    // A failed source check also resolves.
    let fresh = CancellationToken::new();
    until_source_changed(&[&fresh], routes.subscribe(), Vec::new(), PROXY_SOURCE_BACKSTOP, || async { false }).await;
}

/// A runtime with one live thread on a fake adapter, and its supervisor's owner watch.
async fn live_owner(dir: &std::path::Path) -> (Arc<Runtime>, Arc<noli_adapter_fake::FakeAgent>, String, tokio::sync::watch::Receiver<u64>) {
    use noli_ui_api as ui;
    let agent = Arc::new(noli_adapter_fake::FakeAgent::new());
    let factory = agent.clone();
    let runtime = Runtime::with_factory(Arc::new(Core::open(&dir.join("owner.db")).unwrap()), crate::runtime::RuntimeConfig {
        identity: crate::runtime::ServerIdentity { server_id: "owner-wake".into(), server_version: "test".into(), started_ms: 0 },
        data_dir: dir.into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
        omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(dir.join("secrets.json"))), live: Arc::new(|_, _| {}),
    }, Arc::new(move |_| factory.clone())).unwrap();
    let settings = ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::AgentDefault, model: None, thinking: None, profile: None };
    let ui::UiCommandResult::ThreadsCreate(thread) = runtime.execute(ui::UiCommand::ThreadsCreate { project_id: None, title: None, worktree: false, base: None, settings }).await.unwrap() else { panic!("thread") };
    let sup = runtime.supervisor(&thread.id);
    let mut owner = sup.ownership();
    runtime.send(&thread.id, "hello".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            owner.changed().await.unwrap();
            if runtime.live(&thread.id).process == ui::ProcessState::Live && sup.state.lock().binding.is_some() { break; }
        }
    }).await.expect("launch and activation publish ownership changes");
    let _ = owner.borrow_and_update();
    (runtime, agent, thread.id, owner)
}

#[tokio::test]
async fn native_owner_wake_fires_on_real_binding_invalidation() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, agent, thread, mut owner) = live_owner(dir.path()).await;
    // An unasked session switch invalidates the binding inside the live process.
    agent.push_event(noli_protocol::AgentEvent::BindingCreated { session: noli_protocol::NativeSessionId::new("unasked-session"), replaces: None });
    let sup = runtime.supervisor(&thread);
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            owner.changed().await.unwrap();
            if sup.state.lock().binding.is_none() { break; }
        }
    }).await.expect("binding invalidation wakes the owner watch");
    assert!(runtime.supervisor(&thread).state.lock().binding.is_none());
    assert_eq!(runtime.live(&thread).process, noli_ui_api::ProcessState::Live, "the process itself is still running");
    runtime.shutdown().await;
}

#[tokio::test]
async fn native_owner_wake_fires_on_real_process_exit() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, _agent, thread, mut owner) = live_owner(dir.path()).await;
    runtime.stop(&thread).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            owner.changed().await.unwrap();
            if runtime.live(&thread).process != noli_ui_api::ProcessState::Live { break; }
        }
    }).await.expect("process exit wakes the owner watch");
    runtime.shutdown().await;
}

/// Owner mesh ingress admits a host-tool intent only for a native principal, before any
/// grant lease, owner-side resolution or journal work (#238).
#[tokio::test]
async fn proxied_tool_proposal_requires_a_native_principal_at_ingress() {
    let (dir, _core, grant, _) = setup();
    let runtime = Runtime::with_factory(Arc::new(Core::open(&dir.path().join("owner.db")).unwrap()), crate::runtime::RuntimeConfig {
        identity: crate::runtime::ServerIdentity { server_id: "owner-server".into(), server_version: "test".into(), started_ms: 0 },
        data_dir: dir.path().into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
        omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))), live: Arc::new(|_, _| {}),
    }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap();
    let caller = Caller { session_id: "mesh-session".into(), scopes: vec![Scope::Read, Scope::Operate], mesh_peer: Some(grant.scope.peer.clone()),
        lifetime: Some(CancellationToken::new()), forge_controller: None };
    let proposal = ForgeWriteToolProposal { target: None, precondition: None,
        payload: ForgeWriteToolPayload::Issue { mutation: ForgeIssueMutation::State { closed: true }, number: Some("17".into()) } };
    let call = |principal: ForgeMutationOwner| ForgeProxyRequest::Call { call: ForgeProxyCall { grant_id: grant.grant_id.clone(),
        caller: ForgeApprovalOwner { server_id: "caller-server".into(), machine_id: grant.scope.peer.clone(),
            subject: ForgeApprovalSubject::Thread { thread_id: "caller-thread".into() }, controller: None, principal },
        original: None, repository: grant.scope.repositories[0].clone(),
        request: ForgeProxyAction::ProposeTool { command_id: "tool-command".into(), proposal: proposal.clone(), expires_ms: now() + 60_000 } } };
    let code = |result: Result<ForgeProxyResponse>| match result { Err(Failure::Other { code, .. }) => code, other => panic!("ingress must refuse this fixture call: {other:?}") };
    let cancel = CancellationToken::new();
    let rpc = runtime.forge_proxy_request(&caller, call(ForgeMutationOwner::Rpc { session_id: "rpc-session".into() }), &cancel).await;
    assert_eq!(code(rpc), "forge_proxy_tool_principal");
    // A native principal passes the gate and reaches grant authorization, which this fixture's caller lacks.
    let native: ForgeMutationOwner = serde_json::from_value(serde_json::json!({"kind":"native","binding_id":"binding","native_session_id":"session","process_generation":1})).unwrap();
    let native = runtime.forge_proxy_request(&caller, call(native), &cancel).await;
    assert_ne!(code(native), "forge_proxy_tool_principal");
    runtime.shutdown().await;
}
