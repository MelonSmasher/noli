//! Opt-in installed OMP regression (uses real model credentials and billed requests):
//! NOLI_CHILD_MODEL=provider/model cargo test -p noli-server --test omp_children -- --ignored --nocapture
//! Optional NOLI_CHILD_ROOT_MODEL selects a different root model. Both selectors
//! must be exact provider/model names supporting NOLI_CHILD_EFFORT (default low).
//! Setup downloads the latest compatible GitHub release and runs official plugin
//! commands in a disposable home. The real session uses existing credentials,
//! explicit release extensions and disposable history; user plugins are unchanged.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use futures::FutureExt;
use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher};
use noli_core::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_protocol::{AgentError, AgentOutput, ChildKind, ChildState, SubagentInfo};
use noli_server::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api as ui;
use parking_lot::Mutex;
use std::{
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Debug)]
struct Official {
    data: PathBuf,
    home: PathBuf,
    pids: Mutex<Vec<u32>>,
}

#[async_trait::async_trait]
impl Launcher for Official {
    async fn launch(
        &self,
        mut command: LaunchCommand,
    ) -> Result<tokio::process::Child, AgentError> {
        let session = command
            .args
            .windows(2)
            .any(|args| args[0] == "--mode" && args[1] == "rpc-ui");
        if session {
            // Runtime normally relies on registered plugin discovery. Load its
            // actual installed bridge explicitly without discovering user plugins.
            let selected: serde_json::Value = serde_json::from_slice(
                &std::fs::read(self.data.join("bridge-active.json")).map_err(|error| {
                    AgentError::Agent {
                        message: error.to_string(),
                    }
                })?,
            )
            .map_err(|error| AgentError::Agent {
                message: error.to_string(),
            })?;
            let version = selected["version"]
                .as_str()
                .ok_or_else(|| AgentError::Agent {
                    message: "Release selection has no version".into(),
                })?;
            let commit = selected["commit"]
                .as_str()
                .ok_or_else(|| AgentError::Agent {
                    message: "Release selection has no commit".into(),
                })?;
            let package = self
                .data
                .join("bridge-releases")
                .join(format!("{version}-{commit}"));
            command.args.extend([
                "--no-extensions".into(),
                "-e".into(),
                package.display().to_string(),
                "--session-dir".into(),
                self.data.join("sessions").display().to_string(),
                "--no-skills".into(),
                "--no-rules".into(),
                "--no-lsp".into(),
                "--no-pty".into(),
            ]);
        } else {
            // Do not fake registration replies: run the installed official OMP,
            // but put every plugin/config/cache write below the disposable home.
            for key in [
                "HOME",
                "PI_CONFIG_DIR",
                "PI_CODING_AGENT_DIR",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_STATE_HOME",
                "XDG_CACHE_HOME",
            ] {
                command.env.retain(|(name, _)| name != key);
                command.env_remove.push(key.into());
            }
            for (key, path) in [
                ("HOME", self.home.clone()),
                ("PI_CODING_AGENT_DIR", self.home.join(".omp/agent")),
                ("XDG_CONFIG_HOME", self.home.join("config")),
                ("XDG_DATA_HOME", self.home.join("data")),
                ("XDG_STATE_HOME", self.home.join("state")),
                ("XDG_CACHE_HOME", self.home.join("cache")),
            ] {
                command.env.push((key.into(), path.display().to_string()));
            }
            command.env.push(("PI_CONFIG_DIR".into(), ".omp".into()));
        }
        let child = LocalLauncher::default().launch(command).await?;
        if session {
            self.pids.lock().push(child.id().expect("official OMP PID"));
        }
        Ok(child)
    }
}

fn native_usage(file: &Path) -> (u64, u64, f64, u64) {
    let mut total = (0, 0, 0.0, 0);
    for line in std::fs::read_to_string(file).unwrap().lines() {
        let entry: serde_json::Value = serde_json::from_str(line).unwrap();
        let usage = if entry["type"] == "model_usage" {
            &entry["usage"]
        } else if entry["type"] == "message" && entry["message"]["role"] == "assistant" {
            total.3 += 1;
            &entry["message"]["usage"]
        } else if entry["type"] == "message"
            && entry["message"]["role"] == "toolResult"
            && entry["message"]["toolName"] == "task"
        {
            // OMP's SessionStatsTracker includes task-result usage in its
            // owning session's totals, but not in assistant request counts.
            let usage = &entry["message"]["details"]["usage"];
            if !usage["input"].is_number()
                || !usage["output"].is_number()
                || !usage["cacheRead"].is_number()
                || !usage["cacheWrite"].is_number()
                || !usage["totalTokens"].is_number()
                || !usage["cost"]["total"].is_number()
            {
                continue;
            }
            usage
        } else {
            continue;
        };
        total.0 += usage["input"].as_u64().expect("native input usage");
        total.1 += usage["output"].as_u64().expect("native output usage");
        total.2 += usage["cost"]["total"].as_f64().expect("native spend");
    }
    total
}

fn telemetry(row: &SubagentInfo, model: &str, effort: &str) -> (u64, u64, f64, u64) {
    assert_eq!(
        row.model.as_deref(),
        Some(model),
        "agent's own model is missing or wrong"
    );
    assert_eq!(
        row.effort.as_deref(),
        Some(effort),
        "agent's own effort is missing or wrong"
    );
    let input = row.input_tokens.expect("observed input tokens");
    let output = row.output_tokens.expect("observed output tokens");
    let cost = row
        .session_cost
        .expect("observed session spend, not a fabricated zero");
    let requests = row.requests.expect("observed request count");
    assert!(input > 0 && output > 0 && requests > 0, "empty agent usage");
    assert!(cost.is_finite() && cost >= 0.0, "invalid actual spend");
    assert!(
        row.context_tokens.is_some_and(|n| n > 0),
        "missing context usage"
    );
    assert!(
        row.context_window.is_some_and(|n| n > 0),
        "missing context window"
    );
    (input, output, cost, requests)
}

fn span_contains(page: &AgentOutput, role: &str, tool: Option<&str>, marker: &str) -> bool {
    let text: Vec<u16> = page.text.encode_utf16().collect();
    page.spans.iter().any(|span| {
        assert!(
            span.start <= span.end && span.end as usize <= text.len(),
            "invalid UTF-16 transcript span"
        );
        span.role == role
            && span.tool.as_deref() == tool
            && String::from_utf16(&text[span.start as usize..span.end as usize])
                .expect("transcript span splits a UTF-16 character")
                .contains(marker)
    })
}

fn plugin_files() -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(
            PathBuf::from(home)
                .join(std::env::var_os("PI_CONFIG_DIR").unwrap_or_else(|| ".omp".into()))
                .join("plugins"),
        );
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        roots.push(PathBuf::from(data).join("omp/plugins"));
    }
    roots
        .into_iter()
        .flat_map(|root| {
            [
                "package.json",
                "omp-plugins.lock.json",
                "bun.lock",
                "bun.lockb",
                "installed_plugins.json",
            ]
            .map(|name| {
                let path = root.join(name);
                let bytes = std::fs::read(&path).ok();
                (path, bytes)
            })
        })
        .collect()
}

#[tokio::test]
#[ignore = "starts installed official OMP and uses configured model credentials"]
async fn child_transcript_and_own_telemetry_survive_parking_without_revival() {
    let model =
        std::env::var("NOLI_CHILD_MODEL").expect("set NOLI_CHILD_MODEL to an exact provider/model");
    let root_model = std::env::var("NOLI_CHILD_ROOT_MODEL").unwrap_or_else(|_| model.clone());
    let effort = std::env::var("NOLI_CHILD_EFFORT").unwrap_or_else(|_| "low".into());
    let version = std::process::Command::new("omp")
        .arg("--version")
        .output()
        .unwrap();
    assert!(
        version.status.success(),
        "installed official OMP unavailable"
    );
    println!(
        "Official runtime: {}",
        String::from_utf8_lossy(&version.stdout).trim()
    );
    let plugins_before = plugin_files();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let project_dir = dir.path().join("project");
    let home = dir.path().join("setup-home");
    for path in [&data, &home, &project_dir.join(".omp")] {
        std::fs::create_dir_all(path).unwrap();
    }
    // An overlay local to this disposable project prevents configured advisors,
    // model overrides or memory work from adding unrelated billed requests.
    std::fs::write(
        project_dir.join(".omp/config.yml"),
        serde_json::to_vec(&serde_json::json!({
            "advisor": {"enabled": false},
            "memory": {"backend": "off"},
            "autolearn": {"enabled": false, "autoContinue": false},
            "prewalk": {"enabled": false},
            "async": {"enabled": true},
            "task": {
                "prewalk": false,
                "agentIdleTtlMs": 1000,
                "agentModelOverrides": {"task": format!("{model}:{effort}")},
                "agentPrewalk": {"task": "off"},
                "agentAdvisor": {"task": "off"}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let core = Arc::new(Core::open(&data.join("core.sqlite")).unwrap());
    let thread = ThreadId::generate();
    core.apply(
        Some(&thread),
        &CommandId::generate(),
        vec![
            DecidedEvent::ProjectAdded {
                project_id: ProjectId::new("children-regression"),
                name: "Child telemetry regression".into(),
                path: project_dir.display().to_string(),
                is_git: false,
                default_branch: None,
            },
            DecidedEvent::ThreadCreated {
                project_id: Some(ProjectId::new("children-regression")),
                title: "Child telemetry regression".into(),
                workspace: ui::Workspace {
                    kind: ui::WorkspaceKind::Checkout,
                    path: project_dir.display().to_string(),
                    branch: None,
                    base: None,
                },
                settings: ui::ThreadSettings {
                    approval: ui::ApprovalMode::Never,
                    model: Some(root_model.clone()),
                    thinking: Some(effort.clone()),
                    profile: None,
                    auto_compaction: None,
                    extended_context: None,
                    prewalk: None,
                },
            },
        ],
        vec![],
    )
    .unwrap();
    let official = Arc::new(Official {
        data: data.clone(),
        home,
        pids: Mutex::new(Vec::new()),
    });
    let runtime = Runtime::new(
        core.clone(),
        RuntimeConfig {
            identity: ServerIdentity {
                server_id: "children-regression".into(),
                server_version: "0.1.0".into(),
                started_ms: 0,
            },
            data_dir: data,
            host: noli_host::Host::local(),
            launcher: official.clone(),
            omp_path: None,
            secrets: Arc::from(
                noli_server::secrets::open(ui::SecretStoreKind::File, dir.path().join("secrets"))
                    .unwrap(),
            ),
            live: Arc::new(|_, _| {}),
        },
    )
    .unwrap();

    // Catch assertions as well as timeouts so the actual Runtime always shuts
    // down before the disposable directory (and child transcripts) disappears.
    let result = AssertUnwindSafe(tokio::time::timeout(Duration::from_secs(240), async {
        let user_marker = format!("CHILD_PROMPT_{}", thread.as_str());
        let tool_marker = format!("CHILD_TOOL_{}", thread.as_str());
        let reply_marker = format!("CHILD_REPLY_{}", thread.as_str());
        let command = format!("touch child-started; sleep 8; printf '{tool_marker}\\n'; touch child-finished");
        let child_prompt = format!("{user_marker}. This is a disposable regression. Run exactly one bash call with command `{command}` and wait for that call to complete. In your next assistant response, write the plain text {reply_marker} before calling the required yield tool to complete. Do not spawn agents, use tools other than bash and yield, or do other work.");
        let prompt = format!("This is an authorized child-observability regression in a disposable project. Use task to launch exactly one background task agent named TelemetryChild with model {model}:{effort}. Give it this exact task: {child_prompt} Return ROOT_LAUNCHED immediately after spawning. Do not wait, message, revive, kill, or spawn any other agent; do no other work.");
        runtime.send(thread.as_str(), prompt, vec![], ui::PromptDelivery::Prompt).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(150);
        let live_child = loop {
            let roster = runtime.agents_list(thread.as_str(), Some(false)).await.unwrap();
            let children: Vec<_> = roster.agents.iter().filter(|row| row.kind == ChildKind::Sub).collect();
            assert!(children.len() <= 1, "model spawned more than one child");
            if let Some(child) = children.first()
                && child.live && child.state == ChildState::Running
                && project_dir.join("child-started").exists()
            {
                break (*child).clone();
            }
            assert!(Instant::now() < deadline, "child never reached its active bash call");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let live_usage = telemetry(&live_child, &model, &effort);
        let live_output = runtime.agents_output(thread.as_str(), live_child.id.clone(), None, Some(500)).await.unwrap();
        assert!(span_contains(&live_output, "user", None, &user_marker), "live child user prompt missing");
        assert!(span_contains(&live_output, "assistant", Some("bash"), "sleep 8"), "live child bash call missing");
        assert!(!project_dir.join("child-finished").exists(), "missed the live child observation window");

        let parked = loop {
            let roster = runtime.agents_list(thread.as_str(), Some(true)).await.unwrap();
            assert_eq!(roster.agents.iter().filter(|row| row.kind == ChildKind::Sub).count(), 1);
            let child = roster.agents.iter().find(|row| row.id == live_child.id).expect("child disappeared");
            assert_ne!(child.state, ChildState::Terminated, "child aborted instead of completing");
            if child.state == ChildState::Parked && !child.live
                && project_dir.join("child-finished").exists()
                && runtime.thread_snapshot(thread.as_str()).unwrap().thread.activity == ui::ThreadActivity::Idle
            {
                break child.clone();
            }
            assert!(Instant::now() < deadline, "child never completed and parked");
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        let parked_usage = telemetry(&parked, &model, &effort);
        assert!(parked_usage.0 >= live_usage.0 && parked_usage.1 > live_usage.1, "live usage was not retained and advanced at completion");
        let binding = core.active_binding(&thread).unwrap().unwrap();
        let root_file = PathBuf::from(binding.handle.0["sessionFile"].as_str().unwrap());
        assert!(root_file.starts_with(dir.path()), "native session escaped the disposable directory");
        let child_file = root_file.with_extension("").join(format!("{}.jsonl", parked.id));
        let child_bytes = std::fs::read(&child_file).expect("official child native transcript");
        let own_native = native_usage(&child_file);
        assert_eq!((parked_usage.0, parked_usage.1, parked_usage.3), (own_native.0, own_native.1, own_native.3), "child metrics must match its own native transcript");
        assert!((parked_usage.2 - own_native.2).abs() < 1e-9, "child spend differs from actual native usage");
        let roster = runtime.agents_list(thread.as_str(), Some(true)).await.unwrap();
        let root = roster.agents.iter().find(|row| row.kind == ChildKind::Main).expect("root telemetry row");
        let root_usage = telemetry(root, &root_model, &effort);
        let root_native = native_usage(&root_file);
        assert_eq!((root_usage.0, root_usage.1, root_usage.3), (root_native.0, root_native.1, root_native.3), "root metrics must match its own native transcript");
        assert!((root_usage.2 - root_native.2).abs() < 1e-9, "root spend differs from actual native usage");
        assert_ne!((root_usage.0, root_usage.1), (parked_usage.0, parked_usage.1), "root and child counts are indistinguishable; cannot prove own usage");
        if root_model != model { assert_ne!(root.model, parked.model); }

        let root_bytes = std::fs::read(&root_file).unwrap();
        let launches = official.pids.lock().len();
        for _ in 0..2 {
            let output = runtime.agents_output(thread.as_str(), parked.id.clone(), None, Some(500)).await.unwrap();
            assert_eq!(output.agent_id, parked.id);
            assert!(span_contains(&output, "user", None, &user_marker), "parked child user prompt missing");
            assert!(span_contains(&output, "assistant", Some("bash"), "sleep 8"), "parked child tool call missing");
            assert!(span_contains(&output, "toolResult", Some("bash"), &tool_marker), "parked child tool result missing");
            assert!(span_contains(&output, "assistant", None, &reply_marker),
                "parked child final assistant response missing; native assistant text marker={}, native yield marker={}",
                String::from_utf8_lossy(&child_bytes).lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok()).any(|entry|
                    entry["message"]["role"] == "assistant" && entry["message"]["content"].as_array().is_some_and(|blocks|
                        blocks.iter().any(|block| block["type"] == "text" && block["text"].as_str().is_some_and(|text| text.contains(&reply_marker))))),
                span_contains(&output, "assistant", Some("yield"), &reply_marker));
            assert_eq!(output.next_offset, None, "short regression transcript unexpectedly paginated");
            let roster = runtime.agents_list(thread.as_str(), Some(true)).await.unwrap();
            let after = roster.agents.iter().find(|row| row.id == parked.id).unwrap();
            assert_eq!(after.state, ChildState::Parked, "output observation revived the child");
            assert!(!after.live && !after.streaming, "output observation made the child live");
            assert_eq!(telemetry(after, &model, &effort), parked_usage, "parked metrics changed during observation");
            assert_eq!((after.context_tokens, after.context_window), (parked.context_tokens, parked.context_window));
            assert!(std::fs::read(&child_file).unwrap() == child_bytes, "read-only child observation mutated native history");
            assert!(std::fs::read(&root_file).unwrap() == root_bytes, "child observation prompted the root");
            assert_eq!(official.pids.lock().len(), launches, "observation launched another root generation");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert_eq!(launches, 1, "regression must use one official root generation");
        println!("OMP_CHILDREN_OK: root model={} input={} output={} requests={} spend={}; child={} model={} effort={} input={} output={} requests={} spend={} context={}/{}; live user/tool-call and parked user/tool-call/tool-result/final-response readable without revival", root_model, root_usage.0, root_usage.1, root_usage.3, root_usage.2, parked.id, model, effort, parked_usage.0, parked_usage.1, parked_usage.3, parked_usage.2, parked.context_tokens.unwrap(), parked.context_window.unwrap());
    })).catch_unwind().await;
    let shutdown = tokio::time::timeout(Duration::from_secs(30), runtime.shutdown()).await;
    for (path, before) in plugins_before {
        assert!(
            std::fs::read(&path).ok() == before,
            "official regression changed an existing user plugin registry"
        );
    }
    shutdown.expect("runtime shutdown timed out");
    for pid in official.pids.lock().iter().copied() {
        assert!(
            !noli_platform::process::exists(pid),
            "official OMP survived runtime shutdown"
        );
    }
    match result {
        Ok(completed) => completed.expect("official child regression timed out"),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
