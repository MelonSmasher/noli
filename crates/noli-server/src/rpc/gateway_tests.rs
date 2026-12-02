//! Behavioral gateway admission, dispatch and latest-state stream coverage.
#![allow(clippy::unwrap_used, clippy::panic)]
use super::*;
use crate::auth::{Authenticator, NoTokens};
use crate::hub::Hub;
use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api::gateway::*;
use serde_json::json;

pub(super) fn fixture() -> (tempfile::TempDir, Arc<Shared>) {
    fixture_with_factory(Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())))
}

pub(super) fn fixture_with_factory(factory: crate::runtime::AgentFactory) -> (tempfile::TempDir, Arc<Shared>) {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(noli_core::Core::open_in_memory().unwrap());
    let hub = Hub::install(&core).unwrap();
    let gateway = crate::gateway::GatewayService::open_with_pricing_feed(
        dir.path(),
        Arc::new(crate::secrets::FileStore::new(
            dir.path().join("secrets.json"),
        )),
        "http://127.0.0.1:0/prices".into(),
    )
    .unwrap();
    let runtime = Runtime::with_factory_and_gateway(
        core.clone(),
        RuntimeConfig {
            identity: ServerIdentity {
                server_id: "gateway-test".into(),
                server_version: "0".into(),
                started_ms: 0,
            },
            data_dir: dir.path().into(),
            host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher {
                binary: None,
                path: None,
            }),
            omp_path: None,
            secrets: Arc::new(crate::secrets::FileStore::new(
                dir.path().join("secrets.json"),
            )),
            live: Arc::new(|_, _| {}),
        },
        factory,
        Some(gateway),
    )
    .unwrap();
    runtime.gateway.attach_runtime(Arc::downgrade(&runtime));
    runtime.gateway.start();
    runtime.gateway.start_replica(Arc::downgrade(&runtime));
    let auth = Authenticator::for_current_user(Arc::new(NoTokens)).unwrap();
    let shared = Arc::new(Shared {
        runtime,
        core,
        hub,
        sessions: crate::rpc::Sessions::new(auth.tokens().clone()),
        descriptor: crate::descriptor("gateway-test", &auth),
        auth,
        inflight: Arc::default(),
        limits: noli_wire::Limits::DEFAULT,
        shutdown: CancellationToken::new(),
    });
    (dir, shared)
}

fn requests() -> Vec<(GatewayRequest, bool)> {
    let query = json!({"from_ms":0,"to_ms":1000,"accounts":null,"models":null,"thread_id":null,"component":null});
    vec![
        (json!({"op":"accounts.list"}), false),
        (json!({"op":"accounts.update","account_id":"a"}), false),
        (json!({"op":"accounts.remove","account_id":"a","everywhere":true}), true),
        (json!({"op":"login.providers"}), false),
        (json!({"op":"login.start","provider":"claude","reconnect_account":"missing","sync":"fleet"}), true),
        (json!({"op":"login.cancel","login_id":"l"}), true),
        (json!({"op":"keys.check","secret":"synthetic-fixture"}), true),
        (json!({"op":"keys.add","secret":"sk-ant-oat-fixture","provider":"anthropic","sync":"fleet"}), true),
        (json!({"op":"policy.get"}), false),
        (json!({"op":"policy.set","expected":18446744073709551615u64,"scope":{"scope":"fleet"},"edit":{"action":"inherit","field":"schedule"}}), false),
        (json!({"op":"policy.resolve","field":"schedule","choose":{"author_machine":"m","sequence":1}}), false),
        (json!({"op":"policy.preview","scope":{"scope":"fleet"},"edit":{"action":"default","field":"schedule"}}), false),
        (json!({"op":"policy.conflicts"}), false),
        (json!({"op":"catalog.list"}), false),
        (json!({"op":"usage.overview","query":query}), false),
        (json!({"op":"usage.breakdown","query":query,"by":"machine","limit":10}), false),
        (json!({"op":"usage.series","query":query,"bucket":"day"}), false),
        (json!({"op":"usage.requests","query":query,"limit":200}), false),
        (json!({"op":"usage.messages","thread_id":"t","response_ids":[]}), false),
        (json!({"op":"usage.projects","keys":[]}), false),
        (json!({"op":"pricing.list"}), false),
        (json!({"op":"pricing.set","model":"model","rates":{},"effective_from_ms":0}), false),
        (json!({"op":"pricing.refresh"}), false),
        (json!({"op":"fleet.grants"}), false),
        (json!({"op":"fleet.grant","peer":"p","domains":["gateway.serve"]}), true),
        (json!({"op":"fleet.revoke","peer":"p","domains":["gateway.secrets"]}), true),
        (json!({"op":"fleet.replicas"}), false),
        (json!({"op":"fleet.replica","peer":"p","replicate":true}), true),
    ].into_iter().map(|(value, trust)| (serde_json::from_value(value).unwrap(), trust)).collect()
}

async fn call(shared: &Arc<Shared>, mesh: bool, command: UiCommand) -> Outcome {
    let caller = Caller {
        session_id: "session".into(),
        scopes: vec![Scope::Read, Scope::Operate, Scope::Admin],
        mesh_peer: mesh.then(|| "authenticated-peer".into()),
        lifetime: None,
        forge_controller: None,
    };
    let command_id = (command.meta().effect == Effect::Mutate)
        .then(|| CommandId(uuid::Uuid::now_v7().to_string()));
    run(
        shared,
        &caller,
        Some("gateway-test".into()),
        Some(2000),
        CommandRequest {
            command_id,
            expected: None,
            command,
        },
        CancellationToken::new(),
    )
    .await
}

fn failure(outcome: Outcome) -> UiError {
    match outcome {
        Outcome::Err { error } => error,
        Outcome::Ok { .. } => panic!("expected gateway admission failure"),
    }
}

async fn machine_account(shared: &Arc<Shared>) -> noli_gateway::accounts::AccountRecord {
    shared
        .runtime
        .gateway
        .auth()
        .unwrap()
        .accounts
        .save(
            noli_gateway::provider::ProviderFamily::OpenAi,
            noli_gateway::provider::Channel::ApiKey { workspace_id: None },
            "Private account".into(),
            noli_gateway::accounts::SecretSyncScope::ThisMachine,
            noli_gateway::auth::SecretMaterial::ApiKey("synthetic-trust-fixture".to_owned().into()),
            None,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn gateway_paired_admin_can_change_credential_scope() {
    let (_dir, shared) = fixture();
    let peer = crate::native_sync::NativeSyncState::new("peer-author".into()).unwrap();
    shared
        .runtime
        .native_settings
        .authorize(
            "authenticated-peer".into(),
            peer.identity().unwrap(),
            "fleet".into(),
            "Peer".into(),
            true,
        )
        .await
        .unwrap();
    // Paired machines exchange offers before signing: a journal that has heard
    // from no member signs nothing (`journal::signing_paused`).
    shared.runtime.gateway.replica().unwrap().heard_from("authenticated-peer").await;
    let record = machine_account(&shared).await;
    for sync in ["fleet", "this_machine"] {
        let request = serde_json::from_value(
            json!({"op":"accounts.update", "account_id":record.id, "sync":sync}),
        )
        .unwrap();
        assert!(matches!(call(&shared, true, UiCommand::Gateway { request }).await, Outcome::Ok { .. }));
        assert_eq!(shared.runtime.gateway.auth().unwrap().accounts.accounts.get(&record.id).unwrap().sync,
            if sync == "fleet" { noli_gateway::accounts::SecretSyncScope::Fleet } else { noli_gateway::accounts::SecretSyncScope::ThisMachine });
    }
    let request = serde_json::from_value(json!({"op":"accounts.update", "account_id":record.id, "label":"Remote label", "order":2, "enabled":false})).unwrap();
    assert!(matches!(
        call(&shared, true, UiCommand::Gateway { request }).await,
        Outcome::Ok { .. }
    ));
    assert_eq!(
        shared
            .runtime
            .gateway
            .auth()
            .unwrap()
            .accounts
            .accounts
            .get(&record.id)
            .unwrap()
            .label,
        "Remote label"
    );
    shared.runtime.shutdown().await;
}



#[tokio::test]
async fn gateway_reserved_transports_require_transport_mesh_identity() {
    let (_dir, shared) = fixture();
    let command = UiCommand::GatewaySync {
        payload: GatewaySyncPayload(json!({"peer":"forged"})),
    };
    let local = failure(call(&shared, false, command.clone()).await);
    assert_eq!(local.code, "gateway.mesh_required");
    assert_eq!(local.class, ErrorClass::Auth);
    assert_eq!(local.retry, Retry::Never);
    assert_eq!(failure(call(&shared, true, command).await).code, "gateway.sync_offline");
    shared.runtime.shutdown().await;
}

/// noli#205: a paired controller holds every scope, so the replica decision is
/// refused for any Mesh caller before dispatch; a local administrator reaches
/// the handler (which then needs the mesh helper).
#[tokio::test]
async fn gateway_replica_decision_is_host_local() {
    let (_dir, shared) = fixture();
    for request in [true, false].map(|replicate| GatewayRequest::FleetReplica { peer: "authenticated-peer".into(), replicate }) {
        let command = UiCommand::Gateway { request };
        let remote = failure(call(&shared, true, command.clone()).await);
        assert_eq!((remote.code.as_str(), remote.class, remote.retry), ("gateway.host_local", ErrorClass::Auth, Retry::Never));
        assert_eq!(failure(call(&shared, false, command).await).code, "gateway.sync_offline");
    }
    // Listing stays an ordinary administrator read.
    assert_eq!(failure(call(&shared, true, UiCommand::Gateway { request: GatewayRequest::FleetReplicas }).await).code, "gateway.sync_offline");
    shared.runtime.shutdown().await;
}

/// noli#325: the device list that tells phones from servers is the owner's;
/// a Mesh caller is refused before dispatch, a local one reaches the handler
/// (which then needs the mesh helper).
#[tokio::test]
async fn mesh_controller_list_is_host_local() {
    let (_dir, shared) = fixture();
    let remote = failure(call(&shared, true, UiCommand::MeshControllers).await);
    assert_eq!((remote.code.as_str(), remote.class, remote.retry), ("mesh.host_local", ErrorClass::Auth, Retry::Never));
    assert_eq!(failure(call(&shared, false, UiCommand::MeshControllers).await).code, "mesh.unavailable");
    shared.runtime.shutdown().await;
}

#[tokio::test]
async fn paired_admin_can_revoke_gateway_domain_grants() {
    let (_dir, shared) = fixture();
    let peer = crate::native_sync::NativeSyncState::new("peer-author".into()).unwrap();
    shared
        .runtime
        .native_settings
        .authorize(
            "authenticated-peer".into(),
            peer.identity().unwrap(),
            "fleet".into(),
            "Peer machine".into(),
            true,
        )
        .await
        .unwrap();
    let replica = shared.runtime.gateway.replica().unwrap();
    let request = GatewayRequest::FleetRevoke {
        peer: "authenticated-peer".into(),
        domains: vec![GatewayDomain::Usage],
    };
    assert!(matches!(call(&shared, true, UiCommand::Gateway { request }).await, Outcome::Ok { .. }));
    let grants = replica.grants().await.unwrap();
    assert!(!grants[0].domains.contains(&GatewayDomain::Usage));
    assert!(grants[0].domains.contains(&GatewayDomain::Policy));
    shared.runtime.shutdown().await;
}

#[tokio::test]
async fn gateway_scope_gate_precedes_domain_handlers() {
    let (_dir, shared) = fixture();
    let caller = Caller {
        session_id: "read-only".into(),
        scopes: vec![Scope::Read],
        mesh_peer: None,
        lifetime: None,
        forge_controller: None,
    };
    for (request, _) in requests()
        .into_iter()
        .filter(|(request, _)| request.meta().scope == Scope::Admin)
    {
        let command = UiCommand::Gateway { request };
        let command_id = (command.meta().effect == Effect::Mutate)
            .then(|| CommandId(uuid::Uuid::now_v7().to_string()));
        let denied = failure(
            run(
                &shared,
                &caller,
                None,
                None,
                CommandRequest {
                    command_id,
                    expected: None,
                    command,
                },
                CancellationToken::new(),
            )
            .await,
        );
        assert_eq!(denied.code, "auth.scope");
    }
    shared.runtime.shutdown().await;
}


#[tokio::test]
async fn gateway_stream_snapshots_each_domain_and_obeys_credit_and_cancel() {
    use crate::rpc::streams::{Credit, StreamCtx};
    use noli_wire::{RequestId, ServerMessage, StreamEnd};
    let (_dir, shared) = fixture();
    shared
        .runtime
        .gateway
        .publish(GatewayItem::Accounts(vec![]));
    shared.runtime.gateway.publish(GatewayItem::Live(LiveUsage {
        threads: vec![],
        updated_ms: 123,
    }));
    let (out, mut messages) = tokio::sync::mpsc::channel(8);
    let cancel = CancellationToken::new();
    let credit = Arc::new(Credit::new(1));
    let ctx = StreamCtx {
        shared: shared.clone(),
        id: RequestId(1),
        token: 0,
        out,
        credit: credit.clone(),
        cancel: cancel.clone(),
        registry: Arc::default(),
        session_id: "stream-test".into(),
        projection: noli_wire::features::Projection::ALL,
    };
    let task = tokio::spawn(crate::rpc::streams::run(ctx, ui::StreamRequest::Gateway {}));
    let first = tokio::time::timeout(Duration::from_secs(2), messages.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(serde_json::from_str::<ServerMessage>(&first).unwrap(), ServerMessage::Items { items, .. } if matches!(&items[..], [ui::StreamItem::Gateway(GatewayItem::Accounts(_))]))
    );
    assert!(messages.try_recv().is_err());
    shared.runtime.gateway.publish(GatewayItem::Live(LiveUsage {
        threads: vec![],
        updated_ms: 456,
    }));
    credit.grant(1);
    let second = tokio::time::timeout(Duration::from_secs(2), messages.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(serde_json::from_str::<ServerMessage>(&second).unwrap(), ServerMessage::Items { items, .. } if matches!(&items[..], [ui::StreamItem::Gateway(GatewayItem::Live(live))] if live.updated_ms == 456))
    );
    cancel.cancel();
    let end = tokio::time::timeout(Duration::from_secs(2), messages.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        serde_json::from_str::<ServerMessage>(&end).unwrap(),
        ServerMessage::End {
            end: StreamEnd::Cancelled,
            ..
        }
    ));
    task.await.unwrap();
    shared.runtime.shutdown().await;
}

#[tokio::test]
async fn gateway_usage_resolves_registry_thread_and_account_labels() {
    use noli_gateway::{
        accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
        auth::SecretRef,
        ids::{AccountId, MachineId},
        provider::{Channel, ProviderFamily},
    };
    let (_dir, shared) = fixture();
    let thread = noli_core::ThreadId::generate();
    shared
        .core
        .apply(
            Some(&thread),
            &noli_core::CommandId::generate(),
            vec![noli_core::DecidedEvent::ThreadCreated {
                project_id: None,
                title: "Quarterly budget".into(),
                workspace: noli_ui_api::Workspace {
                    kind: noli_ui_api::WorkspaceKind::Temporary,
                    path: "/tmp/usage-label-fixture".into(),
                    branch: None,
                    base: None,
                },
                settings: noli_ui_api::ThreadSettings {
                    approval: noli_ui_api::ApprovalMode::AgentDefault,
                    model: None,
                    thinking: None,
                    profile: None,
                    auto_compaction: None,
                    extended_context: None,
                    prewalk: None,
                },
            }],
            vec![],
        )
        .unwrap();
    let peer =
        crate::native_sync::NativeSyncState::new("019a5500-1111-7111-8111-111111111111".into())
            .unwrap();
    shared
        .runtime
        .native_settings
        .authorize(
            "peer-transport".into(),
            peer.identity().unwrap(),
            "fleet".into(),
            "Studio desktop".into(),
            true,
        )
        .await
        .unwrap();
    let store = shared.runtime.gateway.store().unwrap();
    let id = AccountId::generate();
    store
        .upsert(AccountRecord {
            id: id.clone(),
            secret: SecretRef::for_account(&id),
            family: ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None },
            label: "Research budget".into(),
            plan: None,
            state: AccountState::Ready,
            origin: MachineId::new("gateway-test"),
            sync: SecretSyncScope::Fleet,
            created_ms: 0,
            updated_ms: 0,
        })
        .unwrap();
    let account_id = id.to_string();
    let thread_id = thread.to_string();
    let now = crate::reactor::now_ms();
    store.write_blocking(move |conn| {
        for (request,machine,account,thread) in [("local","gateway-test",account_id.as_str(),thread_id.as_str()),("remote","019a5500-1111-7111-8111-111111111111","removed-account-uuid","removed-thread-uuid")] {
            conn.execute("INSERT INTO requests(id,origin_machine,caller_kind,thread_id,client_protocol,requested_model,status,created_ms,finished_ms) VALUES (?1,?2,'{}',?3,'open_ai_chat','model','succeeded',?4,?4)", rusqlite::params![request,machine,thread,now]).unwrap();
            conn.execute("INSERT INTO attempts(id,request_id,n,account_id,provider,upstream_model,channel,upstream_protocol,route_reason,status,started_ms,finished_ms) VALUES (?1,?1,1,?2,'open_ai','model','{}','open_ai_chat','{}','succeeded',?3,?3)", rusqlite::params![request,account,now]).unwrap();
        }
        Ok(())
    }).unwrap();
    let query = UsageQuery {
        from_ms: now - 1,
        to_ms: now + 1,
        machines: UsageMachines::Fleet,
        accounts: None,
        models: None,
        thread_id: None,
        component: None,
    };
    let GatewayResponse::UsageRequests(page) = crate::gateway::rpc::handle(
        &shared.runtime.gateway,
        GatewayRequest::UsageRequests {
            query: query.clone(),
            before: None,
            limit: 10,
        },
    )
    .await
    .unwrap() else {
        panic!("wrong response")
    };
    let local = page
        .rows
        .iter()
        .find(|r| r.machine_label == "This machine")
        .unwrap();
    assert_eq!(local.thread_label.as_deref(), Some("Quarterly budget"));
    assert_eq!(local.account_label, "Research budget");
    let remote = page
        .rows
        .iter()
        .find(|r| r.machine_label == "Studio desktop")
        .unwrap();
    assert_eq!(
        remote.thread_label.as_deref(),
        Some("Remote thread · Studio desktop")
    );
    assert_eq!(remote.account_label, "Removed account");
    assert_eq!(remote.attempts[0].account_label, "Removed account");
    let GatewayResponse::UsageBreakdown(rows) = crate::gateway::rpc::handle(
        &shared.runtime.gateway,
        GatewayRequest::UsageBreakdown {
            query,
            by: Dimension::Machine,
            limit: 10,
        },
    )
    .await
    .unwrap() else {
        panic!("wrong response")
    };
    assert!(rows.iter().any(|r| r.key == "019a5500-1111-7111-8111-111111111111" && r.label == "Studio desktop"));
    shared.runtime.shutdown().await;
}

#[tokio::test]
async fn paired_admin_can_edit_compatible_profiles_and_remove_accounts() {
    let (_dir, shared) = fixture();
    let record = machine_account(&shared).await;
    let caps = noli_gateway::provider::openai_compat::default_capabilities();
    let configuration = json!([{"base_url":"http://127.0.0.1:17317/v1","models":[{"id":"declared","protocol":"open_ai_chat","capabilities":caps}]}]).to_string();
    assert!(matches!(call(&shared, true, UiCommand::Gateway { request:GatewayRequest::CompatibleSet { configuration:configuration.clone() } }).await, Outcome::Ok { .. }));
    let outcome = call(&shared, true, UiCommand::Gateway { request:GatewayRequest::CompatibleGet }).await;
    let Outcome::Ok { result:ui::UiCommandResult::Gateway(GatewayResponse::CompatibleGet(result)) } = outcome else { panic!("profile read failed: {outcome:?}"); };
    assert_eq!(serde_json::from_str::<serde_json::Value>(&result).unwrap(),serde_json::from_str::<serde_json::Value>(&configuration).unwrap());
    assert!(matches!(call(&shared,true,UiCommand::Gateway { request:GatewayRequest::AccountsRemove { account_id:record.id.to_string(),everywhere:false } }).await,Outcome::Ok { .. }));
    assert!(shared.runtime.gateway.auth().unwrap().accounts.accounts.get(&record.id).is_none());
    shared.runtime.shutdown().await;
}

#[tokio::test]
async fn paired_admin_native_configuration_reaches_target_handler() {
    let (_dir, shared) = fixture();
    let request = ui::NativeControlRequest::WriteResource {
        kind:ui::NativeResourceKind::Models,
        path:"agent/models.yml".into(),
        content:"providers: {}".into(),
        expected:None,
        trust:false,
    };
    for mesh in [false,true] {
        let denied = failure(call(&shared,mesh,UiCommand::OmpControl { profile:"missing-profile".into(),request:request.clone() }).await);
        assert_eq!(denied.code,"native.environment_locked");
    }
    shared.runtime.shutdown().await;
}
