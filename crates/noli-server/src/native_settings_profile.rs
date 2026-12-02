//! Opt-in real managed-runtime measurements; never reads/copies mutable user state.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use axum::{
    Json, Router,
    http::header,
    response::IntoResponse,
    routing::{get, post},
};
use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher};
use noli_core::{CommandId, Core, DecidedEvent, ThreadId};
use noli_protocol::AgentError;
use noli_ui_api as ui;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
struct Observed {
    launches: AtomicU64,
    reads: AtomicU64,
    slow: AtomicBool,
    entered: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl Launcher for Observed {
    async fn launch(&self, command: LaunchCommand) -> Result<tokio::process::Child, AgentError> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        if command
            .args
            .iter()
            .any(|arg| arg == crate::native_schema::NATIVE_SETTINGS_DRIVER)
        {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if self.slow.load(Ordering::SeqCst) {
                self.entered.notify_one();
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        LocalLauncher::default().launch(command).await
    }
}
async fn completion(Json(request): Json<Value>) -> impl IntoResponse {
    assert_eq!(request["model"], "stable");
    let chunk = json!({"id":"settings-smoke","object":"chat.completion.chunk","created":1,"model":"stable","choices":[{"index":0,"delta":{"role":"assistant","content":"SETTINGS_SEND_OK"},"finish_reason":null}]}).to_string();
    let done = json!({"id":"settings-smoke","object":"chat.completion.chunk","created":1,"model":"stable","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":16,"completion_tokens":4,"total_tokens":20}}).to_string();
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n"),
    )
}
async fn models() -> Json<Value> {
    Json(json!({"data":[{"id":"stable"}]}))
}
fn mark(root: &Path, name: &str) {
    crate::paths::write_atomic(&root.join(format!("phase-{name}")), b"", 0o600).unwrap();
    println!("PROFILE_PHASE {name}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires NOLI_SETTINGS_PROFILE_CACHE with immutable managed runtime/bridge artifacts"]
async fn managed_settings_profile() {
    let cache = PathBuf::from(
        std::env::var_os("NOLI_SETTINGS_PROFILE_CACHE").expect("scratch immutable artifacts"),
    );
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let data = root.join("private");
    std::fs::create_dir_all(&data).unwrap();
    for name in ["managed-omp", "bridge-releases"] {
        assert!(
            std::process::Command::new("cp")
                .args(["-a"])
                .arg(cache.join(name))
                .arg(data.join(name))
                .status()
                .unwrap()
                .success()
        );
    }
    let selection: crate::managed_omp::Selection =
        serde_json::from_slice(&std::fs::read(data.join("managed-omp/active.json")).unwrap())
            .unwrap();
    crate::paths::create_private_dir(
        &data
            .join("managed-omp/generations")
            .join(selection.state_generation)
            .join("root/xdg/data/omp"),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let capabilities = noli_gateway::provider::ModelCapabilities {
        context_window: Some(32768),
        max_output_tokens: Some(1024),
        tools: true,
        controls: Some(noli_gateway::provider::ModelControls {
            max_tokens: true,
            temperature: true,
            top_p: true,
            stop: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let configured = json!([{"base_url":format!("{url}/"),"models":[{"id":"stable","protocol":"open_ai_chat","capabilities":capabilities}]}]);
    crate::paths::create_private_dir(&data.join("gateway")).unwrap();
    crate::paths::write_atomic(
        &data.join("gateway/compatible-models.json"),
        configured.to_string().as_bytes(),
        0o600,
    )
    .unwrap();
    let core = Arc::new(Core::open(&root.join("core.db")).unwrap());
    let observed = Arc::new(Observed::default());
    let runtime = Runtime::new(
        core.clone(),
        RuntimeConfig {
            identity: ServerIdentity {
                server_id: "settings-profile".into(),
                server_version: "profile".into(),
                started_ms: 0,
            },
            data_dir: data.clone(),
            host: noli_host::Host::local(),
            launcher: observed.clone(),
            omp_path: None,
            secrets: Arc::from(
                crate::secrets::open(ui::SecretStoreKind::File, data.join("secrets")).unwrap(),
            ),
            live: Arc::new(|_, _| {}),
        },
    )
    .unwrap();
    let mut settings = core.settings().unwrap().0;
    settings.omp.profiles[0].source = ui::OmpProfileSource::Managed;
    core.apply(
        None,
        &CommandId::generate(),
        vec![DecidedEvent::SettingsChanged { settings }],
        vec![],
    )
    .unwrap();
    let profile = core.settings().unwrap().0.omp.default_profile;
    let paths = runtime.omp_setup.managed.profile_paths(&profile).unwrap();
    crate::paths::create_private_dir(&paths.agent_dir).unwrap();
    crate::paths::write_atomic(&paths.agent_dir.join("noli-empty.yml"), b"{}\n", 0o600).unwrap();
    let selected = runtime.omp_setup.managed.selection().unwrap();
    let bridge = crate::bridge_updates::Active {
        version: selected.bridge_version,
        commit: selected.bridge_commit,
    }
    .directory(&data)
    .unwrap();
    let launcher = runtime
        .omp_setup
        .managed
        .launcher(&profile, observed.clone(), vec![], false)
        .unwrap();
    let mut child = launcher
        .launch(LaunchCommand {
            binary: None,
            args: vec![
                "plugin".into(),
                "install".into(),
                bridge.to_str().unwrap().into(),
                "--json".into(),
            ],
            working_dir: paths.config_root.clone(),
            env: vec![],
            env_remove: vec![],
        })
        .await
        .unwrap();
    drop(child.stdin.take());
    assert!(child.wait_with_output().await.unwrap().status.success());
    runtime.gateway.start();
    runtime.gateway.attach_runtime(Arc::downgrade(&runtime));
    runtime.gateway.start_replica(Arc::downgrade(&runtime));
    let http = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/v1/chat/completions", post(completion))
                .route("/v1/models", get(models)),
        )
        .await
        .unwrap();
    });
    runtime
        .execute(ui::UiCommand::Gateway {
            request: ui::gateway::GatewayRequest::KeysAdd {
                secret: ui::gateway::KeySecret::new("mock-settings-only".into()),
                provider: ui::gateway::ProviderKind::OpenAiCompatible,
                label: None,
                base_url: Some(url),
                sync: ui::gateway::SyncChoice::ThisMachine,
                workspace_id: None,
            },
        })
        .await
        .unwrap();
    let read_settings = || {
        runtime.execute(ui::UiCommand::OmpControl {
            profile: profile.clone(),
            request: ui::NativeControlRequest::Settings,
        })
    };
    read_settings().await.unwrap();
    // Three actual unchanged reconciliation periods; exclude initialization and provider setup.
    let launches = observed.launches.load(Ordering::SeqCst);
    let reads = observed.reads.load(Ordering::SeqCst);
    mark(root, "idle-start");
    runtime.native_refresh_timings.lock().clear();
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_secs(10)).await;
        runtime
            .refresh_native_settings(&profile, false)
            .await
            .unwrap();
    }
    let idle_gate = runtime
        .native_refresh_timings
        .lock()
        .iter()
        .map(|(wait, hold)| (wait.as_secs_f64() * 1000., hold.as_secs_f64() * 1000.))
        .collect::<Vec<_>>();
    mark(root, "idle-end");
    assert_eq!(
        observed.launches.load(Ordering::SeqCst) - launches,
        0,
        "unchanged idle reconciliation must not launch a runtime subprocess"
    );
    assert_eq!(
        observed.reads.load(Ordering::SeqCst) - reads,
        0,
        "unchanged idle reconciliation must not read through SDK subprocesses"
    );
    println!(
        "PROFILE_IDLE launches={} settings_hosts={} gate_wait_hold_ms={idle_gate:?}",
        observed.launches.load(Ordering::SeqCst) - launches,
        observed.reads.load(Ordering::SeqCst) - reads
    );
    let thread = ThreadId::generate();
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let project_id = noli_core::ProjectId::generate();
    core.apply(
        Some(&thread),
        &CommandId::generate(),
        vec![
            DecidedEvent::ProjectAdded {
                project_id: project_id.clone(),
                name: "Scratch settings".into(),
                path: workspace.display().to_string(),
                is_git: false,
                default_branch: None,
            },
            DecidedEvent::ThreadCreated {
                project_id: Some(project_id),
                title: "Settings profiler".into(),
                workspace: ui::Workspace {
                    kind: ui::WorkspaceKind::Checkout,
                    path: workspace.display().to_string(),
                    branch: None,
                    base: None,
                },
                settings: ui::ThreadSettings {
                    approval: ui::ApprovalMode::Never,
                    model: Some("noli-openai-chat/stable".into()),
                    thinking: None,
                    profile: Some(profile.clone()),
                    auto_compaction: None,
                    extended_context: None,
                    prewalk: None,
                },
            },
        ],
        vec![],
    )
    .unwrap();
    // Cold send enters profile_gate, not a forwarding/mock admission.
    observed.slow.store(true, Ordering::SeqCst);
    mark(root, "slow-start");
    runtime.native_refresh_timings.lock().clear();
    let background = {
        let rt = runtime.clone();
        let profile = profile.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            rt.refresh_native_settings(&profile, true).await.unwrap();
            started.elapsed().as_secs_f64() * 1000.
        })
    };
    observed.entered.notified().await;
    let probe = {
        let rt = runtime.clone();
        tokio::spawn(async move {
            let at = Instant::now();
            let guard = rt.profile_gate.lock().await;
            let wait = at.elapsed().as_secs_f64() * 1000.;
            drop(guard);
            wait
        })
    };
    let settings_latency = {
        let rt = runtime.clone();
        let profile = profile.clone();
        tokio::spawn(async move {
            let at = Instant::now();
            rt.execute(ui::UiCommand::OmpControl {
                profile,
                request: ui::NativeControlRequest::Settings,
            })
            .await
            .unwrap();
            at.elapsed().as_secs_f64() * 1000.
        })
    };
    let catalog_latency = {
        let rt = runtime.clone();
        let profile = profile.clone();
        tokio::spawn(async move {
            let at = Instant::now();
            rt.refresh_model_catalog().await;
            let catalog = rt.model_catalogs().remove(&profile).unwrap();
            assert!(
                catalog
                    .models
                    .iter()
                    .any(|model| model.id == "noli-openai-chat/stable")
            );
            at.elapsed().as_secs_f64() * 1000.
        })
    };
    let at = Instant::now();
    runtime
        .send(
            thread.as_str(),
            "Scratch native settings latency".into(),
            vec![],
            ui::PromptDelivery::Prompt,
        )
        .await
        .unwrap();
    let send = at.elapsed().as_secs_f64() * 1000.;
    let discovery = background.await.unwrap();
    let wait = probe.await.unwrap();
    let settings = settings_latency.await.unwrap();
    let catalog = catalog_latency.await.unwrap();
    let gate = runtime
        .native_refresh_timings
        .lock()
        .iter()
        .map(|(wait, hold)| (wait.as_secs_f64() * 1000., hold.as_secs_f64() * 1000.))
        .collect::<Vec<_>>();
    observed.slow.store(false, Ordering::SeqCst);
    mark(root, "slow-end");
    println!(
        "PROFILE_SLOW discovery_ms={discovery:.3} gate_wait_hold_ms={gate:?} foreground_gate_wait_ms={wait:.3} settings_ms={settings:.3} catalog_ms={catalog:.3} cold_send_ms={send:.3}"
    );
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if runtime
                .thread_snapshot(thread.as_str())
                .unwrap()
                .thread
                .activity
                == ui::ThreadActivity::Idle
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let binding = core.active_binding(&thread).unwrap().unwrap();
    let history =
        std::fs::read_to_string(binding.handle.0["sessionFile"].as_str().unwrap()).unwrap();
    assert!(history.contains("SETTINGS_SEND_OK"));
    // A real external config replacement must appear on the next ten-second poll.
    let native_config = paths.agent_dir.join("config.yml");
    let mut config = std::fs::read_to_string(&native_config).unwrap_or_default();
    config.push_str("\nretry:\n  maxRetries: 9\n");
    let changed = Instant::now();
    crate::paths::write_atomic(&native_config, config.as_bytes(), 0o600).unwrap();
    tokio::time::sleep(Duration::from_secs(10)).await;
    runtime
        .refresh_native_settings(&profile, false)
        .await
        .unwrap();
    let ui::UiCommandResult::OmpControl(ui::NativeControlResponse::Settings(external)) =
        read_settings().await.unwrap()
    else {
        panic!("settings response")
    };
    assert_eq!(
        external
            .settings
            .iter()
            .find(|setting| setting.key == "retry.maxRetries")
            .unwrap()
            .value,
        Some(json!(9))
    );
    println!(
        "PROFILE_EXTERNAL visible_ms={:.3}",
        changed.elapsed().as_secs_f64() * 1000.
    );
    runtime.shutdown().await;
    http.abort();
    println!("NATIVE_SETTINGS_PROFILE_OK");
}
