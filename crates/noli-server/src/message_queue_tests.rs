use super::*;

fn queue(f: &Fixture) -> ui::MessageQueue {
    f.runtime.core.message_queue(&ThreadId::new(&f.thread)).unwrap()
}

fn sends(f: &Fixture) -> Vec<String> {
    f.agent.inner.received().into_iter().filter_map(|operation| match operation {
        Operation::Send { text, .. } => Some(text), _ => None,
    }).collect()
}

fn new_uuid() -> String { uuid::Uuid::now_v7().to_string() }

async fn add(f: &Fixture, text: &str) -> String {
    let id = f.runtime.queued_add(&f.thread, new_uuid(), text.into(), None, vec![]).await.unwrap().id;
    accepted_effects_finished(f).await;
    id
}

/// A live session that can steer and follow up, with no turn started by Noli.
async fn steerable(f: &Fixture) -> Arc<Supervisor> {
    let mut caps = FakeAgent::default_capabilities();
    for capability in [p::Capability::Resume, p::Capability::BranchFrom, p::Capability::SlashCommands, p::Capability::Steer, p::Capability::FollowUp] {
        caps.set(capability, p::CapabilityState::Available { detail: "queue test".into() });
    }
    f.agent.inner.set_capabilities(caps);
    f.start().await
}

async fn running(f: &Fixture) -> Arc<Supervisor> {
    let sup = steerable(f).await;
    f.agent.inner.queue(OpKind::Send, Reply::result(Ok(OperationResult::Done)));
    f.runtime.send(&f.thread, "active".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_effects_finished(f).await;
    assert!(sup.state.lock().running);
    sup
}

async fn sent(f: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while sends(f).len() < count { tokio::task::yield_now().await; }
        accepted_effects_finished(f).await;
    }).await.unwrap();
}

#[tokio::test]
async fn queued_add_waits_for_completed_turn_and_submits_once_with_prompt_timeline() {
    let f = Fixture::new();
    let sup = running(&f).await;
    let id = add(&f, "next user prompt").await;
    assert_eq!(sends(&f), ["active"]);
    assert_eq!(queue(&f).items[0].id, id);
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    sent(&f, 2).await;
    assert_eq!(sends(&f), ["active", "next user prompt"]);
    assert!(queue(&f).items.is_empty());
    let snapshot = f.runtime.thread_snapshot(&f.thread).unwrap();
    assert!(snapshot.items.iter().any(|item| matches!(&item.body,
        ui::TimelineBody::Prompt { text, .. } if text == "next user prompt")));
    let error = f.runtime.queued_edit(&f.thread, &id, queue(&f).revision, "late edit".into(), None, vec![]).await.unwrap_err();
    assert_eq!(error.to_ui("").code, "queued.gone");
}

#[tokio::test]
async fn queued_edit_move_remove_preserve_order_and_reject_gone_ids() {
    let f = Fixture::new();
    running(&f).await;
    let a = add(&f, "a").await;
    let b = add(&f, "b").await;
    let c = add(&f, "c").await;
    f.runtime.queued_edit(&f.thread, &b, queue(&f).revision, "edited b".into(), None, vec![]).await.unwrap();
    f.runtime.queued_move(&f.thread, &c, queue(&f).revision, Some(a.clone())).await.unwrap();
    assert_eq!(queue(&f).items.iter().map(|item| item.text.as_str()).collect::<Vec<_>>(), ["c", "a", "edited b"]);
    f.runtime.queued_move(&f.thread, &c, queue(&f).revision, None).await.unwrap();
    f.runtime.queued_move(&f.thread, &a, queue(&f).revision, Some(a.clone())).await.unwrap();
    f.runtime.queued_remove(&f.thread, &a, queue(&f).revision).await.unwrap();
    assert_eq!(queue(&f).items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), [b.as_str(), c.as_str()]);
    for error in [
        f.runtime.queued_remove(&f.thread, &a, queue(&f).revision).await.unwrap_err(),
        f.runtime.queued_move(&f.thread, &b, queue(&f).revision, Some(a.clone())).await.unwrap_err(),
        f.runtime.queued_move(&f.thread, &a, queue(&f).revision, None).await.unwrap_err(),
        f.runtime.queued_edit(&f.thread, &a, queue(&f).revision, "gone".into(), None, vec![]).await.unwrap_err(),
    ] { assert_eq!(error.to_ui("").code, "queued.gone"); }
}

#[tokio::test]
async fn queued_failed_turn_holds_until_resume_starts_head() {
    let f = Fixture::new();
    let sup = running(&f).await;
    add(&f, "after failure").await;
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Failed, error: None });
    assert_eq!(queue(&f).held, Some(ui::QueueHold::Failed));
    assert_eq!(sends(&f), ["active"]);
    f.runtime.queued_resume(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["active", "after failure"]);
    assert!(queue(&f).items.is_empty());
    assert_eq!(queue(&f).held, None);
    assert!(queue(&f).revision > 0);
}

#[tokio::test]
async fn queued_prompt_dispatch_failure_holds_the_rest() {
    let f = Fixture::new();
    let sup = running(&f).await;
    add(&f, "rejected").await;
    add(&f, "after rejection").await;
    f.agent.inner.queue_result(OpKind::Send, Err(p::AgentError::Agent { message: "rejected".into() }));
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    sent(&f, 2).await;
    assert_eq!(sends(&f), ["active", "rejected"]);
    let queue = queue(&f);
    assert_eq!(queue.held, Some(ui::QueueHold::Failed));
    assert_eq!(queue.items.iter().map(|item| item.text.as_str()).collect::<Vec<_>>(), ["after rejection"]);
}

#[tokio::test]
async fn queued_stop_holds_before_process_exit_until_resume() {
    let f = Fixture::new();
    running(&f).await;
    add(&f, "after stop").await;
    f.runtime.interrupt(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    assert_eq!(queue(&f).held, Some(ui::QueueHold::Stopped));
    assert_eq!(sends(&f), ["active"]);
    let binding = f.runtime.core.active_binding(&ThreadId::new(&f.thread)).unwrap().unwrap();
    f.agent.inner.queue_result(OpKind::Resume, Ok(OperationResult::Started {
        session: binding.session, handle: binding.handle, capabilities: FakeAgent::default_capabilities(),
    }));
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    f.runtime.queued_resume(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["active", "after stop"]);
    assert!(queue(&f).items.is_empty());
}

#[tokio::test]
async fn queued_steer_is_native_and_idle_steer_falls_back_to_follow_up() {
    let f = Fixture::new();
    let sup = running(&f).await;
    let id = add(&f, "native steer").await;
    f.runtime.queued_steer(&f.thread, &id, queue(&f).revision, new_uuid()).await.unwrap();
    accepted_effects_finished(&f).await;
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Steer { text, .. } if text == "native steer")));
    assert!(queue(&f).items.is_empty());
    let retained = add(&f, "promoted while idle").await;
    f.runtime.hold_message_queue(&f.thread, ui::QueueHold::Stopped).unwrap();
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    // Issue #251: no turn is running at this instant, so "Send now" falls back
    // to a native follow-up instead of stranding the item with an error.
    let turn = new_uuid();
    f.runtime.queued_steer(&f.thread, &retained, queue(&f).revision, turn.clone()).await.unwrap();
    accepted_effects_finished(&f).await;
    let operations = f.agent.inner.received();
    assert!(operations.iter().any(|operation| matches!(operation, Operation::FollowUp { text, .. } if text == "promoted while idle")));
    assert!(!operations.iter().any(|operation| matches!(operation, Operation::Steer { text, .. } if text == "promoted while idle")));
    assert!(queue(&f).items.is_empty());
    assert_eq!(prompt(&f, &turn), (ui::PromptState::Sent, ui::PromptDelivery::FollowUp));
    assert!(!f.runtime.summary(&f.thread).unwrap().needs_attention);
}

/// A steer of an older queued message accepted after Mark done is the
/// user's newer input: Mark done's Stop is skipped and the steer delivered.
#[tokio::test]
async fn queued_steer_after_mark_done_keeps_the_turn() {
    let f = Fixture::new();
    let sup = running(&f).await;
    let id = add(&f, "steer after done").await;
    let action = sup.action.clone().lock_owned().await;
    f.runtime.execute(ui::UiCommand::ThreadsSettle { thread_id: f.thread.clone() }).await.unwrap();
    f.runtime.queued_steer(&f.thread, &id, queue(&f).revision, new_uuid()).await.unwrap();
    drop(action);
    accepted_effects_finished(&f).await;
    let operations = f.agent.inner.received();
    assert!(operations.iter().any(|operation| matches!(operation, Operation::Steer { text, .. } if text == "steer after done")));
    assert!(!operations.iter().any(|operation| matches!(operation, Operation::Stop)), "the steer keeps the turn");
    assert_eq!(f.runtime.live(&f.thread).process, ui::ProcessState::Live);
}

#[tokio::test]
async fn queued_add_while_idle_starts_immediately_including_a_cold_process() {
    for live in [false, true] {
        let f = Fixture::new();
        if live { f.start().await; }
        add(&f, "idle prompt").await;
        assert_eq!(sends(&f), ["idle prompt"]);
        assert!(queue(&f).items.is_empty());
        assert_eq!(queue(&f).held, None);
        assert!(queue(&f).revision > 0);
    }
}

#[tokio::test]
async fn queued_restart_reopens_database_with_order_and_restarted_hold() {
    let f = Fixture::persistent();
    running(&f).await;
    let a = add(&f, "a").await;
    let b = add(&f, "b").await;
    f.runtime.queued_move(&f.thread, &b, queue(&f).revision, Some(a.clone())).await.unwrap();
    let reopened = Arc::new(Core::open(&f._dir.path().join("attachments.db")).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let next = Fixture::with_core(dir, reopened);
    next.runtime.start();
    let retained = next.runtime.core.message_queue(&ThreadId::new(&f.thread)).unwrap();
    assert_eq!(retained.held, Some(ui::QueueHold::Restarted));
    assert_eq!(retained.items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), [b.as_str(), a.as_str()]);
    assert!(sends(&next).is_empty());
}

#[tokio::test]
async fn queued_unexpected_process_exit_holds_failed() {
    let f = Fixture::new();
    let sup = running(&f).await;
    add(&f, "after exit").await;
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Failed });
    assert_eq!(queue(&f).held, Some(ui::QueueHold::Failed));
    assert_eq!(sends(&f), ["active"]);
}

#[tokio::test]
async fn queued_checkout_release_retries_head_without_losing_it() {
    let f = Fixture::new();
    f.start().await;
    f.runtime.reserve(&f.other).unwrap();
    add(&f, "waiting for checkout").await;
    assert_eq!(queue(&f).items.len(), 1);
    assert!(sends(&f).is_empty());
    f.runtime.release(&f.other);
    sent(&f, 1).await;
    assert_eq!(sends(&f), ["waiting for checkout"]);
    assert!(queue(&f).items.is_empty());
}

#[tokio::test]
async fn queued_validation_matches_send_and_rejects_without_mutating() {
    let f = Fixture::new();
    running(&f).await;
    for (text, source) in [(String::new(), None), ("prompt".into(), Some("different".into()))] {
        let send = f.runtime.send_context(&f.thread, new_uuid(), text.clone(), source.clone(), vec![], ui::PromptDelivery::Prompt).await.unwrap_err();
        let queued = f.runtime.queued_add(&f.thread, new_uuid(), text, source, vec![]).await.unwrap_err();
        assert_eq!(send.to_ui("test").code, queued.to_ui("test").code);
    }
    assert!(queue(&f).items.is_empty());
}

#[tokio::test]
async fn accept_then_execute_queued_commands_do_not_wait_for_launch() {
    let f = Fixture::new();
    let launch = f.agent.gate(OpKind::Start);
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    let first = tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_add(&f.thread, new_uuid(), "first".into(), None, vec![])).await.unwrap().unwrap();
    notified(&launch.entered).await;
    let second = tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_add(&f.thread, new_uuid(), "second".into(), None, vec![])).await.unwrap().unwrap();
    let third = tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_add(&f.thread, new_uuid(), "third".into(), None, vec![])).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_edit(&f.thread, &second.id, queue(&f).revision, "edited second".into(), None, vec![])).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_move(&f.thread, &third.id, queue(&f).revision, Some(second.id.clone()))).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_edit(&f.thread, &first.id, queue(&f).revision, "edited first".into(), None, vec![])).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_remove(&f.thread, &third.id, queue(&f).revision)).await.unwrap().unwrap();
    assert_eq!(queue(&f).items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), [first.id.as_str(), second.id.as_str()]);
    assert!(sends(&f).is_empty());
    launch.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["edited first"]);
    let sup = f.runtime.supervisor(&f.thread);
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    sent(&f, 2).await;
    assert_eq!(sends(&f), ["edited first", "edited second"]);
}

#[tokio::test]
async fn accept_then_execute_queued_steer_returns_before_dispatch() {
    let f = Fixture::new();
    running(&f).await;
    let id = add(&f, "steer now").await;
    let dispatch = f.agent.gate(OpKind::Steer);
    let accepted = tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_steer(&f.thread, &id, queue(&f).revision, new_uuid())).await.unwrap().unwrap();
    notified(&dispatch.entered).await;
    assert!(!f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Steer { .. })));
    dispatch.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert!(queue(&f).items.is_empty());
    assert!(f.runtime.thread_snapshot(&f.thread).unwrap().items.iter().any(|item| item.turn_id.as_deref() == Some(&accepted.turn_id)));
}

#[tokio::test]
async fn accept_then_execute_queued_resume_returns_before_dispatch_and_preserves_fifo() {
    let f = Fixture::new();
    let sup = running(&f).await;
    add(&f, "first queued").await;
    add(&f, "second queued").await;
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Failed, error: None });
    let dispatch = f.agent.gate(OpKind::Send);
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_resume(&f.thread)).await.unwrap().unwrap();
    notified(&dispatch.entered).await;
    assert_eq!(sends(&f), ["active"]);
    dispatch.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["active", "first queued"]);
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    sent(&f, 3).await;
    assert_eq!(sends(&f), ["active", "first queued", "second queued"]);
}

#[tokio::test]
async fn queued_messages_wait_until_both_native_queues_are_empty() {
    let f = Fixture::new();
    let sup = running(&f).await;
    add(&f, "server queue head").await;
    f.event(&sup, AgentEvent::QueueUpdated { steering: vec!["native steer".into()], follow_up: vec!["native follow-up".into()] });
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["active"]);
    f.event(&sup, AgentEvent::QueueUpdated { steering: vec![], follow_up: vec!["native follow-up".into()] });
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["active"]);
    f.event(&sup, AgentEvent::QueueUpdated { steering: vec![], follow_up: vec![] });
    sent(&f, 2).await;
    assert_eq!(sends(&f), ["active", "server queue head"]);
}

#[tokio::test]
async fn accept_then_execute_stop_preempts_cold_launch_and_holds_pending_prompts() {
    let f = Fixture::new();
    let launch = f.agent.gate(OpKind::Start);
    let pending = f.runtime.send(&f.thread, "original pending prompt".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    notified(&launch.entered).await;
    tokio::time::timeout(Duration::from_millis(250), f.runtime.interrupt(&f.thread)).await.unwrap().unwrap();
    accepted_effects_finished(&f).await;
    assert!(sends(&f).is_empty());
    assert_eq!(queue(&f).held, Some(ui::QueueHold::Stopped));
    assert!(queue(&f).items.is_empty(), "the held first prompt still exposes Resume without queued follow-ups");
    assert!(f.runtime.core.accepted_effect_held(&ThreadId::new(&f.thread), &pending.turn_id).unwrap());
    assert!(f.runtime.thread_snapshot(&f.thread).unwrap().items.iter().any(|item|
        item.turn_id.as_deref() == Some(&pending.turn_id)
            && matches!(&item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Pending, text, .. } if text == "original pending prompt")));
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)));
    // The cancelled launch must not need its gate released before Stop finishes.
    assert_eq!(launch.release.available_permits(), 0);
    f.runtime.queued_add(&f.thread, new_uuid(), "queued after pending".into(), None, vec![]).await.unwrap();
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    f.runtime.queued_resume(&f.thread).await.unwrap();
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["original pending prompt"]);
    assert!(!f.runtime.core.accepted_effect_held(&ThreadId::new(&f.thread), &pending.turn_id).unwrap());
    let sup = f.runtime.supervisor(&f.thread);
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    sent(&f, 2).await;
    assert_eq!(sends(&f), ["original pending prompt", "queued after pending"]);
}

#[tokio::test]
async fn accept_then_execute_stop_reaches_native_while_prompt_dispatch_is_gated() {
    let f = Fixture::new();
    f.start().await;
    let dispatch = f.agent.gate(OpKind::Send);
    f.agent.inner.queue_result(OpKind::Send, Err(p::AgentError::Conflict { message: "stopped before admission".into() }));
    f.runtime.send(&f.thread, "in-flight prompt".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    notified(&dispatch.entered).await;
    f.runtime.queued_add(&f.thread, new_uuid(), "held after stop".into(), None, vec![]).await.unwrap();
    tokio::time::timeout(Duration::from_millis(250), f.runtime.stop(&f.thread)).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Stop)) { tokio::task::yield_now().await; }
    }).await.unwrap();
    assert_eq!(dispatch.release.available_permits(), 0);
    assert_eq!(queue(&f).held, Some(ui::QueueHold::Stopped));
    dispatch.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(queue(&f).items[0].text, "held after stop");
}

#[tokio::test]
async fn accept_then_execute_immediate_resume_waits_for_cold_stop_without_losing_prompt() {
    let f = Fixture::new();
    let launch = f.agent.gate(OpKind::Start);
    let stop = f.agent.gate(OpKind::Stop);
    let pending = f.runtime.send(&f.thread, "resume original prompt".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    notified(&launch.entered).await;
    f.runtime.stop(&f.thread).await.unwrap();
    tokio::time::timeout(Duration::from_millis(250), f.runtime.queued_resume(&f.thread)).await.unwrap().unwrap();
    notified(&stop.entered).await;
    assert!(sends(&f).is_empty());
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    stop.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["resume original prompt"]);
    assert!(f.runtime.thread_snapshot(&f.thread).unwrap().items.iter().any(|item|
        item.turn_id.as_deref() == Some(&pending.turn_id)
            && matches!(&item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Sent, .. })));
}

#[tokio::test]
async fn accept_then_execute_cancel_pending_send_and_steer_never_uses_text_removal() {
    for delivery in [ui::PromptDelivery::Prompt, ui::PromptDelivery::Steer, ui::PromptDelivery::FollowUp] {
        let f = Fixture::new();
        let sup = if delivery == ui::PromptDelivery::Prompt { f.start().await } else { running(&f).await };
        let action = sup.action.clone().lock_owned().await;
        let turn_id = uuid::Uuid::new_v4().to_string();
        let accepted = f.runtime.send_context(&f.thread, turn_id.clone(), "cancel before landing".into(), None, vec![], delivery).await.unwrap();
        assert_eq!(accepted.turn_id, turn_id);
        let item = f.runtime.core.timeline_item(&ThreadId::new(&f.thread), &format!("turn:{turn_id}")).unwrap().unwrap();
        assert!(matches!(item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Pending, .. }));
        if delivery == ui::PromptDelivery::Prompt {
            assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Starting);
        }
        let result = tokio::time::timeout(Duration::from_millis(250), f.runtime.cancel_turn(&f.thread, &turn_id)).await.unwrap().unwrap();
        assert_eq!(result.status, ui::TurnCancelStatus::Cancelled);
        assert_eq!(f.runtime.cancel_turn(&f.thread, &turn_id).await.unwrap().status, ui::TurnCancelStatus::Cancelled);
        if delivery == ui::PromptDelivery::Prompt {
            assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Idle,
                "cancelling the last pending prompt clears accepted-start activity before action is released");
        }
        drop(action);
        accepted_effects_finished(&f).await;
        if delivery == ui::PromptDelivery::Prompt {
            assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Idle);
        }
        assert!(!f.agent.inner.received().iter().any(|operation| match operation {
            Operation::Send { text, .. } | Operation::Steer { text, .. } | Operation::FollowUp { text, .. } => text == "cancel before landing",
            _ => false,
        }));
        assert!(f.runtime.live(&f.thread).queue.steering.is_empty());
        assert!(f.runtime.live(&f.thread).queue.follow_up.is_empty());
    }
}

#[tokio::test]
async fn accept_then_execute_cancel_during_cold_launch_returns_before_native_start() {
    let f = Fixture::new();
    let launch = f.agent.gate(OpKind::Start);
    let accepted = f.runtime.send(&f.thread, "never admit this".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    notified(&launch.entered).await;
    let result = tokio::time::timeout(Duration::from_millis(250), f.runtime.cancel_turn(&f.thread, &accepted.turn_id)).await.unwrap().unwrap();
    assert_eq!(result.status, ui::TurnCancelStatus::Cancelled);
    assert_eq!(launch.release.available_permits(), 0);
    launch.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert!(sends(&f).is_empty());
    let item = f.runtime.core.timeline_item(&ThreadId::new(&f.thread), &format!("turn:{}", accepted.turn_id)).unwrap().unwrap();
    assert!(matches!(item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Cancelled, .. }));
}

#[tokio::test]
async fn native_transfer_wins_cancel_race_without_false_cancellation() {
    let f = Fixture::new();
    running(&f).await;
    let dispatch = f.agent.gate(OpKind::Steer);
    let accepted = f.runtime.send(&f.thread, "native in flight".into(), vec![], ui::PromptDelivery::Steer).await.unwrap();
    notified(&dispatch.entered).await;
    let result = tokio::time::timeout(Duration::from_millis(250), f.runtime.cancel_turn(&f.thread, &accepted.turn_id)).await.unwrap().unwrap();
    assert_eq!(result.status, ui::TurnCancelStatus::Unknown);
    let item = f.runtime.core.timeline_item(&ThreadId::new(&f.thread), &format!("turn:{}", accepted.turn_id)).unwrap().unwrap();
    assert!(matches!(item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Delivering, .. }));
    dispatch.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(f.runtime.cancel_turn(&f.thread, &accepted.turn_id).await.unwrap().status, ui::TurnCancelStatus::Delivered);
}

#[tokio::test]
async fn accepted_send_and_steer_leave_native_reads_unblocked() {
    for delivery in [ui::PromptDelivery::Prompt, ui::PromptDelivery::Steer] {
        let f = Fixture::new();
        if delivery == ui::PromptDelivery::Prompt { f.start().await; } else { running(&f).await; }
        let gate = f.agent.gate(if delivery == ui::PromptDelivery::Prompt { OpKind::Send } else { OpKind::Steer });
        f.runtime.send(&f.thread, "blocked native admission".into(), vec![], delivery).await.unwrap();
        notified(&gate.entered).await;
        tokio::time::timeout(Duration::from_millis(500), f.runtime.commands(&f.thread)).await
            .expect("a native read must not wait for send/steer completion").unwrap();
        assert_eq!(gate.release.available_permits(), 0);
        gate.release.add_permits(1);
        accepted_effects_finished(&f).await;
    }
}

#[tokio::test]
async fn queue_recovery_releases_action_during_cold_start() {
    let f = Fixture::new();
    let gate = f.agent.gate(OpKind::Start);
    f.runtime.queued_add(&f.thread, new_uuid(), "cold queued prompt".into(), None, vec![]).await.unwrap();
    notified(&gate.entered).await;
    let sup = f.runtime.supervisor(&f.thread);
    drop(tokio::time::timeout(Duration::from_millis(500), sup.action.lock()).await
        .expect("queue recovery must not retain the action lock during startup"));
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    tokio::time::timeout(Duration::from_millis(500), tokio::task::spawn_blocking(move || runtime.thread_snapshot(&thread))).await
        .expect("thread reads must remain available during cold queue startup").unwrap().unwrap();
    assert_eq!(gate.release.available_permits(), 0);
    gate.release.add_permits(1);
    accepted_effects_finished(&f).await;
}

#[tokio::test]
async fn late_native_receipt_cannot_change_replacement_owner_state() {
    let f = Fixture::new();
    let sup = running(&f).await;
    let gate = f.agent.gate(OpKind::Steer);
    f.agent.inner.queue_result(OpKind::Steer, Err(p::AgentError::Transport { message: "old owner receipt lost".into() }));
    f.runtime.send(&f.thread, "old owner steer".into(), vec![], ui::PromptDelivery::Steer).await.unwrap();
    notified(&gate.entered).await;
    {
        let mut state = sup.state.lock();
        state.generation += 1;
        state.binding = Some(BindingId::generate());
        state.admission_unknown = false;
        state.running = true;
    }
    gate.release.add_permits(1);
    accepted_effects_finished(&f).await;
    let state = sup.state.lock();
    assert!(!state.admission_unknown, "a stale receipt must not taint the replacement session");
    assert!(state.running, "a stale receipt must not stop replacement work");
}

#[tokio::test]
async fn queued_steer_claims_once_and_publishes_cancellable_identity_before_dispatch() {
    let f = Fixture::new();
    let sup = running(&f).await;
    let queued = add(&f, "promoted steer").await;
    let action = sup.action.clone().lock_owned().await;
    let turn_id = uuid::Uuid::new_v4().to_string();
    let revision = queue(&f).revision;
    let accepted = f.runtime.queued_steer(&f.thread, &queued, revision, turn_id.clone()).await.unwrap();
    assert_eq!(accepted.turn_id, turn_id);
    assert!(queue(&f).items.is_empty());
    assert!(queue(&f).revision > revision);
    let item = f.runtime.core.timeline_item(&ThreadId::new(&f.thread), &format!("turn:{turn_id}")).unwrap().unwrap();
    assert!(matches!(item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Pending, delivery: ui::PromptDelivery::Steer, .. }));
    assert!(f.runtime.queued_steer(&f.thread, &queued, revision, uuid::Uuid::new_v4().to_string()).await.is_err());
    assert_eq!(f.runtime.cancel_turn(&f.thread, &turn_id).await.unwrap().status, ui::TurnCancelStatus::Cancelled);
    drop(action);
    accepted_effects_finished(&f).await;
    assert!(!f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::Steer { text, .. } if text == "promoted steer")));
}

#[tokio::test]
async fn native_read_cannot_claim_an_admitted_prompt_before_its_executor() {
    let f = Fixture::new();
    let sup = f.start().await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    *sup.prompt_admission_gate.lock() = Some((entered.clone(), release.clone()));
    let native = f.agent.gate(OpKind::Send);
    f.runtime.send(&f.thread, "exclusive executor input".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    notified(&entered).await;
    let pending = f.runtime.core.pending_operations(&ThreadId::new(&f.thread)).unwrap();
    assert_eq!(pending.len(), 1);
    tokio::time::timeout(Duration::from_millis(500), f.runtime.commands(&f.thread)).await
        .expect("reads must not claim or wait for an admitted prompt").unwrap();
    assert_eq!(f.runtime.core.pending_operations(&ThreadId::new(&f.thread)).unwrap(), pending);
    assert!(!sup.state.lock().admission_unknown);
    release.add_permits(1);
    notified(&native.entered).await;
    assert!(sup.state.lock().running);
    assert!(!sup.state.lock().admission_unknown);
    native.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["exclusive executor input"]);
    assert!(!sup.state.lock().admission_unknown);
}

/// While another connection holds SQLite's write lock, cold preparation
/// publishes Starting and this test's single runtime thread keeps running
/// other tasks. The lock is held until the test releases it, so the proof
/// is ordering, not elapsed time: a launch that waited on SQLite on the
/// async worker could make no progress until the lock was released (or its
/// busy timeout failed the launch), and the test releases only after it saw
/// that progress.
#[tokio::test]
async fn cold_queue_preparation_database_wait_keeps_the_async_worker_available() {
    let f = Fixture::persistent();
    let path = f._dir.path().join("attachments.db");
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let released = released.clone();
        std::thread::spawn(move || {
            let connection = rusqlite::Connection::open(path).unwrap();
            connection.execute_batch("BEGIN IMMEDIATE").unwrap();
            locked_tx.send(()).unwrap();
            // A hang guard only. Any release is recorded, so progress the
            // test observes after it is never mistaken for progress while held.
            let _ = release_rx.recv_timeout(Duration::from_secs(120));
            released.store(true, Ordering::SeqCst);
            connection.execute_batch("COMMIT").unwrap();
        })
    };
    locked_rx.recv_timeout(Duration::from_secs(120)).unwrap();
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let sup = f.runtime.supervisor(&thread);
    let launch = { let sup = sup.clone(); tokio::spawn(async move { runtime.ensure_live(&thread, &sup).await }) };
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(60), async {
        while sup.state.lock().live.process != ui::ProcessState::Starting { tokio::task::yield_now().await; }
    }).await.expect("cold preparation must publish Starting without blocking its async worker on SQLite");
    // Another task on this runtime thread runs to completion meanwhile.
    tokio::spawn(async {}).await.expect("the async worker must remain available while SQLite is locked");
    assert!(!released.load(Ordering::SeqCst), "the progress happened while SQLite was still locked");
    if launch.is_finished() {
        let outcome = launch.await.unwrap();
        panic!("native launch must still wait for its durable starting state; it ended after {:?} with {:?}", started.elapsed(), outcome.err().map(|error| error.to_ui("test")));
    }
    release_tx.send(()).unwrap();
    launch.await.unwrap().unwrap();
    writer.join().unwrap();
}

/// #274: a writer that outlasts Core's 5 s busy timeout once must not fail a
/// launch that already published Starting; its durable activity write retries
/// with bounded backoff on the blocking pool and succeeds after the release.
#[tokio::test]
async fn cold_launch_survives_a_writer_held_past_the_busy_timeout() {
    let f = Fixture::persistent();
    let path = f._dir.path().join("attachments.db");
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let connection = rusqlite::Connection::open(path).unwrap();
        connection.execute_batch("BEGIN IMMEDIATE").unwrap();
        locked_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(120));
        connection.execute_batch("COMMIT").unwrap();
    });
    locked_rx.recv_timeout(Duration::from_secs(120)).unwrap();
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let sup = f.runtime.supervisor(&thread);
    let launch = { let sup = sup.clone(); tokio::spawn(async move { runtime.ensure_live(&thread, &sup).await }) };
    // Runtime::live also reads Core: polling it can block this async worker
    // behind the busy writer and exhaust the launch's retry budget before release.
    tokio::time::timeout(Duration::from_secs(60), async {
        while sup.state.lock().live.process != ui::ProcessState::Starting { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("cold preparation must publish Starting");
    // Longer than one busy timeout, so the first durable touch fails busy.
    tokio::time::sleep(Duration::from_secs(6)).await;
    if launch.is_finished() {
        panic!("the launch must keep waiting for the writer: {:?}", launch.await.unwrap().err().map(|error| error.to_ui("test")));
    }
    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(60), launch).await.expect("launch after release").unwrap().unwrap();
    writer.join().unwrap();
}

/// #274 review: the launch's busy retry runs outside the publication barrier,
/// and Stop ends it. The writer is held until the test releases it, so a launch
/// that kept `activation` through its retries would hold it for about 30 s, and
/// one that ignored Stop would still be waiting when the short bounds expire.
#[tokio::test]
async fn cold_launch_busy_retry_releases_activation_and_ends_on_stop() {
    let f = Fixture::persistent();
    let path = f._dir.path().join("attachments.db");
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let released = released.clone();
        std::thread::spawn(move || {
            let connection = rusqlite::Connection::open(path).unwrap();
            connection.execute_batch("BEGIN IMMEDIATE").unwrap();
            locked_tx.send(()).unwrap();
            // A hang guard only; a release on its own is recorded.
            let _ = release_rx.recv_timeout(Duration::from_secs(120));
            released.store(true, Ordering::SeqCst);
            connection.execute_batch("COMMIT").unwrap();
        })
    };
    locked_rx.recv_timeout(Duration::from_secs(120)).unwrap();
    let sup = f.runtime.supervisor(&f.thread);
    let stop = sup.launch_cancel.lock().clone();
    let launch = { let (runtime, thread, sup) = (f.runtime.clone(), f.thread.clone(), sup.clone()); tokio::spawn(async move { runtime.ensure_live(&thread, &sup).await }) };
    tokio::time::timeout(Duration::from_secs(60), async {
        while sup.state.lock().live.process != ui::ProcessState::Starting { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("cold preparation must publish Starting");
    // Past one busy timeout, so the launch is in its retry backoff.
    tokio::time::sleep(Duration::from_secs(6)).await;
    drop(tokio::time::timeout(Duration::from_secs(2), sup.activation.write()).await
        .expect("the publication barrier must be free while the launch waits on SQLite"));
    assert!(!launch.is_finished(), "the launch still waits for its durable Starting state");
    stop.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(2), launch).await.expect("Stop must end the busy wait promptly").unwrap();
    assert_eq!(outcome.expect_err("a stopped launch fails").to_ui("test").code, "launch.stopped");
    assert!(!released.load(Ordering::SeqCst), "the launch ended while SQLite was still locked");
    assert!(!sup.state.lock().starting, "a stopped launch no longer claims to be starting");
    release_tx.send(()).unwrap();
    writer.join().unwrap();
}

#[tokio::test]
async fn cold_preparation_is_single_flight_outside_activation_and_action_locks() {
    let f = Fixture::new();
    let sup = f.runtime.supervisor(&f.thread);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    *sup.cold_preparation_gate.lock() = Some((entered.clone(), release.clone()));
    f.runtime.send(&f.thread, "cold single flight".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Starting,
        "durable acceptance must publish Starting before cold preparation or native dispatch");
    notified(&entered).await;
    assert!(sup.preparing.load(Ordering::Acquire));
    assert!(sup.state.lock().admissions > 0, "cleanup must remain excluded");
    assert!(sup.activation.try_write().is_ok(), "filesystem preparation must not retain the publication barrier");
    assert!(sup.action.try_lock().is_ok(), "preparation must not retain the action coordinator");
    let runtime = f.runtime.clone();
    let thread = f.thread.clone();
    let reader = tokio::spawn(async move { runtime.commands(&thread).await });
    release.add_permits(1);
    accepted_effects_finished(&f).await;
    tokio::time::timeout(Duration::from_secs(5), reader).await.unwrap().unwrap().unwrap();
    assert_eq!(f.agent.inner.received().iter().filter(|operation| matches!(operation, Operation::Start { .. } | Operation::Resume { .. })).count(), 1);
    assert_eq!(sends(&f), ["cold single flight"]);
    assert!(!sup.preparing.load(Ordering::Acquire));
}

/// A valid 1×1 PNG: prompt validation decodes attachment bytes.
fn picture(name: &str) -> ui::ImageAttachment {
    ui::ImageAttachment { name: name.into(), mime_type: "image/png".into(),
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aR1sAAAAASUVORK5CYII=".into() }
}

fn prompt(f: &Fixture, turn: &str) -> (ui::PromptState, ui::PromptDelivery) {
    match f.runtime.core.timeline_item(&ThreadId::new(&f.thread), &format!("turn:{turn}")).unwrap().unwrap().body {
        ui::TimelineBody::Prompt { state, delivery, .. } => (state, delivery),
        other => panic!("prompt item expected, got {other:?}"),
    }
}

/// Native consumption of a user message, as OMP records it in history.
fn consumed(entry: &str, text: &str, images: u32) -> AgentEvent {
    AgentEvent::HistoryAppended { entry: p::HistoryEntry {
        id: p::NativeEntryId::new(entry), parent: None, timestamp_ms: None,
        content: p::EntryContent::UserMessage { text: text.into(), images },
    } }
}

fn delivered_texts(f: &Fixture, text: &str) -> usize {
    f.agent.inner.received().iter().filter(|operation| matches!(operation,
        Operation::Send { text: t, .. } | Operation::Steer { text: t, .. } | Operation::FollowUp { text: t, .. } if t == text)).count()
}

fn no_thread_error(f: &Fixture) {
    let summary = f.runtime.summary(&f.thread).unwrap();
    assert!(!summary.needs_attention, "unexpected thread error: {:?}", summary.attention_reason);
}

/// Issue #251: OMP runs turns Noli did not start (IRC, background-job and
/// queued-message wakes). The composer shows them as running; the server must
/// agree. Steers and "Send now" reach that turn, and the queue head waits for
/// it rather than being sent as a prompt OMP refuses as busy.
#[tokio::test]
async fn untracked_native_turn_takes_steers_and_holds_the_queue_until_it_ends() {
    let f = Fixture::new();
    let sup = steerable(&f).await;
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Running });
    assert!(!sup.state.lock().running, "Noli did not start this turn");
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running);
    let queued = f.runtime.queued_add(&f.thread, new_uuid(), "queued during native turn".into(), None, vec![picture("queued.png")]).await.unwrap().id;
    accepted_effects_finished(&f).await;
    assert!(sends(&f).is_empty(), "a plain prompt during a native turn is refused as busy");
    let steer = new_uuid();
    f.runtime.send_context(&f.thread, steer.clone(), "steer the native turn".into(), None, vec![picture("steer.png")], ui::PromptDelivery::Steer).await.unwrap();
    let promoted = add(&f, "send now").await;
    let promoted_turn = new_uuid();
    f.runtime.queued_steer(&f.thread, &promoted, queue(&f).revision, promoted_turn.clone()).await.expect("the native turn accepts Send now");
    accepted_effects_finished(&f).await;
    let operations = f.agent.inner.received();
    assert!(operations.iter().any(|operation| matches!(operation, Operation::Steer { text, images } if text == "steer the native turn" && images.len() == 1)));
    assert!(operations.iter().any(|operation| matches!(operation, Operation::Steer { text, .. } if text == "send now")));
    assert_eq!(prompt(&f, &steer), (ui::PromptState::Sent, ui::PromptDelivery::Steer));
    assert_eq!(prompt(&f, &promoted_turn), (ui::PromptState::Sent, ui::PromptDelivery::Steer));
    assert_eq!(queue(&f).items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), [queued.as_str()]);
    no_thread_error(&f);
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Idle });
    sent(&f, 1).await;
    assert_eq!(sends(&f), ["queued during native turn"]);
    assert!(queue(&f).items.is_empty());
    assert_eq!(prompt(&f, &queued).0, ui::PromptState::Sent);
}

/// Issue #251: a steer whose turn ended before dispatch is delivered as a
/// follow-up (OMP starts it at once when idle), never refused or dropped.
#[tokio::test]
async fn refused_steer_falls_back_to_follow_up_with_its_images() {
    let f = Fixture::new();
    steerable(&f).await;
    let turn = new_uuid();
    f.runtime.send_context(&f.thread, turn.clone(), "too late to steer".into(), None, vec![picture("late.png")], ui::PromptDelivery::Steer).await.unwrap();
    accepted_effects_finished(&f).await;
    let operations = f.agent.inner.received();
    assert!(operations.iter().any(|operation| matches!(operation, Operation::FollowUp { text, images } if text == "too late to steer" && images.len() == 1)));
    assert_eq!(delivered_texts(&f, "too late to steer"), 1);
    assert_eq!(prompt(&f, &turn), (ui::PromptState::Sent, ui::PromptDelivery::FollowUp));
    no_thread_error(&f);
}

/// Issue #251: a direct prompt that meets a native turn Noli did not start is
/// delivered after it as a follow-up, not refused by OMP as busy.
#[tokio::test]
async fn direct_prompt_during_untracked_native_turn_is_delivered_as_follow_up() {
    let f = Fixture::new();
    let sup = steerable(&f).await;
    f.event(&sup, AgentEvent::SessionStatus { status: p::SessionStatus::Running });
    let turn = new_uuid();
    f.runtime.send_context(&f.thread, turn.clone(), "prompt during wake".into(), None, vec![picture("wake.png")], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_effects_finished(&f).await;
    assert!(sends(&f).is_empty(), "a plain prompt during a native turn is refused as busy");
    assert!(f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::FollowUp { text, images } if text == "prompt during wake" && images.len() == 1)));
    assert_eq!(prompt(&f, &turn), (ui::PromptState::Sent, ui::PromptDelivery::FollowUp));
    no_thread_error(&f);
}

/// Issue #251: OMP refusing a prompt (it was busy) means the agent never saw
/// it. That is a visible failure that holds the queue, never "Delivery unknown".
#[tokio::test]
async fn native_busy_refusal_is_a_visible_failure_not_an_unknown_delivery() {
    let f = Fixture::new();
    let sup = running(&f).await;
    let refused = add(&f, "refused as busy").await;
    add(&f, "after refusal").await;
    f.agent.inner.queue_result(OpKind::Send, Err(p::AgentError::Agent {
        message: "Agent is already processing. Use steer() or followUp() to queue messages, or wait for completion.".into(),
    }));
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    sent(&f, 2).await;
    assert_eq!(prompt(&f, &refused).0, ui::PromptState::Failed);
    assert!(!f.runtime.core.thread_events(&ThreadId::new(&f.thread)).unwrap().iter().any(|event|
        matches!(&event.body, noli_core::EventBody::Decided(DecidedEvent::TurnOutcomeUnknown { .. }))));
    assert!(!sup.state.lock().admission_unknown, "an explicit refusal is not an ambiguous admission");
    let held = queue(&f);
    assert_eq!(held.held, Some(ui::QueueHold::Failed));
    assert_eq!(held.items.iter().map(|item| item.text.as_str()).collect::<Vec<_>>(), ["after refusal"]);
}

/// Issue #251: an image steer and an image follow-up whose receipts are lost
/// show "Delivery unknown" without a thread error, then resolve to delivered
/// when native history shows them. Nothing is replayed.
#[tokio::test]
async fn lost_image_receipts_resolve_from_history_without_replay_or_thread_error() {
    let f = Fixture::new();
    let sup = running(&f).await;
    let mut turns = Vec::new();
    for (delivery, kind, text) in [
        (ui::PromptDelivery::Steer, OpKind::Steer, "lost steer with picture"),
        (ui::PromptDelivery::FollowUp, OpKind::FollowUp, "lost follow-up with picture"),
    ] {
        f.agent.inner.queue_result(kind, Err(p::AgentError::Transport { message: "receipt lost during a blocked tool".into() }));
        let turn = new_uuid();
        f.runtime.send_context(&f.thread, turn.clone(), text.into(), None, vec![picture("shot.png")], delivery).await.unwrap();
        accepted_effects_finished(&f).await;
        assert_eq!(prompt(&f, &turn), (ui::PromptState::Unknown, delivery));
        no_thread_error(&f);
        turns.push((turn, text));
    }
    // A genuinely lost receipt stays uncertain and is never replayed.
    f.runtime.wake_message_queue(&f.thread);
    accepted_effects_finished(&f).await;
    for (turn, text) in &turns {
        assert_eq!(prompt(&f, turn).0, ui::PromptState::Unknown);
        assert_eq!(delivered_texts(&f, text), 1);
    }
    assert!(f.runtime.core.pending_operations(&ThreadId::new(&f.thread)).unwrap().is_empty());
    assert!(sup.state.lock().admission_uncertain(), "an unproven admission fences the queue");
    for (index, (turn, text)) in turns.iter().enumerate() {
        f.event(&sup, consumed(&format!("native-user-{index}"), text, 1));
        assert_eq!(prompt(&f, turn).0, ui::PromptState::Sent, "history resolves {text}");
    }
    no_thread_error(&f);
    for (_, text) in &turns { assert_eq!(delivered_texts(&f, text), 1, "{text} is never replayed"); }
    // The resolved receipts no longer fence the queue in this same process:
    // once the running turn ends, the next message advances exactly once.
    assert!(!sup.state.lock().admission_uncertain(), "history released the lost-receipt fences");
    add(&f, "after reconciliation").await;
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    f.event(&sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    sent(&f, 2).await;
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["active", "after reconciliation"]);
    assert!(queue(&f).items.is_empty());
}

/// Issue #251: native history that shows an image steer ends "Delivering…"
/// before its receipt; a receipt lost afterwards never downgrades it.
#[tokio::test]
async fn history_ends_delivering_before_the_receipt_and_a_late_loss_keeps_it_delivered() {
    let f = Fixture::new();
    let sup = running(&f).await;
    let gate = f.agent.gate(OpKind::Steer);
    f.agent.inner.queue_result(OpKind::Steer, Err(p::AgentError::Transport { message: "receipt lost after consumption".into() }));
    let turn = new_uuid();
    f.runtime.send_context(&f.thread, turn.clone(), "steer during wait".into(), None, vec![picture("a.png"), picture("b.png")], ui::PromptDelivery::Steer).await.unwrap();
    notified(&gate.entered).await;
    assert_eq!(prompt(&f, &turn).0, ui::PromptState::Delivering);
    f.event(&sup, consumed("native-steer", "steer during wait", 2));
    assert_eq!(prompt(&f, &turn).0, ui::PromptState::Sent, "correlation clears Delivering while the receipt is outstanding");
    gate.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(prompt(&f, &turn).0, ui::PromptState::Sent);
    no_thread_error(&f);
    assert_eq!(delivered_texts(&f, "steer during wait"), 1);
}

/// Issue #251: a prompt whose receipt was lost resolves when OMP's late turn
/// events carry its turn ID.
#[tokio::test]
async fn late_turn_event_resolves_a_lost_prompt_receipt() {
    let f = Fixture::new();
    let sup = steerable(&f).await;
    f.agent.inner.queue_result(OpKind::Send, Err(p::AgentError::Transport { message: "receipt lost".into() }));
    let turn = new_uuid();
    f.runtime.send_context(&f.thread, turn.clone(), "late receipt prompt".into(), None, vec![picture("p.png")], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_effects_finished(&f).await;
    assert_eq!(prompt(&f, &turn).0, ui::PromptState::Unknown);
    no_thread_error(&f);
    assert_eq!(queue(&f).held, None, "a lost receipt is not a failed turn");
    add(&f, "after the late receipt").await;
    assert_eq!(sends(&f), ["late receipt prompt"], "the unproven admission fences the queue");
    // Unrelated uncertainty (an ambiguous child admission, say) stays fenced
    // when this turn resolves.
    sup.state.lock().admission_unknown = true;
    f.event(&sup, AgentEvent::TurnStarted { turn: Some(p::TurnId::new(&turn)) });
    assert_eq!(prompt(&f, &turn).0, ui::PromptState::Sent);
    assert!(sup.state.lock().uncertain_turns.is_empty());
    assert!(sup.state.lock().admission_uncertain(), "only the resolved turn's fence is released");
    sup.state.lock().admission_unknown = false;
    f.agent.inner.queue_result(OpKind::Send, Ok(OperationResult::Done));
    f.event(&sup, AgentEvent::TurnEnded { turn: Some(p::TurnId::new(&turn)), end: p::TurnEnd::Completed, error: None });
    sent(&f, 2).await;
    accepted_effects_finished(&f).await;
    assert_eq!(sends(&f), ["late receipt prompt", "after the late receipt"], "the queue advances exactly once");
    assert!(queue(&f).items.is_empty());
    no_thread_error(&f);
    assert_eq!(delivered_texts(&f, "late receipt prompt"), 1);
}

/// Issue #251 review: a late TurnStarted for a prompt whose receipt was lost
/// marks the turn running before its fence is released. The checkout stays
/// owned and Idle is never published until the turn ends.
#[tokio::test]
async fn late_turn_started_keeps_the_checkout_and_activity_until_the_turn_ends() {
    let f = Fixture::new();
    let sup = steerable(&f).await;
    f.agent.inner.queue_result(OpKind::Send, Err(p::AgentError::Transport { message: "receipt lost".into() }));
    let turn = new_uuid();
    f.runtime.send_context(&f.thread, turn.clone(), "late start".into(), None, vec![], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_effects_finished(&f).await;
    assert_eq!(prompt(&f, &turn).0, ui::PromptState::Unknown);
    assert!(!sup.state.lock().admission_unknown, "only the turn's own fence holds");
    f.blocked();
    let published = Arc::new(parking_lot::Mutex::new(Vec::new()));
    {
        let (published, sup, thread) = (published.clone(), sup.clone(), ThreadId::new(&f.thread));
        f.runtime.core.set_journal_hook(Arc::new(move |entries: &[noli_core::JournalEntry]| {
            for entry in entries {
                if matches!(entry, noli_core::JournalEntry::Thread { thread_id, .. } if *thread_id == thread) {
                    published.lock().push(sup.state.lock().activity.clone());
                }
            }
        }));
    }
    f.event(&sup, AgentEvent::TurnStarted { turn: Some(p::TurnId::new(&turn)) });
    assert_eq!(prompt(&f, &turn).0, ui::PromptState::Sent);
    assert!(sup.state.lock().uncertain_turns.is_empty(), "the turn event resolved the lost receipt");
    assert!(sup.state.lock().running);
    f.blocked();
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running);
    let while_running = published.lock().clone();
    assert!(!while_running.contains(&ui::ThreadActivity::Idle), "Idle published while the turn runs: {while_running:?}");
    f.event(&sup, AgentEvent::TurnEnded { turn: Some(p::TurnId::new(&turn)), end: p::TurnEnd::Completed, error: None });
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Idle);
    f.released();
    assert_eq!(delivered_texts(&f, "late start"), 1);
}

/// The same ordering when the turn started before its receipt was lost: the
/// lost receipt neither ends the running turn nor releases its checkout.
#[tokio::test]
async fn receipt_lost_after_turn_started_keeps_the_turn_running() {
    let f = Fixture::new();
    let sup = steerable(&f).await;
    let gate = f.agent.gate(OpKind::Send);
    f.agent.inner.queue_result(OpKind::Send, Err(p::AgentError::Transport { message: "receipt lost after start".into() }));
    let turn = new_uuid();
    f.runtime.send_context(&f.thread, turn.clone(), "started first".into(), None, vec![], ui::PromptDelivery::Prompt).await.unwrap();
    notified(&gate.entered).await;
    f.event(&sup, AgentEvent::TurnStarted { turn: Some(p::TurnId::new(&turn)) });
    gate.release.add_permits(1);
    accepted_effects_finished(&f).await;
    assert_eq!(prompt(&f, &turn).0, ui::PromptState::Sent);
    assert!(sup.state.lock().uncertain_turns.is_empty(), "the applied turn start resolved the lost receipt");
    assert!(sup.state.lock().running, "a lost receipt does not end a turn that native reported started");
    f.blocked();
    assert_eq!(f.runtime.summary(&f.thread).unwrap().activity, ui::ThreadActivity::Running);
    f.event(&sup, AgentEvent::TurnEnded { turn: Some(p::TurnId::new(&turn)), end: p::TurnEnd::Completed, error: None });
    f.released();
    no_thread_error(&f);
}

/// Issue #283: the user sent the same text twice while the agent was running
/// and cancelled one copy. A cancel that wins leaves one delivery and a
/// cancelled prompt the transcript omits; a cancel that loses to delivery
/// never reports Cancelled. Raced both ways during a running turn.
#[tokio::test]
async fn cancel_racing_delivery_of_a_duplicate_during_a_running_turn_never_lies() {
    const TEXT: &str = "ok I'm running the new build on mac";
    for hold_executor in [true, false] {
        for _ in 0..if hold_executor { 1 } else { 8 } {
            let f = Fixture::new();
            let sup = running(&f).await;
            let first = new_uuid();
            f.runtime.send_context(&f.thread, first.clone(), TEXT.into(), None, vec![], ui::PromptDelivery::Steer).await.unwrap();
            accepted_effects_finished(&f).await;
            let action = hold_executor.then(|| sup.action.clone());
            let held = match &action { Some(action) => Some(action.clone().lock_owned().await), None => None };
            let second = new_uuid();
            f.runtime.send_context(&f.thread, second.clone(), TEXT.into(), None, vec![], ui::PromptDelivery::Steer).await.unwrap();
            let cancelled = f.runtime.cancel_turn(&f.thread, &second).await.unwrap().status;
            drop(held);
            accepted_effects_finished(&f).await;
            let status = match cancelled {
                // A cancel that lost the race settles to Delivered once the receipt lands.
                ui::TurnCancelStatus::Unknown => f.runtime.cancel_turn(&f.thread, &second).await.unwrap().status,
                status => status,
            };
            let deliveries = delivered_texts(&f, TEXT);
            let shown = f.runtime.thread_snapshot(&f.thread).unwrap().items.iter()
                .any(|item| item.turn_id.as_deref() == Some(second.as_str()));
            assert_eq!(prompt(&f, &first).0, ui::PromptState::Sent);
            match status {
                ui::TurnCancelStatus::Cancelled => {
                    assert_eq!(deliveries, 1, "a cancelled copy never reaches the agent");
                    assert_eq!(prompt(&f, &second).0, ui::PromptState::Cancelled);
                    assert!(!shown, "the transcript omits a cancelled prompt");
                }
                ui::TurnCancelStatus::Delivered => {
                    assert!(!hold_executor, "a held executor cannot deliver before the cancel");
                    assert_eq!(deliveries, 2, "a delivered copy is never reported cancelled");
                    assert_eq!(prompt(&f, &second).0, ui::PromptState::Sent);
                    assert!(shown);
                }
                ui::TurnCancelStatus::Unknown => panic!("the delivered steer must settle"),
            }
            no_thread_error(&f);
        }
    }
}
