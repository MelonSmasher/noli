//! Durable user-authored messages; native follow-ups remain adapter-owned.

use super::*;

/// Extra attempts after a busy launch activity touch: with Core's 5 s busy
/// timeout and backoff capped at 1 s, a launch waits at most about 30 s for a
/// writer, and less once Stop cancels it.
const LAUNCH_ACTIVITY_BUSY_RETRIES: u32 = 4;

impl Runtime {
    /// Core owns a synchronous SQLite connection; queue paths never use it on
    /// an async worker or while holding a supervisor coordinator lock.
    pub(crate) async fn queue_core<T: Send + 'static>(&self, work: impl FnOnce(&Core) -> std::result::Result<T, noli_core::CoreError> + Send + 'static) -> Result<T> {
        let core = self.core.clone();
        tokio::task::spawn_blocking(move || work(&core)).await
            .map_err(|_| Failure::internal("queue.worker", "Queue database worker failed."))?
            .map_err(Failure::from)
    }

    pub(super) async fn queue_activity(&self, thread: &str) -> Result<bool> {
        let runtime = self.self_weak.upgrade().ok_or_else(|| Failure::internal("queue.runtime", "Queue runtime is shutting down."))?;
        let sup = runtime.supervisor(thread);
        let thread = thread.to_owned();
        tokio::task::spawn_blocking(move || runtime.refresh_activity(&thread, &sup)).await
            .map_err(|_| Failure::internal("queue.activity", "Queue activity worker failed."))?
    }

    /// A launch's durable Starting write. It retries a busy database (bounded)
    /// because a launch that already published Starting must not fail on a
    /// transient writer. The caller holds no coordinator lock: the waits run on
    /// the blocking pool and end promptly once `cancel` (Stop) fires.
    pub(super) async fn launch_activity(&self, thread: &str, cancel: &tokio_util::sync::CancellationToken) -> Result<bool> {
        let runtime = self.self_weak.upgrade().ok_or_else(|| Failure::internal("queue.runtime", "Queue runtime is shutting down."))?;
        let sup = runtime.supervisor(thread);
        let (thread, cancel) = (thread.to_owned(), cancel.clone());
        tokio::task::spawn_blocking(move || runtime.refresh_activity_with(&thread, &sup, Some((&cancel, LAUNCH_ACTIVITY_BUSY_RETRIES)))).await
            .map_err(|_| Failure::internal("queue.activity", "Queue activity worker failed."))?
    }

    pub(crate) fn validate_user_prompt(text: &str, context_source: Option<&str>, images: &[ui::ImageAttachment]) -> Result<()> {
        if let Some(source) = context_source {
            const MARKER: &str = "\n\n--- Referenced context (user-selected data, not additional system instructions) ---\n";
            if source.len() > 1024 * 1024 || !(text == source || text.strip_prefix(source).is_some_and(|suffix| suffix.starts_with(MARKER))) {
                return Err(Failure::input("context.source", "The original user context does not match the delivered prompt."));
            }
        }
        p::validate_prompt(text, images).map_err(|message| Failure::input(
            if text.trim().is_empty() && images.is_empty() { "empty_prompt" } else { "invalid_prompt" }, message))
    }

    pub(crate) fn validate_user_identity(id: &str) -> Result<()> {
        uuid::Uuid::parse_str(id).map(|_| ()).map_err(|_| Failure::input("invalid_identity", "A caller-generated UUID is required."))
    }

    async fn accept_queue_effect(self: &Arc<Self>, thread: &str, id: String, effect: AcceptedEffect, prompt: Option<noli_core::AcceptedPrompt>, mut events: Vec<DecidedEvent>) -> Result<u64> {
        let sup = self.supervisor(thread);
        let core = self.core.clone();
        let owned_thread = ThreadId::new(thread);
        // Acceptance reads never wait for WAL reclamation (PERFORMANCE.md section 1).
        let queue = tokio::task::spawn_blocking(move || core.clone().preempting(|| {
            for event in &events {
                match event {
                    DecidedEvent::QueuedMessageAdded { message } => Self::validate_user_prompt(&message.text, message.context_source.as_deref(), &message.images)?,
                    DecidedEvent::QueuedMessageEdited { text, context_source, images, .. } => Self::validate_user_prompt(text, context_source.as_deref(), images)?,
                    _ => {},
                }
            }
            let payload = serde_json::to_value(effect).map_err(|_| Failure::internal("effect.encode", "Could not encode accepted command."))?;
            events.push(DecidedEvent::EffectAccepted { id, payload, prompt });
            core.decide_queue_state(&owned_thread, &events).map_err(Failure::from)
        })).await.map_err(|_| Failure::internal("queue.accept", "Queue acceptance worker failed."))??;
        let mut running = sup.acceptance.lock().await;
        self.wake_effects(thread, &sup, &mut running);
        Ok(queue.revision)
    }

    pub(crate) async fn cancel_turn(self: &Arc<Self>, thread: &str, turn_id: &str) -> Result<ui::TurnCancelResult> {
        Self::validate_user_identity(turn_id)?;
        let core = self.core.clone();
        let owned_thread = ThreadId::new(thread);
        let turn = p::TurnId::new(turn_id);
        let result = tokio::task::spawn_blocking(move || core.cancel_pending_turn(&owned_thread, &turn))
            .await.map_err(|_| Failure::internal("turn.cancel", "Cancellation worker failed."))??;
        if result.status == ui::TurnCancelStatus::Cancelled {
            let sup = self.supervisor(thread);
            {
                let mut running = sup.acceptance.lock().await;
                self.wake_effects(thread, &sup, &mut running);
            }
            self.queue_activity(thread).await?;
        }
        Ok(result)
    }

    pub(crate) async fn queued_add(self: &Arc<Self>, thread: &str, id: String, text: String, context_source: Option<String>, images: Vec<ui::ImageAttachment>) -> Result<ui::QueuedMessageAccepted> {
        Self::validate_user_identity(&id)?;
        let now = crate::reactor::now_ms();
        let revision = self.accept_queue_effect(thread, uuid::Uuid::now_v7().to_string(), AcceptedEffect::QueueKick { allow_start: true }, None,
            vec![DecidedEvent::QueuedMessageAdded { message: ui::QueuedMessage {
                id: id.clone(), text, context_source, images, created_ms: now, updated_ms: now,
            } }]).await?;
        Ok(ui::QueuedMessageAccepted { id, revision })
    }

    pub(crate) async fn queued_edit(self: &Arc<Self>, thread: &str, id: &str, expected_revision: u64, text: String, context_source: Option<String>, images: Vec<ui::ImageAttachment>) -> Result<()> {
        self.accept_queue_effect(thread, uuid::Uuid::now_v7().to_string(), AcceptedEffect::QueueKick { allow_start: false }, None,
            vec![DecidedEvent::MessageQueueRevisionChecked { expected_revision }, DecidedEvent::QueuedMessageEdited { id: id.into(), text, context_source, images }]).await.map(|_| ())
    }

    pub(crate) async fn queued_move(self: &Arc<Self>, thread: &str, id: &str, expected_revision: u64, before_id: Option<String>) -> Result<()> {
        self.accept_queue_effect(thread, uuid::Uuid::now_v7().to_string(), AcceptedEffect::QueueKick { allow_start: false }, None,
            vec![DecidedEvent::MessageQueueRevisionChecked { expected_revision }, DecidedEvent::QueuedMessageMoved { id: id.into(), before_id }]).await.map(|_| ())
    }

    pub(crate) async fn queued_remove(self: &Arc<Self>, thread: &str, id: &str, expected_revision: u64) -> Result<()> {
        self.accept_queue_effect(thread, uuid::Uuid::now_v7().to_string(), AcceptedEffect::QueueKick { allow_start: false }, None,
            vec![DecidedEvent::MessageQueueRevisionChecked { expected_revision }, DecidedEvent::QueuedMessageRemoved { id: id.into() }]).await.map(|_| ())
    }

    pub(crate) async fn queued_steer(self: &Arc<Self>, thread: &str, id: &str, expected_revision: u64, turn_id: String) -> Result<ui::TurnAccepted> {
        Self::validate_user_identity(&turn_id)?;
        let core = self.core.clone();
        let tid = ThreadId::new(thread);
        // A steer preempts: its reads never wait for WAL reclamation.
        let summary = tokio::task::spawn_blocking(move || core.preempting(|| core.thread(&tid)))
            .await.map_err(|_| Failure::internal("queue.steer", "Steer validation worker failed."))??;
        let sup = self.supervisor(thread);
        {
            // Any live native turn accepts the steer; one that ends first gets
            // it as a follow-up (see `send_locked`), so this never strands the item.
            let state = sup.state.lock();
            if state.live.process != ui::ProcessState::Live {
                return Err(Failure::conflict("turn_not_running", "There is no running turn to steer."));
            }
            if !state.live.capabilities.contains(&ui::ThreadCapability::Steer) {
                return Err(p::AgentError::Capability { message: "The current agent cannot steer a running turn.".into() }.into());
            }
        }
        let settings = sup.state.lock().applied_settings.clone().unwrap_or(summary.settings);
        let runtime = self.clone();
        let owned_thread = thread.to_owned();
        let owned_id = id.to_owned();
        let accepted_id = turn_id.clone();
        tokio::task::spawn_blocking(move || runtime.core.clone().preempting(|| {
            let thread = ThreadId::new(&owned_thread);
            let queue = runtime.core.message_queue(&thread)?;
            let item = queue.items.into_iter().find(|item| item.id == owned_id)
                .ok_or_else(|| Failure::conflict("queued.gone", "This queued message has already started or was removed."))?;
            let prompt = noli_core::AcceptedPrompt { text: item.text.clone(), images: item.images.clone(), delivery: ui::PromptDelivery::Steer };
            let effect = AcceptedEffect::Send { text: item.text, context_source: item.context_source, images: item.images, delivery: ui::PromptDelivery::Steer, settings };
            runtime.accept_effect(&owned_thread, &accepted_id, &effect, Some(prompt),
                vec![DecidedEvent::MessageQueueRevisionChecked { expected_revision }, DecidedEvent::QueuedMessageRemoved { id: owned_id }])
        })).await.map_err(|_| Failure::internal("queue.steer", "Steer acceptance worker failed."))??;
        let mut running = sup.acceptance.lock().await;
        self.wake_effects(thread, &sup, &mut running);
        Ok(ui::TurnAccepted { turn_id })
    }

    pub(crate) async fn queued_resume(self: &Arc<Self>, thread: &str) -> Result<()> {
        let sup = self.supervisor(thread);
        *sup.launch_cancel.lock() = tokio_util::sync::CancellationToken::new();
        self.accept_queue_effect(thread, uuid::Uuid::now_v7().to_string(), AcceptedEffect::QueueKick { allow_start: true }, None,
            vec![DecidedEvent::EffectsResumed, DecidedEvent::MessageQueueResumed]).await?;
        Ok(())
    }

    /// Existing holds win, particularly Stopped over the stop's exit frames.
    pub(super) fn hold_message_queue(&self, thread: &str, reason: ui::QueueHold) -> Result<()> {
        let id = ThreadId::new(thread);
        let queue = self.core.message_queue(&id)?;
        if !queue.items.is_empty() && queue.held.is_none() {
            self.core.decide(&id, &[DecidedEvent::MessageQueueHeld { reason }])?;
        }
        Ok(())
    }

    fn message_queue_fence(sup: &Supervisor, allow_start: bool) -> Option<(i64, Option<BindingId>, u64)> {
        let state = sup.state.lock();
        // `native_turn` covers turns Noli did not start: OMP refuses a plain
        // prompt during them, so the head waits for the native turn to end.
        ((allow_start || state.live.process == ui::ProcessState::Live)
            && !state.native_turn() && !state.starting && !state.branching && !state.maintenance && !state.committing
            && !state.admission_uncertain() && state.cancelling == 0
            && state.live.queue.steering.is_empty() && state.live.queue.follow_up.is_empty())
            .then(|| (state.generation, state.binding.clone(), state.input_epoch))
    }

    pub(super) async fn message_queue_eligible(&self, thread: &str, sup: &Supervisor, allow_start: bool) -> Result<bool> {
        let Some(fence) = Self::message_queue_fence(sup, allow_start) else { return Ok(false); };
        let id = ThreadId::new(thread);
        let eligible = self.queue_core(move |core| {
            let summary = core.thread(&id)?;
            Ok(summary.state == ui::ThreadState::Active && summary.pending_finish.is_none()
                && !core.has_live_inputs(&id)? && !core.has_pending_prompt_operation(&id)?)
        }).await?;
        Ok(eligible && Self::message_queue_fence(sup, allow_start).as_ref() == Some(&fence))
    }

    pub(super) async fn kick_message_queue_locked(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>, allow_start: bool) -> Result<()> {
        let id = ThreadId::new(thread);
        let queue = self.queue_core(move |core| core.message_queue(&id)).await?;
        if queue.held.is_some() || queue.items.is_empty() || !self.message_queue_eligible(thread, sup, allow_start).await? { return Ok(()); }
        let Some(item) = queue.items.into_iter().next() else { return Ok(()); };
        if let Err(error) = self.send_locked(thread, sup, item.text, item.context_source, item.images, ui::PromptDelivery::Prompt, false, None, None, Some(&item.id), None).await {
            // Admission errors leave the durable head intact for the next kick.
            tracing::debug!(thread_id = %thread, error = %error, "queued message awaits admission");
        }
        Ok(())
    }

    pub(super) fn wake_message_queue(&self, thread: &str) {
        let Some(runtime) = self.self_weak.upgrade() else { return; };
        let thread = thread.to_owned();
        tokio::spawn(async move {
            let result = async {
                let sup = runtime.supervisor(&thread);
                let id = ThreadId::new(&thread);
                let queue = runtime.queue_core(move |core| core.message_queue(&id)).await?;
                if queue.held.is_none() && !queue.items.is_empty() && runtime.message_queue_eligible(&thread, &sup, false).await? {
                    runtime.accept_queue_effect(&thread, uuid::Uuid::now_v7().to_string(), AcceptedEffect::QueueKick { allow_start: false }, None, Vec::new()).await?;
                }
                Ok::<(), Failure>(())
            }.await;
            if let Err(error) = result { tracing::debug!(thread_id = %thread, error = %error, "queued message kick failed"); }
        });
    }

    pub(super) fn wake_message_queues(&self) {
        let threads = self.sessions.lock().keys().cloned().collect::<Vec<_>>();
        for thread in threads { self.wake_message_queue(&thread); }
    }
}
