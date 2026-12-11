use super::*;
use serde_json::{Value, json};

pub(super) struct FinishState {
    pending: ui::PendingThreadFinish,
    input_epoch: u64,
    acknowledged: bool,
    pub(super) completed: bool,
    /// Requested in a run OMP started itself, outside any Noli-started turn.
    woken: bool,
}

impl Runtime {
    pub(super) fn clear_thread_finish(&self, thread: &str, sup: &Supervisor) -> Result<()> {
        sup.state.lock().finish = None;
        if let Some(pending) = self.core.thread(&ThreadId::new(thread))?.pending_finish {
            self.core.decide(
                &ThreadId::new(thread),
                &[DecidedEvent::ThreadFinishCancelled {
                    request_id: pending.request_id,
                }],
            )?;
        }
        Ok(())
    }

    pub(crate) async fn cancel_thread_finish(
        self: &Arc<Self>,
        thread: &str,
        request_id: &str,
    ) -> Result<ui::ThreadSummary> {
        let sup = self.thread_supervisor(thread)?;
        let _action = sup.action.lock().await;
        if sup
            .state
            .lock()
            .finish
            .as_ref()
            .is_some_and(|finish| finish.pending.request_id == request_id)
        {
            sup.state.lock().finish = None;
        }
        self.core.decide(
            &ThreadId::new(thread),
            &[DecidedEvent::ThreadFinishCancelled {
                request_id: request_id.into(),
            }],
        )?;
        self.summary(thread)
    }

    pub(super) fn consume_thread_control(
        self: &Arc<Self>,
        thread: &str,
        sup: &Supervisor,
        event: &AgentEvent,
    ) -> Result<bool> {
        match event {
            AgentEvent::ThreadControlRequested { request } => {
                if request.tool == model_roles::TOOL {
                    self.consume_model_roles(thread, sup, request);
                    return Ok(true);
                }
                // The adapter verified any subagent requester; defend the tool policy here too.
                if !forge_status::requester_permits(&request.tool, request.requester.as_ref()) {
                    let error = if matches!(request.requester, Some(p::NativeRequester::Advisor)) { forge_status::read_only_requester() }
                        else { Failure::other(ui::ErrorClass::Auth, "thread_control_main_only", "Only the main agent may call this Noli tool.") };
                    let supervisor = self.supervisor(thread);
                    let request = request.clone();
                    tokio::spawn(async move {
                        let _ = supervisor.agent.execute(Operation::ThreadControlReply {
                            result: json!({"status":"error", "error":error.to_ui(&request.id)}),
                            request_id: request.id, session: request.session, is_error: true,
                        }).await;
                    });
                    return Ok(true);
                }
                if request.tool == forge_status::TOOL {
                    self.consume_forge_status(thread, sup, request);
                    return Ok(true);
                }
                if request.tool == "noli_forge_read_v1" {
                    self.consume_forge_read(thread, sup, request);
                    return Ok(true);
                }
                if request.tool == "noli_forge_watch" {
                    self.consume_forge_watch(thread, sup, request);
                    return Ok(true);
                }
                if matches!(request.tool.as_str(), "noli_forge_write_v1" | "noli_forge_write_status_v1") {
                    self.consume_forge_write(thread, sup, request);
                    return Ok(true);
                }
                if request.tool == "noli_forge_resource" {
                    self.consume_forge_resource(thread, sup, request);
                    return Ok(true);
                }
                if request.tool == "noli_attach_file" {
                    self.consume_attachment(thread, sup, request);
                    return Ok(true);
                }
                if request.tool == "noli_thread_read" {
                    self.consume_reference_read(thread, sup, request);
                    return Ok(true);
                }
                if request.tool == "noli_thread_open" {
                    self.consume_thread_open(thread, sup, request);
                    return Ok(true);
                }
                let result = self.accept_thread_control(thread, sup, request);
                let (value, is_error) = match result {
                    Ok(value) => (value, false),
                    Err(error) => (json!({"status":"error","message":error.to_string()}), true),
                };
                let runtime = self.clone();
                let supervisor = self.supervisor(thread);
                let thread = thread.to_owned();
                let request = request.clone();
                tokio::spawn(async move {
                    let result = supervisor
                        .agent
                        .execute(Operation::ThreadControlReply {
                            request_id: request.id.clone(),
                            session: request.session,
                            result: value,
                            is_error,
                        })
                        .await;
                    if !is_error {
                        if result.is_err() {
                            let _ = runtime.cancel_thread_finish(&thread, &request.id).await;
                        } else {
                            let mut state = supervisor.state.lock();
                            if let Some(finish) = state
                                .finish
                                .as_mut()
                                .filter(|finish| finish.pending.request_id == request.id)
                            {
                                finish.acknowledged = true;
                            }
                            drop(state);
                            runtime.wake_thread_finish(&thread);
                        }
                    }
                });
                Ok(true)
            }
            AgentEvent::ThreadControlCancelled {
                request_id,
                session,
            } => {
                let state = sup.state.lock();
                if let Some((owner, generation, cancellation)) = state.attachment_calls.get(request_id)
                    && owner == session && *generation == state.generation {
                    cancellation.cancel();
                }
                if let Some((owner, generation, cancellation)) = state.reference_calls.get(request_id)
                    && owner == session && *generation == state.generation {
                    cancellation.cancel();
                }
                drop(state);
                if let Some((pending,status,_)) = self.core.thread_open_request(&ThreadId::new(thread),request_id)?
                    && status == "pending" && pending.session_id == session.as_str() && pending.generation == sup.state.lock().generation {
                    self.core.decide(&ThreadId::new(thread), &[DecidedEvent::ThreadOpenResolved { request_id: request_id.clone(), created_thread_id: None }])?;
                }
                let matches = sup.state.lock().finish.as_ref().is_some_and(|finish| {
                    finish.pending.request_id == *request_id
                        && finish.pending.session_id == session.as_str()
                });
                if matches {
                    self.clear_thread_finish(thread, sup)?;
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub(super) fn accept_thread_control(
        &self,
        thread: &str,
        sup: &Supervisor,
        request: &p::ThreadControlRequest,
    ) -> Result<Value> {
        let id = ThreadId::new(thread);
        let summary = self.core.thread(&id)?;
        let (binding_id, generation, input_epoch, in_turn) = {
            let state = sup.state.lock();
            if state.live.process != ui::ProcessState::Live || state.starting || state.branching {
                return Err(Failure::conflict(
                    "not_running",
                    "This Noli session is not ready.",
                ));
            }
            (
                state.binding.clone(),
                state.generation,
                state.input_epoch,
                state.native_turn(),
            )
        };
        let binding = self
            .core
            .active_binding(&id)?
            .ok_or_else(|| Failure::conflict("no_binding", "No active Noli session."))?;
        if binding_id.as_ref() != Some(&binding.id) || binding.session != request.session {
            return Err(Failure::conflict(
                "session_changed",
                "The requesting session no longer owns this thread.",
            ));
        }
        let args = request.arguments.as_object().ok_or_else(|| {
            Failure::input("invalid_arguments", "Tool arguments must be an object.")
        })?;
        match request.tool.as_str() {
            "noli_thread_get" if args.is_empty() => Ok(json!({
                "thread":{"id":summary.id,"title":summary.title},
                "currentUserRequest":self.core.latest_user_directive(&id,&binding.id)?.filter(|(_,text)| text.len() <= 65536 && !text.is_empty()).map(|(turn_id,text)| json!({"turn_id":turn_id,"text":text})),
                "pendingThreadOpen":summary.pending_thread_open,
                "lifecycle":{"settled":summary.settlement.settled,"archived":summary.state == ui::ThreadState::Archived},
                "pendingLifecycleRequest":summary.pending_finish.as_ref().map(|pending| json!({"requestId":pending.request_id,"action":pending.action,"status":"pending"})),
                "permittedActions":if summary.state == ui::ThreadState::Archived || summary.settlement.settled { vec![] } else { vec!["settle","archive"] }
            })),
            "noli_thread_finish" if args.len() == 1 => {
                let action: p::ThreadFinishAction =
                    serde_json::from_value(args.get("action").cloned().unwrap_or(Value::Null))
                        .map_err(|_| {
                            Failure::input("invalid_action", "Choose settle or archive.")
                        })?;
                if !in_turn {
                    return Err(Failure::conflict(
                        "no_turn",
                        "Finish must be requested during the owning agent's turn.",
                    ));
                }
                let pending = ui::PendingThreadFinish {
                    request_id: request.id.clone(),
                    action,
                    binding_id: binding.id.to_string(),
                    session_id: request.session.to_string(),
                    generation,
                    requested_ms: crate::reactor::now_ms(),
                };
                let mut state = sup.state.lock();
                if state.input_epoch != input_epoch
                    || state.generation != generation
                    || state.binding.as_ref() != Some(&binding.id)
                    || !state.native_turn()
                {
                    return Err(Failure::conflict(
                        "session_changed",
                        "User input or the owning run changed before scheduling.",
                    ));
                }
                self.core.decide(
                    &id,
                    &[DecidedEvent::ThreadFinishRequested {
                        pending: pending.clone(),
                    }],
                )?;
                state.finish = Some(FinishState {
                    pending,
                    input_epoch,
                    acknowledged: false,
                    completed: false,
                    woken: !state.running,
                });
                Ok(
                    json!({"status":"scheduled","action":action,"requestId":request.id,
                    "message":"Scheduled after your final response and all native work finish. This thread is not closed yet."}),
                )
            }
            _ => Err(Failure::input(
                "invalid_arguments",
                "Unknown tool or unsupported arguments; tools affect only the current thread.",
            )),
        }
    }

    pub(super) fn observe_thread_finish(
        &self,
        thread: &str,
        sup: &Supervisor,
        event: &AgentEvent,
    ) -> Result<()> {
        match event {
            AgentEvent::TurnEnded {
                end: p::TurnEnd::Completed,
                ..
            } => {
                if let Some(finish) = sup.state.lock().finish.as_mut() {
                    finish.completed = true;
                }
            }
            // A run OMP started itself (IRC, background-job or queued-message
            // wake) has no TurnEnded: its terminal `agent_end` reports how it
            // ended. So does a run resuming a Noli-started turn that already
            // ended. Pauses decide nothing: OMP retries and recovers inside the
            // run. While Noli's turn runs, its TurnEnded decides instead.
            AgentEvent::Ext {
                ext: p::ExtEvent::OmpRunEnded { terminal, succeeded },
            } => {
                let mut state = sup.state.lock();
                if !terminal || state.running || state.finish.is_none() {
                    return Ok(());
                }
                if *succeeded {
                    if let Some(finish) = state.finish.as_mut() {
                        finish.completed = true;
                    }
                } else {
                    drop(state);
                    self.clear_thread_finish(thread, sup)?;
                }
            }
            AgentEvent::TurnEnded { .. }
            | AgentEvent::BindingCreated { .. }
            | AgentEvent::SessionStatus {
                status: p::SessionStatus::Stopped | p::SessionStatus::Failed,
            } => {
                self.clear_thread_finish(thread, sup)?;
            }
            // Only inside a Noli-started turn: outside one, the run's terminal
            // end decides, since OMP retries and recovers after a persisted
            // error or abort.
            AgentEvent::HistoryAppended { entry }
                if matches!(
                    &entry.content,
                    p::EntryContent::AssistantMessage {
                        stop: Some(p::StopReason::Error | p::StopReason::Aborted),
                        ..
                    }
                ) && sup.state.lock().running =>
            {
                self.clear_thread_finish(thread, sup)?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn wake_thread_finish(self: &Arc<Self>, thread: &str) {
        let sup = self.supervisor(thread);
        {
            let mut state = sup.state.lock();
            if state.finish_worker || !Self::finish_ready(&state) {
                return;
            }
            state.finish_worker = true;
        }
        let runtime = self.clone();
        let thread = thread.to_owned();
        tokio::spawn(async move {
            let result = runtime.apply_thread_finish(&thread, &sup).await;
            sup.state.lock().finish_worker = false;
            if let Err(error) = result {
                let _ = runtime.clear_thread_finish(&thread, &sup);
                runtime.emit_live(
                    &thread,
                    ui::LiveEvent::Notice {
                        level: ui::NoticeLevel::Error,
                        message: format!("Scheduled thread closure was not applied: {error}"),
                        source: None,
                    },
                );
            }
            runtime.wake_thread_finish(&thread);
        });
    }

    fn finish_ready(state: &Session) -> bool {
        state.live.process == ui::ProcessState::Live
            && !state.busy()
            && state.finish.as_ref().is_some_and(|finish| {
                // `failed` describes the last Noli-started turn, which a finish
                // requested in a later agent-woken run does not belong to.
                (finish.woken || !state.failed)
                    && finish.acknowledged
                    && finish.completed
                    && finish.pending.generation == state.generation
                    && finish.input_epoch == state.input_epoch
                    && state.binding.as_ref().map(BindingId::as_str)
                        == Some(finish.pending.binding_id.as_str())
            })
            && state
                .live
                .session
                .as_ref()
                .and_then(|session| session.native_settlement.as_ref())
                .is_some_and(|settlement| settlement.settled)
    }

    async fn apply_thread_finish(
        self: &Arc<Self>,
        thread: &str,
        sup: &Arc<Supervisor>,
    ) -> Result<()> {
        // Terminals close after the decision (see `close_thread_terminals`);
        // no global gate is held across synchronize or Stop.
        let action = sup.action.lock().await;
        if !Self::finish_ready(&sup.state.lock()) {
            return Ok(());
        }
        self.synchronize(thread, sup).await?;
        if !Self::finish_ready(&sup.state.lock()) {
            return Ok(());
        }
        let pending = self.core.thread(&ThreadId::new(thread))?.pending_finish;
        let Some(pending) = pending else {
            sup.state.lock().finish = None;
            return Ok(());
        };
        if !sup
            .state
            .lock()
            .finish
            .as_ref()
            .is_some_and(|finish| finish.pending == pending)
        {
            return Ok(());
        }
        // Final history and authoritative state have crossed the consumed stream barrier.
        // Remove the request before Stop: exit cancellation must not leave it resumable.
        self.clear_thread_finish(thread, sup)?;
        self.queue_action(thread, sup, Operation::Stop, true, Vec::new())
            .await?;
        let event = match pending.action {
            p::ThreadFinishAction::Settle => DecidedEvent::ThreadSettled {
                reason: ui::SettleReason::Manual,
            },
            p::ThreadFinishAction::Archive => DecidedEvent::ThreadArchived,
        };
        self.core.decide(&ThreadId::new(thread), &[event])?;
        drop(action);
        if pending.action == p::ThreadFinishAction::Archive {
            drop(self.close_thread_terminals(thread));
        }
        Ok(())
    }
}
