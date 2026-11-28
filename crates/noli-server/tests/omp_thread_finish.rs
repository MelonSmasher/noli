//! Opt-in real OMP workflow: NOLI_FINISH_MODEL=cli-api/gpt-6.1-sol cargo test -p noli-server --test omp_thread_finish -- --ignored --nocapture
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher};
use noli_core::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_protocol::AgentError;
use noli_server::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api as ui;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
struct Official {
    pids: Mutex<Vec<u32>>,
}
#[async_trait::async_trait]
impl Launcher for Official {
    async fn launch(&self, command: LaunchCommand) -> Result<tokio::process::Child, AgentError> {
        let session = command
            .args
            .windows(2)
            .any(|args| args == ["--mode", "rpc-ui"]);
        let child = LocalLauncher::default().launch(command).await?;
        if session {
            self.pids.lock().push(child.id().unwrap());
        }
        Ok(child)
    }
}

#[tokio::test]
#[ignore = "starts installed OMP and uses configured model credentials"]
async fn agent_requested_finish_preserves_final_reply_and_exits() {
    let model = std::env::var("NOLI_FINISH_MODEL").expect("set NOLI_FINISH_MODEL");
    for action in ["settle", "archive"] {
        let dir = tempfile::tempdir().unwrap();
        let core = Arc::new(Core::open_in_memory().unwrap());
        let thread = ThreadId::generate();
        let project = ProjectId::generate();
        core.apply(
            Some(&thread),
            &CommandId::generate(),
            vec![
                DecidedEvent::ProjectAdded {
                    project_id: project.clone(),
                    name: "Finish smoke".into(),
                    path: dir.path().display().to_string(),
                    is_git: false,
                    default_branch: None,
                },
                DecidedEvent::ThreadCreated {
                    project_id: Some(project),
                    title: "Finish smoke".into(),
                    workspace: ui::Workspace {
                        kind: ui::WorkspaceKind::Checkout,
                        path: dir.path().display().to_string(),
                        branch: None,
                        base: None,
                    },
                    settings: ui::ThreadSettings {
                        approval: ui::ApprovalMode::Never,
                        model: Some(model.clone()),
                        thinking: None,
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
        let official = Arc::new(Official::default());
        let runtime = Runtime::new(
            core.clone(),
            RuntimeConfig {
                identity: ServerIdentity {
                    server_id: "finish-smoke".into(),
                    server_version: "0".into(),
                    started_ms: 0,
                },
                data_dir: dir.path().into(),
                host: noli_host::Host::local(),
                launcher: official.clone(),
                omp_path: None,
                secrets: Arc::from(
                    noli_server::secrets::open(
                        ui::SecretStoreKind::File,
                        dir.path().join("secrets"),
                    )
                    .unwrap(),
                ),
                live: Arc::new(|_, _| {}),
            },
        )
        .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(180), async {
            let token = format!("NOLI_FINAL_{}",thread.as_str());
            let prompt = format!("Authorized Noli lifecycle smoke in a disposable directory. Read skill://noli, call noli_thread_get, then noli_thread_finish with action {action}. Do not use bash or task. After the tool returns scheduled, reply exactly {token} and say {action} scheduled, not completed. No other work.");
            runtime.send(thread.as_str(),prompt,vec![],ui::PromptDelivery::Prompt).await.unwrap();
            let deadline = Instant::now()+Duration::from_secs(150);
            loop {
                let snapshot = runtime.thread_snapshot(thread.as_str()).unwrap();
                let closed = if action == "settle" { snapshot.thread.settlement.settled } else { snapshot.thread.state == ui::ThreadState::Archived };
                if closed {
                    assert_eq!(snapshot.live.process,ui::ProcessState::Exited);
                    assert!(snapshot.thread.pending_finish.is_none());
                    let binding = core.active_binding(&thread).unwrap().unwrap();
                    let file = binding.handle.0["sessionFile"].as_str().unwrap();
                    let history = std::fs::read_to_string(file).unwrap();
                    let rows:Vec<serde_json::Value> = history.lines().map(|line|serde_json::from_str(line).unwrap()).collect();
                    assert!(rows.iter().any(|row|row["message"]["role"]=="assistant" && row["message"]["content"].to_string().contains(&token)),"final reply lost");
                    let details = rows.iter().find_map(|row| {
                        let message = &row["message"];
                        if message["role"] != "toolResult" || message["isError"] == true { return None; }
                        if message["toolName"] == "noli_thread_get" { return Some(&message["details"]); }
                        let xdev = &message["details"]["xdev"];
                        (message["toolName"] == "write" && xdev["tool"] == "noli_thread_get" && xdev["mode"] == "execute").then_some(&xdev["inner"])
                    }).expect("thread read result missing");
                    assert_eq!(details["thread"]["id"], thread.as_str());
                    assert_eq!(details["thread"]["title"], "Finish smoke");
                    assert_eq!(details["lifecycle"], serde_json::json!({"settled":false,"archived":false}));
                    assert_eq!(details["permittedActions"], serde_json::json!(["settle","archive"]));
                    assert!(details["pendingLifecycleRequest"].is_null());
                    let pid = official.pids.lock()[0];
                    assert!(!noli_platform::process::exists(pid),"OMP survived closure");
                    assert_eq!(official.pids.lock().len(),1,"automatic restart");
                    println!("OMP_THREAD_FINISH_OK: {action}; final reply persisted; PID {pid} exited");
                    break;
                }
                assert!(Instant::now()<deadline,"finish never applied: {:?}; pending {:?}; native {:?}",snapshot.thread.activity,snapshot.thread.pending_finish,snapshot.live.session);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }).await;
        runtime.shutdown().await;
        result.expect("live finish timed out");
    }
}
