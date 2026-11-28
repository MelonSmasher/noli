#![allow(clippy::unwrap_used)]
use noli_core::{CommandId, Core, DecidedEvent, ThreadId};
use noli_ui_api::{ApprovalMode, AutoModelDecision, ThreadSettings, Workspace, WorkspaceKind};
fn apply(core: &Core, thread: &ThreadId, event: DecidedEvent) -> Result<noli_core::CommandOutcome, noli_core::CoreError> {
    core.apply(Some(thread), &CommandId::generate(), vec![event], vec![])
}
fn create(core: &Core, selected: &str) -> ThreadId {
    let id=ThreadId::generate();
    apply(core,&id,DecidedEvent::ThreadCreated { project_id:None,title:"Auto qualification".into(),workspace:Workspace {kind:WorkspaceKind::Temporary,path:"/tmp/auto-qualification".into(),branch:None,base:None},settings:ThreadSettings { approval:ApprovalMode::Never,model:Some(selected.into()),thinking:Some("auto".into()),profile:None, auto_compaction: None, extended_context: None, prewalk:None }}).unwrap();
    id
}
fn choice() -> AutoModelDecision { AutoModelDecision {model:"noli-anthropic/selected".into(),thinking:"high".into(),reason:"Best eligible intelligence/cost tradeoff for this task.".into(),snapshot_id:Some("signed-qualification".into()),policy_revision:7,selected_ms:1,benchmark_backed:true,record_id:Some("selected-high".into()),data:None,selection_status:"selected".into(),frontier:None} }
#[test]
fn auto_model_choice_is_atomic_durable_and_preserves_original_provenance_after_manual_change() {
    let dir=tempfile::tempdir().unwrap();let path=dir.path().join("core.db");let core=Core::open(&path).unwrap();let id=create(&core,"auto");
    apply(&core,&id,DecidedEvent::ThreadAutoModelSelected {decision:choice()}).unwrap();
    let selected=core.thread(&id).unwrap();assert_eq!(selected.settings.model.as_deref(),Some("noli-anthropic/selected"));assert_eq!(selected.settings.thinking.as_deref(),Some("high"));assert_eq!(selected.presentation.auto_model,Some(choice()));
    assert!(apply(&core,&id,DecidedEvent::ThreadAutoModelSelected {decision:choice()}).is_err());
    let mut settings=selected.settings;settings.model=Some("noli-codex/manual".into());
    apply(&core,&id,DecidedEvent::ThreadSettingsChanged {settings}).unwrap();drop(core);
    let core=Core::open(&path).unwrap();core.rebuild_projections().unwrap();let reloaded=core.thread(&id).unwrap();assert_eq!(reloaded.settings.model.as_deref(),Some("noli-codex/manual"));assert_eq!(reloaded.presentation.auto_model,Some(choice()));
}
#[test]
fn auto_model_manual_selection_cannot_be_overwritten() {
    let core=Core::open_in_memory().unwrap();let id=create(&core,"noli-anthropic/manual");let before=core.thread(&id).unwrap();assert!(apply(&core,&id,DecidedEvent::ThreadAutoModelSelected {decision:choice()}).is_err());assert_eq!(core.thread(&id).unwrap(),before);
}
#[test]
fn recorded_auto_selection_keeps_a_newer_saved_choice_in_one_transaction() {
    let core=Core::open_in_memory().unwrap();
    // Unchanged since the send read them: the selection applies directly.
    let id=create(&core,"auto");let requested=core.thread(&id).unwrap().settings;
    core.record_auto_model_selection(&id,&requested,&choice()).unwrap();
    let summary=core.thread(&id).unwrap();assert_eq!(summary.settings.model.as_deref(),Some("noli-anthropic/selected"));assert_eq!(summary.settings.thinking.as_deref(),Some("high"));assert_eq!(summary.presentation.auto_model,Some(choice()));
    // A later still-Auto choice keeps its other fields and adopts the selection.
    let id=create(&core,"auto");let requested=core.thread(&id).unwrap().settings;
    let mut later=requested.clone();later.approval=ApprovalMode::AgentDefault;later.profile=Some("work".into());
    apply(&core,&id,DecidedEvent::ThreadSettingsChanged {settings:later.clone()}).unwrap();
    core.record_auto_model_selection(&id,&requested,&choice()).unwrap();
    let summary=core.thread(&id).unwrap();later.model=Some("noli-anthropic/selected".into());later.thinking=Some("high".into());
    assert_eq!(summary.settings,later);assert_eq!(summary.presentation.auto_model,Some(choice()));
    // A later manual choice survives; the selection is still recorded for the send.
    let id=create(&core,"auto");let requested=core.thread(&id).unwrap().settings;
    let mut manual=requested.clone();manual.model=Some("noli-codex/manual".into());manual.thinking=Some("low".into());
    apply(&core,&id,DecidedEvent::ThreadSettingsChanged {settings:manual.clone()}).unwrap();
    core.record_auto_model_selection(&id,&requested,&choice()).unwrap();
    let summary=core.thread(&id).unwrap();assert_eq!(summary.settings,manual);assert_eq!(summary.presentation.auto_model,Some(choice()));
    // A rejected selection rolls back the temporary restore with it.
    let events=core.thread_events(&id).unwrap();
    assert!(core.record_auto_model_selection(&id,&requested,&choice()).is_err());
    assert_eq!(core.thread(&id).unwrap(),summary);assert_eq!(core.thread_events(&id).unwrap(),events);
}
#[test]
fn conditional_settings_decision_applies_only_to_the_expected_settings() {
    let core=Core::open_in_memory().unwrap();let id=create(&core,"noli-anthropic/manual");
    let expected=core.thread(&id).unwrap().settings;
    let mut stale=expected.clone();stale.profile=Some("stale".into());
    let events=core.thread_events(&id).unwrap();
    // Unchanged settings and a stale expectation write nothing.
    core.decide_thread_settings_if_current(&id,&expected,&expected).unwrap();
    core.decide_thread_settings_if_current(&id,&stale,&stale).unwrap();
    assert_eq!(core.thread(&id).unwrap().settings,expected);assert_eq!(core.thread_events(&id).unwrap(),events);
    // Racing writers that read the same settings: exactly one wins.
    let gate=std::sync::Barrier::new(8);
    let candidates:Vec<ThreadSettings>=(0..8).map(|index|{let mut settings=expected.clone();settings.profile=Some(format!("writer-{index}"));settings}).collect();
    std::thread::scope(|scope|{for settings in &candidates{let (core,id,expected,gate)=(&core,&id,&expected,&gate);scope.spawn(move||{gate.wait();core.decide_thread_settings_if_current(id,expected,settings).unwrap();});}});
    let winner=core.thread(&id).unwrap().settings;assert!(candidates.contains(&winner));
    assert_eq!(core.thread_events(&id).unwrap().len(),events.len()+1);
}

#[test]
fn generated_title_is_conditional_and_manual_ownership_wins() {
    let core = Core::open_in_memory().unwrap();
    let id = create(&core, "noli-anthropic/manual");
    let original = core.thread(&id).unwrap().title;
    let before = core.thread_events(&id).unwrap();
    // A manual rename to the same text still suppresses the automatic title.
    core.rename_generated_thread_title(&id, &original, "Generated".into(), || false).unwrap();
    assert_eq!(core.thread_events(&id).unwrap(), before);
    let gate = std::sync::Barrier::new(8);
    let titles: Vec<String> = (0..8).map(|index| format!("Generated {index}")).collect();
    std::thread::scope(|scope| {
        for title in &titles {
            let (core, id, original, gate) = (&core, &id, &original, &gate);
            scope.spawn(move || {
                gate.wait();
                core.rename_generated_thread_title(id, original, title.clone(), || true).unwrap();
            });
        }
    });
    assert!(titles.contains(&core.thread(&id).unwrap().title));
    assert_eq!(core.thread_events(&id).unwrap().len(), before.len() + 1);
    apply(&core, &id, DecidedEvent::ThreadArchived).unwrap();
    let archived = core.thread(&id).unwrap();
    let before = core.thread_events(&id).unwrap();
    core.rename_generated_thread_title(&id, &archived.title, "Too late".into(), || true).unwrap();
    assert_eq!(core.thread(&id).unwrap(), archived);
    assert_eq!(core.thread_events(&id).unwrap(), before);
}
