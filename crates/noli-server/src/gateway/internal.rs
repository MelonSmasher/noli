//! GW-INTERNAL-API: background tasks and HTTP use the same Executor admission.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures::{StreamExt, stream};
use noli_gateway::caller::{CallerIdentity, CallerKind, Component, TokenScope};
use noli_gateway::canonical::{
    CanonicalRequest, ErrorClass, GatewayError, StreamEvent, TimeoutPhase, WireProtocol,
};
use noli_gateway::exec::{
    ClientChunk, ClientOperation, ClientRequest, ClientStream, ClientTransport, Executor,
};
use noli_gateway::ids::MachineId;
use noli_gateway::policy::RoleName;
use parking_lot::RwLock;
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::tokens::{AdmissionError, Caller, CallerTokens, SessionCapability, now_ms};

/// Installed by the execution story. An empty slot fails closed, never succeeds.
/// Requests execute only through this machine's gateway and local accounts.
#[derive(Clone, Default)]
pub struct ExecutorSlot {
    executor: Arc<RwLock<Option<Arc<dyn Executor>>>>,
}

impl fmt::Debug for ExecutorSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecutorSlot")
            .field("configured", &self.executor.read().is_some())
            .finish()
    }
}

impl ExecutorSlot {
    pub fn install(&self, executor: Arc<dyn Executor>) {
        *self.executor.write() = Some(executor);
    }
    pub fn clear(&self) {
        *self.executor.write() = None;
    }
    pub fn is_ready(&self) -> bool {
        self.executor.read().is_some()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    #[error("gateway not ready")]
    NotReady,
    #[error(transparent)]
    Admission(#[from] AdmissionError),
}

impl DispatchError {
    pub(crate) fn gateway_error(&self) -> GatewayError {
        match self {
            Self::NotReady => status_error(503, ErrorClass::Transient),
            Self::Admission(AdmissionError::Unauthorized) => GatewayError::Unauthorized,
            Self::Admission(AdmissionError::Model) => status_error(403, ErrorClass::Forbidden),
            Self::Admission(AdmissionError::Budget | AdmissionError::Busy) => {
                status_error(429, ErrorClass::RateLimited)
            }
        }
    }
}

pub(crate) fn status_error(status: u16, class: ErrorClass) -> GatewayError {
    GatewayError::Upstream { class,
    status,
    retry_after_ms: None, diagnostic: None }
}

/// The pump owns admission independently of downstream response-body polling.
/// Cancellation or completion releases both admission and task capabilities.
struct ExecutionGuard {
    cancel: CancellationToken,
    _permit: Option<OwnedSemaphorePermit>,
    _waiting: Option<OwnedSemaphorePermit>,
    _capability: Option<SessionCapability>,
}

impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(crate) fn dispatch(
    slot: &ExecutorSlot,
    caller: Arc<Caller>,
    request: ClientRequest,
    runtime_cancel: CancellationToken,
    timeout: Duration,
    capability: Option<SessionCapability>,
) -> Result<ClientStream, DispatchError> {
    if runtime_cancel.is_cancelled() {
        return Err(DispatchError::NotReady);
    }
    let (permit, waiting) = match caller.admit(request.operation.model()) {
        Ok(permit) => (Some(permit), None),
        Err(AdmissionError::Busy) => (None, Some(caller.queue_managed()?)),
        Err(error) => return Err(error.into()),
    };
    let executor = slot
        .executor
        .read()
        .clone()
        .ok_or(DispatchError::NotReady)?;
    let revoked = caller.cancellation();
    // Set the terminal cause before waking the executor's cancellation branch.
    // A child of `revoked` can otherwise record ordinary cancellation first.
    let cancel = CancellationToken::new();
    let expires_in = Duration::from_millis(
        caller
            .identity
            .scope
            .expires_ms
            .saturating_sub(now_ms())
            .max(0) as u64,
    );
    let expires = Instant::now() + expires_in;
    // Delayed preparation survives normal request cleanup through a logical child
    // of the real runtime: owner cancellation cannot stop unrelated runtime work.
    // Authenticated caller revocation and expiry remain live fences.
    request.termination.set_post_response_owner(noli_gateway::provider::PostResponseOwner::scoped(
        runtime_cancel.child_token(), revoked.clone(), expires,
    ));
    let deadline = Instant::now() + timeout;
    let streaming = matches!(&request.operation, ClientOperation::Generate(request) if request.stream);
    let termination = request.termination.clone();
    let mut guard = ExecutionGuard {
        cancel: cancel.clone(),
        _permit: permit,
        _waiting: waiting,
        _capability: capability,
    };
    // One queued chunk bounds read-ahead. Terminal delivery has a separate slot
    // so a full data channel cannot keep admission alive or swallow a timeout.
    let (sender, receiver) = mpsc::channel(1);
    let (terminal_sender, terminal_receiver) = oneshot::channel();
    let consumer_guard = cancel.clone().drop_guard();
    tokio::spawn(async move {
        if guard._permit.is_none() {
            let admitted = tokio::select! {
                biased;
                _ = runtime_cancel.cancelled() => Err(GatewayError::Interrupted),
                _ = revoked.cancelled() => Err(GatewayError::Unauthorized),
                _ = tokio::time::sleep_until(expires) => Err(GatewayError::Unauthorized),
                _ = cancel.cancelled() => Err(GatewayError::Cancelled),
                permit = caller.wait_admission(request.operation.model()) => permit
                    .map_err(|error| DispatchError::Admission(error).gateway_error()),
                _ = tokio::time::sleep_until(deadline) => Err(GatewayError::Timeout { phase: TimeoutPhase::Admission }),
            };
            match admitted {
                Ok(permit) => guard._permit = Some(permit),
                Err(error) => {
                    termination.set(error.clone());
                    drop(guard);
                    drop(sender);
                    let _ = terminal_sender.send([Some(ClientChunk::Event(StreamEvent::Error(error))), None]);
                    return;
                }
            }
            guard._waiting.take();
        }
        let response = executor.run(caller.identity.clone(), request, cancel.clone());
        let mut response_items = response.items.fuse();
        let pump = async {
            loop {
                let slot = match tokio::time::timeout(timeout, sender.reserve()).await {
                    Ok(Ok(slot)) => slot,
                    Ok(Err(_)) => return None,
                    Err(_) => return Some(ClientChunk::Event(StreamEvent::Error(
                        GatewayError::Timeout { phase: TimeoutPhase::Delivery },
                    ))),
                };
                let chunk = response_items.next().await?;
                if matches!(&chunk, ClientChunk::Event(event) if event.is_terminal()) {
                    return Some(chunk);
                }
                slot.send(chunk);
            }
        };
        let terminal = tokio::select! {
            biased;
            _ = runtime_cancel.cancelled() => Some(ClientChunk::Event(StreamEvent::Error(GatewayError::Interrupted))),
            _ = revoked.cancelled() => Some(ClientChunk::Event(StreamEvent::Error(GatewayError::Unauthorized))),
            _ = tokio::time::sleep_until(expires) => Some(ClientChunk::Event(StreamEvent::Error(GatewayError::Unauthorized))),
            _ = cancel.cancelled() => None,
            terminal = pump => terminal,
            _ = tokio::time::sleep_until(deadline), if !streaming => Some(ClientChunk::Event(StreamEvent::Error(
                GatewayError::Timeout { phase: TimeoutPhase::Total },
            ))),
        };
        let selected_error = matches!(&terminal, Some(ClientChunk::Event(StreamEvent::Error(_))));
        if let Some(ClientChunk::Event(StreamEvent::Error(error))) = &terminal {
            termination.set(error.clone());
        }
        let preserve_completion = selected_error && termination.is_complete();
        let terminal = if selected_error {
            termination.error().map(|error| ClientChunk::Event(StreamEvent::Error(error)))
        } else { terminal };
        // A completed executor has at most one queued data chunk and its
        // dedicated terminal. Retain both if completion beat ingress shutdown
        // or a delivery timer; never turn a losing local cause into a new result.
        let mut final_chunks = [terminal, None];
        let mut final_count = 0;
        // Generation inactivity belongs to the executor. This wrapper only
        // owns admission, delivery, explicit non-stream limits and security.
        // Keep the permit until the cancelled executor has finalized its ledger.
        cancel.cancel();
        if tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(chunk) = response_items.next().await {
                if preserve_completion {
                    if final_count == final_chunks.len() {
                        tracing::error!("Completed executor exceeded its bounded final delivery queue");
                        final_chunks = [None, None];
                        break;
                    }
                    final_chunks[final_count] = Some(chunk);
                    final_count += 1;
                }
                tokio::task::yield_now().await;
            }
        }).await.is_err() {
            tracing::warn!("Gateway executor did not drain within cancellation grace");
        }
        drop(guard);
        drop(sender);
        let _ = terminal_sender.send(final_chunks);
    });
    let items = stream::unfold(
        (receiver, Some(terminal_receiver), [None, None].into_iter(), consumer_guard),
        |(mut receiver, mut terminal, mut pending, guard)| async move {
            let chunk = match receiver.recv().await {
                Some(chunk) => chunk,
                None => match pending.find_map(std::convert::identity) {
                    Some(chunk) => chunk,
                    None => {
                        pending = terminal.take()?.await.ok()?.into_iter();
                        pending.find_map(std::convert::identity)?
                    }
                },
            };
            Some((chunk, (receiver, terminal, pending, guard)))
        },
    )
    .boxed();
    Ok(ClientStream { items })
}

/// Explicit role references avoid conflating aliases/model IDs with policy roles.
#[derive(Debug, Clone)]
pub enum RoleOrModel {
    Role(RoleName),
    Model(String),
}

/// An in-process handle; it never opens HTTP or distributes bearer credentials.
#[derive(Debug, Clone)]
pub struct GatewayClient {
    machine: MachineId,
    tokens: Arc<CallerTokens>,
    executor: ExecutorSlot,
    cancel: CancellationToken,
    timeout: Duration,
}

impl GatewayClient {
    pub fn new(
        machine: MachineId,
        tokens: Arc<CallerTokens>,
        executor: ExecutorSlot,
        cancel: CancellationToken,
        timeout: Duration,
    ) -> Self {
        Self {
            machine,
            tokens,
            executor,
            cancel,
            timeout,
        }
    }


    /// Complete a trusted background task through the same accounting executor.
    /// Role resolution/fallback belongs to Executor; no second routing policy.
    pub fn complete(
        &self,
        component: Component,
        task_id: String,
        target: RoleOrModel,
        mut request: CanonicalRequest,
    ) -> Result<ClientStream, DispatchError> {
        let role = match target {
            RoleOrModel::Role(role) => {
                request.model.clear();
                Some(role)
            }
            RoleOrModel::Model(model) => {
                request.model = model;
                None
            }
        };
        let capability = self.tokens.task(CallerIdentity {
            machine: self.machine.clone(),
            kind: CallerKind::Background { component, task_id },
            scope: TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: now_ms()
                    .saturating_add(self.timeout.as_millis().min(i64::MAX as u128) as i64),
            },
        })?;
        let caller = self
            .tokens
            .authenticate(&capability.token().secret)
            .ok_or(AdmissionError::Unauthorized)?;
        // A fresh authenticated task capability owns this native conversation.
        // Never share an OMP root, a caller-supplied task ID or helper history;
        // even repeated tasks and clients retained across restart get new keys.
        let native = noli_gateway::provider::native_cli::RequestContext { omit_omp_session_metadata: false, session: capability.token().id.to_string(),
        purpose: noli_gateway::provider::native_cli::RequestPurpose::Auxiliary,
        omit_omp_cache_key: false, };
        dispatch(
            &self.executor,
            caller,
            ClientRequest {
                protocol: WireProtocol::OpenAiResponses,
                body: Default::default(),
                operation: ClientOperation::Generate(request),
                transport: ClientTransport::Internal,
                role,
                route: None,
                affinity: None,
                subagent_hint: None,
                project_id: None,
                forward_headers: Default::default(),
                client_frames: None,
                session: None,
                native: Some(native),
                termination: Default::default(),
            },
            self.cancel.child_token(),
            self.timeout,
            Some(capability),
        )
    }
    /// Image generation/editing shares trusted task attribution and admission.
    pub fn images(
        &self,
        component: Component,
        task_id: String,
        request: noli_gateway::images::ImageRequest,
    ) -> Result<ClientStream, DispatchError> {
        let capability = self.tokens.task(CallerIdentity {
            machine: self.machine.clone(),
            kind: CallerKind::Background { component, task_id },
            scope: TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: now_ms()
                    .saturating_add(self.timeout.as_millis().min(i64::MAX as u128) as i64),
            },
        })?;
        let caller = self
            .tokens
            .authenticate(&capability.token().secret)
            .ok_or(AdmissionError::Unauthorized)?;
        let native = noli_gateway::provider::native_cli::RequestContext { omit_omp_session_metadata: false, session: capability.token().id.to_string(),
        purpose: noli_gateway::provider::native_cli::RequestPurpose::Auxiliary,
        omit_omp_cache_key: false, };
        dispatch(
            &self.executor,
            caller,
            ClientRequest {
                protocol: WireProtocol::OpenAiResponses,
                body: Default::default(),
                operation: ClientOperation::Images(request),
                transport: ClientTransport::Internal,
                role: None,
                route: None,
                affinity: None,
                subagent_hint: None,
                project_id: None,
                forward_headers: Default::default(),
                client_frames: None,
                session: None,
                native: Some(native),
                termination: Default::default(),
            },
            self.cancel.child_token(),
            self.timeout,
            Some(capability),
        )
    }
}

#[cfg(test)]
#[path = "internal_helper_tests.rs"]
pub(crate) mod helper_session_tests;
