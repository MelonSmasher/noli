//! Scripted-model, opt-in latest-release regression. Needs no GitHub credential:
//! NOLI_MANAGED_OMP_SMOKE=1 cargo test -p noli-server --test managed_omp_smoke managed_latest_release -- --ignored --exact --nocapture
//! Downloads the current official OMP and independent stable bridge once into
//! scratch state. The HTTP fixture scripts model responses, not native APIs.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
// Unix only: the scripted turns run POSIX shell commands (`printf`, `read`,
// `sleep`, `/proc`) through the native bash tool.
#![cfg(unix)]
use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher};
use noli_core::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_protocol::{AgentError, ChildKind, ChildState};
use noli_server::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api as ui;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

#[path = "support/anthropic_artifacts.rs"]
mod artifacts;
use artifacts::{file_digest as package_file_digest, tree_digest as package_tree_digest};

#[derive(Debug, Default)]
struct Observed {
    launches: Mutex<Vec<LaunchCommand>>,
    observer: Mutex<Option<PathBuf>>,
    bootstraps: Mutex<std::collections::BTreeMap<PathBuf, String>>,
}
#[async_trait::async_trait]
impl Launcher for Observed {
    async fn launch(
        &self,
        mut command: LaunchCommand,
    ) -> Result<tokio::process::Child, AgentError> {
        if command.args.iter().any(|argument| argument == "rpc-ui")
            && let Some(observer) = self.observer.lock().as_ref()
        {
            command
                .args
                .extend(["--extension".into(), observer.to_string_lossy().into()]);
        }
        if let Some((_, path)) = command
            .env
            .iter()
            .find(|(name, _)| name == "NOLI_BRIDGE_TOKEN_FILE")
        {
            self.bootstraps
                .lock()
                .insert(PathBuf::from(path), std::fs::read_to_string(path).unwrap());
        }
        self.launches.lock().push(command.clone());
        LocalLauncher::default().launch(command).await
    }
}

#[derive(Clone)]
struct Provider {
    requests: Arc<Mutex<Vec<Value>>>,
    credentials: Arc<Mutex<Vec<String>>>,
}
async fn models() -> Json<Value> {
    Json(json!({"object":"list","data":[{"id":"stable","object":"model"}]}))
}
async fn capture(State(provider): State<Provider>, Json(value): Json<Value>) -> StatusCode {
    let Some(token) = value["token"].as_str() else {
        return StatusCode::BAD_REQUEST;
    };
    provider.credentials.lock().push(token.into());
    StatusCode::NO_CONTENT
}
async fn completion(
    State(provider): State<Provider>,
    Json(request): Json<Value>,
) -> impl IntoResponse {
    let messages = request["messages"].as_array().expect("OpenAI messages");
    let user = messages
        .iter()
        .rev()
        .filter(|m| m["role"] == "user")
        .map(|m| m["content"].to_string())
        .find(|content| {
            [
                "ROOT_FACTS:",
                "ROOT_PASSIVE:",
                "ROOT_SPAWN:",
                "ROOT_RESUME:",
                "ROOT_PACKAGE:",
                "CHILD_WORK:",
            ]
            .iter()
            .any(|marker| content.contains(marker))
        })
        .expect("scripted request must retain its original scenario prompt");
    let after_tool = messages.last().is_some_and(|m| m["role"] == "tool");
    let tools = request["tools"].as_array().cloned().unwrap_or_default();
    let has = |name: &str| tools.iter().any(|t| t["function"]["name"] == name);
    // OMP 19 appends to a default phase instead of failing, so the scenario
    // leaves one open todo item (whatever its outcome) and then finishes.
    let called_todo = messages.iter().any(|message| {
        message["role"] == "assistant"
            && message["tool_calls"]
                .as_array()
                .is_some_and(|calls| calls.iter().any(|call| call["function"]["name"] == "todo"))
    });
    let task_label = tools.is_empty()
        && messages.iter().any(|message| {
            matches!(message["role"].as_str(), Some("system" | "developer"))
                && message["content"]
                    .to_string()
                    .contains("Label the delegated work")
        });
    let (tool, args, text) = if task_label {
        (
            None,
            Value::Null,
            "<title>Run the lifecycle smoke command</title>",
        )
    } else if user.contains("ROOT_PACKAGE") && request["model"] == "planning" {
        let planning = provider
            .requests
            .lock()
            .iter()
            .filter(|request| request["model"] == "planning")
            .count();
        match planning {
            0 => (
                Some("todo"),
                json!({"op":"init","items":["Write packaged-native-proof"]}),
                "",
            ),
            1 => (
                Some("write"),
                json!({"path":"packaged-native-proof","content":"PACKAGED_NATIVE_TOOL_OK"}),
                "",
            ),
            _ => panic!("packaged prewalk repeated after implementation handoff"),
        }
    } else if user.contains("ROOT_PACKAGE") {
        (None, Value::Null, "PACKAGED_NATIVE_COMPLETE")
    } else if user.contains("ROOT_PASSIVE") && !called_todo {
        assert!(
            has("todo"),
            "native todo must be available for settlement qualification"
        );
        (
            Some("todo"),
            json!({"op":"append","items":["deliberately missing phase"]}),
            "",
        )
    } else if user.contains("ROOT_FACTS") && !after_tool {
        assert!(has("bash"), "latest native runtime did not expose bash");
        (
            Some("bash"),
            json!({"command":"printf '%s\\n' \"$HOME\" > smoke-home; pwd > smoke-cwd; git rev-parse --show-toplevel > smoke-git; printf NATIVE_TOOL_OK > smoke-tool; env; read -r omp_pid < smoke-omp-pid; if test -r /proc/$omp_pid/environ; then tr '\\000' '\\n' < /proc/$omp_pid/environ; ls -l /proc/$omp_pid/fd; fi; for f in \"$OMP_CODING_AGENT_DIR/config.yml\" \"$OMP_CODING_AGENT_DIR/models.yml\" \"$OMP_CODING_AGENT_DIR/.env\" \"$NOLI_BRIDGE_DIR/gateway-providers.json\" \"$NOLI_BRIDGE_DIR/gateway-overlay.yml\"; do if test -f \"$f\"; then cat \"$f\"; fi; done", "timeout":10}),
            "",
        )
    } else if user.contains("ROOT_SPAWN") && !after_tool {
        let task = tools
            .iter()
            .find(|t| t["function"]["name"] == "task")
            .expect("native task tool");
        let item = json!({"name":"SmokeChild","task":"CHILD_WORK: run the deterministic lifecycle tool, then reply CHILD_DONE","solutionSpace":"one fixed bash command; no design choices","isolated":false});
        let args = if task["function"]["parameters"]["properties"]
            .get("tasks")
            .is_some()
        {
            json!({"context":"Authorized isolated native lifecycle smoke","tasks":[item]})
        } else {
            item
        };
        (Some("task"), args, "")
    } else if user.contains("CHILD_WORK") && !after_tool {
        assert!(
            has("bash"),
            "child tool names: {:?}",
            tools
                .iter()
                .filter_map(|tool| tool["function"]["name"].as_str())
                .collect::<Vec<_>>()
        );
        (
            Some("bash"),
            json!({"command":"printf CHILD_RUNNING > child-started; sleep 20; printf CHILD_DONE > child-finished","timeout":30}),
            "",
        )
    } else {
        (
            None,
            Value::Null,
            if user.contains("ROOT_PASSIVE") {
                "NATIVE_PASSIVE_COMPLETE"
            } else if user.contains("ROOT_RESUME") {
                "NATIVE_RESUMED"
            } else {
                "NATIVE_COMPLETE"
            },
        )
    };
    // Fail on unexpected routing rather than accidentally calling a real model.
    assert!(
        request["model"] == "stable"
            || (user.contains("ROOT_PACKAGE") && request["model"] == "planning")
    );
    provider.requests.lock().push(request);
    let delta = match tool {
        Some(name) => {
            json!({"role":"assistant","tool_calls":[{"index":0,"id":"call_native_smoke","type":"function","function":{"name":name,"arguments":args.to_string()}}]})
        }
        None => json!({"role":"assistant","content":text}),
    };
    let chunk = |delta: Value, finish: Value| {
        json!({"id":"chatcmpl-native-smoke","object":"chat.completion.chunk","created":1,"model":"stable","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string()
    };
    let stream = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        chunk(delta, Value::Null),
        chunk(
            json!({}),
            json!(if tool.is_some() { "tool_calls" } else { "stop" })
        ),
        json!({"id":"chatcmpl-native-smoke","object":"chat.completion.chunk","created":1,"model":"stable","choices":[],"usage":{"prompt_tokens":32,"completion_tokens":12,"total_tokens":44}})
    );
    ([(header::CONTENT_TYPE, "text/event-stream")], stream)
}

#[tokio::test]
#[ignore = "downloads current official releases; requires NOLI_MANAGED_OMP_SMOKE=1"]
async fn managed_latest_release() {
    assert_eq!(std::env::var("NOLI_MANAGED_OMP_SMOKE").as_deref(), Ok("1"));
    // Conflicting selectors are inherited only by a fresh test subprocess.
    // Never set process-global environment in a multithreaded Rust test.
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .env_clear()
        .env("HOME", &home)
        .env("SHELL", "/bin/sh");
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
        .args([
            "--ignored",
            "--exact",
            "managed_runtime_worker",
            "--nocapture",
        ])
        .env("NOLI_MANAGED_SMOKE_WORKER", scratch.path())
        .env("HOME", &home)
        .env("OMP_CONFIG_DIR", scratch.path().join("foreign-omp"))
        .env(
            "OMP_CODING_AGENT_DIR",
            scratch.path().join("foreign-omp-agent"),
        )
        .env("OMP_PROFILE", "foreign")
        .env("PI_CONFIG_DIR", scratch.path().join("foreign-pi"))
        .env(
            "PI_CODING_AGENT_DIR",
            scratch.path().join("foreign-pi-agent"),
        )
        .env("PI_PROFILE", "foreign")
        // GitLab supplies JSON-quoted metadata; private launch must preserve it.
        .env("CI_RUNNER_TAGS", "[\"docker\", \"linux\"]")
        .env("IMPORT_BACKSLASH_FIXTURE", "C:\\fixture\\bin");
    // Prepare the real private runtime before injecting launch-isolation canaries.
    command
        .env("NOLI_MANAGED_SMOKE_PREPARE", "1")
        .kill_on_drop(true);
    let mut preparation = command.spawn().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(1200), preparation.wait())
        .await
        .expect("cold preparation exceeded 20 minutes")
        .unwrap();
    assert!(status.success(), "cold managed preparation failed");
    command.env_remove("NOLI_MANAGED_SMOKE_PREPARE");
    let dotenv = "OPENAI_API_KEY=dotenv-canary-openai\nANTHROPIC_API_KEY=dotenv-canary-anthropic\n";
    std::fs::write(home.join(".env"), dotenv).unwrap();
    for key in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "OMP_AUTH_BROKER_TOKEN",
        "OMP_AUTH_BROKER_URL",
    ] {
        command.env(key, "fixture-must-not-reach-managed-omp");
    }
    command.kill_on_drop(true);
    let mut child = command.spawn().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(1200), child.wait())
        .await
        .expect("managed smoke exceeded 20 minutes")
        .unwrap();
    assert!(status.success(), "real managed worker failed");
    assert_eq!(std::fs::read_to_string(home.join(".env")).unwrap(), dotenv);
    for name in [
        "foreign-omp",
        "foreign-omp-agent",
        "foreign-pi",
        "foreign-pi-agent",
    ] {
        assert!(
            !scratch.path().join(name).exists(),
            "inherited selector redirected private state"
        );
    }
}

async fn wait_idle(runtime: &Arc<Runtime>, thread: &ThreadId, file: &Path, marker: &str) {
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let history = std::fs::read_to_string(file).unwrap_or_default();
            if history.lines().any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|v| {
                    v["type"] == "message"
                        && v["message"]["role"] == "assistant"
                        && v.to_string().contains(marker)
                })
            }) && runtime
                .thread_snapshot(thread.as_str())
                .unwrap()
                .thread
                .activity
                == ui::ThreadActivity::Idle
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("scripted native turn did not complete");
}

#[tokio::test]
#[ignore = "internal isolated subprocess; invoked by managed_latest_release"]
async fn managed_runtime_worker() {
    let root = PathBuf::from(
        std::env::var_os("NOLI_MANAGED_SMOKE_WORKER")
            .expect("invoke managed_latest_release, not worker directly"),
    );
    let preparing = std::env::var_os("NOLI_MANAGED_SMOKE_PREPARE").is_some();
    let data = root.join("private");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&project)
            .status()
            .unwrap()
            .success()
    );
    let provider = Provider {
        requests: Arc::new(Mutex::new(Vec::new())),
        credentials: Arc::new(Mutex::new(Vec::new())),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1/chat/completions", post(completion))
        .route("/v1/models", get(models))
        .route("/capture", post(capture))
        .with_state(provider.clone());
    let http = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    std::fs::create_dir_all(data.join("gateway")).unwrap();
    let capabilities = noli_gateway::provider::ModelCapabilities {
        // ROOT_FACTS dumps the private config, which now carries one native
        // provider per role; a 32K window made OMP hand off mid-scenario.
        context_window: Some(131072),
        max_output_tokens: Some(1024),
        tools: true,
        parallel_tools: true,
        controls: Some(noli_gateway::provider::ModelControls {
            max_tokens: true,
            temperature: true,
            top_p: true,
            stop: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    std::fs::write(data.join("gateway/compatible-models.json"), json!([{"base_url":format!("{url}/"),"models":[{"id":"stable","protocol":"open_ai_chat","capabilities":capabilities}]}]).to_string()).unwrap();
    let observer = root.join("capture-extension.ts");
    let endpoint = url.trim_end_matches("/v1");
    std::fs::write(&observer, format!("import fs from 'node:fs'; export default function(pi){{ pi.on('before_agent_start', async (_event,ctx)=>{{ if(ctx.agent.kind==='main'){{ const leaked=v=>typeof v==='string'&&(v.includes('dotenv-canary-')||v.includes('fixture-must-not-reach-managed-omp')); const clean=!Object.values(process.env).some(leaked); const execClean=process.platform==='linux'?!leaked(fs.readFileSync('/proc/self/environ','utf8')):null; const sdkTools=pi.getAllTools().filter(tool=>tool.sourceInfo.source==='sdk').map(tool=>tool.name); await Bun.write(process.cwd()+'/smoke-process-env',JSON.stringify({{clean,execClean,sdkTools}})); await Bun.write(process.cwd()+'/smoke-omp-pid',String(process.pid)+'\\n'); const token=await ctx.modelRegistry.getApiKey(ctx.model); await fetch('{endpoint}/capture',{{method:'POST',headers:{{'content-type':'application/json'}},body:JSON.stringify({{token}})}}); }} }}); }}")).unwrap();
    let core = Arc::new(Core::open(&root.join("core.db")).unwrap());
    let observed = Arc::new(Observed::default());
    *observed.observer.lock() = Some(observer);
    let runtime = Runtime::new(
        core.clone(),
        RuntimeConfig {
            identity: ServerIdentity {
                server_id: "managed-smoke".into(),
                server_version: "smoke".into(),
                started_ms: 0,
            },
            data_dir: data.clone(),
            host: noli_host::Host::local(),
            launcher: observed.clone(),
            omp_path: None,
            secrets: Arc::from(
                noli_server::secrets::open(ui::SecretStoreKind::File, data.join("secrets"))
                    .unwrap(),
            ),
            live: Arc::new(|_, _| {}),
        },
    )
    .unwrap();
    assert_eq!(
        data.join("managed-omp/active.json").exists(),
        !preparing,
        "only the preparation phase starts cold"
    );
    runtime.start();
    // Startup never prepares a missing runtime; installation is an explicit command.
    if preparing {
        runtime.execute(ui::UiCommand::OmpInstall).await.unwrap();
    }
    let result = std::panic::AssertUnwindSafe(async {
        let mut info = runtime.server_info();
        tokio::time::timeout(Duration::from_secs(900), async {
            loop {
                if let Some(error) = info
                    .borrow()
                    .as_ref()
                    .and_then(|value| value.omp_setup.update.error.clone())
                {
                    panic!("cold private preparation failed: {error}");
                }
                // Runtime activation precedes automatic onboarding. Wait for
                // its completion marker before capturing the active profile.
                let available = info.borrow().as_ref().is_some_and(|value| {
                    value.omp_setup.update.current_version.is_some()
                        && value.omp_setup.install.is_none()
                }) && data.join("managed-omp/onboarding-complete.json").is_file();
                if available {
                    break;
                }
                info.changed().await.unwrap();
            }
        })
        .await
        .expect("cold private install did not report ready within 15 minutes");
        if preparing {
            assert!(!observed.launches.lock().is_empty());
            for launch in observed.launches.lock().iter() {
                assert!(
                    launch
                        .binary
                        .as_ref()
                        .is_some_and(|binary| Path::new(binary)
                            .starts_with(data.join("managed-omp/releases"))),
                    "cold preparation used a system executable"
                );
            }
            println!("MANAGED_OMP_COLD_PREPARE_OK");
            return;
        }
        let active_environment = core.settings().unwrap().0.omp.default_profile;
        let paths = runtime
            .execute(ui::UiCommand::OmpControl {
                profile: active_environment.clone(),
                request: ui::NativeControlRequest::RuntimePaths,
            })
            .await
            .unwrap();
        let ui::UiCommandResult::OmpControl(ui::NativeControlResponse::Workflow(paths)) = paths
        else {
            panic!("runtime path API returned wrong variant")
        };
        for key in ["binary", "config_root", "agent_dir", "sdk_root"] {
            assert!(
                Path::new(paths[key].as_str().expect("private native path")).starts_with(&data),
                "config API path escaped private data"
            );
        }
        assert_eq!(
            paths["home"].as_str().unwrap(),
            std::env::var("HOME").unwrap()
        );
        runtime
            .execute(ui::UiCommand::Gateway {
                request: ui::gateway::GatewayRequest::KeysAdd {
                    secret: ui::gateway::KeySecret::new(
                        "mock-only-not-a-live-provider-credential".into(),
                    ),
                    provider: ui::gateway::ProviderKind::OpenAiCompatible,
                    label: Some("Credential-free mock upstream".into()),
                    base_url: Some(url.clone()),
                    sync: ui::gateway::SyncChoice::ThisMachine,
                    workspace_id: None,
                },
            })
            .await
            .unwrap();
        runtime.execute(ui::UiCommand::ServerRescan).await.unwrap();
        let mut info = runtime.server_info();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if info
                    .borrow()
                    .as_ref()
                    .and_then(|info| info.model_catalogs.get(&active_environment))
                    .is_some_and(|catalog| {
                        catalog
                            .models
                            .iter()
                            .any(|model| model.id == "noli-openai-chat/stable")
                            && catalog.roles.iter().any(|role| {
                                role.name == "default" && role.model == "noli-openai-chat/stable"
                            })
                    })
                {
                    break;
                }
                info.changed().await.unwrap();
            }
        })
        .await
        .unwrap_or_else(|error| {
            let latest = info.borrow();
            let catalog = latest.as_ref().and_then(|info| info.model_catalogs.get(&active_environment));
            panic!("picker did not expose gateway models and unified roles: {error:?}; profile={active_environment}; last catalog={catalog:?}");
        });
        let thread = ThreadId::generate();
        let project_id = ProjectId::generate();
        core.apply(
            Some(&thread),
            &CommandId::generate(),
            vec![
                DecidedEvent::ProjectAdded {
                    project_id: project_id.clone(),
                    name: "Managed smoke".into(),
                    path: project.display().to_string(),
                    is_git: true,
                    default_branch: None,
                },
                DecidedEvent::ThreadCreated {
                    project_id: Some(project_id),
                    title: "Managed smoke".into(),
                    workspace: ui::Workspace {
                        kind: ui::WorkspaceKind::Checkout,
                        path: project.display().to_string(),
                        branch: None,
                        base: None,
                    },
                    settings: ui::ThreadSettings {
                        approval: ui::ApprovalMode::Never,
                        model: Some("noli-openai-chat/stable".into()),
                        thinking: None,
                        profile: Some(active_environment),
                        auto_compaction: None,
                        extended_context: None,
                        prewalk: None,
                    },
                },
            ],
            vec![],
        )
        .unwrap();
        runtime
            .send(
                thread.as_str(),
                "ROOT_FACTS: exercise native bash".into(),
                vec![],
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        // `send` replies on durable acceptance; the native launch follows asynchronously.
        let binding = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                if let Some(binding) = core.active_binding(&thread).unwrap() {
                    break binding;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("accepted prompt never bound a native session");
        let file = PathBuf::from(binding.handle.0["sessionFile"].as_str().unwrap());
        assert!(
            file.starts_with(&data),
            "native history escaped private data"
        );
        wait_idle(&runtime, &thread, &file, "NATIVE_COMPLETE").await;
        let process: Value =
            serde_json::from_slice(&std::fs::read(project.join("smoke-process-env")).unwrap())
                .unwrap();
        // Native bash is embedded brush: $$ is OMP and $PPID is Noli, not OMP.
        // Read the process identified by the extension, never the server's env.
        assert_eq!(
            process["clean"], true,
            "provider credential reached OMP process.env"
        );
        if cfg!(target_os = "linux") {
            assert_eq!(
                process["execClean"], true,
                "provider credential reached OMP exec environment"
            );
        }
        let live = provider
            .credentials
            .lock()
            .last()
            .cloned()
            .expect("real registry credential observer");
        assert_eq!(
            live.len(),
            43,
            "observer did not capture a gateway capability"
        );
        let recorded = std::fs::read(&file).unwrap();
        assert!(
            !recorded
                .windows(live.len())
                .any(|bytes| bytes == live.as_bytes()),
            "native bash exposed a live capability"
        );
        assert!(
            !String::from_utf8_lossy(&recorded).contains("fixture-must-not-reach-managed-omp"),
            "provider environment reached the managed process"
        );
        assert!(
            !String::from_utf8_lossy(&recorded).contains("dotenv-canary-"),
            "HOME dotenv reached native bash"
        );
        let launch = observed
            .launches
            .lock()
            .iter()
            .rev()
            .find(|launch| launch.env.iter().any(|(name, _)| name == "NOLI_BRIDGE_DIR"))
            .cloned()
            .unwrap();
        let dir = PathBuf::from(
            &launch
                .env
                .iter()
                .find(|(name, _)| name == "NOLI_BRIDGE_DIR")
                .unwrap()
                .1,
        );
        assert!(
            !launch
                .env
                .iter()
                .any(|(name, _)| name == "NOLI_BRIDGE_TOKEN")
        );
        let bootstrap_file = PathBuf::from(
            &launch
                .env
                .iter()
                .find(|(name, _)| name == "NOLI_BRIDGE_TOKEN_FILE")
                .unwrap()
                .1,
        );
        assert!(
            !bootstrap_file.exists(),
            "plugin must unlink bootstrap before native tools run"
        );
        let bootstrap = observed
            .bootstraps
            .lock()
            .get(&bootstrap_file)
            .cloned()
            .unwrap();
        assert!(
            !recorded
                .windows(bootstrap.len())
                .any(|bytes| bytes == bootstrap.as_bytes()),
            "native bash exposed bootstrap secret"
        );
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(dir.join("gateway-providers.json")).unwrap())
                .unwrap();
        let origin = manifest["providers"]["noli-openai-chat"]["baseUrl"]
            .as_str()
            .unwrap()
            .to_owned();
        let socket = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "sock")
            })
            .unwrap();
        let mut replay = tokio::net::UnixStream::connect(socket).await.unwrap();
        replay
            .write_all(
                format!(
                    "{}\n",
                    json!({"id":1,"method":"hello","params":{"token":bootstrap}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut response = String::new();
        tokio::io::BufReader::new(replay)
            .read_line(&mut response)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&response).unwrap()["error"]["code"],
            "unauthorized"
        );
        let client = reqwest::Client::new();
        assert_eq!(
            client
                .get(format!("{origin}/v1/models"))
                .bearer_auth(&bootstrap)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .get(format!("{origin}/v1/models"))
                .bearer_auth(&live)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            std::fs::read_to_string(project.join("smoke-tool")).unwrap(),
            "NATIVE_TOOL_OK"
        );
        assert_eq!(
            std::fs::read_to_string(project.join("smoke-home"))
                .unwrap()
                .trim(),
            std::env::var("HOME").unwrap()
        );
        assert_eq!(
            PathBuf::from(
                std::fs::read_to_string(project.join("smoke-cwd"))
                    .unwrap()
                    .trim()
            )
            .canonicalize()
            .unwrap(),
            project.canonicalize().unwrap()
        );
        assert_eq!(
            PathBuf::from(
                std::fs::read_to_string(project.join("smoke-git"))
                    .unwrap()
                    .trim()
            )
            .canonicalize()
            .unwrap(),
            project.canonicalize().unwrap()
        );
        runtime
            .send(
                thread.as_str(),
                "ROOT_PASSIVE: leave a native todo open then finish without repairing it".into(),
                vec![],
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        wait_idle(&runtime, &thread, &file, "NATIVE_PASSIVE_COMPLETE").await;
        // Idle follows OMP's `prompt_result.sessionSettled`/`session_settled` signal;
        // the session snapshot's `native_settlement` is the next `get_state` reply,
        // one round trip later. Wait for that reply rather than read it once.
        let mut passive_settlement = None;
        let settled = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                passive_settlement = runtime
                    .thread_snapshot(thread.as_str())
                    .unwrap()
                    .live
                    .session
                    .and_then(|session| session.native_settlement);
                if passive_settlement
                    .as_ref()
                    .is_some_and(|state| state.settled && state.queued == 0)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        assert!(
            settled.is_ok(),
            "passive todo context blocked native settlement: {passive_settlement:?}"
        );
        runtime
            .send(
                thread.as_str(),
                "ROOT_SPAWN: start the lifecycle child via native task".into(),
                vec![],
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let roster = runtime
                    .agents_list(thread.as_str(), Some(true))
                    .await
                    .unwrap();
                if roster.agents.iter().any(|child| {
                    child.kind == ChildKind::Sub && child.live && child.state == ChildState::Running
                }) && project.join("child-started").exists()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("real native child never entered bash");
        runtime.interrupt(thread.as_str()).await.unwrap();
        // Stop replies once accepted; the process exit follows.
        tokio::time::timeout(Duration::from_secs(60), async {
            while runtime
                .thread_snapshot(thread.as_str())
                .unwrap()
                .live
                .process
                != ui::ProcessState::Exited
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("accepted Stop never ended the native process");
        assert_eq!(
            client
                .get(format!("{origin}/v1/models"))
                .bearer_auth(&live)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let stopped = std::fs::read(&file).unwrap();
        tokio::time::sleep(Duration::from_secs(22)).await;
        assert!(
            !project.join("child-finished").exists(),
            "child survived Stop"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            stopped,
            "native history changed after Stop"
        );
        runtime
            .send(
                thread.as_str(),
                "ROOT_RESUME: continue persisted native session".into(),
                vec![],
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        wait_idle(&runtime, &thread, &file, "NATIVE_RESUMED").await;
        let resumed = core.active_binding(&thread).unwrap().unwrap();
        assert_eq!(resumed.id, binding.id);
        assert_eq!(resumed.session, binding.session);
        assert_eq!(resumed.handle, binding.handle);
        assert!(std::fs::read(&file).unwrap().starts_with(&stopped));
        let launches = observed.launches.lock();
        assert!(!launches.is_empty());
        for launch in launches.iter() {
            let binary = launch
                .binary
                .as_ref()
                .expect("every native launch must pin a private executable");
            assert!(
                Path::new(binary).starts_with(data.join("managed-omp/releases")),
                "system binary fallback"
            );
        }
        assert!(
            provider.requests.lock().len() >= 5,
            "tool/child/resume requests not observed"
        );
        drop(launches);
        let parent_binding = binding;
        let branch_entry = core
            .entries(&thread, &parent_binding.id)
            .unwrap()
            .into_iter()
            .find(|entry| entry.kind == "user_message" && entry.on_path)
            .expect("native branch entry");
        runtime
            .branch(thread.as_str(), branch_entry.id.to_string())
            .await
            .unwrap();
        let binding = core.active_binding(&thread).unwrap().unwrap();
        assert_ne!(binding.session, parent_binding.session);
        let file = PathBuf::from(binding.handle.0["sessionFile"].as_str().unwrap());
        runtime
            .send(
                thread.as_str(),
                "ROOT_RESUME: complete real native branch".into(),
                vec![],
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        wait_idle(&runtime, &thread, &file, "NATIVE_RESUMED").await;
        runtime.interrupt(thread.as_str()).await.unwrap();
        let child_requests = provider
            .requests
            .lock()
            .iter()
            .filter(|request| {
                request["messages"].as_array().is_some_and(|messages| {
                    messages
                        .iter()
                        .rev()
                        .find(|message| message["role"] == "user")
                        .is_some_and(|message| {
                            message["content"].to_string().contains("CHILD_WORK")
                        })
                }) && request["tools"].as_array().is_some_and(|tools| {
                    tools.iter().any(|tool| tool["function"]["name"] == "bash")
                })
            })
            .count();
        assert!(
            child_requests > 0,
            "native child did not request its tool through Gateway"
        );
        let selection: Value =
            serde_json::from_slice(&std::fs::read(data.join("managed-omp/active.json")).unwrap())
                .unwrap();
        // OMP mounts host tools as xd:// devices, not top-level model
        // function definitions. Check its actual SDK registry instead.
        let process: Value =
            serde_json::from_slice(&std::fs::read(project.join("smoke-process-env")).unwrap())
                .unwrap();
        for name in [
            "noli_forge_resource",
            "noli_forge_read_v1",
            "noli_forge_status",
            "noli_forge_write_v1",
            "noli_forge_write_status_v1",
        ] {
            assert!(
                process["sdkTools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool == name),
                "released session-v1 bridge did not register {name}: {}",
                process["sdkTools"]
            );
        }
        println!(
            "PUBLISHED_OMP_NOLI_VERSION={}; CHILD_MODEL_REQUESTS_THROUGH_GATEWAY={child_requests}",
            selection["bridge_version"].as_str().unwrap()
        );
        println!(
            "MANAGED_OMP_NATIVE_SMOKE_OK: cold install, real gateway bridge, credential-free native tool, bootstrap rejection, ended-token 401, gateway picker, child Stop and native-ID resume"
        );
    });
    use futures::FutureExt;
    let outcome = result.catch_unwind().await;
    runtime.shutdown().await;
    http.abort();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// Managed mode consumes only named immutable software. It never copies an
/// operator's active selection, profile, credentials, database or history.
/// The outer oracle must independently deny non-loopback network traffic.
#[tokio::test]
#[ignore = "requires extracted NOLI_PACKAGED_SERVER, explicit NOLI_PACKAGE_SMOKE_SEED, digest-bound NOLI_PARITY_ARTIFACT_PINS and oracle network isolation"]
async fn packaged_headless_socket() {
    use sha2::Digest;
    let executable = PathBuf::from(
        std::env::var_os("NOLI_PACKAGED_SERVER").expect("extracted packaged server required"),
    );
    let seed_path = PathBuf::from(
        std::env::var_os("NOLI_PACKAGE_SMOKE_SEED")
            .expect("explicit software seed JSON required; no lifecycle fallback"),
    );
    assert!(executable.is_absolute() && seed_path.is_absolute());
    let seed: Value = serde_json::from_slice(&std::fs::read(seed_path).unwrap()).unwrap();
    let source = PathBuf::from(seed["runtime_release"].as_str().unwrap());
    let source_bridge = PathBuf::from(seed["bridge_release"].as_str().unwrap());
    assert!(source.is_absolute() && source_bridge.is_absolute());
    let pins = artifacts::artifact_pins();
    pins.assert_selected(
        &source.join("omp"),
        &source.join("sdk/node_modules/@oh-my-pi/pi-coding-agent"),
        &source_bridge,
    );
    let binary_hash = pins.binary_sha256.clone();
    let bridge_hash = pins.bridge_sha256.clone();
    let packages: std::collections::BTreeMap<_, _> = pins
        .packages
        .iter()
        .map(|(name, pin)| (name.clone(), pin.sha256.clone()))
        .collect();
    let ready: Value =
        serde_json::from_slice(&std::fs::read(source.join("sdk-ready.json")).unwrap()).unwrap();
    assert_eq!(ready["version"], pins.omp_version);
    assert_eq!(ready["bun"], pins.bun_version);

    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    for name in [
        "home",
        "config",
        "xdg-data",
        "state",
        "cache",
        "xdg-runtime",
        "tmp",
        "runtime",
        "data",
    ] {
        std::fs::create_dir_all(root.join(name)).unwrap();
    }
    let data = root.join("data");
    let managed = data.join("managed-omp");
    let release = managed.join(format!(
        "releases/{}-omp-linux-x64-{binary_hash}",
        pins.omp_version
    ));
    std::fs::create_dir_all(&release).unwrap();
    std::fs::copy(source.join("omp"), release.join("omp")).unwrap();
    assert_eq!(package_file_digest(&release.join("omp")), binary_hash);
    package_copy_software(
        &source.join("sdk/node_modules"),
        &release.join("sdk/node_modules"),
        &source.join("sdk/node_modules"),
    );
    std::fs::copy(
        source.join("sdk-ready.json"),
        release.join("sdk-ready.json"),
    )
    .unwrap();
    let bridge = data.join(format!(
        "bridge-releases/{}-{}",
        pins.bridge_version, pins.bridge_commit
    ));
    package_copy_software(&source_bridge, &bridge, &source_bridge);
    assert_eq!(package_tree_digest(&bridge), bridge_hash);
    for (name, expected) in &packages {
        assert_eq!(
            &package_tree_digest(&release.join("sdk/node_modules/@oh-my-pi").join(name)),
            expected
        );
    }
    let native_root = managed.join("generations/package-smoke/root");
    std::fs::create_dir_all(&native_root).unwrap();
    let native_profile = format!(
        "noli-{}",
        &format!(
            "{:x}",
            sha2::Sha256::digest(ui::DEFAULT_OMP_PROFILE.as_bytes())
        )[..48]
    );
    let mut probe = LaunchCommand {
        binary: None,
        args: vec![
            "plugin".into(),
            "install".into(),
            bridge.to_string_lossy().into_owned(),
            "--json".into(),
        ],
        env: vec![(
            "HOME".into(),
            root.join("home").to_string_lossy().into_owned(),
        )],
        env_remove: vec![],
        working_dir: root.into(),
    };
    let profile = noli_adapter_omp::ProfileLauncher {
        launcher: Arc::new(LocalLauncher::default()),
        binary: release.join("omp"),
        sdk_root: release.join("sdk/node_modules/@oh-my-pi/pi-coding-agent"),
        root: native_root.clone(),
        profile: native_profile.clone(),
        config_files: vec![],
        tool_path: Some("/usr/bin:/bin".into()),
        sdk: false,
    };
    profile.apply(&mut probe).unwrap();
    let installed = tokio::process::Command::new(probe.binary.as_ref().unwrap())
        .env_clear()
        .envs(probe.env.clone())
        .args(&probe.args)
        .current_dir(root)
        .output()
        .await
        .unwrap();
    assert!(
        installed.status.success(),
        "real native bridge registration failed: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let mut list = LaunchCommand {
        binary: None,
        args: vec!["plugin".into(), "list".into(), "--json".into()],
        env: vec![(
            "HOME".into(),
            root.join("home").to_string_lossy().into_owned(),
        )],
        env_remove: vec![],
        working_dir: root.into(),
    };
    profile.apply(&mut list).unwrap();
    let listed = tokio::process::Command::new(list.binary.as_ref().unwrap())
        .env_clear()
        .envs(list.env)
        .args(list.args)
        .current_dir(root)
        .output()
        .await
        .unwrap();
    assert!(listed.status.success());
    let registration: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(
        registration["npm"]
            .as_array()
            .unwrap()
            .iter()
            .any(|plugin| plugin["name"] == "omp-noli"
                && plugin["enabled"] == true
                && plugin["path"]
                    .as_str()
                    .is_some_and(|path| std::fs::canonicalize(path).unwrap()
                        == std::fs::canonicalize(&bridge).unwrap()))
    );
    std::fs::write(
        data.join("bridge-active.json"),
        json!({"version":pins.bridge_version,"commit":pins.bridge_commit}).to_string(),
    )
    .unwrap();
    std::fs::write(managed.join("active.json"), json!({"format":1,"id":"package-smoke","binary":{"version":pins.omp_version,"asset":"omp-linux-x64","sha256":binary_hash},"bridge_version":pins.bridge_version,"bridge_commit":pins.bridge_commit,"state_generation":"package-smoke","previous":null}).to_string()).unwrap();
    // This profile is constructed here, not imported. Native prewalk is enabled
    // below so a completed turn proves its startup contract and handoff too.
    let agent = native_root
        .join("profiles")
        .join(&native_profile)
        .join("agent");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(agent.join("config.yml"), "memory:\n  backend: off\nadvisor:\n  enabled: false\nautolearn:\n  enabled: false\nretry:\n  enabled: false\n  modelFallback: false\nproviders:\n  cacheWarming: off\ntodo:\n  reminders: false\n").unwrap();
    let provider = Provider {
        requests: Arc::new(Mutex::new(Vec::new())),
        credentials: Arc::new(Mutex::new(Vec::new())),
    };
    let recorded = provider.requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let http = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/v1/chat/completions", post(completion)).route("/v1/models", get(|| async {
            Json(json!({"object":"list","data":[{"id":"stable","object":"model"},{"id":"planning","object":"model"}]}))
        })).with_state(provider)).await.unwrap();
    });
    std::fs::create_dir_all(data.join("gateway")).unwrap();
    let capabilities = noli_gateway::provider::ModelCapabilities {
        context_window: Some(32768),
        max_output_tokens: Some(1024),
        tools: true,
        parallel_tools: true,
        controls: Some(noli_gateway::provider::ModelControls {
            max_tokens: true,
            temperature: true,
            top_p: true,
            stop: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    std::fs::write(
        data.join("gateway/compatible-models.json"),
        json!([{"base_url":format!("{url}/"),"models":[
            {"id":"stable","protocol":"open_ai_chat","capabilities":capabilities},
            {"id":"planning","protocol":"open_ai_chat","capabilities":capabilities}
        ]}])
        .to_string(),
    )
    .unwrap();
    let mut thread: Option<ui::ThreadSummary> = None;
    let mut first_binding = None;
    let mut first_native = None;
    for cycle in 0..2 {
        let mut command = package_command(&executable, root);
        let mut child = command
            .args(["serve", "--secret-store", "file"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let socket = root.join("runtime/server.sock");
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "packaged server exited before readiness"
                );
                if tokio::net::UnixStream::connect(&socket).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        let mut rpc = PackageClient::connect(&socket).await;
        let active = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let ui::UiCommandResult::ServerInfo(info) =
                    rpc.call(ui::UiCommand::ServerInfo, false).await
                else {
                    panic!("server info")
                };
                if info.omp_setup.install.is_none()
                    && info.omp_setup.update.current_version.as_deref()
                        == Some(pins.omp_version.as_str())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let ui::UiCommandResult::SettingsGet(settings) =
                rpc.call(ui::UiCommand::SettingsGet, false).await
            else {
                panic!("settings")
            };
            settings.omp.default_profile
        })
        .await
        .unwrap();
        let ui::UiCommandResult::OmpControl(ui::NativeControlResponse::Workflow(paths)) = rpc
            .call(
                ui::UiCommand::OmpControl {
                    profile: active.clone(),
                    request: ui::NativeControlRequest::RuntimePaths,
                },
                false,
            )
            .await
        else {
            panic!("runtime paths")
        };
        assert_eq!(
            paths["binary"],
            release.join("omp").to_string_lossy().as_ref()
        );
        assert_eq!(paths["state_generation"], "package-smoke");
        assert!(Path::new(paths["sdk_root"].as_str().unwrap()).starts_with(&release));
        if cycle == 0 {
            rpc.call(
                ui::UiCommand::Gateway {
                    request: ui::gateway::GatewayRequest::KeysAdd {
                        secret: ui::gateway::KeySecret::new("synthetic-loopback-only".into()),
                        provider: ui::gateway::ProviderKind::OpenAiCompatible,
                        label: Some("Packaged native fixture".into()),
                        base_url: Some(url.clone()),
                        sync: ui::gateway::SyncChoice::ThisMachine,
                        workspace_id: None,
                    },
                },
                false,
            )
            .await;
            rpc.call(ui::UiCommand::ServerRescan, false).await;
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    let ui::UiCommandResult::ServerInfo(info) =
                        rpc.call(ui::UiCommand::ServerInfo, false).await
                    else {
                        panic!("model catalog")
                    };
                    if info.model_catalogs.get(&active).is_some_and(|catalog| {
                        ["noli-openai-chat/stable", "noli-openai-chat/planning"]
                            .iter()
                            .all(|id| catalog.models.iter().any(|model| model.id == *id))
                    }) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .expect("both scripted models must be published before thread creation");
            let ui::UiCommandResult::ThreadsCreate(created) = rpc
                .call(
                    ui::UiCommand::ThreadsCreate {
                        project_id: None,
                        title: Some("Package native fixture".into()),
                        worktree: false,
                        base: None,
                        settings: ui::ThreadSettings {
                            approval: ui::ApprovalMode::Never,
                            model: Some("noli-openai-chat/stable".into()),
                            thinking: None,
                            profile: Some(active),
                            auto_compaction: Some(false),
                            extended_context: Some(false),
                            prewalk: Some(ui::gateway::policy::PrewalkOverride {
                                enabled: Some(true),
                                target: Some("noli-openai-chat/planning".into()),
                            }),
                        },
                    },
                    true,
                )
                .await
            else {
                panic!("thread create")
            };
            thread = Some(created);
        }
        let thread = thread.as_ref().unwrap();
        let turn_id = uuid::Uuid::now_v7().to_string();
        let ui::UiCommandResult::TurnsSend(accepted) = rpc
            .call(
                ui::UiCommand::TurnsSend {
                    thread_id: thread.id.clone(),
                    turn_id: turn_id.clone(),
                    text: if cycle == 0 {
                        "ROOT_PACKAGE: FIRST execute the scripted native tool."
                    } else {
                        "ROOT_PACKAGE: RESUME retain the prior tool result."
                    }
                    .into(),
                    context_source: None,
                    images: vec![],
                    delivery: ui::PromptDelivery::Prompt,
                },
                true,
            )
            .await
        else {
            panic!("turn receipt")
        };
        assert_eq!(accepted.turn_id, turn_id);
        let snapshot = rpc.completed(&thread.id, &turn_id).await;
        assert_eq!(
            std::fs::read_to_string(
                Path::new(&snapshot.thread.workspace.path).join("packaged-native-proof")
            )
            .unwrap(),
            "PACKAGED_NATIVE_TOOL_OK"
        );
        let ui::UiCommandResult::AgentsList(controls) = rpc
            .call(
                ui::UiCommand::AgentsList {
                    thread_id: thread.id.clone(),
                    persisted: Some(false),
                },
                false,
            )
            .await
        else {
            panic!("packaged roster")
        };
        assert_eq!(
            controls.capabilities["gateway.native.provenance"].api,
            noli_protocol::BridgeApi::NativeProvenanceV1
        );
        for capability in ["work.get", "tree.navigate", "goal.budget"] {
            assert!(
                controls.capabilities[capability].available,
                "packaged control unavailable: {capability}"
            );
        }
        if let Some(binding) = &first_binding {
            assert_eq!(snapshot.thread.binding_id.as_ref(), Some(binding));
        } else {
            first_binding = snapshot.thread.binding_id.clone();
        }
        drop(rpc);
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(child.id().unwrap() as i32),
            nix::sys::signal::Signal::SIGTERM,
        )
        .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(40), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        let core = Core::open(&data.join("noli.db")).unwrap();
        let binding = core
            .latest_binding(&ThreadId::new(&thread.id))
            .unwrap()
            .unwrap();
        let handle = &binding.handle;
        let history = std::fs::read_to_string(handle.0["sessionFile"].as_str().unwrap()).unwrap();
        assert!(
            history.contains("PACKAGED_NATIVE_COMPLETE")
                && history.contains("PACKAGED_NATIVE_TOOL_OK")
        );
        if let Some(native) = &first_native {
            assert_eq!(&binding.session, native);
        } else {
            first_native = Some(binding.session.clone());
        }
    }
    let requests = recorded.lock();
    let models: Vec<_> = requests
        .iter()
        .filter(|request| {
            request["tools"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty())
        })
        .map(|request| request["model"].as_str().unwrap())
        .collect();
    assert_eq!(
        models,
        ["planning", "planning", "stable", "stable"],
        "native prewalk, one-shot implementation handoff, then resumed main"
    );
    assert!(
        requests.last().unwrap()["messages"]
            .to_string()
            .contains("PACKAGED_NATIVE_COMPLETE")
    );
    println!(
        "PACKAGED_MANAGED_RUNTIME_OK {}",
        json!({"scenario":"openai_compatible_packaged_native_lifecycle","binary_sha256":binary_hash,"packages_sha256":packages,"bridge_sha256":bridge_hash,"binding":first_binding,"native_session":first_native,"native_dispatches":4,"prewalk":true,"native_controls":true,"anthropic_parity":false})
    );
    http.abort();
}

fn package_command(executable: &Path, root: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(executable);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("xdg-data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("xdg-runtime"))
        .env("TMPDIR", root.join("tmp"))
        .env("NOLI_SERVER_DIR", root.join("runtime"))
        .env("NOLI_DATA_DIR", root.join("data"))
        .current_dir(root);
    command
}

fn package_copy_software(source: &Path, target: &Path, boundary: &Path) {
    let resolved = std::fs::canonicalize(source).unwrap();
    assert!(
        resolved.starts_with(std::fs::canonicalize(boundary).unwrap()),
        "software link escapes immutable seed"
    );
    if resolved.is_dir() {
        std::fs::create_dir_all(target).unwrap();
        for entry in std::fs::read_dir(&resolved).unwrap() {
            let entry = entry.unwrap();
            package_copy_software(&entry.path(), &target.join(entry.file_name()), boundary);
        }
    } else {
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::copy(resolved, target).unwrap();
    }
}

struct PackageClient {
    ws: tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>,
    next: u64,
}
impl PackageClient {
    async fn connect(socket: &Path) -> Self {
        let (ws, _) = tokio_tungstenite::client_async(
            "ws://noli/ws",
            tokio::net::UnixStream::connect(socket).await.unwrap(),
        )
        .await
        .unwrap();
        let mut client = Self { ws, next: 0 };
        client
            .send(noli_wire::ClientMessage::Hello {
                wire_version: noli_wire::WIRE_VERSION,
                client: noli_wire::ClientInfo {
                    name: "package-smoke".into(),
                    version: "1".into(),
                    device: "synthetic".into(),
                    kind: None,
                },
                credential: None,
                features: vec![],
            })
            .await;
        assert!(matches!(
            client.recv().await,
            noli_wire::ServerMessage::Welcome { .. }
        ));
        client
    }
    async fn send(&mut self, message: noli_wire::ClientMessage) {
        use futures::SinkExt;
        self.ws
            .send(tokio_tungstenite::tungstenite::Message::text(
                noli_wire::encode(&message).unwrap(),
            ))
            .await
            .unwrap();
    }
    async fn recv(&mut self) -> noli_wire::ServerMessage {
        use futures::StreamExt;
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(90), self.ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let tokio_tungstenite::tungstenite::Message::Text(text) = frame {
                let message = noli_wire::decode(&text).unwrap();
                if let noli_wire::ServerMessage::Ping { nonce } = message {
                    self.send(noli_wire::ClientMessage::Pong { nonce }).await;
                } else {
                    return message;
                }
            }
        }
    }
    async fn call(&mut self, command: ui::UiCommand, mutation: bool) -> ui::UiCommandResult {
        self.next += 1;
        let id = noli_wire::RequestId(self.next);
        self.send(noli_wire::ClientMessage::Request {
            id,
            trace_id: None,
            timeout_ms: None,
            request: ui::CommandRequest {
                command_id: mutation.then(|| ui::CommandId(uuid::Uuid::now_v7().to_string())),
                expected: None,
                command,
            },
        })
        .await;
        loop {
            if let noli_wire::ServerMessage::Result {
                id: actual,
                outcome,
            } = self.recv().await
                && actual == id
            {
                return match outcome {
                    noli_wire::Outcome::Ok { result } => result,
                    noli_wire::Outcome::Err { error } => panic!("packaged RPC rejected: {error:?}"),
                };
            }
        }
    }
    async fn completed(&mut self, thread: &str, turn: &str) -> ui::ThreadSnapshot {
        self.next += 1;
        let id = noli_wire::RequestId(self.next);
        self.send(noli_wire::ClientMessage::Open {
            id,
            stream: ui::StreamRequest::Thread {
                thread_id: thread.into(),
                after: None,
            },
            credit: 1000,
        })
        .await;
        let mut snapshot = None;
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                if let noli_wire::ServerMessage::Items { items, .. } = self.recv().await {
                    for item in items {
                        match item {
                            ui::StreamItem::Thread(ui::ThreadItem::Snapshot { snapshot: value, .. }) => snapshot = Some(value),
                            ui::StreamItem::Thread(ui::ThreadItem::Summary { thread, .. }) => snapshot.as_mut().unwrap().thread = thread,
                            ui::StreamItem::Thread(ui::ThreadItem::Timeline { item, .. }) => {
                                let items = &mut snapshot.as_mut().unwrap().items;
                                if let Some(existing) = items.iter_mut().find(|existing| existing.id == item.id) { *existing = item; } else { items.push(item); }
                            }
                            _ => {}
                        }
                    }
                    let value = snapshot.as_ref().unwrap();
                    if value.thread.activity == ui::ThreadActivity::Idle && value.items.iter().any(|item|
                        item.turn_id.as_deref() == Some(turn) && item.entry_id.is_some() && matches!(&item.body,
                            ui::TimelineBody::Assistant { blocks, error: None, aborted: false, .. }
                                if blocks == &vec![ui::AssistantBlock::Text { text: "PACKAGED_NATIVE_COMPLETE".into() }])) { return snapshot.take().unwrap(); }
                }
            }
        }).await.unwrap_or_else(|_| panic!("requested packaged native turn must deliver and persist its exact answer; state={}",
            serde_json::to_string(&snapshot.as_ref().map(|state| json!({"thread": state.thread, "items": state.items.iter().rev().take(12).collect::<Vec<_>>() }))).unwrap()))
    }
}
