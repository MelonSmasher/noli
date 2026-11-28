#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use crate::native_settings::NativeSettingsStore;
use crate::native_sync::DesiredValue;
use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_adapter_fake::FakeAgent;
use noli_adapter_omp::{LaunchCommand, Launcher};
use noli_core::{CommandId, Core, DecidedEvent, ThreadId};
use noli_protocol::{AgentError, Operation};
use noli_ui_api as ui;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use std::collections::BTreeMap;
use tokio::sync::{Notify, Semaphore};

#[derive(Debug)]
struct ControlledLauncher {
    launches: AtomicUsize,
    hold: AtomicBool,
    hold_launch: AtomicUsize,
    fail_write: AtomicBool,
    fail_read: AtomicBool,
    fail_validate: AtomicBool,
    /// The installed validator deterministically rejects submitted `set` values.
    reject_validate: AtomicBool,
    /// Fails the discovery that follows a successful write (post-write readback).
    fail_readback: AtomicBool,
    entered: Notify,
    release: Semaphore,
}
impl Default for ControlledLauncher {
    fn default() -> Self {
        Self {
            launches: AtomicUsize::new(0),
            hold: AtomicBool::new(false),
            hold_launch: AtomicUsize::new(0),
            fail_write: AtomicBool::new(false),
            fail_read: AtomicBool::new(false),
            fail_validate: AtomicBool::new(false),
            reject_validate: AtomicBool::new(false),
            fail_readback: AtomicBool::new(false),
            entered: Notify::new(),
            release: Semaphore::new(0),
        }
    }
}
#[async_trait::async_trait]
impl Launcher for ControlledLauncher {
    async fn launch(&self, command: LaunchCommand) -> Result<tokio::process::Child, AgentError> {
        let driver = command
            .args
            .iter()
            .any(|arg| arg == crate::native_schema::NATIVE_SETTINGS_DRIVER);
        let launch=self.launches.fetch_add(1, Ordering::SeqCst)+1;
        if self.hold.swap(false, Ordering::SeqCst) || self.hold_launch.load(Ordering::SeqCst)==launch {
            self.entered.notify_one();
            self.release
                .acquire()
                .await
                .expect("release SDK read")
                .forget();
        }
        if !driver {
            // Resource/workflow SDK children: the test only observes gate scope
            // while this child is held; the request itself then fails.
            return tokio::process::Command::new(crate::test_support::PYTHON)
                .arg("-c")
                .arg("import sys; sys.exit(1)")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| AgentError::Input { message: error.to_string() });
        }
        // Exercise the actual driver stdin/stdout and scratch native file I/O.
        // The process is controlled discovery, not a source/wiring assertion.
        let script = r#"import json,sys,pathlib
q=json.load(sys.stdin)
p=pathlib.Path(q['agentDir'])/'config.yml'
v=json.loads(p.read_text()) if p.exists() else {}
if q['action']=='read' and sys.argv[2]=='fail':sys.exit(1)
marker=pathlib.Path(q['agentDir'])/'written.marker'
if q['action']=='read' and sys.argv[4]=='fail' and marker.exists():
 marker.unlink();sys.exit(1)
if q['action']=='validate':
 if sys.argv[3]=='fail' and any(c['mode']=='set' for c in q['changes']):sys.exit(1)
 if q.get('verdicts') and sys.argv[5]=='reject':
  print(json.dumps([dict(key=c['key'],rejected=True) if c['mode']=='set' else c for c in q['changes']]));sys.exit(0)
 print(json.dumps(q['changes']));sys.exit(0)
if q['action']=='write':
 if sys.argv[1]=='fail':sys.exit(1)
 for c in q['changes']:
  if c['mode']=='set':v[c['key']]=c['value']
  else:v.pop(c['key'],None)
 p.write_text(json.dumps(v))
 marker.write_text('')
s=v.get('notifications.enabled')
defs=[dict(key='notifications.enabled',label='Notifications',description='Show notifications.',value_type='boolean',choices=[],default=True,effective=True if s is None else s,saved=s,provenance='default' if s is None else 'global')]
for key,default in [('dev.autoqaConsent','unset'),('tools.approvalMode','never')]:
 if key in v:
  defs.append(dict(key=key,label=key,description='Drift fixture.',value_type='enum',choices=['unset','granted','denied'] if key=='dev.autoqaConsent' else [],default=default,effective=v[key],saved=v[key],provenance='global'))
print(json.dumps(defs))
"#;
        tokio::process::Command::new(crate::test_support::PYTHON)
            .arg("-c")
            .arg(script)
            .arg(if self.fail_write.load(Ordering::SeqCst) {
                "fail"
            } else {
                "ok"
            })
            .arg(if self.fail_read.load(Ordering::SeqCst) {
                "fail"
            } else {
                "ok"
            })
            .arg(if self.fail_validate.load(Ordering::SeqCst) { "fail" } else { "ok" })
            .arg(if self.fail_readback.load(Ordering::SeqCst) { "fail" } else { "ok" })
            .arg(if self.reject_validate.load(Ordering::SeqCst) { "reject" } else { "ok" })
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| AgentError::Input {
                message: error.to_string(),
            })
    }
}
struct Fixture {
    runtime: Arc<Runtime>,
    launcher: Arc<ControlledLauncher>,
    agent: Arc<FakeAgent>,
    thread: String,
    _dir: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("scratch native runtime");
        let core = Arc::new(Core::open_in_memory().expect("core"));
        let mut settings = core.settings().expect("settings").0;
        settings.omp.profiles[0].source = ui::OmpProfileSource::Managed;
        settings.omp.profiles.push(ui::OmpProfile {
            id: "other".into(),
            ..settings.omp.profiles[0].clone()
        });
        core.apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::SettingsChanged { settings }],
            vec![],
        )
        .expect("managed profiles");
        let thread = ThreadId::generate();
        let project_id = noli_core::ProjectId::generate();
        core.apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::ProjectAdded {
                project_id: project_id.clone(),
                name: "Native settings fixture".into(),
                path: dir.path().display().to_string(),
                is_git: false,
                default_branch: None,
            }],
            vec![],
        )
        .expect("scratch project");
        core.apply(
            Some(&thread),
            &CommandId::generate(),
            vec![DecidedEvent::ThreadCreated {
                project_id: Some(project_id),
                title: "Native settings".into(),
                workspace: ui::Workspace {
                    kind: ui::WorkspaceKind::Checkout,
                    path: dir.path().display().to_string(),
                    branch: None,
                    base: None,
                },
                settings: ui::ThreadSettings {
                    profile: Some("default".into()),
                    model: None,
                    thinking: None,
                    approval: ui::ApprovalMode::Never,
                    auto_compaction: None,
                    extended_context: None,
                    prewalk: None,
                },
            }],
            vec![],
        )
        .expect("thread");
        let launcher = Arc::new(ControlledLauncher::default());
        let agent = Arc::new(FakeAgent::new());
        let mut capabilities = FakeAgent::default_capabilities();
        capabilities.set(
            noli_protocol::Capability::SlashCommands,
            noli_protocol::CapabilityState::Available {
                detail: "native admission test".into(),
            },
        );
        agent.set_capabilities(capabilities);
        let factory_agent = agent.clone();
        let runtime = Runtime::with_factory(
            core,
            RuntimeConfig {
                identity: ServerIdentity {
                    server_id: "native-control-test".into(),
                    server_version: "0".into(),
                    started_ms: 0,
                },
                data_dir: dir.path().into(),
                host: noli_host::Host::local(),
                launcher: launcher.clone(),
                omp_path: None,
                secrets: Arc::new(crate::secrets::FileStore::new(
                    dir.path().join("secrets.json"),
                )),
                live: Arc::new(|_, _| {}),
            },
            Arc::new(move |_| factory_agent.clone()),
        )
        .expect("runtime");
        Self {
            runtime,
            launcher,
            agent,
            thread: thread.to_string(),
            _dir: dir,
        }
    }
    fn hold(&self) {
        self.launcher.hold.store(true, Ordering::SeqCst);
    }
    async fn entered(&self) {
        // A hang guard only: a loaded machine can take seconds to start the SDK child (#274).
        tokio::time::timeout(Duration::from_secs(60), self.launcher.entered.notified())
            .await
            .expect("SDK discovery entered");
    }
    fn release(&self) {
        self.launcher.release.add_permits(1);
    }
    async fn settings(&self, profile: &str) -> ui::NativeSettingsSnapshot {
        let ui::NativeControlResponse::Settings(snapshot) = self
            .runtime
            .native_control(profile, ui::NativeControlRequest::Settings)
            .await
            .expect("Settings")
        else {
            panic!("Settings response");
        };
        snapshot
    }
    fn select_profile(&self, profile: &str) {
        let mut settings = self.runtime.core().settings().expect("settings").0;
        settings.omp.default_profile = profile.into();
        self.runtime
            .core()
            .apply(
                None,
                &CommandId::generate(),
                vec![DecidedEvent::SettingsChanged { settings }],
                vec![],
            )
            .expect("select profile");
    }
    async fn peer(&self) -> NativeSettingsStore {
        let peer = NativeSettingsStore::open(&self._dir.path().join("peer"), "native-peer".into())
            .expect("peer");
        self.runtime
            .native_settings
            .authorize(
                "mesh-peer".into(),
                peer.identity().await.expect("peer identity"),
                "group".into(),
                "Peer".into(),
                true,
            )
            .await
            .expect("grant peer");
        peer.authorize(
            "mesh-local".into(),
            self.runtime
                .native_settings
                .identity()
                .await
                .expect("local identity"),
            "group".into(),
            "Local".into(),
            true,
        )
        .await
        .expect("grant local");
        peer
    }
    async fn pending(&self, peer: &NativeSettingsStore, profile: &str) {
        peer.state
            .lock()
            .await
            .sync
            .append(
                profile,
                "notifications.enabled",
                DesiredValue::Set(json!(false)),
            )
            .expect("signed desired state");
        let _gate = self.runtime.profile_gate.lock().await;
        self.runtime
            .native_settings
            .merge_from(
                "mesh-peer",
                peer.encode_for("mesh-local")
                    .await
                    .expect("signed envelope"),
            )
            .await
            .expect("verified pending state");
    }
    /// Waits, via the store's change notification, until accepted settings have
    /// left the pending set (materialized or reported as application errors).
    async fn settled(&self, profile: &str) -> ui::NativeSyncStatus {
        let mut updates = self.runtime.native_settings.preference_updates();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if !self.runtime.native_settings.unsettled(profile).await { return; }
                updates.changed().await.expect("store alive");
            }
        }).await.expect("background materialization settles");
        // The materializing refresh holds this gate until it has published its
        // refresh identity; acquiring it orders later reads after completion.
        drop(self.runtime.native_refresh_gate.lock().await);
        self.runtime.native_settings.status().await
    }
}

#[tokio::test]
async fn removed_workflows_return_typed_errors_without_native_runtime() {
    let f = Fixture::new();
    for workflow in [
        "broker.status",
        "gateway.status",
        "gateway.check",
        "broker.serve",
        "gateway.serve",
    ] {
        for confirmed in [false, true] {
            let error = f
                .runtime
                .native_control(
                    "default",
                    ui::NativeControlRequest::Workflow {
                        workflow: workflow.into(),
                        parameters: std::collections::BTreeMap::new(),
                        confirmed,
                    },
                )
                .await
                .expect_err("removed workflow")
                .to_ui("removed-workflow");
            assert_eq!(error.code, "workflow.removed");
            assert_eq!(error.class, ui::ErrorClass::Capability);
            assert_eq!(error.retry, ui::Retry::Never);
            assert!(error.message.contains("Noli Gateway"));
        }
    }
    assert_eq!(f.launcher.launches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn model_provider_configuration_returns_gateway_moved_without_native_runtime() {
    let f = Fixture::new();
    let error = f
        .runtime
        .native_control(
            "default",
            ui::NativeControlRequest::Workflow {
                workflow: "providers.configure".into(),
                parameters: std::collections::BTreeMap::from([
                    ("provider".into(), serde_json::json!("custom")),
                    ("secret".into(), serde_json::json!("fixture-secret-must-not-echo")),
                ]),
                confirmed: true,
            },
        )
        .await
        .expect_err("model provider configuration moved")
        .to_ui("gateway-moved");
    assert_eq!(error.code, "gateway.moved");
    assert_eq!(error.class, ui::ErrorClass::Capability);
    assert_eq!(error.retry, ui::Retry::Never);
    assert!(error.message.contains("Noli Gateway"));
    assert!(!error.message.contains("fixture-secret-must-not-echo"));
    assert_eq!(f.launcher.launches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn model_provider_keys_never_launch_native_processes() {
    let f = Fixture::new();
    let paths = f.runtime.omp_setup.managed.profile_paths("default").unwrap();
    std::fs::create_dir_all(&paths.agent_dir).unwrap();
    std::fs::write(paths.agent_dir.join("models.yml"), "providers:\n  ReviewCustom:\n    apiKey: REVIEW_CUSTOM_KEY\n    baseUrl: https://models.invalid/v1\n    api: openai-completions\n").unwrap();
    for provider in ["openai", "OpenAI", "ReviewCustom", "reviewcustom"] {
        let error = f.runtime.native_control("default", ui::NativeControlRequest::Workflow {
            workflow: "credentials.set_key".into(),
            parameters: std::collections::BTreeMap::from([("provider".into(), json!(provider)), ("secret".into(), json!("fixture-secret"))]),
            confirmed: true,
        }).await.unwrap_err().to_ui("prelaunch");
        assert_eq!(error.code, "gateway.moved");
        assert_eq!(error.retry, ui::Retry::Never);
    }
    assert_eq!(f.launcher.launches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cold_settings_discovery_leaves_status_and_cold_launch_available() {
    let f = Fixture::new();
    f.hold();
    let refresh = tokio::spawn({
        let runtime = f.runtime.clone();
        async move {
            runtime
                .native_control("default", ui::NativeControlRequest::Settings)
                .await
        }
    });
    f.entered().await;
    let gate = tokio::time::timeout(Duration::from_secs(2), f.runtime.profile_gate.lock())
        .await
        .expect("foreground gate free");
    drop(gate);
    tokio::time::timeout(
        Duration::from_secs(2),
        f.runtime
            .native_control("default", ui::NativeControlRequest::SyncStatus),
    )
    .await
    .expect("status while discovery held")
    .expect("status");
    tokio::time::timeout(
        Duration::from_secs(2),
        f.runtime.send(
            &f.thread,
            "Foreground prompt".into(),
            vec![],
            ui::PromptDelivery::Prompt,
        ),
    )
    .await
    .expect("cold native admission does not await refresh")
    .expect("cold send");
    f.runtime.wait_accepted_effects(&f.thread).await.expect("cold send dispatched while discovery held");
    assert!(
        f.agent
            .received()
            .iter()
            .any(|operation| matches!(operation, Operation::Start { .. }))
    );
    assert!(
        f.agent
            .received()
            .iter()
            .any(|operation| matches!(operation, Operation::Send { .. }))
    );
    f.release();
    refresh
        .await
        .expect("refresh worker")
        .expect("cold Settings completed");
}

#[tokio::test]
async fn cached_settings_remain_available_during_forced_discovery() {
    let f = Fixture::new();
    let first = f.settings("default").await;
    let launches = f.launcher.launches.load(Ordering::SeqCst);
    f.hold();
    let refresh = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.refresh_native_settings("default", true).await }
    });
    f.entered().await;
    for _ in 0..32 {
        let cached = tokio::time::timeout(Duration::from_secs(2), f.settings("default"))
            .await
            .expect("cached read does not await discovery");
        assert_eq!(cached.revision, first.revision);
        assert_eq!(cached.profile, "default");
    }
    tokio::time::timeout(
        Duration::from_secs(2),
        f.runtime.recover_pending_native_settings(),
    )
    .await
    .expect("no legacy migration does not await discovery")
    .expect("no migration");
    f.release();
    refresh
        .await
        .expect("refresh worker")
        .expect("refresh commit");
    let _drain = f.runtime.native_refresh_gate.lock().await;
    assert_eq!(f.launcher.launches.load(Ordering::SeqCst), launches + 1);
}

#[tokio::test]
async fn profile_switch_and_aba_reject_inflight_discovery() {
    for aba in [false, true] {
        let f = Fixture::new();
        f.hold();
        let refresh = tokio::spawn({
            let runtime = f.runtime.clone();
            async move { runtime.refresh_native_settings("default", true).await }
        });
        f.entered().await;
        {
            let _gate = f.runtime.profile_gate.lock().await;
            f.select_profile("other");
            if aba {
                f.select_profile("default");
            }
        }
        f.release();
        assert!(refresh.await.expect("refresh worker").is_err());
        let snapshot = f.settings(if aba { "default" } else { "other" }).await;
        assert_eq!(snapshot.profile, if aba { "default" } else { "other" });
    }
}

#[tokio::test]
async fn activation_writer_obtains_lease_before_refresh_reentry_and_stale_selection_is_rejected() {
    let f = Fixture::new();
    f.settings("default").await;
    f.hold();
    let refresh = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.refresh_native_settings("default", true).await }
    });
    f.entered().await;
    let profile = f.runtime.profile_gate.clone().lock_owned().await;
    let writer_entered = Arc::new(Notify::new());
    let writer = tokio::spawn({
        let runtime = f.runtime.clone();
        let entered = writer_entered.clone();
        async move {
            entered.notify_one();
            let _activation = runtime.omp_setup.managed.activation.write().await;
            let mut selection = runtime.omp_setup.managed.selection().expect("selection");
            // Same files, binary version and state root: full selection ID still changes.
            selection.id = "replacement-selection".into();
            runtime
                .omp_setup
                .managed
                .publish(&selection)
                .expect("activate selection");
            drop(_activation);
            drop(profile);
        }
    });
    writer_entered.notified().await;
    f.release();
    tokio::time::timeout(Duration::from_secs(2), writer)
        .await
        .expect("pinned reader released before profile reentry")
        .expect("activation worker");
    assert!(
        tokio::time::timeout(Duration::from_secs(2), refresh)
            .await
            .expect("refresh does not deadlock")
            .expect("refresh worker")
            .is_err()
    );
    f.hold();
    let settings = tokio::spawn({
        let runtime = f.runtime.clone();
        async move {
            runtime
                .native_control("default", ui::NativeControlRequest::Settings)
                .await
        }
    });
    f.entered().await; // Old cache cannot be served for a new same-path selection.
    assert!(!settings.is_finished());
    f.release();
    settings
        .await
        .expect("settings worker")
        .expect("new selection discovered");
}

#[tokio::test]
async fn newer_pending_during_discovery_is_retained_then_applied_before_launch() {
    let f = Fixture::new();
    f.settings("default").await;
    let peer = f.peer().await;
    f.hold();
    let refresh = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.refresh_native_settings("default", true).await }
    });
    f.entered().await;
    f.pending(&peer, "default").await;
    let cached = f.settings("default").await;
    assert_eq!(cached.settings[0].status, "pending");
    f.release();
    assert!(refresh.await.expect("refresh worker").is_err());
    f.runtime
        .commands(&f.thread)
        .await
        .expect("pending applied before launch");
    assert!(
        f.runtime
            .native_settings
            .status()
            .await
            .pending_profiles
            .is_empty()
    );
    let paths = f
        .runtime
        .omp_setup
        .managed
        .profile_paths("default")
        .expect("native paths");
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(paths.agent_dir.join("config.yml")).expect("materialized native file"),
    )
    .expect("native fixture");
    assert_eq!(file["notifications.enabled"], json!(false));
}

#[tokio::test]
async fn pending_arriving_while_project_admission_waits_is_not_bypassed() {
    let f = Fixture::new();
    f.settings("default").await;
    let peer = f.peer().await;
    let projects = f.runtime.projects_gate.lock().await;
    let mut launch = Box::pin(f.runtime.commands(&f.thread));
    assert!(matches!(
        futures::poll!(launch.as_mut()),
        std::task::Poll::Pending
    ));
    f.pending(&peer, "default").await;
    f.launcher.fail_write.store(true, Ordering::SeqCst);
    drop(projects);
    assert!(launch.await.is_err());
    assert!(
        !f.agent
            .received()
            .iter()
            .any(|operation| matches!(operation, Operation::Start { .. }))
    );
    assert!(
        f.runtime
            .native_settings
            .status()
            .await
            .pending_profiles
            .contains(&"default".into())
    );
    f.launcher.fail_write.store(false, Ordering::SeqCst);
    f.runtime
        .commands(&f.thread)
        .await
        .expect("durable pending retry launches after application");
    assert!(
        f.runtime
            .native_settings
            .status()
            .await
            .pending_profiles
            .is_empty()
    );
}

#[tokio::test]
async fn historical_pending_cannot_materialize_into_active_profile_on_launch() {
    let f = Fixture::new();
    f.settings("default").await;
    let peer = f.peer().await;
    f.pending(&peer, "default").await;
    {
        let _gate = f.runtime.profile_gate.lock().await;
        f.select_profile("other");
    }
    assert!(f.runtime.commands(&f.thread).await.is_err());
    assert!(
        !f.agent
            .received()
            .iter()
            .any(|operation| matches!(operation, Operation::Start { .. }))
    );
    assert!(
        f.runtime
            .native_settings
            .status()
            .await
            .pending_profiles
            .contains(&"default".into())
    );
    let paths = f
        .runtime
        .omp_setup
        .managed
        .profile_paths("other")
        .expect("active paths");
    assert!(!paths.agent_dir.join("config.yml").exists());
}

#[tokio::test]
async fn sync_exchange_discovery_is_off_gate_and_revoked_grant_cannot_encode_response() {
    let f = Fixture::new();
    f.settings("default").await;
    let peer = f.peer().await;
    peer.state
        .lock()
        .await
        .sync
        .append(
            crate::native_settings::ACTIVE_SYNC_SCOPE,
            "notifications.enabled",
            DesiredValue::Set(json!(false)),
        )
        .expect("portable active desired");
    let payload = json!({"settings": peer.encode_for("mesh-local").await.expect("signed settings"), "content": peer.encode_content_for("mesh-local").await.expect("signed content")});
    f.hold();
    let exchange = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.native_sync_exchange("mesh-peer", payload).await }
    });
    f.entered().await;
    {
        let _gate = tokio::time::timeout(Duration::from_secs(2), f.runtime.profile_gate.lock())
            .await
            .expect("sync discovery leaves profile gate free");
        f.runtime
            .native_settings
            .revoke("mesh-peer")
            .await
            .expect("revoke admitted grant");
    }
    f.release();
    assert!(exchange.await.expect("exchange worker").is_err());
    // Already admitted signed desired state is retained, not silently rolled back.
    assert!(
        f.runtime
            .native_settings
            .status()
            .await
            .pending_profiles
            .contains(&"default".into())
    );
}

#[tokio::test]
async fn failed_cold_discovery_is_error_not_cached_success() {
    let f = Fixture::new();
    f.launcher.fail_read.store(true, Ordering::SeqCst);
    assert!(
        f.runtime
            .native_control("default", ui::NativeControlRequest::Settings)
            .await
            .is_err()
    );
    assert!(f.runtime.native_refresh_identity.lock().is_none());
    f.launcher.fail_read.store(false, Ordering::SeqCst);
    assert_eq!(f.settings("default").await.profile, "default");
}

#[tokio::test]
async fn runtime_selection_aba_republication_rejects_old_observation() {
    let f = Fixture::new();
    f.settings("default").await;
    f.hold();
    let refresh = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.refresh_native_settings("default", true).await }
    });
    f.entered().await;
    {
        let _gate = f.runtime.profile_gate.lock().await;
        let original = f
            .runtime
            .omp_setup
            .managed
            .selection()
            .expect("original selection");
        let mut changed = original.clone();
        changed.id = "intermediate-selection".into();
        f.runtime
            .omp_setup
            .managed
            .publish(&changed)
            .expect("selection B");
        f.runtime
            .omp_setup
            .managed
            .publish(&original)
            .expect("selection A again");
    }
    f.release();
    assert!(refresh.await.expect("refresh worker").is_err());
}

#[tokio::test]
async fn failed_cached_discovery_preserves_state_but_next_settings_propagates_failure() {
    let f = Fixture::new();
    let initial = f.settings("default").await;
    let state_path = f._dir.path().join("native-settings/state.json");
    let retained = std::fs::read(&state_path).expect("retained state");
    f.hold();
    f.launcher.fail_read.store(true, Ordering::SeqCst);
    let refresh = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.refresh_native_settings("default", true).await }
    });
    f.entered().await;
    assert_eq!(f.settings("default").await.revision, initial.revision);
    f.release();
    assert!(refresh.await.expect("refresh worker").is_err());
    assert_eq!(
        std::fs::read(&state_path).expect("state after failed discovery"),
        retained
    );
    assert!(
        f.runtime
            .native_control("default", ui::NativeControlRequest::Settings)
            .await
            .is_err()
    );
    f.launcher.fail_read.store(false, Ordering::SeqCst);
    assert_eq!(f.settings("default").await.revision, initial.revision);
}

#[tokio::test]
async fn stale_failed_discovery_does_not_invalidate_newer_apply_cache() {
    let f = Fixture::new();
    let initial = f.settings("default").await;
    f.hold();
    let refresh = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.refresh_native_settings("default", true).await }
    });
    f.entered().await;
    let ui::NativeControlResponse::Settings(applied) = f
        .runtime
        .native_control(
            "default",
            ui::NativeControlRequest::Apply {
                scope: ui::NativeSettingScope::Machine,
                changes: vec![ui::NativeSettingChange::Set {
                    key: "notifications.enabled".into(),
                    value: json!(false),
                }],
                expected: initial.revision,
                trust: false,
            },
        )
        .await
        .expect("newer apply")
    else {
        panic!("Settings response");
    };
    f.release();
    assert!(refresh.await.expect("stale refresh worker").is_err());
    // Apply acknowledges acceptance; wait for its background materialization.
    f.settled("default").await;
    f.launcher.fail_read.store(true, Ordering::SeqCst);
    let cached = f.settings("default").await;
    // Materialization after the acknowledged Apply publishes a newer revision;
    // the read (with discovery now failing) serves that cache, not a stale one.
    assert_ne!(cached.revision, applied.revision);
    assert_eq!(cached.settings[0].status, "applied");
    assert_eq!(cached.settings[0].saved, Some(json!(false)));
    let _drain = f.runtime.native_refresh_gate.lock().await;
}

#[tokio::test]
async fn under_gate_trust_recheck_refuses_executable_apply_during_discovery() {
    let f = Fixture::new();
    let initial = f.settings("default").await;
    f.hold();
    let refresh = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.refresh_native_settings("default", true).await }
    });
    f.entered().await;
    assert!(
        f.runtime
            .native_control(
                "default",
                ui::NativeControlRequest::Apply {
                    scope: ui::NativeSettingScope::Machine,
                    changes: vec![ui::NativeSettingChange::Set {
                        key: "extensions".into(),
                        value: json!(["executable-package"])
                    }],
                    expected: initial.revision,
                    trust: false,
                }
            )
            .await
            .is_err()
    );
    f.release();
    refresh
        .await
        .expect("refresh worker")
        .expect("unmodified discovery commit");
}

#[tokio::test]
async fn native_settings_lock_apply_leaves_profile_gate_available_during_validation() {
    let f=Fixture::new();
    let initial=f.settings("default").await;
    f.launcher.hold_launch.store(f.launcher.launches.load(Ordering::SeqCst)+2,Ordering::SeqCst);
    let apply=tokio::spawn({let runtime=f.runtime.clone();async move {
        runtime.native_control("default",ui::NativeControlRequest::Apply {
            scope:ui::NativeSettingScope::Machine,
            changes:vec![ui::NativeSettingChange::Set {key:"notifications.enabled".into(),value:json!(false)}],
            expected:initial.revision,trust:false,
        }).await
    }});
    f.entered().await;
    // Reaching the held SDK child is setup (`entered` has a hang guard); the
    // foreground gate and status read keep their short bounds.
    let gate=tokio::time::timeout(Duration::from_millis(250),f.runtime.profile_gate.lock()).await.expect("Apply releases profile gate before native validation");
    drop(gate);
    tokio::time::timeout(Duration::from_millis(250),f.runtime.native_control("default",ui::NativeControlRequest::SyncStatus)).await.expect("status admission stays prompt").expect("sync status");
    f.release();
    apply.await.expect("apply worker").expect("apply finishes");
}

#[tokio::test]
async fn native_settings_lock_refresh_leaves_profile_gate_available_during_validation() {
    let f=Fixture::new();
    f.settings("default").await;
    let peer=f.peer().await;f.pending(&peer,"default").await;
    f.launcher.hold_launch.store(f.launcher.launches.load(Ordering::SeqCst)+2,Ordering::SeqCst);
    let refresh=tokio::spawn({let runtime=f.runtime.clone();async move {runtime.refresh_native_settings("default",true).await}});
    f.entered().await;
    let gate=tokio::time::timeout(Duration::from_millis(250),f.runtime.profile_gate.lock()).await.expect("materialization releases profile gate before native validation");
    drop(gate);
    tokio::time::timeout(Duration::from_millis(250),f.runtime.native_control("default",ui::NativeControlRequest::SyncStatus)).await.expect("status admission stays prompt during materialization").expect("sync status");
    f.release();
    refresh.await.expect("refresh worker").expect("materialization finishes");
}

fn notifications(snapshot: &ui::NativeSettingsSnapshot) -> &ui::NativeSetting {
    snapshot.settings.iter().find(|setting| setting.key == "notifications.enabled").expect("fixture setting")
}

#[tokio::test]
async fn accept_then_execute_native_apply_replies_before_materialization() {
    let f = Fixture::new();
    let initial = f.settings("default").await;
    // Hold the very first SDK child after the request: acceptance must not need
    // discovery, validation or materialization.
    let before = f.launcher.launches.load(Ordering::SeqCst);
    f.launcher.hold_launch.store(before + 1, Ordering::SeqCst);
    let reply = tokio::time::timeout(Duration::from_secs(5), f.runtime.native_control("default", ui::NativeControlRequest::Apply {
        scope: ui::NativeSettingScope::Machine,
        changes: vec![ui::NativeSettingChange::Set { key: "notifications.enabled".into(), value: json!(false) }],
        expected: initial.revision, trust: false,
    })).await.expect("Apply acknowledges while the first SDK child is blocked").expect("accepted");
    assert!(f.launcher.launches.load(Ordering::SeqCst) <= before + 1, "acceptance launched no SDK child of its own");
    f.entered().await;
    let ui::NativeControlResponse::Settings(accepted) = reply else { panic!("Settings response") };
    assert_eq!(notifications(&accepted).status, "pending");
    assert!(notifications(&accepted).error.is_none());
    assert_eq!(notifications(&accepted).machine, Some(json!(false)));
    assert_eq!(f.runtime.get_preferences().await.unwrap().sync.pending_keys, ["default:notifications.enabled"], "per-key progress reaches the preferences stream");
    f.release();
    let status = f.settled("default").await;
    assert!(status.application_errors.is_empty());
    assert!(status.pending_keys.is_empty());
    let applied = f.settings("default").await;
    assert_eq!(notifications(&applied).saved, Some(json!(false)));
    assert_eq!(notifications(&applied).status, "applied");
}

#[tokio::test]
async fn accept_then_execute_native_resolve_replies_before_materialization() {
    let f = Fixture::new();
    f.settings("default").await;
    let _peer = f.peer().await;
    let before = f.launcher.launches.load(Ordering::SeqCst);
    f.launcher.hold_launch.store(before + 1, Ordering::SeqCst);
    let reply = tokio::time::timeout(Duration::from_secs(5), f.runtime.native_control("default", ui::NativeControlRequest::SyncResolve {
        change: ui::NativeSettingChange::Set { key: "notifications.enabled".into(), value: json!(false) },
    })).await.expect("SyncResolve acknowledges while the first SDK child is blocked").expect("accepted");
    assert!(f.launcher.launches.load(Ordering::SeqCst) <= before + 1, "acceptance launched no SDK child of its own");
    f.entered().await;
    let ui::NativeControlResponse::Settings(accepted) = reply else { panic!("Settings response") };
    assert_eq!(notifications(&accepted).status, "pending");
    assert_eq!(notifications(&accepted).global, Some(json!(false)));
    f.release();
    f.settled("default").await;
    assert_eq!(notifications(&f.settings("default").await).saved, Some(json!(false)));
}

#[tokio::test]
async fn background_materialization_failure_surfaces_through_preference_updates() {
    let f = Fixture::new();
    let initial = f.settings("default").await;
    let mut updates = f.runtime.native_settings.preference_updates();
    updates.borrow_and_update();
    f.launcher.fail_write.store(true, Ordering::SeqCst);
    f.runtime.native_control("default", ui::NativeControlRequest::Apply {
        scope: ui::NativeSettingScope::Machine,
        changes: vec![ui::NativeSettingChange::Set { key: "notifications.enabled".into(), value: json!(false) }],
        expected: initial.revision, trust: false,
    }).await.expect("accepted");
    let status = f.settled("default").await;
    assert!(updates.has_changed().expect("store alive"), "the failure wakes preference subscribers");
    assert!(status.application_errors.contains_key("default:notifications.enabled"));
    let preferences = f.runtime.get_preferences().await.expect("preferences snapshot");
    assert!(preferences.sync.application_errors.contains_key("default:notifications.enabled"), "the preferences stream carries the failure");
    let failed = f.settings("default").await;
    assert_eq!(notifications(&failed).status, "incompatible");
    assert!(notifications(&failed).error.is_some());
}

#[tokio::test]
async fn idle_background_refresh_spawns_no_sdk_process_until_a_generation_changes() {
    let f = Fixture::new();
    f.settings("default").await;
    f.runtime.refresh_native_settings_background().await.expect("settled tick");
    let launches = f.launcher.launches.load(Ordering::SeqCst);
    for _ in 0..5 {
        f.runtime.refresh_native_settings_background().await.expect("idle tick");
    }
    assert_eq!(f.launcher.launches.load(Ordering::SeqCst), launches, "idle ticks spawn no SDK child");
    let agent = f.runtime.native_target("default").await.expect("target").agent_dir;
    std::fs::write(agent.join("config.yml"), "{}").expect("external native edit");
    f.runtime.refresh_native_settings_background().await.expect("changed generation");
    assert!(f.launcher.launches.load(Ordering::SeqCst) > launches, "a changed native file is rediscovered");
    let launches = f.launcher.launches.load(Ordering::SeqCst);
    f.runtime.refresh_native_settings_background().await.expect("idle again");
    assert_eq!(f.launcher.launches.load(Ordering::SeqCst), launches);
}

#[tokio::test]
async fn failed_native_keys_back_off_until_desired_state_changes() {
    let f = Fixture::new();
    f.settings("default").await;
    let peer = f.peer().await;
    f.pending(&peer, "default").await;
    f.launcher.fail_write.store(true, Ordering::SeqCst);
    f.runtime.refresh_native_settings_background().await.expect("first attempt records an application error");
    assert!(f.runtime.native_settings.status().await.application_errors.contains_key("default:notifications.enabled"));
    let launches = f.launcher.launches.load(Ordering::SeqCst);
    for _ in 0..3 {
        f.runtime.refresh_native_settings_background().await.expect("deferred tick");
    }
    assert_eq!(f.launcher.launches.load(Ordering::SeqCst), launches, "failed keys back off instead of retrying every tick");
    // New desired state retries at once.
    f.launcher.fail_write.store(false, Ordering::SeqCst);
    f.pending(&peer, "default").await;
    f.runtime.refresh_native_settings_background().await.expect("retry after change");
    assert!(f.launcher.launches.load(Ordering::SeqCst) > launches);
    assert!(f.runtime.native_settings.status().await.application_errors.is_empty());
}

#[tokio::test]
async fn native_resources_lock_runtime_requests_leave_profile_gate_available() {
    let f = Fixture::new();
    f.settings("default").await;
    f.hold();
    let request = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.native_control("default", ui::NativeControlRequest::RuntimePaths).await }
    });
    f.entered().await;
    let gate = tokio::time::timeout(Duration::from_millis(250), f.runtime.profile_gate.lock()).await
        .expect("resource and workflow SDK children run without profile_gate");
    drop(gate);
    tokio::time::timeout(Duration::from_millis(250), f.runtime.native_control("default", ui::NativeControlRequest::SyncStatus))
        .await.expect("status admission stays prompt").expect("sync status");
    f.release();
    let _ = request.await.expect("request worker");
}

async fn apply_notifications(f: &Fixture, value: bool) -> ui::NativeSettingsSnapshot {
    let expected = f.runtime.native_settings.current_revision().await;
    let ui::NativeControlResponse::Settings(snapshot) = f.runtime.native_control("default", ui::NativeControlRequest::Apply {
        scope: ui::NativeSettingScope::Machine,
        changes: vec![ui::NativeSettingChange::Set { key: "notifications.enabled".into(), value: json!(value) }],
        expected, trust: false,
    }).await.expect("accepted") else { panic!("Settings response") };
    snapshot
}

#[tokio::test]
async fn failed_background_discovery_is_recorded_on_the_accepted_key() {
    let f = Fixture::new();
    f.settings("default").await;
    let mut updates = f.runtime.native_settings.preference_updates();
    f.launcher.fail_read.store(true, Ordering::SeqCst);
    let accepted = apply_notifications(&f, false).await;
    assert_eq!(notifications(&accepted).status, "pending");
    updates.borrow_and_update();
    let status = f.settled("default").await;
    assert!(updates.has_changed().expect("store alive"), "the failure is published");
    assert!(status.application_errors.contains_key("default:notifications.enabled"), "discovery failure is not only logged");
    assert!(f.runtime.get_preferences().await.unwrap().sync.application_errors.contains_key("default:notifications.enabled"));
    // The intent is retained and a later attempt applies it.
    f.launcher.fail_read.store(false, Ordering::SeqCst);
    let applied = f.settings("default").await;
    assert_eq!(notifications(&applied).saved, Some(json!(false)));
    assert_eq!(notifications(&applied).status, "applied");
}

#[tokio::test]
async fn failed_post_write_readback_is_recorded_and_recovers() {
    let f = Fixture::new();
    f.settings("default").await;
    f.launcher.fail_readback.store(true, Ordering::SeqCst);
    apply_notifications(&f, false).await;
    let status = f.settled("default").await;
    assert!(status.application_errors.contains_key("default:notifications.enabled"), "readback failure is recorded on the key");
    f.launcher.fail_readback.store(false, Ordering::SeqCst);
    let applied = f.settings("default").await;
    assert_eq!(notifications(&applied).saved, Some(json!(false)));
    assert_eq!(notifications(&applied).status, "applied");
    assert!(f.runtime.native_settings.status().await.application_errors.is_empty());
}

#[tokio::test]
async fn replacement_save_clears_the_superseded_error_while_materialization_is_blocked() {
    let f = Fixture::new();
    f.settings("default").await;
    f.launcher.fail_write.store(true, Ordering::SeqCst);
    apply_notifications(&f, false).await;
    assert!(f.settled("default").await.application_errors.contains_key("default:notifications.enabled"));
    f.launcher.fail_write.store(false, Ordering::SeqCst);
    let before = f.launcher.launches.load(Ordering::SeqCst);
    f.launcher.hold_launch.store(before + 1, Ordering::SeqCst);
    let replacement = apply_notifications(&f, true).await;
    assert_eq!(notifications(&replacement).status, "pending", "the replacement is not shown as the old failure");
    assert!(notifications(&replacement).error.is_none());
    assert!(!f.runtime.get_preferences().await.unwrap().sync.application_errors.contains_key("default:notifications.enabled"));
    f.entered().await;
    f.release();
    f.settled("default").await;
    let applied = f.settings("default").await;
    assert_eq!(notifications(&applied).saved, Some(json!(true)));
    assert_eq!(notifications(&applied).status, "applied");
}

#[tokio::test]
async fn validator_rejection_reports_the_key_and_keeps_the_submission_recoverable() {
    let f = Fixture::new();
    f.settings("default").await;
    f.launcher.reject_validate.store(true, Ordering::SeqCst);
    apply_notifications(&f, false).await;
    let status = f.settled("default").await;
    assert!(status.application_errors.contains_key("default:notifications.enabled"));
    assert!(!status.pending_profiles.contains(&"default".to_owned()), "a rejected save keeps the previous setting and does not block new sessions");
    assert!(status.pending_keys.is_empty());
    f.launcher.reject_validate.store(false, Ordering::SeqCst);
    let current = f.settings("default").await;
    assert_eq!(notifications(&current).status, "incompatible");
    assert_eq!(notifications(&current).saved, None, "the rejected value was never written");
    assert_eq!(notifications(&current).machine, Some(json!(false)), "the submitted value stays recoverable in the editor");
}

#[tokio::test]
async fn validator_execution_failure_retains_the_save_and_applies_it_without_resubmission() {
    let f = Fixture::new();
    f.settings("default").await;
    let mut updates = f.runtime.native_settings.preference_updates();
    f.launcher.fail_validate.store(true, Ordering::SeqCst);
    apply_notifications(&f, false).await;
    updates.borrow_and_update();
    let status = f.settled("default").await;
    assert!(updates.has_changed().expect("store alive"), "the failure is published");
    assert!(status.application_errors.contains_key("default:notifications.enabled"));
    assert_eq!(status.pending_keys, ["default:notifications.enabled"], "the accepted save stays pending");
    // Retries back off while the validator stays unavailable.
    let launches = f.launcher.launches.load(Ordering::SeqCst);
    f.runtime.refresh_native_settings_background().await.expect("deferred tick");
    assert_eq!(f.launcher.launches.load(Ordering::SeqCst), launches, "retry waits for its backoff");
    // Restore the validator: the original value applies without resubmission.
    f.launcher.fail_validate.store(false, Ordering::SeqCst);
    // An interactive refresh (settings read, launch) retries at once.
    let applied = f.runtime.refresh_native_settings("default", false).await.expect("retry");
    assert_eq!(notifications(&applied).saved, Some(json!(false)));
    assert_eq!(notifications(&applied).status, "applied");
    let status = f.runtime.native_settings.status().await;
    assert!(status.application_errors.is_empty() && status.pending_keys.is_empty());
}

#[tokio::test]
async fn sensitive_resolve_values_never_reach_state_responses_or_sync() {
    let f = Fixture::new();
    f.settings("default").await;
    let peer = f.peer().await;
    for value in [json!("sk-review-secret"), json!({"nested": {"apiKey": "nested-review-secret"}}), json!(["Bearer review-secret-token"])] {
        let error = f.runtime.native_control("default", ui::NativeControlRequest::SyncResolve {
            change: ui::NativeSettingChange::Set { key: "notifications.enabled".into(), value },
        }).await.expect_err("sensitive resolution rejected before staging").to_ui("resolve");
        assert!(!error.message.contains("review-secret"));
    }
    let snapshot = serde_json::to_string(&f.settings("default").await).unwrap();
    let state = std::fs::read_to_string(f._dir.path().join("native-settings/state.json")).expect("private state");
    let envelope = serde_json::to_string(&f.runtime.native_settings.encode_for("mesh-peer").await.expect("envelope")).unwrap();
    let preferences = serde_json::to_string(&f.runtime.get_preferences().await.unwrap()).unwrap();
    for text in [&snapshot, &state, &envelope, &preferences] {
        assert!(!text.contains("review-secret"), "sensitive Resolve input leaked");
    }
    drop(peer);
}

#[tokio::test]
async fn runtime_selection_change_bypasses_retry_backoff() {
    let f = Fixture::new();
    f.settings("default").await;
    let peer = f.peer().await;
    f.pending(&peer, "default").await;
    f.launcher.fail_write.store(true, Ordering::SeqCst);
    f.runtime.refresh_native_settings_background().await.expect("first attempt");
    f.runtime.refresh_native_settings_background().await.expect("deferred");
    let launches = f.launcher.launches.load(Ordering::SeqCst);
    f.runtime.refresh_native_settings_background().await.expect("still deferred");
    assert_eq!(f.launcher.launches.load(Ordering::SeqCst), launches, "backoff holds while nothing changed");
    {
        let _activation = f.runtime.omp_setup.managed.activation.write().await;
        let mut selection = f.runtime.omp_setup.managed.selection().expect("selection");
        // Same files and state root; only the runtime selection identity changes.
        selection.id = "replacement-selection".into();
        f.runtime.omp_setup.managed.publish(&selection).expect("activate selection");
    }
    f.runtime.refresh_native_settings_background().await.expect("rediscovery after selection change");
    assert!(f.launcher.launches.load(Ordering::SeqCst) > launches, "a runtime selection change is rediscovered despite backoff");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_preference_projection_keeps_profile_gate_until_its_core_write() {
    let f = Fixture::new();
    let expected = f.runtime.native_settings.preferences_snapshot().await.unwrap().revision;
    f.runtime.native_settings.preferences_apply(ui::PreferencesApply { expected, scope: ui::PreferenceScope::ThisMachine, edits: vec![ui::PreferenceEdit {
        key: ui::PreferenceKey::RefreshIntervalSecs, change: ui::PreferenceChange::Set(ui::PreferenceValue::RefreshIntervalSecs(300)),
    }] }).await.unwrap();
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    *f.runtime.native_settings.projection_hold.lock() = Some((entered, release_rx));
    let projection = tokio::spawn({ let runtime = f.runtime.clone(); async move { runtime.reconcile_preferences().await } });
    entered_rx.await.expect("projection read Core settings");
    // The receive that started it is cancelled (ephemeral RPC timeout).
    projection.abort();
    let _ = projection.await;
    let patch = tokio::spawn({ let runtime = f.runtime.clone(); async move {
        runtime.patch_settings(ui::SettingsPatch { auto_respond_to_advisor: Some(true), ..Default::default() }).await
    } });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!patch.is_finished(), "a settings mutation cannot interleave with the detached projection");
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), patch).await.expect("patch proceeds after projection").unwrap().expect("patch");
    let settings = f.runtime.core().settings().unwrap().0;
    assert_eq!(settings.refresh_interval_secs, 300, "projection committed");
    assert!(settings.auto_respond_to_advisor, "the later mutation was not overwritten");
}

#[tokio::test]
async fn accept_then_execute_skills_replies_while_url_fetch_is_blocked() {
    let fixture = Fixture::new();
    let url = format!("https://skills-{}.invalid/SKILL.md", uuid::Uuid::now_v7());
    let (entered, release) = crate::skill_install::hold_download(url.clone());
    let response = tokio::time::timeout(Duration::from_secs(5), fixture.runtime.native_control("default", ui::NativeControlRequest::Workflow {
        workflow: "skills.install".into(),
        parameters: BTreeMap::from([("url".into(), json!(url)), ("trust".into(), json!(true))]),
        confirmed: true,
    })).await.expect("Skills acceptance must not wait for URL execution").expect("durable acceptance");
    let ui::NativeControlResponse::Workflow(accepted) = response else { panic!("Expected accepted workflow"); };
    let id = accepted["operation_id"].as_str().expect("accepted operation identity");
    assert_eq!(accepted["state"], "pending");
    tokio::time::timeout(Duration::from_secs(60), entered.notified()).await.expect("URL execution entered");
    let status = tokio::time::timeout(Duration::from_secs(5), fixture.runtime.native_control("default", ui::NativeControlRequest::Workflow { workflow: "skills.operations".into(), parameters: BTreeMap::new(), confirmed: false })).await.expect("Status must not wait for blocked URL execution").unwrap();
    let ui::NativeControlResponse::Workflow(status) = status else { panic!("Expected operation state"); };
    assert!(status["operations"].as_array().unwrap().iter().any(|operation| operation["operation_id"] == id && operation["state"] == "running"));
    let held = std::fs::read_to_string(fixture._dir.path().join("native-settings/state.json")).unwrap();
    assert!(held.contains(id), "The accepted identity is persisted before execution");
    release.add_permits(1);
}

#[tokio::test]
async fn bundled_skill_deletion_is_refused_before_acceptance() {
    use sha2::{Digest, Sha256};
    let fixture = Fixture::new();
    let agent = fixture.runtime.omp_setup.managed.profile_paths("default").unwrap().agent_dir;
    crate::paths::create_private_dir(&agent).unwrap();
    crate::bundled_skills::ensure_bundled_skills(&agent, None).unwrap();
    let generation = std::fs::read_dir(agent.join("noli-bundled-skills")).unwrap().flatten().map(|entry| entry.path()).find(|path| path.is_dir()).unwrap();
    let skill = std::fs::canonicalize(generation.join("council")).unwrap();
    let id = format!("local:{}", &format!("{:x}", Sha256::digest(skill.to_str().unwrap().as_bytes()))[..24]);
    let before = std::fs::read(skill.join("SKILL.md")).unwrap();
    let error = fixture.runtime.native_control("default", ui::NativeControlRequest::Workflow {
        workflow: "skills.remove".into(),
        parameters: BTreeMap::from([("id".into(), json!(id))]),
        confirmed: true,
    }).await.expect_err("bundled deletion must be refused synchronously");
    assert!(matches!(&error, crate::runtime::Failure::Other { class: ui::ErrorClass::Input, code: "skills.bundled", .. }), "{error:?}");
    assert_eq!(error.to_string(), "Bundled skills can be disabled but not deleted");
    let status = fixture.runtime.native_control("default", ui::NativeControlRequest::Workflow { workflow: "skills.operations".into(), parameters: BTreeMap::new(), confirmed: false }).await.unwrap();
    let ui::NativeControlResponse::Workflow(status) = status else { panic!("Expected operation state"); };
    assert_eq!(status["operations"], json!([]), "no operation is recorded");
    assert_eq!(std::fs::read(skill.join("SKILL.md")).unwrap(), before, "bundled files are untouched");
}

#[tokio::test]
async fn native_consent_answer_is_adopted_during_pending_launch_recovery() {
    for answer in ["granted", "denied"] {
        let f = Fixture::new();
        f.settings("default").await;
        let paths = f.runtime.omp_setup.managed.profile_paths("default").expect("native paths");
        std::fs::write(paths.agent_dir.join("config.yml"), json!({"dev.autoqaConsent":"unset"}).to_string()).expect("consent baseline");
        f.runtime.refresh_native_settings("default", true).await.expect("initial consent");
        let peer = f.peer().await;
        f.pending(&peer, "default").await;
        std::fs::write(paths.agent_dir.join("config.yml"), json!({"dev.autoqaConsent":answer}).to_string()).expect("OMP answer");
        tokio::time::timeout(Duration::from_secs(10), f.runtime.commands(&f.thread)).await.expect("launch settles").expect("new session after native answer");
        assert!(f.agent.received().iter().any(|operation| matches!(operation, Operation::Start { .. })));
        let snapshot = f.settings("default").await;
        let consent = snapshot.settings.iter().find(|setting| setting.key == "dev.autoqaConsent").expect("consent");
        assert_eq!(consent.machine, Some(json!(answer)));
        assert_eq!(consent.value, Some(json!(answer)));
        assert_eq!(consent.status, "adopted");
        assert!(consent.global.is_none());
        assert!(snapshot.sync.pending_profiles.is_empty());
    }
}

#[tokio::test]
async fn benign_native_drift_launches_with_actual_file_and_keeps_diagnostics() {
    let f = Fixture::new();
    f.settings("default").await;
    let paths = f.runtime.omp_setup.managed.profile_paths("default").expect("native paths");
    let config = paths.agent_dir.join("config.yml");
    std::fs::write(&config, json!({"notifications.enabled":true}).to_string()).expect("baseline");
    f.runtime.refresh_native_settings("default", true).await.expect("baseline observed");
    // The native baseline was initially absent, so explicitly save it before drifting.
    let snapshot = f.settings("default").await;
    f.runtime.native_control("default", ui::NativeControlRequest::Apply { scope:ui::NativeSettingScope::Machine, changes:vec![ui::NativeSettingChange::Set { key:"notifications.enabled".into(), value:json!(true) }], expected:snapshot.revision, trust:false }).await.expect("explicit baseline");
    f.settled("default").await;
    let peer = f.peer().await;
    f.pending(&peer, "default").await;
    std::fs::write(&config, json!({"notifications.enabled":false}).to_string()).expect("external drift");
    f.runtime.refresh_native_settings("default", true).await.expect("drift observed");
    tokio::time::timeout(Duration::from_secs(10), f.runtime.commands(&f.thread)).await.expect("benign launch does not spin").expect("benign drift launches");
    assert!(f.agent.received().iter().any(|operation| matches!(operation, Operation::Start { .. })));
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&std::fs::read(&config).expect("native file")).expect("fixture")["notifications.enabled"], false);
    let snapshot = f.settings("default").await;
    assert_eq!(snapshot.settings[0].status, "drift");
    assert!(snapshot.sync.pending_profiles.contains(&"default".into()));
    assert!(snapshot.sync.application_errors.contains_key("default:notifications.enabled"));
}

#[tokio::test]
async fn authority_native_drift_blocks_launch_and_names_machine_key_and_settings() {
    let f = Fixture::new();
    f.settings("default").await;
    let paths = f.runtime.omp_setup.managed.profile_paths("default").expect("native paths");
    let config = paths.agent_dir.join("config.yml");
    std::fs::write(&config, json!({"tools.approvalMode":"never"}).to_string()).expect("authority baseline");
    f.runtime.refresh_native_settings("default", true).await.expect("baseline observed");
    let peer = f.peer().await;
    peer.state.lock().await.sync.append("default", "tools.approvalMode", DesiredValue::Set(json!("never"))).expect("pending authority intent");
    {
        let _gate = f.runtime.profile_gate.lock().await;
        f.runtime.native_settings.merge_from("mesh-peer", peer.encode_for("mesh-local").await.expect("envelope")).await.expect("pending authority settings");
    }
    std::fs::write(&config, json!({"tools.approvalMode":"always"}).to_string()).expect("authority drift");
    f.runtime.refresh_native_settings("default", true).await.expect("drift observed");
    let error = f.runtime.commands(&f.thread).await.expect_err("unsafe drift blocks").to_ui("unsafe-drift");
    assert_eq!(error.code, "native.pending");
    assert!(error.message.contains("tools.approvalMode"));
    assert!(error.message.contains("native-control-test"));
    assert!(error.message.contains("Settings") && error.message.contains("Oh My Pi"));
    assert!(!f.agent.received().iter().any(|operation| matches!(operation, Operation::Start { .. })));
}

#[tokio::test]
async fn failed_consent_save_names_privacy_resolution_on_affected_machine() {
    let f = Fixture::new();
    f.settings("default").await;
    let paths = f.runtime.omp_setup.managed.profile_paths("default").expect("native paths");
    std::fs::write(paths.agent_dir.join("config.yml"), json!({"dev.autoqaConsent":"unset"}).to_string()).expect("baseline");
    let snapshot = f.runtime.refresh_native_settings("default", true).await.expect("baseline observed");
    f.launcher.fail_validate.store(true, Ordering::SeqCst);
    f.runtime.native_control("default", ui::NativeControlRequest::Apply {
        scope:ui::NativeSettingScope::Machine,
        changes:vec![ui::NativeSettingChange::Set { key:"dev.autoqaConsent".into(), value:json!("denied") }],
        expected:snapshot.revision, trust:false,
    }).await.expect("save accepted before unavailable validator");
    f.settled("default").await;
    let error = f.runtime.commands(&f.thread).await.expect_err("actual failed save blocks").to_ui("consent-pending");
    for detail in ["dev.autoqaConsent", "native-control-test", "General > Privacy > Tool issue reporting"] {
        assert!(error.message.contains(detail), "missing resolution detail {detail}");
    }
    assert!(!f.agent.received().iter().any(|operation| matches!(operation, Operation::Start { .. })));
}
