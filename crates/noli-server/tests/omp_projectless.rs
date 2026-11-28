//! Opt-in: NOLI_PROJECTLESS_MODEL=cli-api/gpt-6.1-sol cargo test -p noli-server --test omp_projectless -- --ignored --nocapture
//! Official setup runs in a disposable home. Sessions inherit existing auth,
//! explicitly load the installed bridge, and never mutate user plugin registries.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::{panic::AssertUnwindSafe, path::{Path, PathBuf}, sync::Arc, time::Duration};

use futures::FutureExt;
use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher};
use noli_core::{Core, ThreadId};
use noli_protocol::AgentError;
use noli_server::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api as ui;

#[derive(Debug)]
struct IsolatedOfficial {
    data: PathBuf,
    home: PathBuf,
}

#[async_trait::async_trait]
impl Launcher for IsolatedOfficial {
    async fn launch(&self, mut command: LaunchCommand) -> Result<tokio::process::Child, AgentError> {
        if command.args.windows(2).any(|args| args[0] == "--mode" && args[1] == "rpc-ui") {
            let selected: serde_json::Value = serde_json::from_slice(
                &std::fs::read(self.data.join("bridge-active.json")).map_err(|error| AgentError::Agent { message: error.to_string() })?
            ).map_err(|error| AgentError::Agent { message: error.to_string() })?;
            let version = selected["version"].as_str().ok_or_else(|| AgentError::Agent { message: "Missing bridge version".into() })?;
            let commit = selected["commit"].as_str().ok_or_else(|| AgentError::Agent { message: "Missing bridge commit".into() })?;
            command.args.extend([
                "--no-extensions".into(), "-e".into(),
                self.data.join("bridge-releases").join(format!("{version}-{commit}")).display().to_string(),
                "--session-dir".into(), self.data.join("sessions").display().to_string(),
                "--no-skills".into(), "--no-rules".into(), "--no-lsp".into(), "--no-pty".into(),
            ]);
        } else {
            for key in ["HOME", "PI_CONFIG_DIR", "PI_CODING_AGENT_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
                command.env.retain(|(name, _)| name != key);
                command.env_remove.push(key.into());
            }
            for (key, path) in [
                ("HOME", self.home.clone()), ("PI_CODING_AGENT_DIR", self.home.join(".omp/agent")),
                ("XDG_CONFIG_HOME", self.home.join("config")), ("XDG_DATA_HOME", self.home.join("data")),
                ("XDG_STATE_HOME", self.home.join("state")), ("XDG_CACHE_HOME", self.home.join("cache")),
            ] {
                command.env.push((key.into(), path.display().to_string()));
            }
            command.env.push(("PI_CONFIG_DIR".into(), ".omp".into()));
        }
        LocalLauncher::default().launch(command).await
    }
}

fn runtime(core: Arc<Core>, data: &Path, launcher: Arc<dyn Launcher>) -> Arc<Runtime> {
    Runtime::new(core, RuntimeConfig {
        identity: ServerIdentity { server_id: "projectless-smoke".into(), server_version: "0".into(), started_ms: 0 },
        data_dir: data.into(), host: noli_host::Host::local(), launcher, omp_path: None,
        secrets: Arc::from(noli_server::secrets::open(ui::SecretStoreKind::File, data.join("secrets")).unwrap()),
        live: Arc::new(|_, _| {}),
    }).unwrap()
}

async fn wait_idle(runtime: &Arc<Runtime>, thread: &ThreadId) {
    loop {
        let snapshot = runtime.thread_snapshot(thread.as_str()).unwrap();
        if runtime.core().open_turns(thread).unwrap().is_empty() && snapshot.thread.activity == ui::ThreadActivity::Idle {
            assert!(!runtime.core().last_turn_failed(thread).unwrap());
            assert_eq!(snapshot.live.process, ui::ProcessState::Live);
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
#[ignore = "starts official OMP with configured model credentials"]
async fn official_projectless_thread_restores_cwd_and_resumes_native_conversation() {
    let model = std::env::var("NOLI_PROJECTLESS_MODEL").expect("set NOLI_PROJECTLESS_MODEL");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let launcher: Arc<dyn Launcher> = Arc::new(IsolatedOfficial { data: data.clone(), home });
    let database = data.join("noli.db");
    let core = Arc::new(Core::open(&database).unwrap());
    let mut active = runtime(core.clone(), &data, launcher.clone());
    let ui::UiCommandResult::ThreadsCreate(summary) = active.execute(ui::UiCommand::ThreadsCreate {
        project_id: None, title: Some("Projectless real smoke".into()), worktree: false, base: None,
        settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: Some(model), thinking: None, profile: None },
    }).await.unwrap() else { panic!("thread create"); };
    let thread = ThreadId::new(&summary.id);
    let workspace = PathBuf::from(&summary.workspace.path);
    let token = format!("PROJECTLESS_{}", uuid::Uuid::new_v4().simple());
    let result = AssertUnwindSafe(tokio::time::timeout(Duration::from_secs(360), async {
        assert_eq!(summary.project_id, None);
        assert_eq!(summary.workspace.kind, ui::WorkspaceKind::Temporary);
        assert!(core.list_projects().unwrap().is_empty());
        active.send(thread.as_str(), format!(
            "Remember this exact token for our conversation: {token}. Use bash to execute exactly `pwd > projectless-pwd.txt; printf '%s' '{token}' > projectless-first.txt`. Do not create any other files. Reply FIRST_DONE."
        ), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        wait_idle(&active, &thread).await;
        assert_eq!(std::fs::read_to_string(workspace.join("projectless-first.txt")).unwrap(), token);
        assert_eq!(std::fs::read_to_string(workspace.join("projectless-pwd.txt")).unwrap().trim(), summary.workspace.path);
        assert!(!workspace.join(".git").exists());
        let binding = core.latest_binding(&thread).unwrap().unwrap();
        active.stop(thread.as_str()).await.unwrap();
        active.shutdown().await;
        // Remove only files this test asked the agent to create; remove_dir
        // refuses unexpected user/agent contents instead of deleting them.
        std::fs::remove_file(workspace.join("projectless-first.txt")).unwrap();
        std::fs::remove_file(workspace.join("projectless-pwd.txt")).unwrap();
        std::fs::remove_dir(&workspace).unwrap();
        let reopened = Arc::new(Core::open(&database).unwrap());
        assert_eq!(reopened.thread(&thread).unwrap().workspace, summary.workspace);
        active = runtime(reopened.clone(), &data, launcher.clone());
        active.send(thread.as_str(),
            "Recall the exact token from my first message. Use bash to write only that token (no newline) to projectless-resumed.txt in your current working directory, and run `pwd > projectless-resumed-pwd.txt`. Do not create any other files. Reply only with the recalled token.".into(),
            vec![], ui::PromptDelivery::Prompt,
        ).await.unwrap();
        wait_idle(&active, &thread).await;
        assert_eq!(std::fs::read_to_string(workspace.join("projectless-resumed.txt")).unwrap(), token);
        assert_eq!(std::fs::read_to_string(workspace.join("projectless-resumed-pwd.txt")).unwrap().trim(), summary.workspace.path);
        let resumed = reopened.latest_binding(&thread).unwrap().unwrap();
        assert_eq!(resumed.id, binding.id);
        assert_eq!(resumed.session, binding.session);
        assert_eq!(resumed.handle, binding.handle);
        let snapshot = active.thread_snapshot(thread.as_str()).unwrap();
        let reply = snapshot.items.iter().rev().find_map(|item| match &item.body {
            ui::TimelineBody::Assistant { blocks, .. } => Some(blocks.iter().filter_map(|block| match block {
                ui::AssistantBlock::Text { text } => Some(text.as_str()), _ => None,
            }).collect::<String>()),
            _ => None,
        }).unwrap();
        assert_eq!(reply.trim(), token);
        assert!(reopened.list_projects().unwrap().is_empty());
        assert!(!workspace.join(".git").exists());
        println!("PROJECTLESS_REAL: isolated temporary cwd; actual bash files; durable path; restored directory; same binding/native session; recalled conversation token");
    })).catch_unwind().await;
    let stopped = tokio::time::timeout(Duration::from_secs(30), active.shutdown()).await;
    for name in ["projectless-first.txt", "projectless-pwd.txt", "projectless-resumed.txt", "projectless-resumed-pwd.txt"] {
        let _ = std::fs::remove_file(workspace.join(name));
    }
    let _ = std::fs::remove_dir(&workspace);
    stopped.expect("runtime shutdown timed out");
    match result {
        Ok(result) => result.expect("projectless real smoke timed out"),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
