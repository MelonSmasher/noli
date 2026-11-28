//! Authenticated native-session host callbacks. Tool arguments never provide authority.
//! A verified subagent of the session proposes under the session's own authority,
//! attributed to it; the advisor never writes.
use std::sync::Arc;
use noli_core::CommandId;
use noli_protocol::{Operation, ThreadControlRequest};
use noli_ui_api::{ForgeWriteStatusRequest, ForgeWriteToolProposal};
use tokio_util::sync::CancellationToken;
use super::{Failure, Runtime, Supervisor};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ForgeWritePhase { Authorizing, Preparing, Approval, Admission, Validating, Sending, Receipt }
impl ForgeWritePhase {
    fn message(self) -> &'static str {
        match self {
            Self::Authorizing => "Preparing forge write: checking the local session, checkout and acting account. No write has been sent.",
            Self::Preparing => "Preparing forge write: resolving its target and checking current protection and CI. Nothing has been sent.",
            Self::Approval => "Forge write prepared; waiting for the approval decision in the message dock.",
            Self::Admission => "Forge write waiting for transport admission: local quota, queued work and provider backoff apply. Nothing has been sent; forge status reports the current budget and reset.",
            Self::Validating => "Transport admitted the forge write; rechecking current provider evidence and local authorization before dispatch. Nothing has been sent.",
            Self::Sending => "Forge write claimed for dispatch; waiting for the provider response. Do not replay the write.",
            Self::Receipt => "Recording the forge write outcome. An uncertain result must be reconciled, not replayed.",
        }
    }
}
tokio::task_local! { static WRITE_PHASE: tokio::sync::watch::Sender<ForgeWritePhase>; }
pub(super) fn forge_write_phase(phase: ForgeWritePhase) {
    let _ = WRITE_PHASE.try_with(|sender| sender.send_if_modified(|current| {
        if *current == phase { false } else { *current = phase; true }
    }));
}

// One read-only, source-keyed notice for a slow call. No timer runs at rest, no
// provider text enters it, and dropping/cancelling the call clears only its notice.
struct WriteNotice<'a> { runtime: &'a Runtime, thread: &'a str, source: String, visible: bool }
impl WriteNotice<'_> {
    fn show(&mut self, phase: ForgeWritePhase) {
        self.visible = true;
        self.runtime.emit_live(self.thread, noli_ui_api::LiveEvent::Notice {
            level: noli_ui_api::NoticeLevel::Info, message: phase.message().into(), source: Some(self.source.clone()),
        });
    }
}
impl Drop for WriteNotice<'_> {
    fn drop(&mut self) {
        if self.visible {
            self.runtime.emit_live(self.thread, noli_ui_api::LiveEvent::Notice {
                level: noli_ui_api::NoticeLevel::Info, message: String::new(), source: Some(self.source.clone()),
            });
        }
    }
}

impl Runtime {
    pub(super) async fn with_forge_write_progress<T>(&self, thread: &str, request: &str,
        work: impl Future<Output = T>) -> T {
        let (sender, mut phases) = tokio::sync::watch::channel(ForgeWritePhase::Authorizing);
        let work = WRITE_PHASE.scope(sender, work);
        let delay = tokio::time::sleep(std::time::Duration::from_secs(2));
        tokio::pin!(work, delay);
        let mut notice = WriteNotice { runtime: self, thread, source: format!("forge-write:{request}"), visible: false };
        loop {
            tokio::select! { biased;
                result = &mut work => return result,
                _ = &mut delay, if !notice.visible => notice.show(*phases.borrow_and_update()),
                changed = phases.changed(), if notice.visible => {
                    if changed.is_ok() { notice.show(*phases.borrow_and_update()); }
                },
            }
        }
    }
}

impl Runtime {
    pub(super) fn consume_forge_write(self: &Arc<Self>, thread: &str, sup: &Supervisor,
        request: &ThreadControlRequest) {
        let cancellation = CancellationToken::new();
        let supervisor = self.sessions.lock().get(thread)
            .filter(|current| std::ptr::eq(current.as_ref(), sup)).cloned();
        let owner = supervisor.as_ref().ok_or_else(|| Failure::conflict("session_changed", "The requesting native supervisor is no longer current."))
            .and_then(|_| self.attachment_owner(thread, sup, &request.session)).and_then(|owner| {
            let mut state = sup.state.lock();
            if state.reference_calls.len() >= 16 || state.reference_calls.contains_key(&request.id) {
                return Err(Failure::conflict("forge_calls_busy", "Too many pending scoped forge calls."));
            }
            state.reference_calls.insert(request.id.clone(), (request.session.clone(), owner.1, cancellation.clone()));
            Ok(owner)
        });
        let accepted_generation = owner.as_ref().ok().map(|owner| owner.1);
        let runtime = self.clone();
        let thread = thread.to_owned();
        let request = request.clone();
        tokio::spawn(async move {
            let _cancel_on_drop = cancellation.clone().drop_guard();
            let work = async {
                let supervisor = supervisor.as_ref().ok_or_else(|| Failure::conflict("session_changed", "The requesting native supervisor is no longer current."))?;
                let owner = owner?;
                // Capture the real stream owner before deserializing any model intent.
                let requester = match &request.requester {
                    None => None,
                    Some(noli_protocol::NativeRequester::Child { agent_id }) => Some(agent_id.clone()),
                    Some(noli_protocol::NativeRequester::Advisor) => return Err(super::forge_status::read_only_requester()),
                };
                let authority = runtime.native_forge_approval_authority_as(&thread, supervisor.clone(),
                    &request.session, requester, &cancellation).await?;
                if runtime.attachment_owner(&thread, &supervisor, &request.session)? != owner {
                    return Err(Failure::conflict("session_changed", "The requesting native owner changed."));
                }
                let value = match request.tool.as_str() {
                    "noli_forge_write_v1" => {
                        let proposal: ForgeWriteToolProposal = serde_json::from_value(request.arguments.clone())
                            .map_err(|_| Failure::input("forge_write_arguments", "Provide a supported typed forge write proposal."))?;
                        let correlation = serde_json::to_string(&(owner.0.as_str(), request.session.as_str(), owner.1, &request.id))
                            .map_err(|error| Failure::internal("forge_command", error.to_string()))?;
                        let command = CommandId::new(format!("forge-native:{correlation}"));
                        let admitted = runtime.propose_native_forge_write(&authority, &command, proposal,
                            crate::rpc::now_ms().saturating_add(60 * 60 * 1000)).await?;
                        serde_json::to_value(admitted).map_err(|error| Failure::internal("forge_admission", error.to_string()))?
                    },
                    "noli_forge_write_status_v1" => {
                        let intent: ForgeWriteStatusRequest = serde_json::from_value(request.arguments.clone())
                            .map_err(|_| Failure::input("forge_status_arguments", "Provide the retained operation ID only."))?;
                        let status = runtime.native_forge_write_status(&authority, intent).await?;
                        serde_json::json!({"trust":"untrusted_provider_content", "result":status})
                    },
                    _ => return Err(Failure::input("forge_tool", "Unknown native forge write tool.")),
                };
                runtime.check_forge_approval_authority(&authority).await?;
                Ok(value)
            };
            let result = if request.tool == "noli_forge_write_v1" {
                let progress_id = format!("{}:{}:{}", request.session.as_str(), accepted_generation.unwrap_or_default(), request.id);
                runtime.with_forge_write_progress(&thread, &progress_id, work).await
            } else { work.await };
            {
                let Some(supervisor) = supervisor.as_ref() else { return; };
                let mut state = supervisor.state.lock();
                if state.reference_calls.get(&request.id).is_some_and(|(session, generation, _)|
                    session == &request.session && Some(*generation) == accepted_generation) {
                    state.reference_calls.remove(&request.id);
                }
            }
            let (result, is_error) = match result {
                Ok(value) => (value, false),
                Err(error) => (serde_json::json!({"status":"error", "error":error.to_ui(&request.id)}), true),
            };
            let Some(supervisor) = supervisor.as_ref() else { return; };
            let _ = supervisor.agent.execute(Operation::ThreadControlReply {
                request_id: request.id, session: request.session, result, is_error,
            }).await;
        });
    }
}
