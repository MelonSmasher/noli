//! Opt-in live regression: NOLI_STOP_MODEL=cli-api/gpt-6.1-sol cargo test -p noli-server --test omp_stop -- --ignored --nocapture
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher};
use noli_core::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_protocol::{AgentError, ChildKind, ChildState};
use noli_server::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api as ui;
use parking_lot::Mutex;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
struct Official {
    pids: Mutex<Vec<u32>>,
}
#[async_trait::async_trait]
impl Launcher for Official {
    async fn launch(&self, command: LaunchCommand) -> Result<tokio::process::Child, AgentError> {
        // Setup now launches plugin discovery/registration commands through the
        // same launcher; only rpc-ui children are session generations.
        let session = command.args.windows(2).any(|args| args[0] == "--mode" && args[1] == "rpc-ui");
        let child = LocalLauncher::default().launch(command).await?;
        if session {
            self.pids.lock().push(child.id().expect("official OMP PID"));
        }
        Ok(child)
    }
}
fn native_messages(file: &str) -> Vec<serde_json::Value> {
    std::fs::read_to_string(file)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row.get("type").and_then(|v| v.as_str()) == Some("message"))
        .collect()
}
#[tokio::test]
#[ignore = "starts installed official OMP and uses configured model credentials"]
async fn stop_quiesces_background_child_and_resume_preserves_history() {
    quiesce_and_resume(false).await;
}

#[tokio::test]
#[ignore = "starts installed official OMP and uses configured model credentials"]
async fn mark_done_quiesces_background_child_and_resume_preserves_history() {
    quiesce_and_resume(true).await;
}

async fn quiesce_and_resume(mark_done: bool) {
    let model = std::env::var("NOLI_STOP_MODEL")
        .expect("set NOLI_STOP_MODEL to an available provider/model");
    let version = std::process::Command::new("omp")
        .arg("--version")
        .output()
        .unwrap();
    assert!(version.status.success());
    println!(
        "Official runtime: {}",
        String::from_utf8_lossy(&version.stdout).trim()
    );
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
                name: "Stop regression".into(),
                path: dir.path().display().to_string(),
                is_git: false,
                default_branch: None,
            },
            DecidedEvent::ThreadCreated {
                project_id: Some(project),
                title: "Stop regression".into(),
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
                server_id: "stop-regression".into(),
                server_version: "0.1.0".into(),
                started_ms: 0,
            },
            data_dir: dir.path().into(),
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
    let result = tokio::time::timeout(Duration::from_secs(240), async {
        let token = format!("STOP_HISTORY_{}", thread.as_str());
        let prompt = format!("This is an authorized lifecycle regression in a disposable directory. Remember {token}. Use task to spawn exactly one background task agent named StopChild using model {model}. Its sole task: run bash `touch child-started; sleep 12; touch child-finished` then reply CHILD_FINISHED. Return CHILD_LAUNCHED immediately after spawning; do not wait or kill the child. Do no other work.");
        runtime.send(thread.as_str(),prompt,vec![],ui::PromptDelivery::Prompt).await.unwrap();
        let deadline = Instant::now()+Duration::from_secs(120);
        let child_id = loop {
            let roster = runtime.agents_list(thread.as_str(),Some(true)).await.unwrap();
            if let Some(child) = roster.agents.iter().find(|c|c.kind==ChildKind::Sub && c.live && c.state==ChildState::Running)
                && dir.path().join("child-started").exists() { break child.id.clone(); }
            assert!(Instant::now()<deadline,"child never reached active bash tool");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert!(!dir.path().join("child-finished").exists(),"child finished before Stop");
        let binding = core.active_binding(&thread).unwrap().unwrap();
        let file = binding.handle.0["sessionFile"].as_str().unwrap().to_owned();
        let before = native_messages(&file);
        assert!(before.iter().any(|row|row.to_string().contains(&token)),"prompt absent from native history");
        let pid = official.pids.lock()[0];
        if mark_done {
            let result = runtime.execute(ui::UiCommand::ThreadsSettle { thread_id: thread.to_string() }).await.unwrap();
            assert!(matches!(result, ui::UiCommandResult::ThreadsSettle(summary) if summary.settlement.settled));
        } else {
            runtime.interrupt(thread.as_str()).await.unwrap();
        }
        assert_eq!(runtime.thread_snapshot(thread.as_str()).unwrap().live.process,ui::ProcessState::Exited);
        assert!(!noli_platform::process::exists(pid),"OMP survived Stop");
        let stopped = native_messages(&file);
        tokio::time::sleep(Duration::from_secs(14)).await;
        assert!(!dir.path().join("child-finished").exists(),"child tool continued writing after Stop");
        assert_eq!(native_messages(&file),stopped,"native agent continued after Stop");
        assert_eq!(official.pids.lock().len(),1,"automatic process restart");
        println!("Stopped official OMP PID {pid}, active child {child_id}; no child completion or native history changes after deadline");
        runtime.send(thread.as_str(),"Without tools, reply with the exact STOP_HISTORY token from my earlier message. Do not resume earlier child work.".into(),vec![],ui::PromptDelivery::Prompt).await.unwrap();
        let deadline = Instant::now()+Duration::from_secs(90);
        loop {
            let messages = native_messages(&file);
            let recalled = messages.iter().skip(stopped.len()).any(|row|row["message"]["role"]=="assistant" && row.to_string().contains(&token));
            if recalled && runtime.thread_snapshot(thread.as_str()).unwrap().thread.activity==ui::ThreadActivity::Idle { break; }
            assert!(Instant::now()<deadline,"resumed model did not recall persisted history");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let resumed = core.active_binding(&thread).unwrap().unwrap();
        assert_eq!(resumed.id,binding.id); assert_eq!(resumed.session,binding.session); assert_eq!(resumed.handle,binding.handle);
        let after = native_messages(&file);
        for row in &before { assert!(after.contains(row),"native history entry lost or changed"); }
        assert_eq!(official.pids.lock().len(),2);
        println!("OMP_STOP_RESUME_OK: native session {} retained {} prior messages and recalled history after explicit resume",resumed.session.as_str(),before.len());
        if mark_done { println!("OMP_MARK_DONE_RESUME_OK: background child stopped before durable settlement; history preserved"); }
    }).await;
    runtime.shutdown().await;
    result.expect("official stop/resume regression timed out");
}
