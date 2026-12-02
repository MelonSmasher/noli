//! Settings changes must not strand a turn or bypass explicit Stop.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use noli_adapter_fake::{FakeAgent, OpKind, Reply};
use noli_core::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_protocol::{AgentEvent, Operation, OperationResult, SessionStatus};
use noli_server::runtime::{Runtime, RuntimeConfig, ServerIdentity};
use noli_ui_api as ui;
use std::{sync::Arc, time::Duration};
mod support;
#[path = "../../noli-gateway/tests/support/catalog.rs"]
mod catalog_fixture;

fn reasoning_catalog(data: &std::path::Path) {
    use noli_gateway::{AccountStore, Channel, Effort, ProviderFamily};
    use noli_gateway::translate::effort::{EffortEncoding, EffortMapping};
    let store = noli_gateway::ledger::store::GatewayStore::open(data).unwrap();
    let account = catalog_fixture::account("effort-account", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None });
    store.upsert(account.clone()).unwrap();
    let mut model = catalog_fixture::model("reasoning");
    let caps = model.capabilities.as_mut().unwrap();
    caps.reasoning = true;
    caps.efforts = vec![Effort::High, Effort::Xhigh];
    caps.effort_mapping = Some(EffortMapping {
        levels: caps.efforts.iter().map(|effort| (*effort, EffortEncoding::Level(*effort))).collect(),
        budget_range: None,
    });
    store.save_catalog_snapshot(&account.id, 0, Some(vec![model])).unwrap();
}

fn setup(
    agent: Option<FakeAgent>,
    model: Option<String>,
) -> (tempfile::TempDir, Arc<Core>, Arc<Runtime>, ThreadId) {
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
                name: "Settings regression".into(),
                path: dir.path().display().to_string(),
                is_git: false,
                default_branch: None,
            },
            DecidedEvent::ThreadCreated {
                project_id: Some(project),
                title: "Settings regression".into(),
                workspace: ui::Workspace {
                    kind: ui::WorkspaceKind::Checkout,
                    path: dir.path().display().to_string(),
                    branch: None,
                    base: None,
                },
                settings: ui::ThreadSettings {
                    approval: ui::ApprovalMode::Never,
                    model,
                    thinking: None,
                    profile: None,
                    prewalk: None,
                    auto_compaction: None,
                    extended_context: None,
                },
            },
        ],
        vec![],
    )
    .unwrap();
    if agent.is_some() {
        support::managed_selection(dir.path());
        // Populate before Runtime opens its process-local account/catalog view.
        reasoning_catalog(dir.path());
    }
    let config = RuntimeConfig {
        identity: ServerIdentity {
            server_id: "settings-regression".into(),
            server_version: "0.1.0".into(),
            started_ms: 0,
        },
        data_dir: dir.path().into(),
        host: noli_host::Host::local(),
        launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
        omp_path: None,
        secrets: Arc::from(
            noli_server::secrets::open(ui::SecretStoreKind::File, dir.path().join("secrets"))
                .unwrap(),
        ),
        live: Arc::new(|_, _| {}),
    };
    let runtime = match agent {
        Some(agent) => Runtime::with_factory(
            core.clone(),
            config,
            Arc::new(move |_| Arc::new(agent.clone())),
        ),
        None => Runtime::new(core.clone(), config),
    }
    .unwrap();
    (dir, core, runtime, thread)
}
async fn accepted_effects_finished(core: &Core, thread: &ThreadId) {
    tokio::time::timeout(Duration::from_secs(10), async {
        // Native-outbox transfer removes the accepted effect before dispatch.
        // Observe its durable receipt too, not just the now-empty intent FIFO.
        while core.next_accepted_effect(thread).unwrap().is_some()
            || core.snapshot(thread).unwrap().1.iter().any(|item| matches!(&item.body,
                ui::TimelineBody::Prompt { state: ui::PromptState::Pending | ui::PromptState::Delivering, .. }))
        {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
}

fn resumable_capabilities() -> noli_protocol::Capabilities {
    let mut capabilities = FakeAgent::default_capabilities();
    capabilities.set(
        noli_protocol::Capability::Resume,
        noli_protocol::CapabilityState::Available {
            detail: "settings lifecycle".into(),
        },
    );
    for capability in [noli_protocol::Capability::ThinkingLevels, noli_protocol::Capability::SlashCommands, noli_protocol::Capability::Steer, noli_protocol::Capability::FollowUp] {
        capabilities.set(capability, noli_protocol::CapabilityState::Available { detail: "settings lifecycle".into() });
    }
    capabilities
}
fn resumable_agent() -> FakeAgent {
    let agent = FakeAgent::new();
    agent.set_capabilities(resumable_capabilities());
    agent
}
fn active_send(agent: &FakeAgent) {
    agent.queue(
        OpKind::Send,
        Reply {
            events: vec![AgentEvent::SessionStatus {
                status: SessionStatus::Running,
            }],
            outcome: Ok(OperationResult::Done).into(),
        },
    );
}
fn stop_without_closing(agent: &FakeAgent) {
    agent.queue(
        OpKind::Stop,
        Reply {
            events: vec![AgentEvent::SessionStatus {
                status: SessionStatus::Stopped,
            }],
            outcome: Ok(OperationResult::Done).into(),
        },
    );
    agent.queue_result(
        OpKind::Resume,
        Ok(OperationResult::Started {
            session: noli_protocol::NativeSessionId::new(FakeAgent::SESSION_ID),
            handle: noli_protocol::ResumeHandle(
                serde_json::json!({"session": FakeAgent::SESSION_ID}),
            ),
            capabilities: resumable_capabilities(),
        }),
    );
}
#[tokio::test]
async fn model_selection_applies_asynchronously_before_next_send() {
    for delivery in [ui::PromptDelivery::Steer, ui::PromptDelivery::FollowUp] {
        let agent = resumable_agent();
        let (_dir, core, runtime, thread) = setup(Some(agent.clone()), Some("test/old".into()));
        active_send(&agent);
        runtime
            .send(
                thread.as_str(),
                "Original work".into(),
                vec![],
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        accepted_effects_finished(&core, &thread).await;
        let binding = core.active_binding(&thread).unwrap().unwrap();
        stop_without_closing(&agent);
        active_send(&agent);
        runtime
            .set_session(thread.as_str(), Some(Some("test/new".into())), None, None, None)
            .await
            .unwrap();
        accepted_effects_finished(&core, &thread).await;
        assert_eq!(
            runtime.live(thread.as_str()).process,
            ui::ProcessState::Live
        );
        assert!(!agent.received().iter().any(|op| matches!(
            op,
            Operation::Interrupt
                | Operation::SetModel { .. }
                | Operation::SetThinking { .. }
        )));
        runtime
            .send(thread.as_str(), "New instruction".into(), vec![], delivery)
            .await
            .unwrap();
        accepted_effects_finished(&core, &thread).await;
        let ops = agent.received();
        let resume = ops.iter().position(|op| matches!(op, Operation::Resume { config, .. } if config.model.as_deref() == Some("test/new"))).unwrap();
        assert!(matches!(&ops[resume - 1], Operation::Stop));
        assert_eq!(ops.iter().filter(|op| matches!(op, Operation::Stop)).count(), 1);
        assert_eq!(ops.iter().filter(|op| matches!(op, Operation::Resume { .. })).count(), 1);
        assert!(matches!(&ops[resume + 1], Operation::Send { text, .. } if text.contains("Continue the work")));
        assert!(match delivery {
            ui::PromptDelivery::Steer => ops.iter().any(|op| matches!(op, Operation::Steer { text, .. } if text == "New instruction")),
            ui::PromptDelivery::FollowUp => ops.iter().any(|op| matches!(op, Operation::FollowUp { text, .. } if text == "New instruction")),
            ui::PromptDelivery::Prompt => unreachable!(),
        });
        assert_eq!(
            core.active_binding(&thread).unwrap().unwrap().id,
            binding.id
        );
        runtime.shutdown().await;
    }
}
#[tokio::test]
async fn permissions_continue_active_work_but_explicit_stop_stays_stopped() {
    let agent = resumable_agent();
    let (_dir, core, runtime, thread) = setup(Some(agent.clone()), None);
    active_send(&agent);
    runtime
        .send(
            thread.as_str(),
            "Original work".into(),
            vec![],
            ui::PromptDelivery::Prompt,
        )
        .await
        .unwrap();
    accepted_effects_finished(&core, &thread).await;
    let binding = core.active_binding(&thread).unwrap().unwrap();
    stop_without_closing(&agent);
    active_send(&agent);
    runtime
        .set_session(
            thread.as_str(),
            None,
            None,
            Some(ui::ApprovalMode::AlwaysAsk),
            None,
        )
        .await
        .unwrap();
    accepted_effects_finished(&core, &thread).await;
    assert!(agent.received().iter().any(|op| matches!(op, Operation::Resume { config, .. } if config.approval == noli_protocol::ApprovalPolicy::AlwaysAsk)));
    assert_eq!(
        core.active_binding(&thread).unwrap().unwrap().id,
        binding.id
    );
    assert_eq!(
        agent
            .received()
            .iter()
            .filter(|op| matches!(op, Operation::Send { .. }))
            .count(),
        2
    );
    stop_without_closing(&agent);
    runtime.interrupt(thread.as_str()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        runtime.live(thread.as_str()).process,
        ui::ProcessState::Exited
    );
    assert_eq!(
        agent
            .received()
            .iter()
            .filter(|op| matches!(op, Operation::Send { .. }))
            .count(),
        2
    );
    runtime
        .set_session(thread.as_str(), None, None, Some(ui::ApprovalMode::Never), None)
        .await
        .unwrap();
    accepted_effects_finished(&core, &thread).await;
    assert_eq!(
        runtime.live(thread.as_str()).process,
        ui::ProcessState::Exited
    );
    runtime.shutdown().await;
}
#[tokio::test]
async fn effort_changes_steer_active_work_without_restarting() {
    let agent = resumable_agent();
    let (_dir, core, runtime, thread) = setup(Some(agent.clone()), Some("noli-openai-responses/reasoning".into()));
    active_send(&agent);
    runtime.send(thread.as_str(), "Original work".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_effects_finished(&core, &thread).await;
    let binding = core.active_binding(&thread).unwrap().unwrap();
    runtime.set_session(thread.as_str(), None, Some("xhigh".into()), None, None).await.unwrap();
    accepted_effects_finished(&core, &thread).await;
    let ops = agent.received();
    let effort = ops.iter().position(|op| matches!(op, Operation::SetThinking { level } if level == "xhigh")).unwrap();
    assert!(matches!(&ops[effort + 1], Operation::Steer { text, .. } if text.contains("xhigh")));
    assert!(!ops.iter().any(|op| matches!(op, Operation::Stop | Operation::Interrupt | Operation::Resume { .. })));
    assert_eq!(core.active_binding(&thread).unwrap().unwrap().id, binding.id);
    assert_eq!(core.thread(&thread).unwrap().settings.thinking.as_deref(), Some("xhigh"));
    runtime.send(thread.as_str(), "Keep going".into(), vec![], ui::PromptDelivery::Steer).await.unwrap();
    accepted_effects_finished(&core, &thread).await;
    assert!(!agent.received().iter().any(|op| matches!(op, Operation::Stop | Operation::Resume { .. })));
    runtime.shutdown().await;
}

#[tokio::test]
async fn effort_change_on_idle_session_does_not_start_work() {
    let agent = resumable_agent();
    let (_dir, core, runtime, thread) = setup(Some(agent.clone()), Some("noli-openai-responses/reasoning".into()));
    runtime.commands(thread.as_str()).await.unwrap();
    runtime.set_session(thread.as_str(), None, Some("xhigh".into()), None, None).await.unwrap();
    accepted_effects_finished(&core, &thread).await;
    assert!(agent.received().iter().any(|op| matches!(op, Operation::SetThinking { level } if level == "xhigh")));
    assert!(!agent.received().iter().any(|op| matches!(op, Operation::Send { .. } | Operation::Steer { .. } | Operation::Stop)));
    runtime.shutdown().await;
}

#[tokio::test]
#[ignore = "starts official OMP with configured credentials"]
async fn official_permission_change_continues_and_effort_steers_live() {
    let model = std::env::var("NOLI_SETTINGS_MODEL").expect("NOLI_SETTINGS_MODEL");
    let (dir, core, runtime, thread) = setup(None, Some(model));
    let outcome = tokio::time::timeout(Duration::from_secs(180), async {
        runtime.send(thread.as_str(), "Authorized lifecycle smoke in a disposable directory. First run bash `touch started; sleep 8`. Then create completed containing SETTINGS_CONTINUED. If interrupted, continue remaining work; avoid repeating the sleep. Do nothing else.".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        while !dir.path().join("started").exists() { tokio::time::sleep(Duration::from_millis(100)).await; }
        let binding = core.active_binding(&thread).unwrap().unwrap();
        runtime.set_session(thread.as_str(), None, Some("high".into()), None, None).await.unwrap();
        assert_eq!(runtime.live(thread.as_str()).process, ui::ProcessState::Live);
        runtime.set_session(thread.as_str(), None, None, Some(ui::ApprovalMode::AgentDefault), None).await.unwrap();
        while !dir.path().join("completed").exists() { tokio::time::sleep(Duration::from_millis(100)).await; }
        assert!(std::fs::read_to_string(dir.path().join("completed")).unwrap().contains("SETTINGS_CONTINUED"));
        assert_eq!(core.active_binding(&thread).unwrap().unwrap().id, binding.id);
        while runtime.summary(thread.as_str()).unwrap().activity != ui::ThreadActivity::Idle { tokio::time::sleep(Duration::from_millis(100)).await; }
        runtime.send(thread.as_str(), "Run bash `touch next-started; sleep 8`, then write next-completed containing EFFORT_SENT. If interrupted continue without repeating sleep.".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        while !dir.path().join("next-started").exists() { tokio::time::sleep(Duration::from_millis(100)).await; }
        runtime.set_session(thread.as_str(), None, Some("medium".into()), None, None).await.unwrap();
        while !dir.path().join("next-completed").exists() { tokio::time::sleep(Duration::from_millis(100)).await; }
        assert!(std::fs::read_to_string(dir.path().join("next-completed")).unwrap().contains("EFFORT_SENT"));
        assert_eq!(runtime.live(thread.as_str()).session.unwrap().thinking.as_deref(), Some("medium"));
        assert_eq!(core.active_binding(&thread).unwrap().unwrap().id, binding.id);
        println!("OFFICIAL_EFFORT_STEER_OK: live effort interjection continued original work");
        println!("OFFICIAL_SETTINGS_CONTINUED: completed original work without user continuation message");
    }).await;
    runtime.shutdown().await;
    outcome.expect("official settings regression timed out");
}

#[tokio::test]
#[ignore = "starts official OMP with configured credentials"]
async fn official_explicit_effort_before_first_prompt_and_resume() {
    let model = std::env::var("NOLI_SETTINGS_MODEL").expect("NOLI_SETTINGS_MODEL");
    let (dir, core, runtime, thread) = setup(None, Some(model));
    std::fs::create_dir(dir.path().join(".omp")).unwrap();
    std::fs::write(dir.path().join(".omp/config.yml"), "defaultThinkingLevel: auto\n").unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(180), async {
        runtime.set_session(thread.as_str(), None, Some("xhigh".into()), None, None).await.unwrap();
        for phase in ["fresh", "resume"] {
            runtime.commands(thread.as_str()).await.unwrap();
            assert_eq!(runtime.live(thread.as_str()).session.unwrap().thinking.as_deref(), Some("xhigh"));
            let binding = core.active_binding(&thread).unwrap().unwrap();
            runtime.send(thread.as_str(), "Reply with exactly ACK. Do not call tools.".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
            loop {
                if core.open_turns(&thread).unwrap().is_empty() && runtime.summary(thread.as_str()).unwrap().activity == ui::ThreadActivity::Idle {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(!core.last_turn_failed(&thread).unwrap());
            assert_eq!(runtime.live(thread.as_str()).session.unwrap().thinking.as_deref(), Some("xhigh"));
            assert_eq!(core.active_binding(&thread).unwrap().unwrap().id, binding.id);
            println!("NOLI_EXPLICIT_EFFORT_{phase}: xhigh before and after completed prompt");
            runtime.stop(thread.as_str()).await.unwrap();
        }
    }).await;
    runtime.shutdown().await;
    outcome.expect("explicit effort regression timed out");
}

#[tokio::test]
async fn saved_context_controls_survive_projection_rebuild_without_starting_a_session() {
    let (_dir, core, runtime, thread) = setup(None, Some("@default".into()));
    let prewalk = ui::gateway::policy::PrewalkOverride {
        enabled: Some(true), target: Some("@slow".into()),
    };
    runtime.set_prewalk(thread.as_str(), Some(prewalk.clone())).await.unwrap();
    runtime.set_auto_compaction(thread.as_str(), Some(false)).await.unwrap();
    runtime.set_extended_context(thread.as_str(), Some(true)).await.unwrap();
    core.rebuild_projections().unwrap();
    let settings = core.thread(&thread).unwrap().settings;
    assert_eq!(settings.prewalk, Some(prewalk));
    assert_eq!((settings.auto_compaction, settings.extended_context), (Some(false), Some(true)));
    assert_eq!(settings.model.as_deref(), Some("@default"));
    assert!(core.active_binding(&thread).unwrap().is_none());
    runtime.set_prewalk(thread.as_str(), Some(ui::gateway::policy::PrewalkOverride {
        enabled: Some(false), target: Some("@slow".into()),
    })).await.unwrap();
    assert_eq!(core.thread(&thread).unwrap().settings.prewalk.unwrap().target.as_deref(), Some("@slow"));
    let error = runtime.set_prewalk(thread.as_str(), Some(ui::gateway::policy::PrewalkOverride {
        enabled: Some(true), target: Some("@slow,@smol".into()),
    })).await.unwrap_err();
    assert!(matches!(error, noli_server::runtime::Failure::Other { code: "prewalk.target", .. }));
    assert_eq!(core.thread(&thread).unwrap().settings.prewalk.unwrap().enabled, Some(false));
    runtime.set_prewalk(thread.as_str(), None).await.unwrap();
    core.rebuild_projections().unwrap();
    assert!(core.thread(&thread).unwrap().settings.prewalk.is_none());
    assert_eq!(core.thread(&thread).unwrap().settings.auto_compaction, Some(false));
    assert!(core.active_binding(&thread).unwrap().is_none());
    runtime.shutdown().await;
}
