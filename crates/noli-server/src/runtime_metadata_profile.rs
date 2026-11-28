//! Opt-in cold/warm agent launch profile on a real managed OMP and installed
//! bridge. Copies immutable artifacts into scratch state; never reads mutable
//! user profiles or credentials.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use axum::{Json, Router, http::header, response::IntoResponse, routing::post};
use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher};
use noli_core::{CommandId, Core, DecidedEvent, ThreadId};
use noli_protocol::AgentError;
use noli_ui_api as ui;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
struct Observed {
    launches: AtomicU64,
    plugin: AtomicU64,
    sessions: AtomicU64,
}
#[async_trait::async_trait]
impl Launcher for Observed {
    async fn launch(&self, command: LaunchCommand) -> Result<tokio::process::Child, AgentError> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        if command.args.iter().any(|arg| arg == "plugin") {
            self.plugin.fetch_add(1, Ordering::SeqCst);
        }
        if command.args.windows(2).any(|pair| pair[0] == "--mode" && pair[1] == "rpc-ui") {
            self.sessions.fetch_add(1, Ordering::SeqCst);
        }
        LocalLauncher::default().launch(command).await
    }
}
async fn completion(Json(request): Json<Value>) -> impl IntoResponse {
    assert_eq!(request["model"], "stable");
    let chunk = json!({"id":"launch-profile","object":"chat.completion.chunk","created":1,"model":"stable","choices":[{"index":0,"delta":{"role":"assistant","content":"LAUNCH_PROFILE_OK"},"finish_reason":null}]}).to_string();
    let done = json!({"id":"launch-profile","object":"chat.completion.chunk","created":1,"model":"stable","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":16,"completion_tokens":4,"total_tokens":20}}).to_string();
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n"),
    )
}

#[derive(Debug, Clone, Copy)]
struct Counts {
    walks: usize,
    schemas: usize,
    plugin: u64,
    launches: u64,
    sessions: u64,
}
fn counts(observed: &Observed) -> Counts {
    Counts {
        walks: crate::bridge_updates::TREE_WALKS.load(Ordering::SeqCst),
        schemas: crate::bridge_updates::SCHEMA_PARSES.load(Ordering::SeqCst),
        plugin: observed.plugin.load(Ordering::SeqCst),
        launches: observed.launches.load(Ordering::SeqCst),
        sessions: observed.sessions.load(Ordering::SeqCst),
    }
}
fn delta(after: Counts, before: Counts) -> String {
    format!(
        "tree_walks={} schema_parses={} plugin_subprocesses={} subprocesses={} sessions={}",
        after.walks - before.walks,
        after.schemas - before.schemas,
        after.plugin - before.plugin,
        after.launches - before.launches,
        after.sessions - before.sessions
    )
}
fn runtime(core: Arc<Core>, data: PathBuf, observed: Arc<Observed>) -> Arc<Runtime> {
    Runtime::new(
        core,
        RuntimeConfig {
            identity: ServerIdentity {
                server_id: "launch-profile".into(),
                server_version: "profile".into(),
                started_ms: 0,
            },
            secrets: Arc::from(
                crate::secrets::open(ui::SecretStoreKind::File, data.join("secrets")).unwrap(),
            ),
            data_dir: data,
            host: noli_host::Host::local(),
            launcher: observed,
            omp_path: None,
            live: Arc::new(|_, _| {}),
        },
    )
    .unwrap()
}
async fn wait_idle(runtime: &Arc<Runtime>, thread: &ThreadId) {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let snapshot = runtime.thread_snapshot(thread.as_str()).unwrap();
            if snapshot.thread.activity == ui::ThreadActivity::Idle
                && snapshot.live.process == ui::ProcessState::Live
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires NOLI_LAUNCH_PROFILE_CACHE with immutable managed runtime/bridge artifacts"]
async fn managed_launch_profile() {
    let cache = PathBuf::from(
        std::env::var_os("NOLI_LAUNCH_PROFILE_CACHE").expect("scratch immutable artifacts"),
    );
    let rounds: usize = std::env::var("NOLI_LAUNCH_PROFILE_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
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
            .join(&selection.state_generation)
            .join("root/xdg/data/omp"),
    )
    .unwrap();
    let core = Arc::new(Core::open(&root.join("core.db")).unwrap());
    let observed = Arc::new(Observed::default());
    let runtime = runtime(core.clone(), data.clone(), observed.clone());
    let mut settings = core.settings().unwrap().0;
    settings.omp.profiles[0].source = ui::OmpProfileSource::Managed;
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![])
        .unwrap();
    let profile = core.settings().unwrap().0.omp.default_profile;
    let paths = runtime.omp_setup.managed.profile_paths(&profile).unwrap();
    crate::paths::create_private_dir(&paths.agent_dir).unwrap();
    crate::paths::write_atomic(&paths.agent_dir.join("noli-empty.yml"), b"{}\n", 0o600).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let http = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/v1/chat/completions", post(completion)))
            .await
            .unwrap();
    });
    let models = json!({"providers":{"noli-launch":{"baseUrl":url,"api":"openai-completions","auth":"none","models":[{"id":"stable","name":"Scratch launch provider","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":32768,"maxTokens":1024}]}}});
    crate::paths::write_atomic(&paths.agent_dir.join("models.yml"), models.to_string().as_bytes(), 0o600)
        .unwrap();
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
                name: "Scratch launch".into(),
                path: workspace.display().to_string(),
                is_git: false,
                default_branch: None,
            },
            DecidedEvent::ThreadCreated {
                project_id: Some(project_id),
                title: "Launch profiler".into(),
                workspace: ui::Workspace {
                    kind: ui::WorkspaceKind::Checkout,
                    path: workspace.display().to_string(),
                    branch: None,
                    base: None,
                },
                settings: ui::ThreadSettings {
                    approval: ui::ApprovalMode::Never,
                    model: Some("noli-launch/stable".into()),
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

    // Isolated validation cost on the installed bridge: full validation versus
    // a cached identity check (tree walk plus manifest/protocol bytes).
    {
        let bridge = crate::bridge_updates::Active { version: selection.bridge_version.clone(), commit: selection.bridge_commit.clone() }
            .directory(&data)
            .unwrap();
        let at = Instant::now();
        for _ in 0..100 {
            crate::bridge_updates::validate_directory(&bridge, &selection.bridge_version).unwrap();
        }
        let full = at.elapsed().as_secs_f64() * 10.;
        let cache = crate::bridge_updates::BridgeCache::default();
        cache.validate(&bridge, &selection.bridge_version).unwrap();
        let at = Instant::now();
        for _ in 0..100 {
            cache.validate(&bridge, &selection.bridge_version).unwrap();
        }
        let cached = at.elapsed().as_secs_f64() * 10.;
        println!("PROFILE_VALIDATE full_validation_ms={full:.4} cached_identity_ms={cached:.4}");
    }
    // Bridge preparation phase alone: cold then warm on one Runtime.
    let mut bridge = Vec::new();
    for round in 0..=rounds {
        let before = counts(&observed);
        let at = Instant::now();
        runtime.ensure_bridge_for(&profile).await.unwrap();
        let ms = at.elapsed().as_secs_f64() * 1000.;
        let label = if round == 0 { "cold" } else { "warm" };
        println!("PROFILE_BRIDGE {label} ms={ms:.3} {}", delta(counts(&observed), before));
        bridge.push(ms);
    }
    // End-to-end launch (send until idle): restart Runtime so the first launch
    // is cold, then stop/resume for warm launches on the same Runtime.
    runtime.shutdown().await;
    drop(runtime);
    let runtime = self::runtime(core.clone(), data.clone(), observed.clone());
    let mut sends = Vec::new();
    for round in 0..=rounds {
        let before = counts(&observed);
        let at = Instant::now();
        runtime
            .send(thread.as_str(), format!("launch profile round {round}"), vec![], ui::PromptDelivery::Prompt)
            .await
            .unwrap();
        let accepted = at.elapsed().as_secs_f64() * 1000.;
        wait_idle(&runtime, &thread).await;
        let idle = at.elapsed().as_secs_f64() * 1000.;
        let label = if round == 0 { "cold" } else { "warm" };
        println!(
            "PROFILE_LAUNCH {label} send_accepted_ms={accepted:.3} idle_ms={idle:.3} {}",
            delta(counts(&observed), before)
        );
        sends.push(accepted);
        runtime.stop(thread.as_str()).await.unwrap();
    }
    let binding = core.active_binding(&thread).unwrap().unwrap();
    let history = std::fs::read_to_string(binding.handle.0["sessionFile"].as_str().unwrap()).unwrap();
    assert_eq!(history.matches("LAUNCH_PROFILE_OK").count(), rounds + 1);
    let median = |values: &[f64]| {
        let mut warm = values[1..].to_vec();
        warm.sort_by(f64::total_cmp);
        warm[warm.len() / 2]
    };
    println!(
        "PROFILE_SUMMARY bridge_cold_ms={:.3} bridge_warm_median_ms={:.3} send_cold_ms={:.3} send_warm_median_ms={:.3}",
        bridge[0],
        median(&bridge),
        sends[0],
        median(&sends)
    );
    runtime.shutdown().await;
    http.abort();
    println!("MANAGED_LAUNCH_PROFILE_OK");
}
