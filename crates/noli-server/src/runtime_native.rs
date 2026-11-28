//! Live native actions reuse the outbox and binding-created event barrier.
use super::*;

#[derive(serde::Deserialize)]
struct NativeBindingChange {
    session: p::NativeSessionId,
    handle: p::ResumeHandle,
    editor_text: Option<String>,
}
impl Runtime {
    pub async fn native_session(self: &Arc<Self>, thread: &str, action: p::NativeSessionAction) -> Result<serde_json::Value> {
        if let p::NativeSessionAction::Branch { entry } = action {
            return serde_json::to_value(self.branch(thread, entry.to_string()).await?).map_err(|e| Failure::internal("native.result", e.to_string()));
        }
        match &action {
            p::NativeSessionAction::Compact { instructions } => {
                self.maintenance(thread, Operation::Compact { instructions: instructions.clone() }).await?;
                return Ok(serde_json::Value::Null);
            }
            p::NativeSessionAction::Handoff { instructions } => {
                self.maintenance(thread, Operation::Handoff { instructions: instructions.clone() }).await?;
                return Ok(serde_json::Value::Null);
            }
            _ => {}
        }
        let runtime = self.clone();
        let thread = thread.to_owned();
        // Once admitted, transport cancellation cannot leave a native switch unreconciled.
        tokio::spawn(async move { runtime.native_session_admitted(&thread, action).await })
            .await.map_err(|_| Failure::internal("native.task", "Native action worker stopped."))?
    }
    async fn native_session_admitted(self: &Arc<Self>, thread: &str, action: p::NativeSessionAction) -> Result<serde_json::Value> {
        let sup = self.thread_supervisor(thread)?;
        let mut action_lock = Some(Self::lock_settled(&sup).await);
        // Set once the switch releases the action lock; dropped after cleanup.
        let mut settlement = None;
        let summary = self.core.thread(&ThreadId::new(thread))?;
        if summary.state == ui::ThreadState::Archived { return Err(Failure::conflict("thread_archived", "This thread is archived.")); }
        // External switching must not bypass workspace ownership or open an arbitrary file.
        if let p::NativeSessionAction::SwitchSession { session_path } | p::NativeSessionAction::OpenSession { session_dir: session_path } = &action {
            let root = self.omp_setup.managed.profile_paths(summary.settings.profile.as_deref().unwrap_or("default")).map_err(|message| Failure::input("native.profile", message))?.agent_dir;
            let path = std::fs::canonicalize(session_path).map_err(|_| Failure::input("native.session", "The selected native session is unavailable."))?;
            let root = std::fs::canonicalize(root).map_err(|_| Failure::input("native.profile", "The private profile is unavailable."))?;
            if !path.starts_with(&root) { return Err(Failure::input("native.session", "Select a native session in this thread’s private profile.")); }
        }
        self.ensure_live(thread, &sup).await?;
        self.synchronize(thread, &sup).await?;
        if !action.changes_binding() && !matches!(action, p::NativeSessionAction::NavigateTree { .. }) {
            let _checkout = self.hold_checkout(thread, &sup)?;
            let result = if matches!(action, p::NativeSessionAction::MemorySave { .. }) {
                sup.agent.execute(Operation::NativeControl { action }).await?
            } else {
                self.queue_action(thread, &sup, Operation::NativeControl { action }, true, Vec::new()).await?
            };
            self.synchronize(thread, &sup).await?;
            return match result { OperationResult::NativeControl { data } => Ok(data), _ => Err(Failure::internal("native.result", "Unexpected native operation result.")) };
        }
        if sup.state.lock().busy() { return Err(Failure::conflict("turn_running", "Stop or finish all native work before changing sessions.")); }
        let _checkout = self.hold_checkout(thread, &sup)?;
        let current = self.core.active_binding(&ThreadId::new(thread))?.ok_or_else(|| Failure::conflict("no_binding", "The native session is not ready."))?;
        self.reserve(thread)?;
        sup.state.lock().branching = true;
        sup.ownership_changed();
        let result = self.native_switch_reserved(thread, &sup, current, action, &mut action_lock, &mut settlement).await;
        sup.state.lock().branching = false;
        self.release(thread);
        self.refresh_activity(thread, &sup)?;
        result
    }
    async fn native_switch_reserved(
        self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>, current: noli_core::BindingRecord, action: p::NativeSessionAction,
        action_lock: &mut Option<tokio::sync::MutexGuard<'_, ()>>, settlement: &mut Option<SwitchSettlement>,
    ) -> Result<serde_json::Value> {
        let generation = sup.state.lock().generation;
        let mut operation = NewOperation::new(current.id.clone(), Operation::NativeControl { action });
        operation.process_generation = Some(generation);
        let outcome = self.core.apply(Some(&ThreadId::new(thread)), &CommandId::generate(), Vec::new(), vec![operation])?;
        let id = &outcome.operations[0];
        let operation = match self.core.mark_dispatch_started(id, Some(generation))? {
            Claim::Started(operation) => operation.operation,
            Claim::Abandoned(_) => return Err(Failure::conflict("operation_abandoned", "The native process ended.")),
        };
        let activation = sup.activation.write().await;
        let previous_gateway_binding = sup.gateway_binding.lock().clone();
        let next_gateway_binding = BindingId::generate();
        *sup.gateway_binding.lock() = next_gateway_binding.clone();
        let result = sup.agent.execute(operation).await;
        if !matches!(&result, Ok(OperationResult::NativeControl { data }) if !data.get("binding").is_none_or(serde_json::Value::is_null))
        {
            *sup.gateway_binding.lock() = previous_gateway_binding;
        }
        match result {
            Ok(OperationResult::NativeControl { mut data }) => {
                // Decode before committing; malformed identity is an unknown outcome, never replayed.
                let identity = data.get("binding").cloned().unwrap_or(serde_json::Value::Null);
                if identity.is_null() { self.core.complete(id, Ok(()))?; drop(activation); return Ok(data); }
                let change: NativeBindingChange = match serde_json::from_value(identity) {
                    Ok(change) => change,
                    Err(_) => {
                        self.core.outcome_unknown(id, "Native session identity result was invalid.")?;
                        drop(activation);
                        let _ = sup.agent.execute(Operation::Stop).await;
                        return Err(Failure::internal("native.identity", "Native session identity was uncertain; the agent was stopped."));
                    }
                };
                let binding_id = next_gateway_binding;
                self.core.complete_with(
                    id,
                    Ok(()),
                    &[DecidedEvent::BindingActivated {
                        binding_id: binding_id.clone(),
                        session: change.session.clone(),
                        handle: change.handle,
                        parent: Some(current.id),
                        branched_from: None,
                    }],
                )?;
                let switched = sup.switched.notified();
                tokio::pin!(switched);
                switched.as_mut().enable();
                sup.state.lock().pending_switch = Some((change.session, binding_id.clone()));
                drop(activation);
                // The reply still waits for the new binding's events, but the
                // thread's action lock does not: reads proceed, and native
                // execution waits on the settlement barrier, then re-reads
                // the binding.
                *settlement = Some(SwitchSettlement::begin(sup));
                drop(action_lock.take());
                if tokio::time::timeout(Duration::from_secs(10), switched).await.is_err() {
                    sup.state.lock().pending_switch = None;
                    let _ = sup.agent.execute(Operation::Stop).await;
                    return Err(Failure::internal("native.switch_missing", "The new session was saved but its events did not arrive; the agent was stopped."));
                }
                self.synchronize(thread, sup).await?;
                data["binding_id"] = binding_id.to_string().into();
                data["editor_text"] = serde_json::to_value(change.editor_text).map_err(|_| Failure::internal("native.result", "Cannot encode editor text."))?;
                Ok(data)
            }
            Err(error) => {
                drop(activation);
                if matches!(error, p::AgentError::Transport { .. }) {
                    self.core.outcome_unknown(id, &agent_error_text(&error))?;
                    let _ = sup.agent.execute(Operation::Stop).await;
                } else { self.core.complete(id, Err(&error))?; }
                Err(error.into())
            }
            Ok(_) => {
                drop(activation);
                self.core.outcome_unknown(id, "Unexpected native identity response.")?;
                let _ = sup.agent.execute(Operation::Stop).await;
                Err(Failure::internal("native.result", "Unexpected native identity response; the agent was stopped."))
            }
        }
    }
}
