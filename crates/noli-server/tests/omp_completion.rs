//! Opt-in: NOLI_COMPLETION_MODEL=cli-api/gpt-6.1-sol cargo test -p noli-server --test omp_completion -- --ignored --nocapture
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::{sync::Arc, time::Duration};
use noli_core::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_server::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api as ui;

#[tokio::test]
#[ignore = "starts official OMP with configured model credentials"]
async fn official_completion_returns_thread_to_idle_after_each_prompt() {
    let model = std::env::var("NOLI_COMPLETION_MODEL").expect("set NOLI_COMPLETION_MODEL");
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open_in_memory().unwrap());
    let thread = ThreadId::generate();
    let project = ProjectId::generate();
    core.apply(Some(&thread), &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: "Completion smoke".into(), path: dir.path().display().to_string(), is_git: false, default_branch: None },
        DecidedEvent::ThreadCreated { project_id: Some(project), title: "Completion smoke".into(), workspace: ui::Workspace { kind: ui::WorkspaceKind::Checkout, path: dir.path().display().to_string(), branch: None, base: None }, settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: Some(model), thinking: None, profile: None } },
    ], vec![]).unwrap();
    let runtime = Runtime::new(core.clone(), RuntimeConfig {
        identity: ServerIdentity { server_id: "completion-smoke".into(), server_version: "0".into(), started_ms: 0 },
        data_dir: dir.path().into(), host: noli_host::Host::local(),
        launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
        secrets: Arc::from(noli_server::secrets::open(ui::SecretStoreKind::File, dir.path().join("secrets")).unwrap()),
        live: Arc::new(|_, _| {}),
    }).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(180), async {
        for token in ["COMPLETION_FIRST", "COMPLETION_SECOND"] {
            runtime.send(thread.as_str(), format!("Reply with exactly {token}. Do not call tools."), vec![], ui::PromptDelivery::Prompt).await.unwrap();
            loop {
                let snapshot = runtime.thread_snapshot(thread.as_str()).unwrap();
                if core.open_turns(&thread).unwrap().is_empty() && snapshot.thread.activity == ui::ThreadActivity::Idle {
                    assert_eq!(snapshot.live.session.unwrap().activity, ui::SessionActivity::Idle);
                    assert_eq!(snapshot.live.process, ui::ProcessState::Live);
                    assert!(!core.last_turn_failed(&thread).unwrap());
                    println!("{token}: completed turn, idle thread, live process");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        runtime.send(thread.as_str(), "Use task to spawn one background task agent named CompletionChild. Its only task is to run bash `sleep 4; touch completion-child-finished` then reply DONE. Return CHILD_LAUNCHED immediately without waiting for it. Do no other work.".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        loop {
            let snapshot = runtime.thread_snapshot(thread.as_str()).unwrap();
            if core.open_turns(&thread).unwrap().is_empty() && snapshot.thread.activity == ui::ThreadActivity::Idle && dir.path().join("completion-child-finished").exists() {
                println!("COMPLETION_BACKGROUND: child finished, thread idle");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await;
    runtime.stop(thread.as_str()).await.unwrap();
    result.expect("thread remained busy after completion");
}
