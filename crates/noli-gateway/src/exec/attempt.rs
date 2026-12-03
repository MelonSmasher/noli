use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::cancel::{CancelOnDrop, guarded};
use super::engine::{ExecutionSnapshot, GatewayExecutor};
use super::wire::{Framing, RawUsage, WireFrames};
use super::{ClientChunk, ClientOperation, ClientRequest, ClientTransport, error};
use crate::accounts::AccountRecord;
use crate::auth::lifecycle::now_ms;
use crate::canonical::{GatewayError, StreamEvent, UsageReport};
use crate::catalog::ResolvedModel;
use crate::ids::{AttemptId, RequestId};
use crate::ledger::{AttemptOutcome, AttemptStatus, Ledger, NewAttempt};
use crate::pricing::normalize::account;
use crate::provider::{AccountCtx, AttemptCtx, ProviderAdapter, UpstreamBody, UpstreamOperation};
use crate::router::{AttemptObservation, AttemptResult, RouteCandidate};

pub(super) struct Delivery {
    sender: mpsc::Sender<ClientChunk>,
    pub cancel: CancellationToken,
    post_response_owner: crate::provider::PostResponseOwner,
    pub admission_deadline: Instant,
    pub total_deadline: Option<Instant>,
    pub timeout: Duration,
    keepalive: Duration,
    pub first_byte_ms: Option<i64>,
    pub terminal: Option<ClientChunk>,
    pub native_terminal: bool,
    pub input_accepted: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Delivery {
    pub fn new(
        sender: mpsc::Sender<ClientChunk>,
        cancel: CancellationToken,
        post_response_owner: crate::provider::PostResponseOwner,
        admission_deadline: Instant,
        total_deadline: Option<Instant>,
        timeout: Duration,
        keepalive: Duration,
    ) -> Self {
        Self {
            sender,
            cancel,
            post_response_owner,
            admission_deadline,
            total_deadline,
            timeout,
            keepalive,
            first_byte_ms: None,
            terminal: None,
            native_terminal: false,
            input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }
    pub(super) fn bounded(&self, at: Instant, phase: crate::canonical::TimeoutPhase) -> crate::provider::Deadline {
        if let Some(total) = self.total_deadline && total <= at {
            crate::provider::Deadline::at(total, crate::canonical::TimeoutPhase::Total)
        } else {
            crate::provider::Deadline::at(at, phase)
        }
    }
    pub async fn send(
        &mut self,
        chunk: ClientChunk,
        attempt: Option<&AttemptId>,
        ledger: &dyn Ledger,
    ) -> Result<(), GatewayError> {
        if matches!(&chunk, ClientChunk::Event(event) if event.is_terminal()) {
            self.terminal = Some(chunk);
            return Ok(());
        }
        let slot = guarded(&self.cancel, self.bounded(Instant::now() + self.timeout, crate::canonical::TimeoutPhase::Delivery), self.sender.reserve())
            .await?
            .map_err(|_| GatewayError::Cancelled)?;
        if self.first_byte_ms.is_none() {
            let at = now_ms();
            self.first_byte_ms = Some(at);
            if let Some(attempt) = attempt {
                ledger.mark_first_byte(attempt, at);
            }
        }
        slot.send(chunk);
        Ok(())
    }
}

pub(super) struct Attempt<'a> {
    pub engine: &'a GatewayExecutor,
    pub snapshot: &'a ExecutionSnapshot,
    pub caller: &'a std::sync::Arc<crate::caller::CallerIdentity>,
    pub request: &'a ClientRequest,
    pub model: &'a ResolvedModel,
    pub candidate: &'a RouteCandidate,
    pub permit: &'a crate::router::ConcurrencyPermit,
    pub account: &'a AccountRecord,
    pub adapter: &'a dyn ProviderAdapter,
    pub request_id: &'a RequestId,
    pub number: u32,
    pub image_surface: Option<crate::images::ImageSurface>,
}
impl Attempt<'_> {
    pub async fn run(
        mut self,
        delivery: &mut Delivery,
        body: UpstreamBody,
        applicability: crate::pricing::normalize::UsageApplicability,
        number: &mut u32,
        spent_native_retry: &mut bool,
    ) -> Result<(), GatewayError> {
        // Retain replay input only for the sole credential class that can
        // recover. Each actual retry gets its own attempt row and debit.
        let replay = self.oauth_recovery().then(|| body.clone());
        let recovered = self.run_once(delivery, body, applicability, None, replay.is_some(), spent_native_retry).await?;
        if let Some(grant) = recovered {
            let body = replay.ok_or(GatewayError::Internal)?;
            *number += 1;
            self.number = *number;
            self.run_once(delivery, body, applicability, Some(grant), false, spent_native_retry).await?;
        }
        Ok(())
    }

    fn oauth_recovery(&self) -> bool {
        self.account.family == crate::provider::ProviderFamily::Anthropic
            && matches!(self.account.channel, crate::provider::Channel::Subscription)
    }

    async fn quarantine(&self, delivery: &Delivery, generation: crate::auth::refresh::CredentialGeneration) -> Result<(), GatewayError> {
        guarded(&delivery.cancel,
            delivery.bounded(Instant::now() + self.engine.timeouts.first_event, crate::canonical::TimeoutPhase::FirstEvent),
            self.engine.access.quarantine(&self.account.id, generation))
            .await?.map_err(error::preflight)?;
        Ok(())
    }

    async fn run_once(
        &self,
        delivery: &mut Delivery,
        body: UpstreamBody,
        mut applicability: crate::pricing::normalize::UsageApplicability,
        grant: Option<crate::auth::AccessGrant>,
        recover: bool,
        spent_native_retry: &mut bool,
    ) -> Result<Option<crate::auth::AccessGrant>, GatewayError> {
        let injected_tools = if self.account.family == crate::provider::ProviderFamily::Xai {
            crate::provider::xai::injected_tools(
                self.model.rule.native_tools.unwrap_or_default(),
                &body,
            )
            .map_err(|error| error::provider(error, &self.model.upstream_model))?
        } else {
            Vec::new()
        };
        if !injected_tools.is_empty() {
            applicability.web_search_calls = crate::pricing::normalize::Applicability::Applicable;
        }
        let id = AttemptId::generate();
        let started_ms = now_ms();
        let started = Instant::now();
        self.engine
            .ledger
            .begin_attempt(NewAttempt {
                id: id.clone(),
                request: self.request_id.clone(),
                n: self.number,
                account: self.account.id.clone(),
                provider: self.account.family,
                channel: self.account.channel.clone(),
                upstream_model: self.model.upstream_model.clone(),
                upstream_protocol: self.model.protocol,
                route_reason: self.candidate.reason.clone(),
                started_ms,
                injected_tools,
            })
            .await
            .map_err(|_| GatewayError::Internal)?;
        let mut state = State::default();
        self.request.termination.set_claude_request_id(None);
        self.request.termination.set_claude_accepted(false);
        let post_response_owner = (self.account.family == crate::provider::ProviderFamily::Anthropic)
            .then(|| delivery.post_response_owner.child_token());
        let post_response_guard = post_response_owner.as_ref().map(|owner| {
            state.progress.set_post_response_owner(owner.clone());
            owner.clone().drop_guard()
        });
        let child = delivery.cancel.child_token();
        let guard = CancelOnDrop(child.clone());
        // Generation this attempt's own access starts from; a refresh that
        // lands during the attempt makes it stale, so the router drops it.
        let fresh_generation = grant.is_none().then(|| self.engine.access.current_generation(&self.account.id)).flatten();
        let result = self.send(&id, body, child, delivery, &mut state, grant).await;
        // An ingress sets its cause before cancellation; preserve it before any
        // durable status/accounting decision. Attempt-local pre-delivery errors
        // do not latch the whole request, because safe policy retries may remain.
        let result = if state.completed && matches!(&result, Ok(()) | Err(GatewayError::Cancelled | GatewayError::Timeout { .. })) {
            Ok(())
        } else if let Some(cause) = self.request.termination.error() {
            Err(cause)
        } else { result };
        let result = result.map_err(|cause| {
            if state.progress.committed() { self.request.termination.set(cause.clone()); }
            if delivery.first_byte_ms.is_some()
                || delivery.input_accepted.load(std::sync::atomic::Ordering::Acquire)
                || self.request.client_frames.as_ref().is_some_and(|frames| frames.consumed())
                || matches!(cause, GatewayError::Cancelled | GatewayError::Unauthorized
                    | GatewayError::Timeout { phase: crate::canonical::TimeoutPhase::Admission | crate::canonical::TimeoutPhase::Delivery | crate::canonical::TimeoutPhase::Total })
            {
                self.request.termination.set(cause.clone());
                self.request.termination.error().unwrap_or(cause)
            } else { cause }
        });
        drop(guard); // Close/cancel upstream before any potentially slow ledger write.
        if let Some(observation) = state.progress.take_quota() { state.quota = Some(observation); }
        if result.is_err() && let Some(owner) = &post_response_owner { owner.cancel(); }
        if let Err(GatewayError::Upstream { diagnostic: Some(evidence), .. }) = &result {
            // Only explicit HTTP provenance populates the HTTP ledger column.
            // Official-client local/in-band rejections retain separate evidence.
            if let Some(http_status) = evidence.http_status() { state.status = Some(http_status); }
        }
        let mut recovery = None;
        let mut recovery_error = None;
        // Claude accepts either an actual HTTP401 or the official client's
        // definitive authentication rejection. Native evidence is attempt-local
        // and never promotes an inferred status into HTTP provenance.
        let auth_rejected = state.status == Some(401)
            && matches!(&result, Err(GatewayError::Upstream { status: 401, .. }))
            || state.progress.native_auth_rejection().is_some()
                && matches!(&result, Err(GatewayError::Upstream {
                    class: crate::canonical::ErrorClass::AuthExpired | crate::canonical::ErrorClass::AuthRevoked, .. }));
        if self.oauth_recovery() && auth_rejected
            && !state.progress.committed()
            && delivery.first_byte_ms.is_none()
            && !delivery.input_accepted.load(std::sync::atomic::Ordering::Acquire)
            && !self.request.client_frames.as_ref().is_some_and(|frames| frames.consumed())
            && self.request.termination.error().is_none()
            && !delivery.cancel.is_cancelled()
            && let Some(generation) = state.generation
        {
            if recover {
                match guarded(&delivery.cancel,
                    delivery.bounded(Instant::now() + self.engine.timeouts.first_event, crate::canonical::TimeoutPhase::FirstEvent),
                    self.engine.access.reject(&self.account.id, generation)).await
                {
                    Ok(Ok(rejected)) if rejected.material_changed && rejected.replay_eligible
                        && matches!((&state.sent_bearer, &rejected.grant.header),
                            (Some(old), crate::auth::AuthHeader::Bearer(new)) if old.as_str() != new.as_str()) => recovery = Some(rejected.grant),
                    Ok(Ok(rejected)) => {
                        // Never quarantine a replacement that was not sent.
                        if !rejected.material_changed {
                            recovery_error = self.quarantine(delivery, generation).await.err();
                        }
                    }
                    Ok(Err(error)) => recovery_error = Some(error::preflight(error)),
                    Err(error) => recovery_error = Some(error),
                }
            } else {
                recovery_error = self.quarantine(delivery, generation).await.err();
            }
        }
        if !self.oauth_recovery()
            && matches!(&result, Err(GatewayError::Upstream { class: crate::canonical::ErrorClass::AuthExpired | crate::canonical::ErrorClass::AuthRevoked, .. }))
            && !delivery.cancel.is_cancelled()
            && let Some(generation) = state.generation
        {
            // Preserve legacy refresh-on-next-access without synchronously
            // refreshing/replaying, or invalidating a newer credential.
            recovery_error = match guarded(&delivery.cancel,
                delivery.bounded(Instant::now() + self.engine.timeouts.first_event, crate::canonical::TimeoutPhase::FirstEvent),
                self.engine.access.invalidate_rejected(&self.account.id, generation)).await
            {
                Ok(Ok(_)) => None,
                Ok(Err(error)) => Some(error::preflight(error)),
                Err(error) => Some(error),
            };
        }
        if let Some(facts) = state.progress.cache_writes() {
            applicability = applicability.with_cache_writes(facts);
        }
        if let Some(captured) = &state.image_usage {
            let mut captured = captured.lock();
            state.raw_usage = std::mem::take(&mut captured.raw_usage);
            state.usage = captured.usage;
            state.response_id = captured.response_id.take();
        }
        if applicability.images == crate::pricing::normalize::Applicability::Applicable {
            applicability.observed_output_images = Some(state.images);
        }
        let class = result.as_ref().err().and_then(error::class);
        let retry_after_ms = result
            .as_ref()
            .err()
            .and_then(|e| error::retry_ms(e, now_ms()));
        let status = match &result {
            Ok(()) => AttemptStatus::Succeeded,
            Err(GatewayError::Cancelled) => AttemptStatus::Cancelled,
            Err(_) if delivery.first_byte_ms.is_some() => AttemptStatus::FailedAfterDelivery,
            Err(_) => AttemptStatus::FailedBeforeDelivery,
        };
        let mut accounting = account(
            self.account.family,
            self.model.protocol,
            state.raw_usage.value.as_ref(),
            &applicability,
        );
        accounting.completeness = if state.raw_usage.final_usage {
            crate::pricing::normalize::UsageCompleteness::Complete
        } else if state.raw_usage.value.is_some() {
            crate::pricing::normalize::UsageCompleteness::Partial
        } else {
            crate::pricing::normalize::UsageCompleteness::Unknown
        };
        let claude_response = (result.is_ok() && self.account.family == crate::provider::ProviderFamily::Anthropic)
            .then(|| super::ClaudeResponse { request_id: state.provider_request_id.take(), message_id: state.response_id.clone() });
        self.engine
            .ledger
            .finish_attempt(
                &id,
                AttemptOutcome {
                    status,
                    http_status: state.status,
                    error_class: class,
                    failure: result.as_ref().err().cloned(),
                    retry_after_ms,
                    upstream_response_id: state.response_id,
                    usage: state.usage,
                    accounting,
                    finished_ms: now_ms(),
                },
            )
            .await
            .map_err(|_| GatewayError::Internal)?;
        let observation = AttemptObservation {
            result: match &result {
                Ok(()) => AttemptResult::Succeeded,
                // A credential waiting for another machine's refresh fails here
                // at once on every request, with no backoff in AccessProvider,
                // so it stayed the cold pick and failed every request (#366).
                // Pause it briefly, bound to the generation the attempt started
                // from: new material lifts it at once, and a lease takeover is
                // retried within a minute. Other preflight failures stay owned
                // by AccessProvider, which already backs off their token retries.
                Err(GatewayError::Preflight { kind: crate::canonical::error::PreflightKind::AwaitingRefresh, .. }) => match fresh_generation {
                    Some(generation) => AttemptResult::CredentialFailed {
                        class: crate::canonical::ErrorClass::Transient, retry_after_ms: None, generation,
                    },
                    None => AttemptResult::Cancelled,
                },
                Err(GatewayError::Preflight { .. } | GatewayError::Cancelled | GatewayError::Timeout { .. } | GatewayError::Interrupted | GatewayError::Unauthorized | GatewayError::Internal) => AttemptResult::Cancelled,
                // Anthropic subscription rejection is owned by AccessProvider.
                // Legacy auth cooldowns bind only the actually sent generation.
                Err(GatewayError::Upstream { class: rejected @ (crate::canonical::ErrorClass::AuthExpired | crate::canonical::ErrorClass::AuthRevoked), .. }) => {
                    if self.oauth_recovery() { AttemptResult::Cancelled }
                    else { match state.generation {
                        Some(generation) => AttemptResult::CredentialFailed { class: *rejected, retry_after_ms, generation },
                        None => AttemptResult::Cancelled,
                    } }
                },
                Err(GatewayError::Upstream { class: crate::canonical::ErrorClass::Forbidden, .. }) => match state.generation {
                    Some(generation) => AttemptResult::CredentialFailed { class: crate::canonical::ErrorClass::Forbidden, retry_after_ms, generation },
                    None => AttemptResult::Cancelled,
                },
                Err(GatewayError::Upstream { class: rejected @ crate::canonical::ErrorClass::QuotaExhausted { .. }, diagnostic: Some(diagnostic), .. })
                    if self.account.family == crate::provider::ProviderFamily::OpenAi
                        && self.account.channel == crate::provider::Channel::Subscription
                        && diagnostic.code == Some(crate::canonical::UpstreamErrorCode::BillingHardLimitReached) => AttemptResult::QuotaFailed {
                            class: *rejected, retry_after_ms, funding: crate::quota::QuotaFunding::PaidCredits,
                        },
                // The official client broke its own stream contract (#148).
                // Every account runs the same client, so cooling this one only
                // moves OMP's retry off its warm prompt cache.
                Err(GatewayError::Upstream { class: crate::canonical::ErrorClass::Transient, diagnostic: Some(diagnostic), .. })
                    if crate::auth::native::supported(self.account.family, &self.account.channel)
                        && diagnostic.phase == crate::canonical::UpstreamPhase::SseStream
                        && diagnostic.event == Some(crate::canonical::UpstreamEvent::InvalidFrame) => AttemptResult::Cancelled,
                Err(_) => AttemptResult::Failed {
                    class: class.unwrap_or(crate::canonical::ErrorClass::Transient),
                    retry_after_ms,
                },
            },
            affinity: self.request.affinity.clone(),
            ttft_ms: delivery
                .first_byte_ms
                .map(|at| at.saturating_sub(started_ms).max(0) as u64),
            latency_ms: Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64),
            quota: state.quota,
            now_ms: now_ms(),
        };
        // Observation may wait on the Gateway writer (changed quota, cooldown
        // commits), so it runs on the blocking pool, never a Tokio worker.
        let router = self.snapshot.router.clone();
        let candidate = self.candidate.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || router.observe(&candidate, &observation)).await
            && error.is_panic()
        {
            std::panic::resume_unwind(error.into_panic());
        }
        self.engine.source.debit(self.caller, &id).await?;
        if let Some(response) = claude_response { self.request.termination.set_claude_response(response); }
        if let Some(error) = recovery_error { return Err(error); }
        if recovery.is_some() { return Ok(recovery); }
        if crate::auth::native::supported(self.account.family, &self.account.channel)
            && state.progress.dispatch_count() != 0
            && result.as_ref().is_err_and(error::native_retry_terminal)
        {
            *spent_native_retry = true;
        }
        result.map(|()| {
            if let Some(guard) = post_response_guard { guard.disarm(); }
            None
        })
    }

    async fn send(
        &self,
        id: &AttemptId,
        body: UpstreamBody,
        cancel: CancellationToken,
        delivery: &mut Delivery,
        state: &mut State,
        grant: Option<crate::auth::AccessGrant>,
    ) -> Result<(), GatewayError> {
        let first_event = Instant::now() + self.engine.timeouts.first_event;
        let first_bound = delivery.bounded(first_event, crate::canonical::TimeoutPhase::FirstEvent);
        let progress = state.progress.clone();
        let replay = grant.is_some();
        let grant = match grant {
            Some(grant) => grant,
            None => guarded(&delivery.cancel, first_bound, self.engine.access.access(&self.account.id))
                .await?.map_err(error::preflight)?,
        };
        state.generation = Some(grant.generation);
        if !replay && self.oauth_recovery()
            && let crate::auth::AuthHeader::Bearer(bearer) = &grant.header
        {
            // A new generation can re-save identical token bytes. Retain this
            // attempt's zeroizing bearer solely to reject that unsafe replay.
            state.sent_bearer = Some(bearer.clone());
        }
        let rule = self.snapshot.policy.accounts.get(&self.account.id);
        let mut headers = HeaderMap::new();
        if let Some(rule) = rule {
            for (name, value) in &rule.headers {
                let name =
                    HeaderName::try_from(name.as_str()).map_err(|_| GatewayError::Internal)?;
                let value =
                    HeaderValue::try_from(value.as_str()).map_err(|_| GatewayError::Internal)?;
                headers.insert(name, value);
            }
        }
        let operation = match &self.request.operation {
            ClientOperation::Generate(_) => UpstreamOperation::Generate,
            ClientOperation::CountTokens(_) => UpstreamOperation::CountTokens,
            ClientOperation::ResponsesCompact(_) => UpstreamOperation::ResponsesCompact,
            ClientOperation::Images(image) => match image.operation {
                crate::images::ImageOperation::Generations => UpstreamOperation::ImageGenerations,
                crate::images::ImageOperation::Edits => UpstreamOperation::ImageEdits,
            },
            ClientOperation::ListModels => return Err(GatewayError::Internal),
        };
        let streaming = self.request.operation.stream();
        let proxy = rule.and_then(|rule| rule.proxy.clone());
        let mut extra_headers = self.request.forward_headers.clone();
        if self.account.family == crate::provider::ProviderFamily::OpenCode {
            use sha2::{Digest, Sha256};
            let session = format!(
                "{:x}",
                Sha256::digest(
                    self.request
                        .affinity
                        .as_ref()
                        .map_or(self.request_id.as_str(), |key| key.as_str())
                        .as_bytes()
                )
            );
            extra_headers.insert(
                "x-noli-session",
                HeaderValue::from_str(&session).map_err(|_| GatewayError::Internal)?,
            );
        }
        let ctx = AttemptCtx {
            request: self.request_id.clone(),
            attempt: id.clone(),
            operation,
            account: AccountCtx {
                record: self.account.clone(),
                access: grant.clone(),
                proxy: proxy.clone(),
                headers,
            },
            access: grant,
            upstream_model: self.model.upstream_model.clone(),
            proxy,
            extra_headers,
            timeouts: crate::provider::AttemptTimeouts { first_event, total: delivery.total_deadline },
            progress: progress.clone(),
            stream: streaming,
            native_tools: self.model.rule.native_tools.unwrap_or_default(),
            client_frames: self.request.client_frames.clone(),
            session: self.request.session.clone(),
            caller: Some(self.caller.clone()),
            native: self.request.native.clone(),
            input_accepted: delivery.input_accepted.clone(),
        };
        // Finalizing the rejected attempt may wait on durable writers. Recheck
        // the returned grant and holder lease at dispatch, not only at reject.
        if replay && !self.engine.access.replay_eligible(&self.account.id, ctx.access.generation) {
            return Err(error::preflight(crate::auth::AuthError::AwaitingRefresh(self.account.id.clone())));
        }
        // Credential refresh and durable accounting may outlive the route's
        // eligibility. A held concurrency slot is not permission to dispatch a
        // disabled, exhausted or revoked account (including native retries).
        if !self.snapshot.router.dispatch_allowed(self.candidate, self.permit) {
            return Err(GatewayError::Preflight {
                kind: crate::canonical::error::PreflightKind::Unavailable,
                status: None,
                retry_after_ms: None,
            });
        }
        if crate::auth::native::supported(self.account.family, &self.account.channel) {
            let route = self.snapshot.router.clone().dispatch_check(self.candidate.clone(), self.permit);
            let access = self.engine.access.clone();
            let account = self.account.id.clone();
            let generation = ctx.access.generation;
            progress.set_dispatch_check(std::sync::Arc::new(move || {
                route() && access.dispatch_eligible(&account, generation)
                    && (!replay || access.replay_eligible(&account, generation))
            }));
        }
        let response = guarded(
            &delivery.cancel,
            first_bound,
            self.adapter.send(ctx, body, cancel.clone()),
        )
        .await?;
        let mut response = match response {
            Ok(response) => response,
            Err(failure) => {
                // An adapter that returns an HTTP failure as an error (Claude)
                // keeps its headers here: a 429's quota state is still observed.
                if let Some(headers) = progress.take_error_headers() {
                    state.quota = self.adapter.observe_quota(&headers, now_ms());
                }
                return Err(error::provider(failure, &self.model.upstream_model));
            }
        };
        state.status = Some(response.status);
        if self.account.family == crate::provider::ProviderFamily::Anthropic {
            state.provider_request_id = response.headers.get("request-id")
                .and_then(|value| value.to_str().ok()).filter(|value| value.len() <= 256).map(str::to_owned);
        }
        state.quota = self.adapter.observe_quota(&response.headers, now_ms());
        if !(200..300).contains(&response.status) && response.status != 101 {
            let mut bytes = Vec::new();
            while let Some(chunk) = guarded(
                &delivery.cancel,
                first_bound,
                response.body.next(),
            )
            .await?
            {
                let chunk =
                    chunk.map_err(|error| error::provider(error, &self.model.upstream_model))?;
                if bytes.len().saturating_add(chunk.raw.len()) > 64 * 1024 {
                    break;
                }
                bytes.extend_from_slice(&chunk.raw);
            }
            return Err(GatewayError::Upstream { class: self
                .adapter
                .classify(response.status, &response.headers, &bytes),
            status: response.status,
            retry_after_ms: response
                .headers
                .get(http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .map(|s| s.saturating_mul(1000)), diagnostic: None });
        }
        if self.account.family == crate::provider::ProviderFamily::Anthropic {
            self.request.termination.set_claude_request_id(response.headers.get("request-id").cloned());
        }
        // Accepted upstream (any family serving the route): only now may a
        // managed reference be spent.
        self.request.termination.set_claude_accepted(true);
        let framing = Framing::response(response.status, &response.headers);
        if self.image_surface.is_some() {
            let captured = std::sync::Arc::new(parking_lot::Mutex::new(CapturedUsage::default()));
            state.image_usage = Some(captured.clone());
            let mut accounting_wire = WireFrames::new(framing);
            let protocol = self.model.protocol;
            response.body = response
                .body
                .map(move |result| {
                    if let Ok(chunk) = &result {
                        let mut captured = captured.lock();
                        for event in &chunk.events {
                            match event {
                                StreamEvent::Start { response_id, .. } => {
                                    captured.response_id = response_id.clone()
                                }
                                StreamEvent::Usage(usage) => captured.usage = *usage,
                                _ => {}
                            }
                        }
                        for frame in accounting_wire.push(chunk.raw.clone()).map_err(error::admission)? {
                            if let Some(value) = super::wire::json(&frame, framing, protocol).map_err(error::admission)? {
                                captured.raw_usage.observe(protocol, &value);
                            }
                        }
                        if chunk.events.iter().any(StreamEvent::is_terminal) {
                            for frame in accounting_wire.finish().map_err(error::admission)? {
                                if let Some(value) = super::wire::json(&frame, framing, protocol).map_err(error::admission)? {
                                    captured.raw_usage.observe(protocol, &value);
                                }
                            }
                        }
                    }
                    result
                })
                .boxed();
            response = self.engine.images.wrap(
                self.request_id.clone(),
                id.clone(),
                self.model.protocol,
                streaming,
                response,
                cancel,
            );
        }
        let same_wire = self.request.protocol == self.model.protocol
            || matches!(
                (self.request.protocol, self.model.protocol),
                (
                    crate::canonical::WireProtocol::OpenAiResponses,
                    crate::canonical::WireProtocol::CodexResponses
                ) | (
                    crate::canonical::WireProtocol::CodexResponses,
                    crate::canonical::WireProtocol::OpenAiResponses
                )
            );
        let passthrough = (same_wire
            || matches!(self.request.operation, ClientOperation::Images(_)))
            && match self.request.transport {
                ClientTransport::Internal => false,
                ClientTransport::WebSocket => framing == Framing::WebSocket,
                ClientTransport::Http => {
                    if streaming {
                        framing == Framing::Sse
                    } else {
                        framing == Framing::Json
                    }
                }
            };
        let mut wire = WireFrames::new(framing);
        let mut transferred = 0usize;
        let mut terminal = false;
        let mut buffered = Vec::new();
        let mut preamble = Vec::new();
        let mut preamble_len = 0usize;
        let mut clock = StreamClock::new(first_event, self.engine.timeouts.stream_idle);
        loop {
            let next = tokio::select! {
                biased;
                next = guarded(&delivery.cancel, if streaming { clock.bound(&progress, delivery) } else { crate::provider::Deadline::at(delivery.total_deadline.ok_or(GatewayError::Internal)?, crate::canonical::TimeoutPhase::Total) }, response.body.next()) => {
                    match next {
                        Err(GatewayError::Timeout { phase: crate::canonical::TimeoutPhase::StreamIdle })
                            if clock.deadline(&progress) > Instant::now() => continue,
                        other => other?,
                    }
                },
                _ = tokio::time::sleep(delivery.keepalive.max(Duration::from_millis(1))), if delivery.first_byte_ms.is_some() && streaming => {
                    delivery.send(ClientChunk::Event(StreamEvent::Keepalive), Some(id), &*self.engine.ledger).await?;
                    continue;
                }
            };
            let Some(chunk) = next else {
                break;
            };
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    // Native non-stream decoders can reject the completion
                    // after all raw bytes arrived. Keep its usage for debit.
                    if framing == Framing::Json {
                        for frame in wire.finish()? {
                            if let Some(value) = super::wire::json(&frame, framing, self.model.protocol)? {
                                state.raw_usage.observe(self.model.protocol, &value);
                            }
                        }
                    }
                    return Err(error::provider(error, &self.model.upstream_model));
                }
            };
            let semantic_progress = streaming && clock.observe(&chunk);
            let processing_started = Instant::now();
            if streaming && clock.deadline(&progress) <= Instant::now() {
                return Err(GatewayError::Timeout { phase: clock.phase() });
            }
            for event in &chunk.events {
                if !matches!(event, StreamEvent::Keepalive | StreamEvent::Error(_)) {
                    progress.commit();
                }
                match event {
                    StreamEvent::Start { response_id, .. } => {
                        state.response_id = response_id.clone();
                        // Native records the request id on the assistant
                        // message at receipt; the next turn may follow before
                        // this stream is drained or completion is observed.
                        if let (Some(request), Some(message)) = (&state.provider_request_id, response_id)
                            && self.account.family == crate::provider::ProviderFamily::Anthropic
                        {
                            self.request.termination.claude_receipt(request, message);
                        }
                    }
                    StreamEvent::Usage(usage) => state.usage = *usage,
                    StreamEvent::ImageOutput { .. } => {
                        state.images = state.images.saturating_add(1)
                    }
                    _ => {}
                }
            }
            let failure = chunk.events.iter().find_map(|event| match event {
                StreamEvent::Error(error) => Some(error.clone()),
                _ => None,
            });
            let finishing = streaming && failure.is_none()
                && chunk.events.iter().any(|event| matches!(event, StreamEvent::Stop(_)));
            if !streaming {
                transferred = transferred.checked_add(chunk.raw.len()).ok_or(
                    GatewayError::PayloadTooLarge {
                        limit: super::wire::BODY_LIMIT as u64,
                    },
                )?;
                if transferred > super::wire::BODY_LIMIT {
                    return Err(GatewayError::PayloadTooLarge {
                        limit: super::wire::BODY_LIMIT as u64,
                    });
                }
            }
            let frames = wire.push(chunk.raw)?;
            // JSON framing buffers until EOF. A decoder may report failure
            // first, so drain its complete buffered document for accounting
            // before taking any error return below.
            let mut frames = if failure.is_some() && framing == Framing::Json {
                wire.finish()?
            } else {
                frames
            };
            // Codec failures without a native error envelope must not leak an
            // invalid frame before the executor can select a clean retry.
            if let Some(error) = &failure {
                let mut native_error = false;
                for frame in &frames {
                    if let Some(value) = super::wire::json(frame, framing, self.model.protocol)? {
                        state.raw_usage.observe(self.model.protocol, &value);
                        native_error |= super::wire::raw_error(&value);
                    }
                }
                if !native_error { return Err(error.clone()); }
            }
            // Hold the native terminal locally. Success cannot be sealed while
            // earlier frames in the same upstream read still need delivery credit.
            let native_terminal = if finishing && passthrough && framing != Framing::Json {
                let frame = frames.pop();
                if let Some(value) = frame.as_ref().map(|frame| super::wire::json(frame, framing, self.model.protocol)).transpose()?.flatten() {
                    state.raw_usage.observe(self.model.protocol, &value);
                }
                frame
            } else {
                None
            };
            for frame in frames {
                let admitted = super::wire::json(&frame, framing, self.model.protocol)?;
                if let Some(value) = admitted.as_ref() {
                    state.raw_usage.observe(self.model.protocol, value);
                    if super::wire::raw_error(value) {
                        if passthrough
                            && self.request.client_frames.as_ref().is_some_and(|frames| frames.consumed())
                            && matches!(failure.as_ref(), Some(GatewayError::Upstream { class: crate::canonical::ErrorClass::InvalidRequest, status: 400, .. }))
                            && let Some(frame) = super::wire::native_recovery_error(self.model.protocol, framing, value)
                        {
                            delivery.send(ClientChunk::Raw(frame), Some(id), &*self.engine.ledger).await?;
                            delivery.native_terminal = true;
                        }
                        return Err(failure.clone().unwrap_or_else(|| GatewayError::Upstream { class: self.adapter.classify(502, &response.headers, &frame),
                        status: 502,
                        retry_after_ms: None, diagnostic: None }));
                    }
                }
                if passthrough {
                    if delivery.first_byte_ms.is_none() && super::wire::keepalive(&frame, framing, self.model.protocol, admitted.as_ref()) {
                        preamble_len = preamble_len.saturating_add(frame.len());
                        if preamble_len > super::wire::BODY_LIMIT {
                            return Err(GatewayError::PayloadTooLarge {
                                limit: super::wire::BODY_LIMIT as u64,
                            });
                        }
                        preamble.push(frame);
                        continue;
                    }
                    for frame in preamble.drain(..) {
                        delivery
                            .send(ClientChunk::Raw(frame), Some(id), &*self.engine.ledger)
                            .await?;
                    }
                    delivery
                        .send(ClientChunk::Raw(frame), Some(id), &*self.engine.ledger)
                        .await?;
                }
            }
            for event in chunk.events {
                match &event {
                    StreamEvent::Error(error) => return Err(error.clone()),
                    StreamEvent::Stop(_) => terminal = true,
                    _ => {}
                }
                if matches!(event, StreamEvent::Keepalive) && delivery.first_byte_ms.is_none() {
                    continue;
                }
                if !passthrough {
                    let Some(event) = super::prepare::response_event(event, self.model.protocol, self.request.protocol)? else { continue; };
                    if streaming {
                        delivery
                            .send(ClientChunk::Event(event), Some(id), &*self.engine.ledger)
                            .await?;
                    } else {
                        buffered.push(event);
                    }
                }
            }
            if semantic_progress { clock.pause(processing_started.elapsed()); }
            if terminal {
                if finishing {
                    if !self.request.termination.complete() {
                        return Err(self.request.termination.error().unwrap_or(GatewayError::Cancelled));
                    }
                    state.completed = true;
                    if let Some(frame) = native_terminal {
                        delivery.terminal = Some(ClientChunk::Raw(frame));
                    }
                }
                if passthrough && framing != Framing::Json {
                    delivery.native_terminal = true;
                }
                break;
            }
        }
        for frame in wire.finish()? {
            if let Some(value) = super::wire::json(&frame, framing, self.model.protocol)? {
                state.raw_usage.observe(self.model.protocol, &value);
                if super::wire::raw_error(&value) {
                    return Err(GatewayError::Interrupted);
                }
            }
            if passthrough {
                state.json = Some(frame);
            }
        }
        if !terminal && operation == UpstreamOperation::Generate {
            return Err(GatewayError::Interrupted);
        }
        if let Some(bytes) = state.json.take() {
            delivery
                .send(ClientChunk::Raw(bytes), Some(id), &*self.engine.ledger)
                .await?;
            delivery.native_terminal = true;
        } else if !passthrough {
            for event in buffered {
                delivery
                    .send(ClientChunk::Event(event), Some(id), &*self.engine.ledger)
                    .await?;
            }
        }
        if !self.request.termination.complete() {
            return Err(self.request.termination.error().unwrap_or(GatewayError::Cancelled));
        }
        Ok(())
    }
}

/// Pings and incomplete frames prove transport activity but cannot keep a
/// generation alive forever: semantic silence is capped at three idle windows.
struct StreamClock {
    first_event: Instant,
    idle: Duration,
    semantic: Option<Instant>,
    activity: Option<Instant>,
}
impl StreamClock {
    fn new(first_event: Instant, idle: Duration) -> Self {
        Self { first_event, idle, semantic: None, activity: None }
    }
    fn observe(&mut self, chunk: &crate::provider::UpstreamChunk) -> bool {
        let now = Instant::now();
        if !chunk.raw.is_empty() { self.activity = Some(now); }
        if chunk.events.iter().any(|event| !matches!(event, StreamEvent::Keepalive | StreamEvent::Error(_))) {
            self.semantic = Some(now);
            self.activity = Some(now);
            true
        } else { false }
    }
    fn pause(&mut self, blocked: Duration) {
        self.first_event += blocked;
        if let Some(at) = &mut self.semantic { *at += blocked; }
        if let Some(at) = &mut self.activity { *at += blocked; }
    }
    fn deadline(&self, progress: &crate::provider::AttemptProgress) -> Instant {
        match self.semantic {
            None => self.first_event,
            Some(semantic) => {
                let activity = progress.last_received().into_iter().chain(self.activity).max().unwrap_or(semantic);
                (activity + self.idle).min(semantic + self.idle.saturating_mul(3))
            }
        }
    }
    fn phase(&self) -> crate::canonical::TimeoutPhase {
        if self.semantic.is_some() { crate::canonical::TimeoutPhase::StreamIdle }
        else { crate::canonical::TimeoutPhase::FirstEvent }
    }
    fn bound(&self, progress: &crate::provider::AttemptProgress, delivery: &Delivery) -> crate::provider::Deadline {
        delivery.bounded(self.deadline(progress), if self.semantic.is_some() {
            crate::canonical::TimeoutPhase::StreamIdle
        } else { crate::canonical::TimeoutPhase::FirstEvent })
    }
}
#[derive(Default)]
struct State {
    progress: crate::provider::AttemptProgress,
    generation: Option<crate::auth::refresh::CredentialGeneration>,
    sent_bearer: Option<zeroize::Zeroizing<String>>,
    status: Option<u16>,
    response_id: Option<String>,
    provider_request_id: Option<String>,
    usage: UsageReport,
    raw_usage: RawUsage,
    image_usage: Option<std::sync::Arc<parking_lot::Mutex<CapturedUsage>>>,
    images: u64,
    quota: Option<crate::quota::QuotaObservation>,
    json: Option<Bytes>,
    completed: bool,
}

#[derive(Default)]
struct CapturedUsage {
    raw_usage: RawUsage,
    usage: UsageReport,
    response_id: Option<String>,
}
