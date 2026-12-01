//! Native host-tool proposals use real live-session authority and loopback providers.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::ci_provider;
use crate::runtime::{Failure, Runtime, RuntimeConfig, ServerIdentity};
use noli_adapter_fake::FakeAgent;
use noli_core::{BindingId, CommandId, DecidedEvent, ProjectId, ThreadId};
use noli_protocol::{NativeSessionId, Operation, OperationResult};
use noli_ui_api::*;
use std::{collections::BTreeMap, path::{Path, PathBuf}, sync::{Arc, atomic::Ordering}, time::Duration};
use tokio_util::sync::CancellationToken;

#[path = "../../noli-forge/tests/native_mutations.rs"]
mod issue_provider;

const ROOT: &str = "NOLI_NATIVE_WRITE_TEST_ROOT";
const SUCCESS: &str = "NATIVE_FORGE_WRITE_FLOW_OK";

#[derive(Clone, Copy)]
enum Decision { Yolo, Approve, Deny, PreflightConflict, RepositoryChanged }

/// Environment changes occur only in a re-executed, single-test child. Neither
/// native settings nor forge credentials can reach the installing user's state.
async fn isolated(test: &str) -> Option<PathBuf> {
    if let Some(root) = std::env::var_os(ROOT) { return Some(root.into()); }
    let directory = tempfile::tempdir().unwrap();
    let name = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    crate::test_support::isolated_env(&mut child, directory.path());
    child.args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .env(ROOT, directory.path()).env("XDG_DATA_HOME", directory.path().join("data")).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(180), child.output()).await.expect("isolated native forge regression timed out").unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains(SUCCESS), "child must execute the actual regression");
    for line in String::from_utf8_lossy(&output.stdout).lines() { if let Some((_,metric))=line.split_once("MERGE_ACTOR_BUDGET ") { println!("MERGE_ACTOR_BUDGET {metric}"); } }
    None
}

/// A thread in a git checkout of the provider's `group/repo`, bound to a started
/// fake-adapter session on its live supervisor. As in settlement_smoke_tests, no
/// fabricated ForgeApprovalAuthority or native owner bypasses admission.
struct NativeThread { runtime: Arc<Runtime>, agent: Arc<FakeAgent>, thread: ThreadId, session: NativeSessionId, account: ForgeAccountId }

async fn native_thread(root: &Path, origin: &ForgeOrigin, pem: &str, token: &str, repository: ForgeRepositoryRef, yolo: bool) -> NativeThread {
    native_thread_with_live(root,origin,pem,token,repository,yolo,Arc::new(|_,_|{})).await
}

async fn native_thread_with_live(root: &Path, origin: &ForgeOrigin, pem: &str, token: &str,
    repository: ForgeRepositoryRef, yolo: bool, live: crate::runtime::LiveSink) -> NativeThread {
    let project_path = root.join("project");
    std::fs::create_dir(&project_path).unwrap();
    let remote = format!("{}/group/repo.git", origin.web_base);
    let host = noli_host::Host::local();
    for args in [
        vec!["init", "--initial-branch=topic"],
        vec!["remote", "add", "origin", &remote],
        vec!["config", "branch.topic.remote", "origin"],
        vec!["config", "branch.topic.merge", "refs/heads/topic"],
    ] {
        let mut command = noli_host::Exec::new("git", args);
        command.cwd = Some(project_path.display().to_string());
        let output = host.exec(command).await.unwrap();
        assert!(output.success(), "git fixture setup: {}", String::from_utf8_lossy(&output.stderr));
    }
    let agent = Arc::new(FakeAgent::new());
    let factory_agent = agent.clone();
    let runtime = Runtime::with_factory(Arc::new(noli_core::Core::open(&root.join("core.sqlite")).unwrap()), RuntimeConfig {
        identity: ServerIdentity { server_id: "native-write-flow-test".into(), server_version: "test".into(), started_ms: 0 },
        data_dir: root.to_path_buf(), host,
        launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: Some("/nonexistent/native-write-test-agent".into()), path: None }),
        omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(root.join("secrets.json"))), live,
    }, Arc::new(move |_| factory_agent.clone())).unwrap();
    runtime.register_forge_ca_policy(pem.as_bytes()).unwrap();
    runtime.configure_forge_origin(origin).unwrap();
    let cancel = CancellationToken::new();
    let account = runtime.forge_accounts().connect_token(&origin.id, zeroize::Zeroizing::new(token.into()),
        ForgeCredentialScope::ThisMachine, &cancel).await.unwrap();
    runtime.core().put_forge_repository(&ForgeRepository { repository: repository.clone(), path: "group/repo".into(),
        web_url: format!("{}/group/repo", origin.web_base), default_branch: Some("topic".into()), upstream: None, fetched_ms: 1 }, None, origin.revision).unwrap();
    runtime.forge_accounts().bind_repository(&repository, &account.id).unwrap();
    let mut identity = noli_forge::identity_from_url("origin", &remote, std::slice::from_ref(origin)).unwrap();
    identity.stable = Some(repository.id.clone());
    let project = ProjectId::generate();
    runtime.core().apply(None, &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: "Native write fixture".into(),
            path: project_path.display().to_string(), is_git: true, default_branch: Some("topic".into()) },
        DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(identity.clone()) },
    ], vec![]).unwrap();
    runtime.core().bind_forge_remote(&noli_core::ForgeRemoteBinding { project_id: project.clone(), remote: identity.remote.clone(),
        direction: noli_core::ForgeRemoteDirection::Fetch, locator_key: identity.key.clone(), origin: repository.origin.clone(),
        stable: Some(repository.id.clone()) }).unwrap();
    let thread = ThreadId::generate();
    runtime.core().apply(Some(&thread), &CommandId::generate(), vec![DecidedEvent::ThreadCreated {
        project_id: Some(project), title: "Native write approval".into(), workspace: Workspace { kind: WorkspaceKind::Checkout,
            path: project_path.display().to_string(), branch: Some("topic".into()), base: None },
        settings: ThreadSettings { approval: if yolo { ApprovalMode::Never } else { ApprovalMode::AlwaysAsk },
            model: None, thinking: None, profile: None, auto_compaction: None, extended_context: None, prewalk: None },
    }], vec![]).unwrap();

    let supervisor = runtime.supervisor(thread.as_str());
    let OperationResult::Started { session, handle, .. } = supervisor.agent.execute(Operation::Start {
        config: noli_protocol::SessionConfig { working_dir: project_path, env: vec![], model: None, thinking: None,
            approval: if yolo { noli_protocol::ApprovalPolicy::Never } else { noli_protocol::ApprovalPolicy::AlwaysAsk } },
    }).await.unwrap() else { panic!("fake session did not start"); };
    let binding_id = BindingId::generate();
    runtime.core().decide(&thread, &[DecidedEvent::BindingActivated {
        binding_id: binding_id.clone(), session: session.clone(), handle, parent: None, branched_from: None,
    }]).unwrap();
    {
        let mut state = supervisor.state.lock();
        state.binding = Some(binding_id.clone());
        state.generation = 1;
        state.live.process = ProcessState::Live;
    }
    let turn = noli_protocol::TurnId::new("native-forge-write-turn");
    runtime.core().decide(&thread, &[DecidedEvent::TurnSubmitted {
        turn_id: turn.clone(), binding_id, text: "Write through the fixture provider".into(), images: vec![],
        delivery: PromptDelivery::Prompt, context_source: None, origin: None,
    }]).unwrap();
    agent.push_event(noli_protocol::AgentEvent::TurnStarted { turn: Some(turn) });
    runtime.synchronize(thread.as_str(), &supervisor).await.unwrap();
    assert_eq!(runtime.core().last_generation(&thread).unwrap(), 1);
    NativeThread { runtime, agent, thread, session, account: account.id }
}

async fn scenario(root: PathBuf, decision: Decision) {
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::actions::enable(&provider);
    let repository = provider.context().repository;
    let NativeThread { runtime, agent: _agent, thread, session, account } = native_thread(&root, &provider.origin, &provider.pem,
        ci_provider::TOKEN, repository.clone(), matches!(decision, Decision::Yolo)).await;
    let cancel = CancellationToken::new();
    let target = ForgeResourceHandle { origin: repository.origin.clone(), account, repository: repository.id.clone(),
        kind: ForgeResourceKind::Repository, resource: ForgeResourceId::Gitlab { id: "71".into(), number: None },
        web_url: format!("{}/group/repo", provider.origin.web_base) };
    let authority = runtime.native_forge_approval_authority(thread.as_str(), runtime.supervisor(thread.as_str()), &session, &cancel).await.unwrap();
    let proposal = ForgeWriteToolProposal { target: Some(target), payload: ForgeWriteToolPayload::Ci { action: ForgeCiAction::TriggerPipeline { git_ref: "topic".into(), sha: ci_provider::SHA.into(), variables: BTreeMap::new(), inputs: Default::default(), trigger: Default::default() } }, precondition: Some(ForgeMutationPrecondition::Ci) };
    let subject = ForgeApprovalSubject::Thread { thread_id: thread.to_string() };
    let mut published = runtime.forge_approval_changes.subscribe();
    let send = { let runtime = runtime.clone(); tokio::spawn(async move {
        runtime.propose_native_forge_write(&authority, &CommandId::generate(), proposal, crate::rpc::now_ms() + 60_000).await
    }) };
    tokio::pin!(send);
    let view = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            published.borrow_and_update();
            let page = runtime.core().forge_approval_inputs(Some(&subject), None, false, crate::rpc::now_ms()).unwrap();
            if let Some(input) = page.inputs.into_iter().next() {
                let TimelineBody::Input { prompt: InputPrompt::ForgeApproval { approval }, .. } = input.body else { panic!("approval history must contain the actual approval view"); };
                break approval;
            }
            tokio::select! {
                biased;
                changed = published.changed() => changed.unwrap(),
                result = &mut send => panic!("native proposal finished before publishing an approval: {result:?}"),
            }
        }
    }).await.expect("native proposal must publish its actual approval");
    let operation_id = view.operation.identity.operation_id.clone();
    assert!(matches!(view.operation.identity.owner, ForgeMutationOwner::Native { .. }));
    assert_eq!(view.approval.binding.owner.subject, subject);

    if !matches!(decision, Decision::Yolo) {
        assert!(tokio::time::timeout(Duration::from_millis(100), &mut send).await.is_err(), "native tool must wait for a human decision");
        assert_eq!(runtime.core().forge_mutation(&operation_id).unwrap().unwrap().state, ForgeMutationState::Prepared);
        assert_eq!(runtime.core().forge_approval(&operation_id).unwrap().unwrap().state, ForgeApprovalState::Pending);
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
        assert!(provider.actions.writes.lock().is_empty());
        let tokens = Arc::new(crate::auth::NoTokens);
        let auth = crate::auth::Authenticator::new(noli_platform::user::UserId::current().unwrap(), tokens.clone());
        let grant = auth.authenticate(&crate::listener::PeerIdentity { transport: crate::listener::Transport::UnixSocket,
            user: Some(noli_platform::user::UserId::current().unwrap()), description: "isolated native-write controller".into() }, None, 100).unwrap();
        let sessions = crate::rpc::Sessions::new(tokens);
        let session = sessions.open(&grant, "Native write approval".into(), 100);
        let caller = crate::rpc::Caller { session_id: session.id.clone(), scopes: grant.scopes, mesh_peer: None,
            lifetime: Some(session.revoked.clone()), forge_controller: None };
        if matches!(decision,Decision::PreflightConflict) {
            provider.set("/api/v4/projects/71/repository/commits/topic",serde_json::json!({"id":"2222222222222222222222222222222222222222"}));
        }
        if matches!(decision,Decision::RepositoryChanged) {
            // The thread's checkout now points elsewhere: its account client cannot be built.
            let output=std::process::Command::new("git").current_dir(root.join("project")).args(["remote","set-url","origin","https://elsewhere.invalid/other/repo.git"]).output().unwrap();
            assert!(output.status.success());
        }
        let answer = ForgeApprovalAnswer { operation_id: operation_id.clone(), digest: view.approval.binding.digest,
            decision: if matches!(decision, Decision::Approve|Decision::PreflightConflict|Decision::RepositoryChanged) { ForgeApprovalDecision::Approve { destructive_confirmation: None } } else { ForgeApprovalDecision::Deny } };
        let response = Box::pin(runtime.forge_approvals_request(subject, &caller, Some(&CommandId::generate()),
            ForgeApprovalsRequest::Decide { answer }, &cancel)).await.unwrap();
        assert!(matches!(response, ForgeApprovalsResponse::Decision(_)));
    }
    let result = tokio::time::timeout(Duration::from_secs(30), &mut send).await.expect("native proposal must finish after its decision").unwrap();
    let approval = runtime.core().forge_approval(&operation_id).unwrap().unwrap();
    let operation = runtime.core().forge_mutation(&operation_id).unwrap().unwrap();
    let receipt = approval.receipt.unwrap();
    if matches!(decision, Decision::Deny) {
        assert!(matches!(result, Err(Failure::Other { code: "forge_approval_denied", .. })), "denied native tool must return its exact error: {result:?}");
        assert_eq!(approval.state, ForgeApprovalState::Denied);
        assert_eq!(receipt.policy, None);
        assert_eq!(receipt.answer.decision, ForgeApprovalDecision::Deny);
        assert_eq!(operation.state, ForgeMutationState::Prepared);
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
        assert!(provider.actions.writes.lock().is_empty());
    } else if matches!(decision,Decision::PreflightConflict|Decision::RepositoryChanged) {
        assert!(result.is_err(),"pre-send rejection must reach the proposing tool");
        assert!(matches!(operation.state,ForgeMutationState::Conflict|ForgeMutationState::Failed),"pre-send failures must not strand an approved operation in prepared: {:?} {result:?}",operation.state);
        if matches!(decision,Decision::PreflightConflict) {assert_eq!(operation.state,ForgeMutationState::Conflict);}
        assert!(operation.detail.as_deref().is_some_and(|value| !value.is_empty()));
        assert_eq!(approval.state,ForgeApprovalState::Approved,"a rejected preflight must not consume a send claim");
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst),0);
    } else {
        assert!(matches!(result.unwrap(), ForgeApprovalAdmission::PendingApproval { operation_id: id } if id == operation_id));
        assert_eq!(approval.state, ForgeApprovalState::Consumed);
        assert_eq!(receipt.policy, matches!(decision, Decision::Yolo).then_some(ForgeApprovalPolicy::Yolo));
        assert_eq!(operation.state, ForgeMutationState::Acknowledged);
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 1);
        let writes = provider.actions.writes.lock();
        assert_eq!(writes.len(), 1, "human approval and the waiting native proposal must not both dispatch");
        assert_eq!(writes[0].1, serde_json::json!({"ref":"topic","variables":[]}));
    }
    runtime.shutdown().await;
    println!("{SUCCESS}");
}

fn authenticated_caller() -> (crate::rpc::Caller, crate::rpc::sessions::SessionHandle) {
    let tokens = Arc::new(crate::auth::NoTokens);
    let auth = crate::auth::Authenticator::new(noli_platform::user::UserId::current().unwrap(), tokens.clone());
    let grant = auth.authenticate(&crate::listener::PeerIdentity { transport: crate::listener::Transport::UnixSocket,
        user: Some(noli_platform::user::UserId::current().unwrap()), description: "native outcome controller".into() }, None, 100).unwrap();
    let sessions = crate::rpc::Sessions::new(tokens);
    let session = sessions.open(&grant, "Native outcome".into(), 100);
    let caller = crate::rpc::Caller { session_id: session.id.clone(), scopes: grant.scopes, mesh_peer: None,
        lifetime: Some(session.revoked.clone()), forge_controller: None };
    (caller, session)
}

fn pipeline_proposal(provider: &ci_provider::Fixture, account: ForgeAccountId) -> ForgeWriteToolProposal {
    let repository = provider.context().repository;
    ForgeWriteToolProposal { target: Some(ForgeResourceHandle { origin: repository.origin, account, repository: repository.id,
        kind: ForgeResourceKind::Repository, resource: ForgeResourceId::Gitlab { id: "71".into(), number: None },
        web_url: format!("{}/group/repo", provider.origin.web_base) }),
        payload: ForgeWriteToolPayload::Ci { action: ForgeCiAction::TriggerPipeline { git_ref: "topic".into(), sha: ci_provider::SHA.into(),
            variables: BTreeMap::new(), inputs: Default::default(), trigger: Default::default() } }, precondition: Some(ForgeMutationPrecondition::Ci) }
}

async fn approved_pipeline(native: &NativeThread, provider: &ci_provider::Fixture,
    authority: &crate::runtime::forge_approvals::ForgeApprovalAuthority, caller: &crate::rpc::Caller) -> ForgeApprovalView {
    let view = Box::pin(native.runtime.prepare_tool_forge_approval(authority, &CommandId::generate(),
        pipeline_proposal(provider, native.account.clone()), crate::rpc::now_ms() + 60_000)).await.unwrap();
    let user = native.runtime.user_forge_approval_authority(native.thread.as_str(), caller, &CancellationToken::new()).await.unwrap();
    native.runtime.decide_forge_approval(&user, &ForgeApprovalAnswer { operation_id: view.operation.identity.operation_id.clone(),
        digest: view.approval.binding.digest.clone(), decision: ForgeApprovalDecision::Approve { destructive_confirmation: None } }).await.unwrap();
    view
}

#[tokio::test]
async fn native_forge_write_status_preserves_exact_owner_and_reports_read_denial() {
    let Some(root) = isolated("native_forge_write_status_preserves_exact_owner_and_reports_read_denial").await else { return; };
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::actions::enable(&provider);
    let native = native_thread(&root, &provider.origin, &provider.pem, ci_provider::TOKEN, provider.context().repository, false).await;
    let runtime = &native.runtime;
    let cancel = CancellationToken::new();
    let supervisor = runtime.supervisor(native.thread.as_str());
    let authority = runtime.native_forge_approval_authority(native.thread.as_str(), supervisor.clone(), &native.session, &cancel).await.unwrap();
    let view = Box::pin(runtime.prepare_tool_forge_approval(&authority, &CommandId::generate(),
        pipeline_proposal(&provider, native.account.clone()), crate::rpc::now_ms() + 60_000)).await.unwrap();
    let request = ForgeWriteStatusRequest { operation_id: view.operation.identity.operation_id.clone() };
    let pending = Box::pin(runtime.native_forge_write_status(&authority, request.clone())).await.unwrap();
    assert_eq!((pending.status, pending.journal_state), (ForgeWriteStatus::Pending, ForgeMutationState::Prepared));
    assert_eq!(runtime.core().forge_approval_view(&request.operation_id).unwrap(), view, "pending reads must not rewrite the journal");
    let (caller, _connection) = authenticated_caller();
    let user = runtime.user_forge_approval_authority(native.thread.as_str(), &caller, &cancel).await.unwrap();
    runtime.decide_forge_approval(&user, &ForgeApprovalAnswer { operation_id: request.operation_id.clone(), digest: view.approval.binding.digest.clone(),
        decision: ForgeApprovalDecision::Approve { destructive_confirmation: None } }).await.unwrap();
    Box::pin(runtime.dispatch_forge_mutation(&authority, &view.operation, &ForgeDispatchAuthorization::Approval, &cancel)).await.unwrap();
    let completed = Box::pin(runtime.native_forge_write_status(&authority, request.clone())).await.unwrap();
    assert_eq!(completed.status, ForgeWriteStatus::Acknowledged);
    let journal = runtime.core().forge_approval_view(&request.operation_id).unwrap();
    let effects = provider.actions.effects.load(Ordering::SeqCst);
    let writes = provider.actions.writes.lock().len();
    for boundary in ["sibling", "relaunch", "binding"] {
        if boundary == "relaunch" { supervisor.state.lock().generation += 1; }
        if boundary == "binding" {
            let binding = BindingId::generate();
            let active = runtime.core().active_binding(&native.thread).unwrap().unwrap();
            runtime.core().decide(&native.thread, &[DecidedEvent::BindingActivated { binding_id: binding.clone(), session: native.session.clone(),
                handle: active.handle, parent: None, branched_from: None }]).unwrap();
            supervisor.state.lock().binding = Some(binding);
        }
        let other = runtime.native_forge_approval_authority_as(native.thread.as_str(), supervisor.clone(), &native.session,
            (boundary == "sibling").then(|| "verified-sibling".into()), &cancel).await.unwrap();
        let denied = Box::pin(runtime.native_forge_write_status(&other, request.clone())).await;
        assert!(matches!(&denied, Err(Failure::Other { class: ErrorClass::Auth, code: "forge_write_status_owner_required", .. })),
            "{boundary} must get a read-scoped denial, not approval authority advice: {denied:?}");
        assert_eq!(runtime.core().forge_approval_view(&request.operation_id).unwrap(), journal);
    }
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst), effects);
    assert_eq!(provider.actions.writes.lock().len(), writes);
    runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[tokio::test]
async fn native_forge_write_cancelled_presend_is_durable() {
    let Some(root) = isolated("native_forge_write_cancelled_presend_is_durable").await else { return; };
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::actions::enable(&provider);
    let native = native_thread(&root, &provider.origin, &provider.pem, ci_provider::TOKEN, provider.context().repository, false).await;
    let cancel = CancellationToken::new();
    let authority = native.runtime.native_forge_approval_authority(native.thread.as_str(), native.runtime.supervisor(native.thread.as_str()), &native.session, &cancel).await.unwrap();
    let (caller, _connection) = authenticated_caller();
    let view = approved_pipeline(&native, &provider, &authority, &caller).await;
    let gate = provider.pause("/repository/commits/topic");
    let dispatch = Box::pin(native.runtime.dispatch_forge_mutation(&authority, &view.operation, &ForgeDispatchAuthorization::Approval, &cancel));
    tokio::pin!(dispatch);
    tokio::select! {
        _ = gate.entered.notified() => {},
        result = &mut dispatch => panic!("dispatch must reach the gated native preflight: {result:?}"),
        _ = tokio::time::sleep(Duration::from_secs(30)) => panic!("dispatch did not reach native preflight"),
    }
    cancel.cancel();
    gate.release.notify_one();
    assert!(tokio::time::timeout(Duration::from_secs(30), &mut dispatch).await.unwrap().is_err());
    let operation = native.runtime.core().forge_mutation(&view.operation.identity.operation_id).unwrap().unwrap();
    assert!(matches!(operation.state, ForgeMutationState::Failed | ForgeMutationState::Conflict),
        "cancelled before claim must not strand Approved+Prepared: {operation:?}");
    assert_eq!(native.runtime.core().forge_approval(&operation.identity.operation_id).unwrap().unwrap().state, ForgeApprovalState::Approved);
    assert_eq!(operation.identity, view.operation.identity);
    assert!(operation.detail.is_some());
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
    assert!(provider.actions.writes.lock().is_empty());
    native.runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[tokio::test]
async fn native_forge_write_precancelled_dispatch_is_durable_and_idempotent() {
    let Some(root) = isolated("native_forge_write_precancelled_dispatch_is_durable_and_idempotent").await else { return; };
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::actions::enable(&provider);
    let native = native_thread(&root, &provider.origin, &provider.pem, ci_provider::TOKEN, provider.context().repository, false).await;
    let cancel = CancellationToken::new();
    let authority = native.runtime.native_forge_approval_authority(native.thread.as_str(), native.runtime.supervisor(native.thread.as_str()), &native.session, &cancel).await.unwrap();
    let (caller, _connection) = authenticated_caller();
    let view = approved_pipeline(&native, &provider, &authority, &caller).await;
    let other_cancel = CancellationToken::new();
    let other = native.runtime.native_forge_approval_authority_as(native.thread.as_str(), native.runtime.supervisor(native.thread.as_str()),
        &native.session, Some("verified-sibling".into()), &other_cancel).await.unwrap();
    let prepared = native.runtime.core().forge_approval_view(&view.operation.identity.operation_id).unwrap();
    other_cancel.cancel();
    assert!(Box::pin(native.runtime.dispatch_forge_mutation(&other, &view.operation, &ForgeDispatchAuthorization::Approval, &other_cancel)).await.is_err());
    assert_eq!(native.runtime.core().forge_approval_view(&view.operation.identity.operation_id).unwrap(), prepared,
        "cancellation does not let a different owner finalize another operation");
    cancel.cancel();
    assert!(Box::pin(native.runtime.dispatch_forge_mutation(&authority, &view.operation, &ForgeDispatchAuthorization::Approval, &cancel)).await.is_err());
    let journal = native.runtime.core().forge_approval_view(&view.operation.identity.operation_id).unwrap();
    assert!(matches!(journal.operation.state, ForgeMutationState::Failed | ForgeMutationState::Conflict),
        "an exact cancelled owner must close its unsent operation even before dispatch admission: {journal:?}");
    assert_eq!(journal.approval.state, ForgeApprovalState::Approved);
    assert_eq!(journal.operation.identity, view.operation.identity);
    for _ in 0..2 {
        assert!(Box::pin(native.runtime.dispatch_forge_mutation(&authority, &view.operation, &ForgeDispatchAuthorization::Approval, &cancel)).await.is_err());
        assert_eq!(native.runtime.core().forge_approval_view(&view.operation.identity.operation_id).unwrap(), journal,
            "repeated cancellation must not rewrite the terminal journal or consume approval");
    }
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
    assert!(provider.actions.writes.lock().is_empty());
    native.runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[tokio::test]
async fn native_forge_write_presend_cancellation_cannot_overwrite_concurrent_claim() {
    let Some(root) = isolated("native_forge_write_presend_cancellation_cannot_overwrite_concurrent_claim").await else { return; };
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::actions::enable(&provider);
    let native = native_thread(&root, &provider.origin, &provider.pem, ci_provider::TOKEN, provider.context().repository, false).await;
    let cancel = CancellationToken::new();
    let authority = native.runtime.native_forge_approval_authority(native.thread.as_str(), native.runtime.supervisor(native.thread.as_str()), &native.session, &cancel).await.unwrap();
    let (caller, _connection) = authenticated_caller();
    let view = approved_pipeline(&native, &provider, &authority, &caller).await;
    let gate = provider.pause("/repository/commits/topic");
    let dispatch = Box::pin(native.runtime.dispatch_forge_mutation(&authority, &view.operation, &ForgeDispatchAuthorization::Approval, &cancel));
    tokio::pin!(dispatch);
    tokio::select! {
        _ = gate.entered.notified() => {},
        result = &mut dispatch => panic!("dispatch must reach the gated native preflight: {result:?}"),
        _ = tokio::time::sleep(Duration::from_secs(30)) => panic!("dispatch did not reach native preflight"),
    }
    // A second authorized dispatcher wins the durable claim while this one is reading.
    let claimed = native.runtime.claim_forge_approval(&authority, &view.operation, &ForgeDispatchAuthorization::Approval).unwrap();
    assert_eq!(claimed.state, ForgeMutationState::Dispatched);
    let journal = native.runtime.core().forge_approval_view(&claimed.identity.operation_id).unwrap();
    cancel.cancel();
    gate.release.notify_one();
    assert!(tokio::time::timeout(Duration::from_secs(30), &mut dispatch).await.unwrap().is_err());
    assert_eq!(native.runtime.core().forge_approval_view(&claimed.identity.operation_id).unwrap(), journal,
        "the losing no-send finalizer cannot overwrite the winner's claim or report it unsent");
    assert_eq!(journal.approval.state, ForgeApprovalState::Consumed);
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
    assert!(provider.actions.writes.lock().is_empty());
    native.runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[tokio::test]
async fn native_forge_write_legacy_prepared_check_outcome_is_read_only() {
    let Some(root) = isolated("native_forge_write_legacy_prepared_check_outcome_is_read_only").await else { return; };
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::actions::enable(&provider);
    let native = native_thread(&root, &provider.origin, &provider.pem, ci_provider::TOKEN, provider.context().repository, false).await;
    let cancel = CancellationToken::new();
    let supervisor = native.runtime.supervisor(native.thread.as_str());
    let authority = native.runtime.native_forge_approval_authority(native.thread.as_str(), supervisor.clone(), &native.session, &cancel).await.unwrap();
    let (caller, _connection) = authenticated_caller();
    let view = approved_pipeline(&native, &provider, &authority, &caller).await;
    // Models the legacy timeout: no send claim, the old call ended, then OMP relaunched.
    cancel.cancel();
    supervisor.state.lock().generation += 1;
    let journal = native.runtime.core().forge_approval_view(&view.operation.identity.operation_id).unwrap();
    let revision = native.runtime.summary(native.thread.as_str()).unwrap().revision;
    for _ in 0..3 {
        let response = Box::pin(native.runtime.forge_approvals_request(ForgeApprovalSubject::Thread { thread_id: native.thread.to_string() },
            &caller, None, ForgeApprovalsRequest::Reconcile { operation_id: view.operation.identity.operation_id.clone() }, &CancellationToken::new())).await.unwrap();
        assert!(matches!(response, ForgeApprovalsResponse::Operation(operation) if operation == journal.operation),
            "Check outcome must return the original Prepared record without dispatch or an invented receipt");
        assert_eq!(native.runtime.core().forge_approval_view(&view.operation.identity.operation_id).unwrap(), journal);
        assert_eq!(native.runtime.summary(native.thread.as_str()).unwrap().revision, revision, "unchanged recovery must not append a projection");
    }
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
    assert!(provider.actions.writes.lock().is_empty());
    native.runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[tokio::test]
async fn native_forge_write_presend_failure_is_durable() {
    let Some(root)=isolated("native_forge_write_presend_failure_is_durable").await else{return;};
    scenario(root,Decision::PreflightConflict).await;
}

#[tokio::test]
async fn native_forge_write_client_failure_before_send_is_durable() {
    let Some(root)=isolated("native_forge_write_client_failure_before_send_is_durable").await else{return;};
    scenario(root,Decision::RepositoryChanged).await;
}

#[tokio::test]
async fn native_merge_preparation_and_dispatch_bound_actor_budget_work() {
    let Some(root)=isolated("native_merge_preparation_and_dispatch_bound_actor_budget_work").await else{return;};
    // The scenario's future is large; on the heap it fits the smaller default
    // test-thread stack Windows gives libtest (it overflowed there in CI).
    for pipeline in [false, true] {
        let directory = root.join(if pipeline { "pipeline" } else { "no-pipeline" });
        std::fs::create_dir(&directory).unwrap();
        Box::pin(merge_budget_scenario(directory, pipeline)).await;
    }
}

async fn merge_budget_scenario(root: PathBuf, pipeline: bool) {
    let mut provider=ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    provider.origin.graphql_base=Some(format!("{}/api/graphql",provider.origin.web_base));
    let api="/api/v4/projects/71";
    {
        let mut rows=provider.replies.lock();
        let project=&mut rows.get_mut(api).unwrap().body;
        project["merge_method"]=serde_json::json!("merge");project["squash_option"]=serde_json::json!("default_off");
        project.as_object_mut().unwrap().remove("merge_trains_enabled");
        project["only_allow_merge_if_all_discussions_are_resolved"]=serde_json::json!(true);
        project["only_allow_merge_if_pipeline_succeeds"]=serde_json::json!(pipeline);
        project["permissions"]=serde_json::json!({"project_access":{"access_level":40}});
        let review=&mut rows.get_mut(&format!("{api}/merge_requests/17")).unwrap().body;
        review["diff_refs"]=serde_json::json!({"head_sha":ci_provider::SHA,"base_sha":ci_provider::SHA,"start_sha":ci_provider::SHA});
        review["reviewers"]=serde_json::json!([]);review["detailed_merge_status"]=serde_json::json!("mergeable");
        review["target_branch"]=serde_json::json!("staging");
        if pipeline { review["head_pipeline"]["status"]=serde_json::json!("success"); }
        else { review["head_pipeline"]=serde_json::Value::Null; }
        rows.get_mut(&format!("{api}/pipelines/501")).unwrap().body["status"]=serde_json::json!("success");
        rows.get_mut("/api/v4/personal_access_tokens/self").unwrap().body["scopes"]=serde_json::json!(["api"]);
    }
    for (suffix,value) in [
        ("protected_branches",serde_json::json!([{"id":1,"name":"staging","merge_access_levels":[{"access_level":40}]}])),
        ("merge_requests/17/approvals",serde_json::json!({"user_can_approve":true,"user_has_approved":false,"approved_by":[]})),
        ("repository/branches/staging",serde_json::json!({"name":"staging","commit":{"id":ci_provider::SHA}})),
        ("pipelines/501/jobs?include_retried=false",serde_json::json!([])),
        ("pipelines/501/bridges",serde_json::json!([])),
        (&format!("repository/commits/{}/statuses",ci_provider::SHA),serde_json::json!([])),
    ] {provider.set(&format!("{api}/{suffix}"),value);}
    provider.set("/api/v4/metadata",serde_json::json!({"enterprise":false,"version":"19.3.2"}));
    provider.replies.lock().remove(&format!("{api}/merge_requests/17/status_checks"));
    provider.set("/api/graphql",serde_json::json!({"data":{"project":{"mergeRequest":{"iid":"17","userPermissions":{"canMerge":true}}}}}));
    provider.set(&format!("PUT {api}/merge_requests/17/merge"),serde_json::json!({"id":170,"state":"merged","sha":ci_provider::SHA,"target_branch":"staging","merge_commit_sha":"2222222222222222222222222222222222222222"}));
    let repository=provider.context().repository;
    let NativeThread{runtime,agent:_agent,thread,session,account}=Box::pin(native_thread(&root,&provider.origin,&provider.pem,ci_provider::TOKEN,repository.clone(),true)).await;
    let cancel=CancellationToken::new();
    let authority=Box::pin(runtime.native_forge_approval_authority(thread.as_str(),runtime.supervisor(thread.as_str()),&session,&cancel)).await.unwrap();
    use noli_forge::transport::{ApiRequest, ForgeRequester, Priority};
    let client=runtime.forge_accounts().client_for_repository(&repository).await.unwrap();
    // Consume real quota first, then overlap background requests on the same actor.
    for _ in 0..5 { client.request(ApiRequest::get("projects/71"),&cancel).await.unwrap(); }
    let local_budget = || runtime.forge_accounts().rate_headroom(&repository.origin, &account)
        .into_iter().find(|window| window.budget == "local").expect("live actor budget");
    let before = local_budget();
    provider.seen.lock().clear();
    let started=tokio::time::Instant::now();
    let background=async {
        for _ in 0..2 {
            let mut request=ApiRequest::get("projects/71");request.priority=Priority::Watcher;
            client.request(request,&cancel).await.unwrap();
        }
    };
    let command=CommandId::generate();
    let proposal=ForgeWriteToolProposal{target:None,precondition:None,payload:ForgeWriteToolPayload::Merge{number:Some("17".into()),method:None,mode:None,action:None}};
    let (admitted,())=tokio::join!(Box::pin(runtime.propose_native_forge_write(&authority,&command,proposal,crate::rpc::now_ms()+60_000)),background);
    let ForgeApprovalAdmission::PendingApproval{operation_id}=admitted.unwrap();
    let view=runtime.core().forge_approval(&operation_id).unwrap().unwrap();
    assert_eq!(view.receipt.unwrap().policy,Some(ForgeApprovalPolicy::Yolo));
    let record=runtime.core().forge_mutation(&operation_id).unwrap().unwrap();
    assert_eq!(record.state,ForgeMutationState::Acknowledged,"{:?}",record.detail);
    let seen=provider.seen.lock();
    assert_eq!(seen.iter().filter(|path|path.starts_with(&format!("{api}/protected_branches"))).count(),4,"only one fresh fenced capture at final-send");
    assert_eq!(seen.iter().filter(|path|path.as_str()==format!("PUT {api}/merge_requests/17/merge")).count(),1);
    assert!(seen.len()<=48,"native merge plus two background reads must fit one actor window: {}",seen.len());
    assert_eq!(before.remaining.checked_sub(seen.len() as u32), Some(local_budget().remaining),
        "merge must consume its original actor window, not wait for a refill");
    assert!(seen.iter().any(|path|path.starts_with(&format!("{api}/repository/branches/staging"))));
    assert!(!seen.iter().any(|path|path.starts_with(&format!("{api}/repository/branches/main"))));
    println!("MERGE_ACTOR_BUDGET pipeline={pipeline} preconsumed=5 background=2 requests={} elapsed_ms={}",seen.len(),started.elapsed().as_millis());
    drop(seen);runtime.shutdown().await;println!("{SUCCESS}");
}

/// Completed writes are re-read through the native status tool path. Each read
/// reconciles, so a re-observed outcome must not rewrite the journal.
async fn status_scenario(root: PathBuf) {
    let provider = issue_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    let repository = ForgeRepositoryRef { origin: provider.origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "71".into() } };
    let NativeThread { runtime, agent: _agent, thread, session, account } = native_thread(&root, &provider.origin, &provider.pem,
        issue_provider::TOKEN, repository.clone(), true).await;
    let cancel = CancellationToken::new();
    let authority = runtime.native_forge_approval_authority(thread.as_str(), runtime.supervisor(thread.as_str()), &session, &cancel).await.unwrap();
    let issue = ForgeResourceHandle { origin: repository.origin.clone(), account, repository: repository.id.clone(),
        kind: ForgeResourceKind::Issue, resource: ForgeResourceId::Gitlab { id: "170".into(), number: Some("17".into()) },
        web_url: format!("{}/group/repo/-/issues/17", provider.origin.web_base) };
    let propose = |mutation: ForgeIssueMutation| {
        let (runtime, authority) = (&runtime, &authority);
        let proposal = ForgeWriteToolProposal { target: Some(issue.clone()), payload: ForgeWriteToolPayload::Issue { mutation, number: None },
            precondition: Some(ForgeMutationPrecondition::UpdatedAt { value: "2026-10-11T12:00:00Z".into() }) };
        // Boxed like the production producer task; the inline native frames exceed a test thread's stack.
        async move { Box::pin(runtime.propose_native_forge_write(authority, &CommandId::generate(), proposal, crate::rpc::now_ms() + 60_000)).await }
    };
    let read_repeatedly = |operation_id: String| {
        let (runtime, authority) = (&runtime, &authority);
        async move {
            let mut reads = Vec::new();
            for _ in 0..3 {
                let status = Box::pin(runtime.native_forge_write_status(authority, ForgeWriteStatusRequest { operation_id: operation_id.clone() })).await;
                reads.push(status.unwrap_or_else(|error| panic!("a finished operation's status must settle: {error:?}")));
            }
            assert!(reads.windows(2).all(|pair| pair[0] == pair[1]), "repeated status reads must be identical: {reads:#?}");
            let journal = runtime.core().forge_mutation(&operation_id).unwrap().unwrap();
            assert_eq!((reads[0].revision, reads[0].updated_ms), (journal.revision, journal.updated_ms), "status reads must not rewrite the journal");
            reads.remove(0)
        }
    };
    let admitted = |result: Result<ForgeApprovalAdmission, Failure>| match result.unwrap() { ForgeApprovalAdmission::PendingApproval { operation_id } => operation_id };

    // GitLab drops the trailing newline; the landed edit still has exact evidence and its link.
    let edited = admitted(propose(ForgeIssueMutation::Edit { title: None, body: Some("Updated description\n".into()) }).await);
    assert_eq!(provider.state.lock().body.as_deref(), Some("Updated description"));
    let status = read_repeatedly(edited).await;
    assert_eq!((status.status, status.journal_state), (ForgeWriteStatus::Acknowledged, ForgeMutationState::Acknowledged));
    assert_eq!(status.results, vec![issue.clone()]);

    // A lost response leaves an uncertain outcome. Once reconciliation reports the same
    // result, reads return it unchanged instead of a perpetual forge_status_changed.
    provider.drop_response.store(true, Ordering::SeqCst);
    let uncertain = admitted(propose(ForgeIssueMutation::Edit { title: None, body: Some("Second description".into()) }).await);
    assert_eq!(runtime.core().forge_mutation(&uncertain).unwrap().unwrap().state, ForgeMutationState::Unknown);
    provider.state.lock().body = Some("Changed elsewhere".into());
    let status = read_repeatedly(uncertain.clone()).await;
    assert_eq!((status.status, status.journal_state), (ForgeWriteStatus::Unknown, ForgeMutationState::Unknown));
    assert!(status.results.is_empty());

    // As after a crash between the journal commit and its attention command, the durable
    // Unknown revision has no attention. Startup reconciliation observes the same outcome,
    // leaves the journal unchanged and restores the attention exactly once.
    let journal = runtime.core().forge_mutation(&uncertain).unwrap().unwrap();
    let attention = format!("forge-attention:{uncertain}:{}", journal.revision);
    let raised = || runtime.core().thread_events(&thread).unwrap().into_iter()
        .filter(|event| event.command_id.as_ref().is_some_and(|id| id.as_str() == attention)).count();
    assert_eq!(raised(), 0);
    for _ in 0..2 {
        assert_eq!(Box::pin(runtime.resume_forge_mutations(&cancel)).await.unwrap(), 1);
        assert_eq!(runtime.core().forge_mutation(&uncertain).unwrap().unwrap(), journal, "an unchanged outcome must not rewrite the journal");
        assert_eq!(raised(), 1, "attention for the current revision is restored once");
    }

    // A visible milestone title is approved and journaled as its native ID; an unknown one is an input error.
    let milestone = admitted(propose(ForgeIssueMutation::Milestone { milestone: None, number: None, title: Some("Group plan".into()) }).await);
    let journal = runtime.core().forge_mutation(&milestone).unwrap().unwrap();
    assert_eq!(journal.identity.payload, ForgeMutationPayload::Issue {
        mutation: ForgeIssueMutation::Milestone { milestone: Some("9".into()), number: None, title: None } });
    assert_eq!((journal.state, provider.state.lock().milestone), (ForgeMutationState::Acknowledged, Some(9)));
    let effects = provider.state.lock().effects;
    let unknown = propose(ForgeIssueMutation::Milestone { milestone: None, number: Some("11".into()), title: None }).await;
    assert!(matches!(unknown, Err(Failure::Other { code: "forge_input", .. })), "{unknown:?}");
    assert_eq!(provider.state.lock().effects, effects);

    // An issue named by number is resolved before approval: the journal, and the digest the
    // approval binds, carry the exact issue handle and the precondition Noli captured (#238).
    let by_number = |number: &str, mutation: ForgeIssueMutation| {
        let (runtime, authority) = (&runtime, &authority);
        let proposal = ForgeWriteToolProposal { target: None, payload: ForgeWriteToolPayload::Issue { mutation, number: Some(number.into()) }, precondition: None };
        async move { Box::pin(runtime.propose_native_forge_write(authority, &CommandId::generate(), proposal, crate::rpc::now_ms() + 60_000)).await }
    };
    let closed = admitted(by_number("17", ForgeIssueMutation::State { closed: true }).await);
    let journal = runtime.core().forge_mutation(&closed).unwrap().unwrap();
    assert_eq!(journal.identity.target, issue);
    assert_eq!(journal.identity.precondition, ForgeMutationPrecondition::UpdatedAt { value: "2026-10-11T12:00:00Z".into() });
    assert_eq!((journal.state, provider.state.lock().closed), (ForgeMutationState::Acknowledged, true));
    let binding = runtime.core().forge_approval(&closed).unwrap().unwrap().binding;
    let mut approved = ForgeMutationRecord { revision: binding.prepared_revision, ..journal };
    let digest = |record: &ForgeMutationRecord| noli_core::forge_approvals::approval_digest(record, &binding.owner, binding.created_ms, binding.expires_ms).unwrap();
    assert_eq!(digest(&approved), binding.digest);
    approved.identity.target.resource = ForgeResourceId::Gitlab { id: "180".into(), number: Some("18".into()) };
    assert_ne!(digest(&approved), binding.digest, "the approval digest must cover the resolved issue");
    let effects = provider.state.lock().effects;
    let operations = || runtime.core().forge_mutations_for_thread(thread.as_str(), None, None).unwrap().operations.len();
    let prepared = operations();
    for unknown in [by_number("99", ForgeIssueMutation::State { closed: false }).await, by_number("17", ForgeIssueMutation::Create { title: "T".into(), body: "B".into() }).await] {
        assert!(matches!(unknown, Err(Failure::Other { code: "forge_input", .. })), "{unknown:?}");
    }
    assert_eq!(operations(), prepared, "no operation or approval is prepared for an unknown issue");
    assert_eq!(provider.state.lock().effects, effects);
    runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[tokio::test]
async fn native_forge_write_status_settles_after_completed_write() {
    if let Some(root) = isolated("native_forge_write_status_settles_after_completed_write").await { status_scenario(root).await; }
}

/// Dispatch and reconciliation callers hold pinned pointers, not the reconciliation
/// reads or each scoped request's transport and Git authority state (#216). Inline,
/// their unoptimized poll frames exhausted the default 2 MiB Linux test-thread stack
/// in `native_forge_write_status_settles_after_completed_write`.
#[test]
fn native_forge_reconciliation_and_scoped_requests_stay_boxed() {
    fn returned3<A, B, C, R>(_: impl Fn(A, B, C) -> R) -> usize { std::mem::size_of::<R>() }
    fn returned5<A, B, C, D, E, R>(_: impl Fn(A, B, C, D, E) -> R) -> usize { std::mem::size_of::<R>() }
    fn returned4<A, B, C, D, R>(_: impl Fn(A, B, C, D) -> R) -> usize { std::mem::size_of::<R>() }
    use crate::runtime::{forge_approvals::ForgeApprovalAuthority, forge_mutations::ScopedClient};
    use noli_forge::transport::{ApiRequest, ForgeRequester};
    let pointer = std::mem::size_of::<usize>();
    assert_eq!(returned5::<&Runtime, Option<&ForgeApprovalAuthority>, &ScopedClient<'_>, ForgeMutationRecord, &CancellationToken, _>(
        Runtime::reconcile_single_mutation_with), pointer);
    assert_eq!(returned3::<&ScopedClient<'_>, ApiRequest, &CancellationToken, _>(<ScopedClient<'_> as ForgeRequester>::request), pointer);
    assert_eq!(returned4::<&Arc<Runtime>, &ForgeReadOwner, ForgeCiActionsRequest, &CancellationToken, _>(Runtime::forge_ci_action_options_request), pointer);
    assert_eq!(returned4::<&Arc<Runtime>, &crate::rpc::Caller, ForgeAccountsRequest, &CancellationToken, _>(Runtime::forge_ci_trigger_request), pointer);
}

#[tokio::test]
async fn native_forge_write_yolo_dispatches_without_human_decision() {
    if let Some(root) = isolated("native_forge_write_yolo_dispatches_without_human_decision").await { scenario(root, Decision::Yolo).await; }
}

#[tokio::test]
async fn native_forge_write_always_ask_waits_and_dispatches_once() {
    if let Some(root) = isolated("native_forge_write_always_ask_waits_and_dispatches_once").await { scenario(root, Decision::Approve).await; }
}

#[tokio::test]
async fn native_forge_write_human_denial_returns_error_without_write() {
    if let Some(root) = isolated("native_forge_write_human_denial_returns_error_without_write").await { scenario(root, Decision::Deny).await; }
}

/// #240: a subagent proposes under its parent session's authority. The approval names
/// it, the thread's Always ask policy still holds the write, only the subagent reads its
/// operation, and replacing the parent session ends the pending grant without a send.
async fn subagent_scenario(root: PathBuf) {
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::actions::enable(&provider);
    let repository = provider.context().repository;
    let NativeThread { runtime, agent: _agent, thread, session, account } = native_thread(&root, &provider.origin, &provider.pem,
        ci_provider::TOKEN, repository.clone(), false).await;
    let cancel = CancellationToken::new();
    let supervisor = runtime.supervisor(thread.as_str());
    let as_agent = |requester: Option<&str>| {
        let (runtime, supervisor, session, cancel, thread) = (&runtime, supervisor.clone(), &session, &cancel, &thread);
        let requester = requester.map(str::to_owned);
        async move { runtime.native_forge_approval_authority_as(thread.as_str(), supervisor, session, requester, cancel).await.unwrap() }
    };
    let child = as_agent(Some("0-Explore")).await;
    let target = ForgeResourceHandle { origin: repository.origin.clone(), account, repository: repository.id.clone(),
        kind: ForgeResourceKind::Repository, resource: ForgeResourceId::Gitlab { id: "71".into(), number: None },
        web_url: format!("{}/group/repo", provider.origin.web_base) };
    let proposal = ForgeWriteToolProposal { target: Some(target), payload: ForgeWriteToolPayload::Ci { action: ForgeCiAction::TriggerPipeline { git_ref: "topic".into(), sha: ci_provider::SHA.into(), variables: BTreeMap::new(), inputs: Default::default(), trigger: Default::default() } }, precondition: Some(ForgeMutationPrecondition::Ci) };
    let subject = ForgeApprovalSubject::Thread { thread_id: thread.to_string() };
    let mut published = runtime.forge_approval_changes.subscribe();
    let send = { let runtime = runtime.clone(); tokio::spawn(async move {
        Box::pin(runtime.propose_native_forge_write(&child, &CommandId::generate(), proposal, crate::rpc::now_ms() + 60_000)).await
    }) };
    tokio::pin!(send);
    let view = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            published.borrow_and_update();
            let page = runtime.core().forge_approval_inputs(Some(&subject), None, false, crate::rpc::now_ms()).unwrap();
            if let Some(input) = page.inputs.into_iter().next() {
                let TimelineBody::Input { prompt: InputPrompt::ForgeApproval { approval }, .. } = input.body else { panic!("approval view expected"); };
                break approval;
            }
            published.changed().await.unwrap();
        }
    }).await.expect("the subagent's proposal must publish its approval");
    let operation_id = view.operation.identity.operation_id.clone();
    // The approval and journal name the subagent; the thread still owns the record.
    assert!(matches!(&view.approval.binding.owner.principal, ForgeMutationOwner::Native { requester: Some(agent), native_session_id, .. }
        if agent == "0-Explore" && native_session_id.as_str() == session.as_str()));
    assert_eq!(view.operation.identity.owner, view.approval.binding.owner.principal);
    assert_eq!(view.approval.binding.owner.subject, subject);
    // Always ask holds a subagent's write exactly like the main agent's.
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut send).await.is_err(), "the subagent's proposal must wait for a human");
    assert_eq!(runtime.core().forge_approval(&operation_id).unwrap().unwrap().state, ForgeApprovalState::Pending);
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
    // Only the proposing subagent inspects its operation: not the main agent, not a sibling.
    for other in [None, Some("1-Sibling")] {
        let authority = as_agent(other).await;
        assert!(Box::pin(runtime.inspect_native_forge_write(&authority, &operation_id)).await.is_err(), "{other:?}");
    }
    // Replacing the parent session revokes the subagent's grant: approving later sends nothing.
    let replaced = BindingId::generate();
    runtime.core().decide(&thread, &[DecidedEvent::BindingActivated { binding_id: replaced.clone(),
        session: NativeSessionId::new("replacement-session"), handle: noli_protocol::ResumeHandle(serde_json::json!({"session_file":"replacement"})),
        parent: None, branched_from: None }]).unwrap();
    supervisor.state.lock().binding = Some(replaced);
    // As a real session switch does, wake holders of the captured native owner.
    supervisor.ownership_changed();
    assert!(runtime.native_forge_approval_authority_as(thread.as_str(), supervisor.clone(), &session, Some("0-Explore".into()), &cancel).await.is_err(),
        "a subagent of the replaced session has no authority");
    let tokens = Arc::new(crate::auth::NoTokens);
    let auth = crate::auth::Authenticator::new(noli_platform::user::UserId::current().unwrap(), tokens.clone());
    let grant = auth.authenticate(&crate::listener::PeerIdentity { transport: crate::listener::Transport::UnixSocket,
        user: Some(noli_platform::user::UserId::current().unwrap()), description: "isolated subagent approval controller".into() }, None, 100).unwrap();
    let sessions = crate::rpc::Sessions::new(tokens);
    let rpc = sessions.open(&grant, "Subagent approval".into(), 100);
    let caller = crate::rpc::Caller { session_id: rpc.id.clone(), scopes: grant.scopes, mesh_peer: None,
        lifetime: Some(rpc.revoked.clone()), forge_controller: None };
    let answer = ForgeApprovalAnswer { operation_id: operation_id.clone(), digest: view.approval.binding.digest,
        decision: ForgeApprovalDecision::Approve { destructive_confirmation: None } };
    let _ = Box::pin(runtime.forge_approvals_request(subject, &caller, Some(&CommandId::generate()),
        ForgeApprovalsRequest::Decide { answer }, &cancel)).await;
    // Whether the call returns an error or keeps waiting for its deadline, nothing is sent.
    if let Ok(result) = tokio::time::timeout(Duration::from_secs(2), &mut send).await {
        assert!(result.unwrap().is_err(), "a revoked parent session must end the subagent's write");
    }
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
    assert!(provider.actions.writes.lock().is_empty());
    assert_ne!(runtime.core().forge_mutation(&operation_id).unwrap().unwrap().state, ForgeMutationState::Acknowledged);
    runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[tokio::test]
async fn subagent_forge_write_names_the_subagent_and_dies_with_the_parent_session() {
    if let Some(root) = isolated("subagent_forge_write_names_the_subagent_and_dies_with_the_parent_session").await { subagent_scenario(root).await; }
}

/// #237: status reads Noli's own records only. Signed-in, revoked and unconfigured
/// bindings are reported for every caller with zero provider requests and no secrets.
async fn status_tool_scenario(root: PathBuf) {
    let provider = issue_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    let repository = ForgeRepositoryRef { origin: provider.origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "71".into() } };
    let NativeThread { runtime, agent: _agent, thread, account, .. } = native_thread(&root, &provider.origin, &provider.pem,
        issue_provider::TOKEN, repository.clone(), false).await;
    let requests = || { let state = provider.state.lock(); (state.reads, state.write_requests) };
    let child = noli_protocol::NativeRequester::Child { agent_id: "0-Explore".into() };
    let statuses = |label: &'static str| {
        let (runtime, thread, child) = (&runtime, &thread, &child);
        async move {
            let before = requests();
            let mut statuses = Vec::new();
            for requester in [None, Some(child), Some(&noli_protocol::NativeRequester::Advisor)] {
                let status = Box::pin(runtime.native_forge_status(thread.as_str(), requester)).await.unwrap_or_else(|error| panic!("{label}: {error:?}"));
                let text = serde_json::to_string(&status).unwrap();
                assert!(!text.contains(issue_provider::TOKEN) && !text.contains("Bearer"), "{label}: status must not carry credentials: {text}");
                statuses.push(status);
            }
            assert_eq!(requests(), before, "{label}: status must not send provider requests");
            statuses
        }
    };
    let signed_in = statuses("signed in").await;
    assert_eq!(signed_in[0].state, ForgeBindingState::SignedIn);
    assert_eq!(signed_in[0].repository.as_ref().map(|repository| (repository.provider, repository.path.as_deref())), Some((ForgeKind::Gitlab, Some("group/repo"))));
    assert_eq!(signed_in[0].account.as_ref().map(|current| &current.account), Some(&account));
    assert_eq!((signed_in[0].caller.clone(), signed_in[0].write_approval), (ForgeStatusCaller::Main, ForgeWriteApproval::Human));
    assert!(!signed_in[0].reads.is_empty() && !signed_in[0].writes.is_empty());
    assert_eq!(signed_in[1].caller, ForgeStatusCaller::Child { agent_id: "0-Explore".into() });
    assert!(!signed_in[1].writes.is_empty());
    assert_eq!((signed_in[2].caller.clone(), signed_in[2].write_approval), (ForgeStatusCaller::Advisor, ForgeWriteApproval::Unavailable));
    assert!(signed_in[2].writes.is_empty() && !signed_in[2].reads.is_empty(), "the advisor only reads");

    // Signed in is not enough while the credential renewal requests wait on is
    // failing: status says so, and stops once a request gets a usable credential.
    let forge = runtime.forge_accounts();
    forge.record_renewal_failure_for_test(&account, &noli_forge::ForgeError::Unavailable("Waiting for the refresh lease holder.".into()));
    let failing = statuses("renewal failing").await;
    assert!(failing.iter().all(|status| status.state == ForgeBindingState::SignedIn
        && status.detail.as_deref().is_some_and(|detail| detail.contains("Credential renewal") && detail.contains("Waiting for the refresh lease holder."))), "{failing:#?}");
    let client = Box::pin(forge.client_for_origin(&provider.origin.id, &account)).await.unwrap();
    let _ = noli_forge::transport::ForgeRequester::request(&client, noli_forge::transport::ApiRequest::get("user"), &CancellationToken::new()).await;
    let recovered = statuses("renewal recovered").await;
    assert!(recovered.iter().all(|status| status.state == ForgeBindingState::SignedIn && status.detail.is_none()), "{recovered:#?}");

    // Inherited approval mode resolves the native OMP setting from the settings snapshot.
    // This fixture has no managed OMP runtime, so it fails closed to a human decision.
    let mut settings = runtime.core().thread(&thread).unwrap().settings;
    settings.approval = ApprovalMode::AgentDefault;
    runtime.core().decide(&thread, &[DecidedEvent::ThreadSettingsChanged { settings }]).unwrap();
    let inherited = statuses("inherited approval mode").await;
    assert_eq!((inherited[0].state, inherited[0].write_approval), (ForgeBindingState::SignedIn, ForgeWriteApproval::Human));
    assert_eq!(inherited[1].write_approval, ForgeWriteApproval::Human);
    assert_eq!(inherited[2].write_approval, ForgeWriteApproval::Unavailable);

    Box::pin(runtime.forge_accounts().logout(&account)).await.unwrap();
    let revoked = statuses("revoked").await;
    assert!(revoked.iter().all(|status| status.state == ForgeBindingState::Revoked && status.reads.is_empty() && status.writes.is_empty()), "{revoked:#?}");

    let workspace = runtime.core().thread(&thread).unwrap().workspace.path;
    let mut command = noli_host::Exec::new("git", vec!["remote", "set-url", "origin", "https://unconfigured.example.test/group/repo.git"]);
    command.cwd = Some(workspace);
    assert!(runtime.host.exec(command).await.unwrap().success());
    let unconfigured = statuses("unconfigured").await;
    assert!(unconfigured.iter().all(|status| status.state == ForgeBindingState::Unconfigured && status.repository.is_none()
        && status.detail.as_deref().is_some_and(|detail| detail.contains("unconfigured.example.test"))), "{unconfigured:#?}");
    runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[tokio::test]
async fn forge_status_reports_signed_in_revoked_and_unconfigured_without_provider_requests() {
    if let Some(root) = isolated("forge_status_reports_signed_in_revoked_and_unconfigured_without_provider_requests").await { status_tool_scenario(root).await; }
}


#[derive(Clone,Copy,Debug)]
enum ManagementResource { Metadata, Projects, Boards }
impl ManagementResource {
    fn namespace(self) -> &'static str {
        match self {Self::Metadata=>"metadata",Self::Projects=>"projects",Self::Boards=>"boards"}
    }
    fn key(self) -> String {
        let read = match self {
            Self::Metadata => serde_json::to_string(&ForgeMetadataRead::Labels {scope:ForgeMetadataScope::Repository,include_inherited:false,page:1}).unwrap(),
            Self::Projects => serde_json::to_string(&ForgeProjectRead::Boards {page:1}).unwrap(),
            Self::Boards => serde_json::to_string(&ForgeBoardRead::Discover {after:None}).unwrap(),
        };
        format!("{}:{read}",self.namespace())
    }
}
async fn management_observation(runtime: &Arc<Runtime>, owner: &ForgeReadOwner, resource: ManagementResource, offline: bool, cancel: &CancellationToken) -> crate::runtime::Result<serde_json::Value> {
    match resource {
        ManagementResource::Projects => {
            let response = Box::pin(runtime.forge_projects_request(owner,ForgeProjectsRequest {offline,read:ForgeProjectRead::Boards {page:1}},cancel)).await?;
            Ok(serde_json::to_value(response.snapshot).unwrap())
        },
        ManagementResource::Metadata => {
            let response = Box::pin(runtime.forge_metadata_request(owner,ForgeMetadataRequest {offline,read:ForgeMetadataRead::Labels {scope:ForgeMetadataScope::Repository,include_inherited:false,page:1}},cancel)).await?;
            Ok(serde_json::to_value(response.snapshot).unwrap())
        },
        ManagementResource::Boards => {
            let response = Box::pin(runtime.forge_boards_request(owner,ForgeBoardsRequest {offline,read:ForgeBoardRead::Discover {after:None}},cancel)).await?;
            Ok(serde_json::to_value(response.snapshot).unwrap())
        },
    }
}

async fn management_cache_rows(root: &Path) -> Vec<(String,String,i64,i64,String)> {
    let path = root.join(noli_core::forge_cache::CACHE_FILE_NAME);
    tokio::task::spawn_blocking(move || {
        let db = rusqlite::Connection::open(path).unwrap();
        let mut query = db.prepare("SELECT cache_key,body,fetched_ms,checked_ms,revision FROM resources WHERE instr(cache_key,'metadata:')>0 OR instr(cache_key,'projects:')>0 OR instr(cache_key,'boards:')>0 ORDER BY cache_key").unwrap();
        query.query_map([],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
    }).await.unwrap()
}

async fn management_cache_scenario(root: PathBuf) {
    use crate::runtime::forge_boards::{CacheGate,CACHE_GATE,CACHE_GATE_HOLD};
    let bound = CACHE_GATE_HOLD / 3;
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    provider.set("/api/v4/projects/71/labels",serde_json::json!([]));
    provider.set("/api/v4/projects/71/boards",serde_json::json!([]));
    let NativeThread {runtime,agent:_agent,thread,account,..} = native_thread(&root,&provider.origin,&provider.pem,ci_provider::TOKEN,provider.context().repository,false).await;
    let owner = ForgeReadOwner::Thread {thread_id:thread.to_string()};
    let cancel = CancellationToken::new();
    for resource in [ManagementResource::Metadata,ManagementResource::Projects,ManagementResource::Boards] {
        let first = management_observation(&runtime,&owner,resource,false,&cancel).await.unwrap();
        let rows = management_cache_rows(&root).await;
        assert!(rows.iter().any(|row| row.0.contains(&format!("{}:",resource.namespace()))));
        for _ in 0..3 {
            let repeated = management_observation(&runtime,&owner,resource,false,&cancel).await.unwrap();
            assert_eq!(repeated["data"],first["data"]);
            assert_eq!(management_cache_rows(&root).await,rows,"identical handler observations must preserve durable rows, revisions and timestamps");
        }
        let offline = management_observation(&runtime,&owner,resource,true,&cancel).await.unwrap();
        assert_eq!(offline["data"],first["data"]);
        assert_eq!(offline["fetched_ms"],first["fetched_ms"]);
    }
    for resource in [ManagementResource::Metadata,ManagementResource::Projects,ManagementResource::Boards] {
        for offline in [false,true] {
            for cancel_request in [false,true] {
                let key = resource.key();
                let (entered_tx,entered) = tokio::sync::oneshot::channel();
                let (release,release_rx) = std::sync::mpsc::channel();
                *CACHE_GATE.lock() = Some(CacheGate {account:account.clone(),key,entered:entered_tx,release:release_rx});
                let request_cancel = CancellationToken::new();
                let started = std::time::Instant::now();
                let pending = {
                    let runtime = runtime.clone(); let owner = owner.clone(); let cancel = request_cancel.clone();
                    tokio::spawn(async move {Box::pin(management_observation(&runtime,&owner,resource,offline,&cancel)).await})
                };
                // A bound well under the gate's hold: cache work on the async
                // worker would hold it for all of CACHE_GATE_HOLD. Reaching the
                // gate fetches over HTTPS and runs Git, which takes seconds on a
                // loaded two-core Windows runner.
                tokio::time::timeout(bound,entered).await.unwrap().unwrap();
                assert!(started.elapsed() < bound,"cache work blocked the single async worker");
                assert!(!pending.is_finished(),"cache gate must still be closed");
                let status_started = std::time::Instant::now();
                // The gate holds the cache job until after this returns, so a status
                // that waited on it would take the whole hold: the bound proves it doesn't.
                // The bound is not a latency budget. Status runs about seven git
                // processes in sequence: ~26 ms on bombus, ~140 ms idle on the 2015
                // Intel MacBook Pro, and over 250 ms there under the full suite.
                let status = tokio::time::timeout(bound,Box::pin(runtime.native_forge_status(thread.as_str(),None))).await.unwrap().unwrap();
                assert_eq!(status.state,ForgeBindingState::SignedIn);
                println!("MANAGEMENT_CACHE_STATUS {resource:?} offline={offline} cancelled={cancel_request} elapsed_us={}", status_started.elapsed().as_micros());
                if cancel_request {request_cancel.cancel();}
                release.send(()).unwrap();
                let outcome = pending.await.unwrap();
                assert_eq!(outcome.is_err(),cancel_request,"late cancellation must not publish a cache result");
            }
        }
    }
    let (entered_tx,entered) = tokio::sync::oneshot::channel();
    let (release,release_rx) = std::sync::mpsc::channel();
    *CACHE_GATE.lock() = Some(CacheGate {account:account.clone(),key:ManagementResource::Projects.key(),entered:entered_tx,release:release_rx});
    let pending = {let runtime = runtime.clone(); let owner = owner.clone(); tokio::spawn(async move {Box::pin(management_observation(&runtime,&owner,ManagementResource::Projects,true,&CancellationToken::new())).await})};
    tokio::time::timeout(bound,entered).await.unwrap().unwrap();
    // Fence the durable local revocation, not unrelated upstream token-revoke I/O.
    let previous = runtime.core().forge_account(&account).unwrap().unwrap();
    let mut revoked = previous.clone(); revoked.state = ForgeAccountState::Revoked; revoked.authorization_generation += 1;
    assert!(runtime.core().compare_exchange_forge_account(Some(&previous),&revoked).unwrap());
    release.send(()).unwrap();
    assert!(pending.await.unwrap().is_err(),"revocation while cache work waits cannot return an authorized snapshot");
    runtime.shutdown().await;
    println!("{SUCCESS}");
}

/// #250: genuine selected-file consent, native owner and human approval under Yolo.
async fn variable_scenario(root: PathBuf) {
    const CANARY: &[u8] = b"private-ci-value-250-never-in-transcript\n";
    let log_path = root.join("variable-test.log");
    let log_file = std::sync::Mutex::new(std::fs::File::create(&log_path).unwrap());
    tracing::subscriber::set_global_default(tracing_subscriber::fmt().with_ansi(false).with_max_level(tracing::Level::TRACE)
        .with_writer(log_file).finish()).unwrap();
    tracing::info!("CI_VARIABLE_LOG_CAPTURE_POSITIVE_CONTROL");
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::variables::enable(&provider);
    let repository = provider.context().repository;
    let NativeThread { runtime, agent: _agent, thread, session, .. } = native_thread(&root, &provider.origin, &provider.pem,
        ci_provider::TOKEN, repository, true).await;
    let cancel = CancellationToken::new();
    let tokens = Arc::new(crate::auth::NoTokens);
    let auth = crate::auth::Authenticator::new(noli_platform::user::UserId::current().unwrap(), tokens.clone());
    let grant = auth.authenticate(&crate::listener::PeerIdentity { transport: crate::listener::Transport::UnixSocket,
        user: Some(noli_platform::user::UserId::current().unwrap()), description: "isolated variable controller".into() }, None, 100).unwrap();
    let sessions = crate::rpc::Sessions::new(tokens);
    let rpc = sessions.open(&grant, "Variable approval".into(), 100);
    let caller = crate::rpc::Caller { session_id: rpc.id.clone(), scopes: grant.scopes, mesh_peer: None,
        lifetime: Some(rpc.revoked.clone()), forge_controller: None };
    let owner = ForgeReadOwner::Thread { thread_id: thread.to_string() };
    let subject = ForgeApprovalSubject::Thread { thread_id: thread.to_string() };
    let select = |request| { let (runtime, owner, caller, cancel) = (&runtime, &owner, &caller, &cancel);
        async move { Box::pin(runtime.forge_release_assets_request(owner, caller, request, cancel)).await.unwrap() } };
    let ForgeReleaseAssetResponse::Staging { selection_id, .. } = select(ForgeReleaseAssetRequest::Begin {
        name: "deploy-token.txt".into(), size: CANARY.len() as u64, content_type: "text/plain".into() }).await else { panic!("staging expected"); };
    select(ForgeReleaseAssetRequest::Append { selection_id: selection_id.clone(), offset: 0, bytes: CANARY.to_vec() }).await;
    select(ForgeReleaseAssetRequest::Seal { selection_id: selection_id.clone() }).await;
    let ForgeReleaseAssetResponse::HandedOver { asset, .. } = select(ForgeReleaseAssetRequest::Handover { selection_id }).await else { panic!("explicit handover expected"); };
    let proposal = ForgeWriteToolProposal { target: None, precondition: None, payload: ForgeWriteToolPayload::Variables {
        operation: ForgeVariableWrite::Create {
            target: ForgeVariableTarget { scope: ForgeVariableScope::GitlabProject, kind: ForgeVariableKind::Secret, key: "DEPLOY_TOKEN".into() },
            flags: ForgeVariableFlags { protected: true, visibility: None, selected_repository_ids: Vec::new(), masked: true, hidden: false, raw: true, environment_scope: "*".into(), description: Some("CI deployment".into()) },
            selection_id: asset.selection_id.clone(),
        },
    } };
    let authority = runtime.native_forge_approval_authority(thread.as_str(), runtime.supervisor(thread.as_str()), &session, &cancel).await.unwrap();
    let mut changed = runtime.forge_approval_changes.subscribe();
    let send = { let runtime = runtime.clone(); tokio::spawn(async move {
        Box::pin(runtime.propose_native_forge_write(&authority, &CommandId::generate(), proposal, crate::rpc::now_ms() + 60_000)).await
    }) };
    tokio::pin!(send);
    let view = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            changed.borrow_and_update();
            let inputs = runtime.core().forge_approval_inputs(Some(&subject), None, false, crate::rpc::now_ms()).unwrap();
            if let Some(input) = inputs.inputs.into_iter().next() {
                let TimelineBody::Input { prompt: InputPrompt::ForgeApproval { approval }, .. } = input.body else { panic!("dock approval expected"); };
                break approval;
            }
            tokio::select! {
                changed = changed.changed() => changed.unwrap(),
                result = &mut send => panic!("Yolo must not decide a variable operation: {result:?}"),
            }
        }
    }).await.unwrap();
    let id = view.operation.identity.operation_id.clone();
    assert_eq!(view.approval.state, ForgeApprovalState::Pending);
    assert_eq!(provider.variables.effects.load(Ordering::SeqCst), 0);
    assert!(provider.variables.writes.lock().is_empty());
    let secret = std::str::from_utf8(CANARY).unwrap();
    assert!(!serde_json::to_string(&view).unwrap().contains("private-ci-value-250"));
    let answer = ForgeApprovalAnswer { operation_id: id.clone(), digest: view.approval.binding.digest,
        decision: ForgeApprovalDecision::Approve { destructive_confirmation: None } };
    Box::pin(runtime.forge_approvals_request(subject.clone(), &caller, Some(&CommandId::generate()),
        ForgeApprovalsRequest::Decide { answer }, &cancel)).await.unwrap();
    let admission = tokio::time::timeout(Duration::from_secs(30), &mut send).await.unwrap().unwrap().unwrap();
    assert!(!serde_json::to_string(&admission).unwrap().contains("private-ci-value-250"));
    let operation = runtime.core().forge_mutation(&id).unwrap().unwrap();
    assert_eq!(operation.state, ForgeMutationState::Acknowledged);
    assert_eq!(provider.variables.effects.load(Ordering::SeqCst), 1);
    let writes = provider.variables.writes.lock();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].2["value"].as_str(), Some(secret), "only the approved native request receives the original value bytes");
    drop(writes);
    let approval = runtime.core().forge_approval(&id).unwrap().unwrap();
    assert_eq!(approval.receipt.as_ref().unwrap().policy, None);
    let inputs = runtime.core().forge_approval_inputs(Some(&subject), None, false, crate::rpc::now_ms()).unwrap();
    for output in [serde_json::to_string(&operation).unwrap(), serde_json::to_string(&approval).unwrap(), serde_json::to_string(&inputs).unwrap()] {
        assert!(!output.contains("private-ci-value-250"), "no selected content in journal, receipt or transcript approval history");
    }
    let metadata = runtime.forge_variables_request(&owner, ForgeVariablesRequest { offline: false,
        read: ForgeVariableRead::List { scope: ForgeVariableScope::GitlabProject, kind: ForgeVariableKind::Secret, page: 1 } }, &cancel).await.unwrap();
    assert!(!serde_json::to_string(&metadata).unwrap().contains("private-ci-value-250"));
    let cache_rows = || {
        let path = root.join(noli_core::forge_cache::CACHE_FILE_NAME);
        async move {
            tokio::task::spawn_blocking(move || {
                let db = rusqlite::Connection::open(path).unwrap();
                let mut query = db.prepare("SELECT cache_key,body,fetched_ms,checked_ms,validators,revision,bytes FROM resources WHERE instr(cache_key,'variables:')>0 ORDER BY cache_key").unwrap();
                query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?, row.get::<_, String>(4)?, row.get::<_, String>(5)?, row.get::<_, i64>(6)?)))
                    .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
            }).await.unwrap()
        }
    };
    let original_rows = cache_rows().await;
    assert_eq!(original_rows.len(), 1);
    for _ in 0..3 {
        let repeated = runtime.forge_variables_request(&owner, ForgeVariablesRequest { offline: false,
            read: ForgeVariableRead::List { scope: ForgeVariableScope::GitlabProject, kind: ForgeVariableKind::Secret, page: 1 } }, &cancel).await.unwrap();
        assert_eq!(repeated.snapshot.data, metadata.snapshot.data);
        assert_eq!(cache_rows().await, original_rows, "identical online reads must preserve cache rows, revisions and timestamps");
    }
    let offline = runtime.forge_variables_request(&owner, ForgeVariablesRequest { offline: true,
        read: ForgeVariableRead::List { scope: ForgeVariableScope::GitlabProject, kind: ForgeVariableKind::Secret, page: 1 } }, &cancel).await.unwrap();
    assert_eq!(offline.snapshot.data, metadata.snapshot.data);
    assert_eq!(offline.snapshot.fetched_ms, original_rows[0].2);
    assert_eq!(offline.snapshot.freshness, ForgeFreshness::Stale { checked_ms: original_rows[0].3, reason: ForgeStaleReason::Offline });
    assert_eq!(cache_rows().await, original_rows, "offline reads must not rewrite the cache");
    let mut changed_metadata = provider.replies.lock()["/api/v4/projects/71/variables"].body.clone();
    changed_metadata[0]["description"] = serde_json::json!("Updated deployment credential");
    provider.set("/api/v4/projects/71/variables", changed_metadata);
    let changed = runtime.forge_variables_request(&owner, ForgeVariablesRequest { offline: false,
        read: ForgeVariableRead::List { scope: ForgeVariableScope::GitlabProject, kind: ForgeVariableKind::Secret, page: 1 } }, &cancel).await.unwrap();
    assert_ne!(changed.snapshot.data, metadata.snapshot.data);
    let changed_rows = cache_rows().await;
    assert_eq!(changed_rows.len(), original_rows.len());
    assert_ne!(changed_rows[0].5, original_rows[0].5, "changed metadata must receive a new durable revision");
    select(ForgeReleaseAssetRequest::RevokeHandover { selection_id: asset.selection_id }).await;
    assert!(runtime.selected_variable_bytes(&operation.identity).await.is_err(), "revoked selections cannot supply a future value");
    runtime.shutdown().await;
    let logs = std::fs::read_to_string(&log_path).unwrap();
    assert!(logs.contains("CI_VARIABLE_LOG_CAPTURE_POSITIVE_CONTROL"), "log absence must have a positive control");
    assert!(!logs.contains("private-ci-value-250"), "native diagnostics must not log selected content");
    println!("{SUCCESS}");
}

#[tokio::test]
async fn ci_native_reads_need_a_person_outside_yolo_and_no_question_in_yolo() {
    let Some(root) = isolated("ci_native_reads_need_a_person_outside_yolo_and_no_question_in_yolo").await else { return; };
    for forge in [ForgeKind::Github, ForgeKind::Gitlab] {
        let directory = root.join(if forge == ForgeKind::Github { "github" } else { "gitlab" });
        std::fs::create_dir(&directory).unwrap();
        let provider = ci_provider::Fixture::start(forge).await.unwrap();
        ci_provider::actions::enable(&provider);
        let NativeThread { runtime, agent: _agent, thread, session, account } = native_thread(&directory,
            &provider.origin, &provider.pem, ci_provider::TOKEN, provider.context().repository, false).await;
        let supervisor = runtime.supervisor(thread.as_str());
        let owner = runtime.attachment_owner(thread.as_str(), &supervisor, &session).unwrap();
        let mut run = provider.run_handle();
        run.account = account;
        let job_id = if forge == ForgeKind::Github { "802" } else { "803" };
        let mut job = run.clone();
        job.kind = ForgeResourceKind::Job;
        job.resource = if forge == ForgeKind::Github { ForgeResourceId::Github { id: job_id.into(), node_id: None, number: None } }
            else { ForgeResourceId::Gitlab { id: job_id.into(), number: None } };
        job.web_url = format!("{}/group/repo/{}{job_id}", provider.origin.web_base,
            if forge == ForgeKind::Github { "actions/runs/501/job/" } else { "-/jobs/" });
        let selection = ForgeCiDataSelection { run, job, sha: ci_provider::SHA.into(), attempt: (forge == ForgeKind::Github).then_some(2) };
        let request = |read| noli_protocol::ThreadControlRequest { id: "native-ci-read".into(), session: session.clone(),
            tool: "noli_forge_read_v1".into(), requester: None, arguments: serde_json::to_value(ForgeReadToolRequest::Read { read, byte_budget: 65536 }).unwrap() };
        let cancel = CancellationToken::new();
        let options = request(ForgeReadToolIntent::CiActions(ForgeCiActionsRequest::Inspect {
            selection: ForgeCiSelection { sha: Some(ci_provider::SHA.into()), git_ref: Some("topic".into()), ..Default::default() },
            workflow_id: (forge == ForgeKind::Github).then(|| "42".into()),
        }));
        let page = runtime.native_forge_read(thread.as_str(), &supervisor, &options, owner.clone(), &cancel).await.unwrap();
        assert!(page.next_cursor.is_none());
        let options: ForgeCiActionsResponse = serde_json::from_str(&page.content).unwrap();
        assert_eq!(options.target.kind, ForgeResourceKind::Repository);
        let artifact_id = if forge == ForgeKind::Github { "601" } else { "803" };
        let download = request(ForgeReadToolIntent::DownloadArtifact { selection: selection.clone(), artifact_id: artifact_id.into() });
        let page = runtime.native_forge_read(thread.as_str(), &supervisor, &download, owner.clone(), &cancel).await.unwrap();
        assert!(page.next_cursor.is_none());
        let metadata: ForgeCiDataResponse = serde_json::from_str(&page.content).unwrap();
        assert!(matches!(metadata.data, ForgeCiData::Artifact(ForgeCiStoredArtifact { ticket: Some(_), .. })));
        assert!(!page.content.contains("failure detail") && !page.content.contains("signed="));
        for read in [ForgeReadToolIntent::Log { selection: selection.clone(), window: ForgeCiLogWindow::Tail { length: 64 } },
            ForgeReadToolIntent::Report { selection: selection.clone(), artifact_id: None },
            ForgeReadToolIntent::Report { selection: selection.clone(), artifact_id: Some(artifact_id.into()) }] {
            assert!(runtime.native_forge_read(thread.as_str(), &supervisor, &request(read), owner.clone(), &cancel).await.is_err(),
                "discovery and download must not grant log, report or JUnit access");
        }
        assert!(runtime.core().has_live_inputs(&thread).unwrap(), "denied native CI content must publish a durable dock prompt");
        let (_, timeline, _, _) = runtime.core().snapshot(&thread).unwrap();
        let consent_inputs: Vec<_> = timeline.iter().filter_map(|item| match &item.body {
            TimelineBody::Input { request_id, prompt: InputPrompt::ForgeReadConsent { selection: selected, class }, state: InputState::Live, .. } => {
                assert_eq!(selected, &selection, "dock consent must bind the exact native job/run/head/attempt");
                Some((request_id.clone(), class.clone()))
            }, _ => None,
        }).collect();
        assert_eq!(consent_inputs.len(), 3, "log, provider reports and JUnit each need their own durable question");
        let log_read = request(ForgeReadToolIntent::Log { selection: selection.clone(), window: ForgeCiLogWindow::Tail { length: 64 } });
        assert!(runtime.native_forge_read(thread.as_str(), &supervisor, &log_read, owner.clone(), &cancel).await.is_err());
        let (_, repeated, _, _) = runtime.core().snapshot(&thread).unwrap();
        assert_eq!(repeated.len(), timeline.len(), "repeated denied reads must coalesce their dock prompt");
        let tokens = Arc::new(crate::auth::NoTokens);
        let auth = crate::auth::Authenticator::new(noli_platform::user::UserId::current().unwrap(), tokens.clone());
        let grant = auth.authenticate(&crate::listener::PeerIdentity { transport:crate::listener::Transport::UnixSocket,
            user:Some(noli_platform::user::UserId::current().unwrap()), description:"CI content consent controller".into() },None,100).unwrap();
        let sessions = crate::rpc::Sessions::new(tokens);
        let controller_session = sessions.open(&grant,"CI content consent".into(),100);
        let controller = runtime.forge_logins.open_session(&controller_session.revoked).unwrap();
        let caller = crate::rpc::Caller { session_id:controller_session.id.clone(),scopes:grant.scopes,mesh_peer:None,
            lifetime:Some(controller_session.revoked.clone()),forge_controller:Some(controller.controller()) };
        let (log_id, _) = consent_inputs.iter().find(|(_, class)| *class == ForgeReadContentClass::Log).unwrap();
        assert!(runtime.answer(thread.as_str(), log_id.clone(), InputAnswer::Confirmed { confirmed:true }).await.is_err(), "generic/native inputs must not bypass human-controller authentication");
        let before_permission = provider.seen.lock().len();
        runtime.answer_forge_read_consent(thread.as_str(), &caller, log_id, InputAnswer::Confirmed { confirmed:true }).await.unwrap();
        assert_eq!(provider.seen.lock().len(), before_permission, "recording consent must not wait for or call the provider");
        let page = runtime.native_forge_read(thread.as_str(), &supervisor, &log_read, owner.clone(), &cancel).await.unwrap();
        let response: ForgeCiDataResponse = serde_json::from_str(&page.content).unwrap();
        assert!(matches!(response.data, ForgeCiData::Log(_)), "permitted content must use the production native read handler");
        assert!(runtime.native_forge_read(thread.as_str(), &supervisor, &request(ForgeReadToolIntent::Report { selection:selection.clone(),artifact_id:None }), owner.clone(), &cancel).await.is_err(), "granting the log must not authorize reports");
        // A human denial is remembered: the same content raises no new question.
        let (reports_id, _) = consent_inputs.iter().find(|(_, class)| *class == ForgeReadContentClass::Report { artifact_id: None }).unwrap();
        runtime.answer_forge_read_consent(thread.as_str(), &caller, reports_id, InputAnswer::Confirmed { confirmed:false }).await.unwrap();
        let (_, answered, _, _) = runtime.core().snapshot(&thread).unwrap();
        let denied_again = runtime.native_forge_read(thread.as_str(), &supervisor, &request(ForgeReadToolIntent::Report { selection:selection.clone(),artifact_id:None }), owner.clone(), &cancel).await.err().map(|failure| failure.to_string());
        assert_eq!(denied_again.as_deref(), Some("A human denied this exact CI content read in Noli. Continue without it; do not ask again for this content."), "a denied read returns the human's decision");
        let (_, after_denial, _, _) = runtime.core().snapshot(&thread).unwrap();
        assert_eq!(after_denial.len(), answered.len(), "a denied question is not raised again");
        // Yolo reads the still-unanswered JUnit content without a new question.
        // The person's denial of provider reports still stands.
        let junit = request(ForgeReadToolIntent::Report { selection: selection.clone(), artifact_id: Some(artifact_id.into()) });
        let mut settings = runtime.core().thread(&thread).unwrap().settings;
        settings.approval = ApprovalMode::Never;
        runtime.core().decide(&thread, &[DecidedEvent::ThreadSettingsChanged { settings: settings.clone() }]).unwrap();
        let (_, before_yolo, _, _) = runtime.core().snapshot(&thread).unwrap();
        let page = runtime.native_forge_read(thread.as_str(), &supervisor, &junit, owner.clone(), &cancel).await.unwrap();
        let response: ForgeCiDataResponse = serde_json::from_str(&page.content).unwrap();
        assert!(matches!(response.data, ForgeCiData::Reports(_)), "Yolo reads the requested JUnit report through the production handler");
        runtime.native_forge_read(thread.as_str(), &supervisor, &junit, owner.clone(), &cancel).await.unwrap();
        let denied_in_yolo = runtime.native_forge_read(thread.as_str(), &supervisor, &request(ForgeReadToolIntent::Report { selection:selection.clone(),artifact_id:None }), owner.clone(), &cancel).await.err().map(|failure| failure.to_string());
        assert_eq!(denied_in_yolo.as_deref(), Some("A human denied this exact CI content read in Noli. Continue without it; do not ask again for this content."));
        let (_, in_yolo, _, _) = runtime.core().snapshot(&thread).unwrap();
        assert_eq!(in_yolo.len(), before_yolo.len(), "Yolo reads raise no dock question");
        // Leaving Yolo ends its automatic grant; the person's log grant remains.
        settings.approval = ApprovalMode::AlwaysAsk;
        runtime.core().decide(&thread, &[DecidedEvent::ThreadSettingsChanged { settings }]).unwrap();
        assert!(runtime.native_forge_read(thread.as_str(), &supervisor, &junit, owner.clone(), &cancel).await.is_err(), "the Yolo grant must not outlive Yolo");
        runtime.native_forge_read(thread.as_str(), &supervisor, &log_read, owner.clone(), &cancel).await.unwrap();
        if forge == ForgeKind::Github {
            let signed = provider.data.signed.lock().len();
            let mut wrong_attempt = selection;
            wrong_attempt.attempt = Some(1);
            assert!(runtime.native_forge_read(thread.as_str(), &supervisor, &request(ForgeReadToolIntent::DownloadArtifact {
                selection: wrong_attempt, artifact_id: artifact_id.into(),
            }), owner, &cancel).await.is_err());
            assert_eq!(provider.data.signed.lock().len(), signed, "wrong attempts must fail before byte I/O");
        }
        assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
        let calls = provider.seen.lock().len();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(provider.seen.lock().len(), calls, "native CI reads must stay idle after their explicit request completes");
        runtime.shutdown().await;
    }
    println!("{SUCCESS}");
}

#[tokio::test]
async fn native_variables_keep_values_private_and_require_human_approval_in_yolo() {
    if let Some(root) = isolated("native_variables_keep_values_private_and_require_human_approval_in_yolo").await { variable_scenario(root).await; }
}

#[tokio::test]
async fn private_trigger_provider_echo_never_enters_durable_or_thread_records() {
    let Some(root) = isolated("private_trigger_provider_echo_never_enters_durable_or_thread_records").await else { return; };
    let provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::actions::enable(&provider);
    provider.actions.private_trigger_error_status.store(500,Ordering::SeqCst);
    let repository = provider.context().repository;
    let NativeThread {runtime,agent:_agent,thread,account,..} = native_thread(&root,&provider.origin,&provider.pem,ci_provider::TOKEN,repository.clone(),false).await;
    let cancel = CancellationToken::new();
    let tokens = Arc::new(crate::auth::NoTokens);
    let auth = crate::auth::Authenticator::new(noli_platform::user::UserId::current().unwrap(), tokens.clone());
    let grant = auth.authenticate(&crate::listener::PeerIdentity {transport:crate::listener::Transport::UnixSocket,user:Some(noli_platform::user::UserId::current().unwrap()),description:"private CI error regression".into()},None,100).unwrap();
    let sessions = crate::rpc::Sessions::new(tokens);
    let session = sessions.open(&grant,"Private CI approval".into(),100);
    let controller = runtime.forge_logins.open_session(&session.revoked).unwrap();
    let caller = crate::rpc::Caller {session_id:session.id.clone(),scopes:grant.scopes,mesh_peer:None,lifetime:Some(session.revoked.clone()),forge_controller:Some(controller.controller())};
    let subject = ForgeApprovalSubject::Thread {thread_id:thread.to_string()};
    let secret = ci_provider::actions::PRIVATE_TRIGGER_TOKEN;
    let selected = runtime.forge_ci_trigger_request(&caller,ForgeAccountsRequest::SelectCiTrigger {repository:repository.clone(),subject:subject.clone(),git_ref:"topic".into(),sha:ci_provider::SHA.into(),trigger_id:"88".into(),token:ForgeTokenInput(secret.into())},&cancel).await.unwrap();
    let ForgeAccountsResponse::SelectCiTrigger {selection_id,..} = selected else {panic!("missing private selection")};
    let target = ForgeResourceHandle {origin:repository.origin.clone(),account,repository:repository.id.clone(),kind:ForgeResourceKind::Repository,resource:ForgeResourceId::Gitlab {id:"71".into(),number:None},web_url:format!("{}/group/repo",provider.origin.web_base)};
    let response = Box::pin(runtime.forge_approvals_request(subject.clone(),&caller,Some(&CommandId::generate()),ForgeApprovalsRequest::Prepare {proposal:ForgeWriteProposal {target,payload:ForgeMutationPayload::Ci {action:ForgeCiAction::TriggerPipeline {git_ref:"topic".into(),sha:ci_provider::SHA.into(),variables:Default::default(),inputs:Default::default(),trigger:ForgeCiPipelineTrigger::PrivateToken {selection_id}}},precondition:ForgeMutationPrecondition::Ci}},&cancel)).await.unwrap();
    let ForgeApprovalsResponse::Approval(view) = response else {panic!("missing exact approval")};
    let operation = view.operation.identity.operation_id.clone();
    let answer = ForgeApprovalAnswer {operation_id:operation.clone(),digest:view.approval.binding.digest.clone(),decision:ForgeApprovalDecision::Approve {destructive_confirmation:None}};
    let response = Box::pin(runtime.forge_approvals_request(subject,&caller,Some(&CommandId::generate()),ForgeApprovalsRequest::Decide {answer},&cancel)).await;
    assert!(!format!("{response:?}").contains(secret),"returned approval errors must not echo the private token");
    let stored = runtime.core().forge_mutation(&operation).unwrap().unwrap();
    assert_eq!(stored.state,ForgeMutationState::Unknown);
    assert!(stored.detail.as_deref().is_some_and(|detail|detail.contains("HTTP 500")));
    let approval = runtime.core().forge_approval(&operation).unwrap().unwrap();
    assert_eq!(approval.state,ForgeApprovalState::Consumed);
    let authority = runtime.user_forge_approval_authority(thread.as_str(),&caller,&cancel).await.unwrap();
    let status = runtime.read_forge_approval(&authority,&operation).await.unwrap();
    let events = runtime.core().thread_events(&thread).unwrap();
    assert!(events.iter().any(|event|event.command_id.as_ref().is_some_and(|id|id.as_str().starts_with(&format!("forge-attention:{operation}:")))),"the real failure must reach thread attention");
    for text in [serde_json::to_string(&view).unwrap(),serde_json::to_string(&stored).unwrap(),serde_json::to_string(&approval).unwrap(),serde_json::to_string(&status).unwrap(),format!("{events:?}"),format!("{:?}",runtime.core().thread(&thread).unwrap())] {
        assert!(!text.contains(secret),"private provider echoes must not reach durable approvals, status or thread state");
    }
    assert_eq!(provider.actions.writes.lock().len(),1,"a failed trigger is never replayed");
    runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[test]
fn management_cache_handlers_are_nonblocking_noop_free_and_authority_fenced() {
    // One cache job may occupy half the blocking pool. Status must use the
    // remaining worker, even though async coordination has only one thread.
    tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(2).build().unwrap().block_on(async {
        if let Some(root) = isolated("management_cache_handlers_are_nonblocking_noop_free_and_authority_fenced").await {management_cache_scenario(root).await;}
    });
}

#[test]
fn native_forge_entrypoint_futures_have_bounded_inline_state() {
    use noli_forge::transport::{ApiRequest, ForgeRequester};
    // Infer opaque future layouts without constructing them on the test stack.
    macro_rules! future_bytes {
        ($method:expr, $($argument:ty),* $(,)?) => {{
            fn bytes<F: Future>(_: impl FnOnce($($argument),*) -> F) -> usize {
                std::mem::size_of::<F>()
            }
            bytes($method)
        }};
    }

    let read = future_bytes!(Runtime::native_forge_read,
        &'static Arc<Runtime>, &'static str, &'static Arc<crate::runtime::Supervisor>,
        &'static noli_protocol::ThreadControlRequest, (BindingId, i64), &'static CancellationToken);
    let approval = future_bytes!(Runtime::forge_approvals_request,
        &'static Arc<Runtime>, ForgeApprovalSubject, &'static crate::rpc::Caller,
        Option<&'static CommandId>, ForgeApprovalsRequest, &'static CancellationToken);
    let lookup = future_bytes!(crate::sources::lookup,
        &'static Runtime, &'static ForgeOriginId, &'static ForgeAccountId, &'static str);
    let request = future_bytes!(<crate::forge_accounts::AuthorizedForgeClient as ForgeRequester>::request,
        &'static crate::forge_accounts::AuthorizedForgeClient, ApiRequest, &'static CancellationToken);
    let before_send = future_bytes!(crate::forge_accounts::AuthorizedForgeClient::request_with_before_send,
        &'static crate::forge_accounts::AuthorizedForgeClient, ApiRequest, &'static CancellationToken,
        fn() -> std::future::Ready<std::result::Result<(), noli_forge::ForgeError>>);
    eprintln!("authorized future bytes: request={request}, before_send={before_send}");
    eprintln!("native entrypoint future bytes: read={read}, approval={approval}, lookup={lookup}");
    let pointer = std::mem::size_of::<usize>();
    assert_eq!(request, pointer, "authorized reads must not inline credential and transport state");
    assert_eq!(before_send, pointer, "final-send reads must not inline the revalidation state machine");
    assert_eq!(read, pointer, "native reads must not inline the combined provider state machine");
    for (name, size) in [("approval", approval), ("lookup", lookup)] {
        assert!(size <= 64 * 1024, "{name} must not inline nested provider state machines: {size} bytes");
    }
}

#[tokio::test]
async fn documented_gitlab_reads_reach_the_real_native_handler() {
    let Some(root) = isolated("documented_gitlab_reads_reach_the_real_native_handler").await else { return; };
    let mut provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    provider.origin.graphql_base = Some(format!("{}/api/graphql", provider.origin.web_base));
    ci_provider::actions::enable(&provider);
    provider.set("/api/v4/projects/71/milestones", serde_json::json!([]));
    let item = serde_json::json!({"id":"gid://gitlab/WorkItem/345","iid":"345","title":"Fixture work item",
        "webUrl":format!("{}/group/repo/-/work_items/345",provider.origin.web_base),
        "namespace":{"id":"gid://gitlab/Namespaces::ProjectNamespace/71","fullPath":"group/repo"},
        "project":{"id":"gid://gitlab/Project/71","fullPath":"group/repo"},
        "workItemType":{"id":"gid://gitlab/WorkItems::Type/1","name":"Issue","canUserCreateItems":true,"widgetDefinitions":[]},
        "confidential":false,"state":"OPEN","updatedAt":"2026-10-17T11:25:30Z","lockVersion":1,"author":null,
        "userPermissions":{"updateWorkItem":true,"deleteWorkItem":true,"setWorkItemMetadata":true,"adminParentLink":true},"widgets":[]});
    provider.set("work-items-list", serde_json::json!({"data":{"namespace":{"fullPath":"group/repo","workItems":{"nodes":[item.clone()],"pageInfo":{"hasNextPage":false}}}}}));
    provider.set("work-items-read", serde_json::json!({"data":{"namespace":{"fullPath":"group/repo","workItem":item}}}));
    let NativeThread { runtime, agent: _agent, thread, session, account } = native_thread(&root,
        &provider.origin, &provider.pem, ci_provider::TOKEN, provider.context().repository, true).await;
    let supervisor = runtime.supervisor(thread.as_str());
    let owner = runtime.attachment_owner(thread.as_str(), &supervisor, &session).unwrap();
    let mut review = provider.review_handle(); review.account = account;
    let scope = serde_json::json!({"kind":"project","project_id":"71","full_path":"group/repo"});
    // Only deployment/repository identities are substituted for the isolated fixture.
    let mut reads = vec![
        serde_json::json!({"resource":"work_items","request":{"action":"list","scope":scope,"type_ids":[]}}),
        serde_json::json!({"resource":"work_items","request":{"action":"read","iid":"345","scope":scope}}),
        serde_json::json!({"resource":"ci_actions","request":{"op":"inspect","workflow_id":null,"selection":{"review":review,"git_ref":"topic","sha":ci_provider::SHA}}}),
        serde_json::json!({"resource":"issues","request":{"offline":false,"read":{"action":"list","page":1,"query":{"provider":"gitlab","labels":[],"order_by":"iid","search":"","sort":"desc","state":"opened"}}}}),
    ];
    provider.set("/api/v4/projects/71/issues", serde_json::json!([]));
    for (include_inherited, state) in [(true,"open"),(false,"all")] {
        reads.push(serde_json::json!({"resource":"metadata","request":{"offline":false,"read":{"action":"milestones","include_inherited":include_inherited,"page":1,"scope":{"scope":"repository"},"state":state}}}));
    }
    for read in reads {
        let arguments = serde_json::json!({"action":"read","read":read});
        serde_json::from_value::<ForgeReadToolRequest>(arguments.clone()).unwrap();
        let request = noli_protocol::ThreadControlRequest { id:"documented-read".into(),session:session.clone(),tool:"noli_forge_read_v1".into(),requester:None,arguments };
        let page = runtime.native_forge_read(thread.as_str(), &supervisor, &request, owner.clone(), &CancellationToken::new()).await.unwrap();
        assert!(!page.content.is_empty());
    }
    let invalid = noli_protocol::ThreadControlRequest { id:"invalid-issue-filter".into(),session:session.clone(),tool:"noli_forge_read_v1".into(),requester:None,
        arguments:serde_json::json!({"action":"read","read":{"resource":"issues","request":{"offline":false,"read":{"action":"list","page":1,"query":{"provider":"gitlab","labels":[],"order_by":"updated_at","search":"","sort":"desc","state":"open"}}}}}) };
    let error = runtime.native_forge_read(thread.as_str(), &supervisor, &invalid, owner, &CancellationToken::new()).await.unwrap_err();
    assert!(format!("{error:?}").contains("state must be opened, closed, or all."), "{error:?}");
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst), 0);
    runtime.shutdown().await;
    println!("{SUCCESS}");
}

#[tokio::test]
async fn incident_work_item_scopes_are_served_without_rewriting_the_requests() {
    let Some(root) = isolated("incident_work_item_scopes_are_served_without_rewriting_the_requests").await else { return; };
    for (project_id, full_path, action) in [("584","security/panoptes","list"),("37","MelonSmasher/noli","read")] {
        let directory = root.join(project_id); std::fs::create_dir(&directory).unwrap();
        let mut provider = ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    provider.origin.graphql_base = Some(format!("{}/api/graphql", provider.origin.web_base));
        let mut project = provider.replies.lock()["/api/v4/projects/71"].body.clone();
        project["id"] = serde_json::json!(project_id.parse::<u64>().unwrap());
        project["path_with_namespace"] = serde_json::json!(full_path);
        project["web_url"] = serde_json::json!(format!("{}/{full_path}",provider.origin.web_base));
        provider.set(&format!("/api/v4/projects/{project_id}"), project.clone());
        provider.set("/api/v4/projects/group%2Frepo", project);
        let item = serde_json::json!({"id":"gid://gitlab/WorkItem/345","iid":"345","title":"Incident regression",
            "webUrl":format!("{}/{full_path}/-/work_items/345",provider.origin.web_base),
            "namespace":{"fullPath":full_path}, "project":{"id":format!("gid://gitlab/Project/{project_id}"),"fullPath":full_path},
            "workItemType":{"id":"gid://gitlab/WorkItems::Type/1","name":"Issue","canUserCreateItems":true,"widgetDefinitions":[]},
            "confidential":false,"state":"OPEN","updatedAt":"2026-10-17T11:25:30Z","lockVersion":1,"author":null,
            "userPermissions":{"updateWorkItem":true,"deleteWorkItem":true,"setWorkItemMetadata":true,"adminParentLink":true},"widgets":[]});
        provider.set("work-items-list", serde_json::json!({"data":{"namespace":{"fullPath":full_path,"workItems":{"nodes":[item.clone()],"pageInfo":{"hasNextPage":false}}}}}));
        provider.set("work-items-read", serde_json::json!({"data":{"namespace":{"fullPath":full_path,"workItem":item}}}));
        let mut repository = provider.context().repository;
        repository.id = StableRepositoryId::Gitlab { project_id:project_id.into() };
        let NativeThread { runtime, agent:_agent,thread,session,.. } = native_thread(&directory,&provider.origin,&provider.pem,ci_provider::TOKEN,repository,true).await;
        let supervisor = runtime.supervisor(thread.as_str());
        let owner = runtime.attachment_owner(thread.as_str(),&supervisor,&session).unwrap();
        let scope = serde_json::json!({"kind":"project","full_path":full_path,"project_id":project_id});
        let read = if action == "list" { serde_json::json!({"action":"list","scope":scope,"type_ids":[]}) }
            else { serde_json::json!({"action":"read","iid":"345","scope":scope}) };
        let request = noli_protocol::ThreadControlRequest { id:"incident-work-item".into(),session,tool:"noli_forge_read_v1".into(),requester:None,
            arguments:serde_json::json!({"action":"read","read":{"resource":"work_items","request":read}}) };
        let page = runtime.native_forge_read(thread.as_str(),&supervisor,&request,owner,&CancellationToken::new()).await.unwrap();
        assert!(page.content.contains("Incident regression"));
        runtime.shutdown().await;
    }
    println!("{SUCCESS}");
}

#[tokio::test]
async fn native_forge_write_progress_is_bounded_and_cleared_on_cancellation() {
    let Some(root)=isolated("native_forge_write_progress_is_bounded_and_cleared_on_cancellation").await else{return;};
    let provider=ci_provider::Fixture::start(ForgeKind::Gitlab).await.unwrap();
    ci_provider::actions::enable(&provider);
    let (notices,mut received)=tokio::sync::mpsc::unbounded_channel();
    let live=Arc::new(move |thread:&str,event:LiveEvent| {
        if let LiveEvent::Notice {message,source:Some(source),..}=event
            && source.starts_with("forge-write:") { let _=notices.send((thread.to_owned(),source,message)); }
    });
    let repository=provider.context().repository;
    let NativeThread{runtime,agent:_agent,thread,session,account}=native_thread_with_live(&root,&provider.origin,&provider.pem,ci_provider::TOKEN,repository.clone(),true,live).await;
    let cancel=CancellationToken::new();
    let authority=runtime.native_forge_approval_authority(thread.as_str(),runtime.supervisor(thread.as_str()),&session,&cancel).await.unwrap();
    let target=ForgeResourceHandle {origin:repository.origin.clone(),account,repository:repository.id.clone(),kind:ForgeResourceKind::Repository,
        resource:ForgeResourceId::Gitlab {id:"71".into(),number:None},web_url:format!("{}/group/repo",provider.origin.web_base)};
    let proposal=ForgeWriteToolProposal {target:Some(target),payload:ForgeWriteToolPayload::Ci {action:ForgeCiAction::TriggerPipeline {git_ref:"topic".into(),sha:ci_provider::SHA.into(),variables:Default::default(),inputs:Default::default(),trigger:Default::default()}},precondition:Some(ForgeMutationPrecondition::Ci)};
    let gate=provider.pause("/repository/commits/topic");
    let pending={let runtime=runtime.clone();let thread=thread.clone();tokio::spawn(async move {
        runtime.with_forge_write_progress(thread.as_str(),"held-provider",Box::pin(runtime.propose_native_forge_write(&authority,&CommandId::generate(),proposal,crate::rpc::now_ms()+60_000))).await
    })};
    tokio::time::timeout(Duration::from_secs(10),gate.entered.notified()).await.unwrap();
    let notice=tokio::time::timeout(Duration::from_secs(5),received.recv()).await.unwrap().unwrap();
    assert_eq!((&notice.0,notice.1.as_str()),(&thread.to_string(),"forge-write:held-provider"));
    assert!(notice.2.contains("Preparing forge write"),"the blocked preflight must not claim dispatch: {}",notice.2);
    assert!(!notice.2.contains(ci_provider::TOKEN));
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst),0);
    let calls=provider.seen.lock().len();
    let status=tokio::time::timeout(Duration::from_secs(2),Box::pin(runtime.native_forge_status(thread.as_str(),None))).await.unwrap().unwrap();
    assert_eq!(status.state,ForgeBindingState::SignedIn);
    let local=status.rate_limits.iter().find(|limit|limit.budget=="local").unwrap();
    assert!(local.remaining<local.limit,"headerless local pressure must be visible while the request waits");
    assert_eq!(provider.seen.lock().len(),calls,"status must not probe the provider");
    assert!(received.try_recv().is_err(),"unchanged preparation must not publish repeated notices");
    cancel.cancel();gate.release.notify_one();
    assert!(tokio::time::timeout(Duration::from_secs(5),pending).await.unwrap().unwrap().is_err());
    let cleared=received.recv().await.unwrap();
    assert_eq!((cleared.0,cleared.1),(notice.0,notice.1));assert!(cleared.2.is_empty());
    assert_eq!(provider.actions.effects.load(Ordering::SeqCst),0,"cancellation before approval cannot dispatch");
    assert!(received.try_recv().is_err(),"cancelled progress has no queued updates");
    runtime.shutdown().await;println!("{SUCCESS}");
}
