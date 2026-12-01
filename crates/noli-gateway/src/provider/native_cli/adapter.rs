use std::sync::Arc;
use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, stream};
use http::HeaderMap;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use crate::{accounts::AccountRecord, canonical::{CanonicalRequest, ErrorClass, WireProtocol}, quota::QuotaObservation,
    protocol::{StreamDecoder, StreamTransport}, provider::{AccountCtx, AttemptCtx, Channel, DiscoveredModel, KeyPrefix, ModelCapabilities, PassthroughRewrite, ProviderAdapter, ProviderError, ProviderFamily, UpstreamBody, UpstreamChunk, UpstreamOperation, UpstreamResponse}};
use super::{NativeClientHost, host::reject_headers};
use crate::provider::openai::reasoning::{ReplayBinding, ReplayGuard, caller_fingerprint};

/// Only subscription accounts take the official-client path. Metered adapters
/// retain their existing request, discovery and credential behavior unchanged.
pub struct NativeAdapter {
    api: Arc<dyn ProviderAdapter>,
    host: Arc<NativeClientHost>,
}
impl NativeAdapter {
    pub fn new(api: Arc<dyn ProviderAdapter>, host: Arc<NativeClientHost>) -> Self { Self { api, host } }
    fn subscription(&self, channel: &Channel) -> bool { auth_supported(self.family(), channel) }
}
fn auth_supported(family: ProviderFamily, channel: &Channel) -> bool { crate::auth::native::supported(family, channel) }
fn protocol(family: ProviderFamily) -> WireProtocol {
    match family { ProviderFamily::Anthropic => WireProtocol::AnthropicMessages, _ => WireProtocol::CodexResponses }
}

#[async_trait]
impl ProviderAdapter for NativeAdapter {
    fn family(&self) -> ProviderFamily { self.api.family() }
    fn replay_guard(&self) -> Option<Arc<ReplayGuard>> { self.api.replay_guard() }
    fn native_protocol(&self, channel: &Channel, model: &str) -> WireProtocol {
        if self.subscription(channel) { protocol(self.family()) } else { self.api.native_protocol(channel, model) }
    }
    fn capabilities(&self, account: &AccountRecord, model: &str) -> Option<ModelCapabilities> {
        if self.subscription(&account.channel) { None } else { self.api.capabilities(account, model) }
    }
    fn supports_history_projection(&self, protocol: WireProtocol) -> bool { self.api.supports_history_projection(protocol) }
    async fn project_history(&self, request: &CanonicalRequest, caller: &crate::caller::CallerIdentity,
        target: Option<&crate::canonical::ReasoningOrigin>, protocol: WireProtocol, bytes: Bytes,
    ) -> Result<Bytes, ProviderError> { self.api.project_history(request, caller, target, protocol, bytes).await }
    async fn discover(&self, account: &AccountCtx, cancel: &CancellationToken) -> Result<Vec<DiscoveredModel>, ProviderError> {
        if !self.subscription(&account.record.channel) { return self.api.discover(account, cancel).await; }
        reject_headers(&account.headers)?;
        let discovery = self.host.discover(account, cancel).await?;
        let models = discovery.get("models").and_then(Value::as_array).filter(|models| models.len() <= 4096)
            .ok_or_else(|| ProviderError::Decode("invalid native model catalog".into()))?;
        models.iter().map(|model| discovered_model(self.family(), model)).collect()
    }
    fn builtin_models(&self, account: &AccountRecord) -> Option<Arc<[DiscoveredModel]>> {
        if self.subscription(&account.channel) { None } else { self.api.builtin_models(account) }
    }
    async fn send(&self, ctx: AttemptCtx, body: UpstreamBody, cancel: CancellationToken) -> Result<UpstreamResponse, ProviderError> {
        if !self.subscription(&ctx.account.record.channel) { return self.api.send(ctx, body, cancel).await; }
        let cancel = cancel.child_token();
        if ctx.operation != UpstreamOperation::Generate {
            return Err(ProviderError::Unsupported("official-client non-inference endpoint".into()));
        }
        reject_headers(&ctx.account.headers)?;
        let betas = native_header_betas(&ctx.extra_headers)?;
        if ctx.client_frames.is_some() || ctx.native_tools.x_search {
            return Err(ProviderError::Unsupported("native client steering or hosted tools".into()));
        }
        let context = ctx.native.as_ref().ok_or_else(|| ProviderError::Unsupported("authenticated native request context".into()))?;
        let native = protocol(self.family());
        let model = ctx.upstream_model.clone();
        let bytes = tokio::task::spawn_blocking(move || match body {
            UpstreamBody::Passthrough { protocol, bytes, rewrite } if protocol == native
                || (native == WireProtocol::CodexResponses && protocol == WireProtocol::OpenAiResponses) => {
                if rewrite.model.as_ref().is_some_and(|rewrite| rewrite != &model) { return Err(ProviderError::Unsupported("conflicting native model rewrite".into())); }
                crate::translate::passthrough(bytes, &PassthroughRewrite { model: Some(model) })
                    .map_err(|_| ProviderError::Unsupported("native body rewrite".into()))
            }
            UpstreamBody::Canonical(mut request) => {
                request.model = model;
                crate::protocol::emit_request(native, &request).map_err(|_| ProviderError::Unsupported("canonical native request encoding".into()))
            }
            _ => Err(ProviderError::Unsupported("non-native request body".into())),
        }).await.map_err(|_| ProviderError::Transport("native request encoder unavailable".into()))??;
        let replay = self.api.replay_guard().ok_or_else(|| ProviderError::Unsupported("native history provenance".into()))?;
        let binding = ReplayBinding { caller: ctx.caller.as_deref().map(caller_fingerprint), origin: crate::canonical::ReasoningOrigin {
            family: self.family(), account: ctx.account.record.id.clone(), upstream_model: ctx.upstream_model.clone(),
        }};
        let source = bytes.clone();
        let request = tokio::task::spawn_blocking(move || crate::protocol::parse_request(native, &source, None)).await
            .map_err(|_| ProviderError::Transport("native history parser unavailable".into()))?
            .map_err(|_| ProviderError::Unsupported("native history encoding".into()))?;
        let bytes = if self.family() == ProviderFamily::Anthropic {
            let caller = ctx.caller.as_deref().ok_or_else(|| ProviderError::Unsupported("authenticated native caller".into()))?;
            // Claude signatures are caller/model-bound but portable between accounts.
            // Reuse the same authenticated projection as the metered Claude route.
            self.api.project_history(&request, caller, Some(&binding.origin), native, bytes).await?
        } else {
            // Codex ciphertext is bound to the exact originating account too.
            replay.check_request_async(&request, &binding, false).await?;
            bytes
        };
        let mut body: Value = tokio::task::spawn_blocking(move || serde_json::from_slice(&bytes)).await
            .map_err(|_| ProviderError::Transport("native request encoder unavailable".into()))?
            .map_err(|_| ProviderError::Decode("invalid native request".into()))?;
        if !betas.is_empty() {
            let object = body.as_object_mut().ok_or_else(|| ProviderError::Decode("invalid native request object".into()))?;
            let current = object.entry("betas").or_insert_with(|| json!([]));
            let current = current.as_array_mut().ok_or_else(|| ProviderError::Unsupported("conflicting native beta controls".into()))?;
            for beta in betas { if !current.iter().any(|value| value.as_str() == Some(&beta)) { current.push(json!(beta)); } }
        }
        let params = json!({"id":ctx.attempt.to_string(),"session":context.session,"purpose":context.purpose,"model":ctx.upstream_model,"body":body,"omitOmpCacheKey":context.omit_omp_cache_key,"omitOmpSessionMetadata":context.omit_omp_session_metadata});
        let mut receive = self.host.call(&ctx.account, &ctx.access, context, ctx.proxy.as_ref(), "infer", params, cancel.clone(), Some((ctx.input_accepted.clone(), ctx.progress.clone()))).await?;
        let first_deadline = ctx.timeouts.first_event_deadline();
        let first = loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                _ = first_deadline.wait() => { cancel.cancel(); return Err(first_deadline.error()); },
                value = receive.recv() => match value {
                    Some(Ok(value)) if value.pointer("/event/type").and_then(Value::as_str) == Some("sse") => break value,
                    Some(Ok(value)) if value.pointer("/event/type").and_then(Value::as_str) == Some("quota") => observe_native_quota(&ctx.progress, self.family(), &value),
                    Some(Ok(value)) if value.get("result").is_some() => return Err(ProviderError::Decode("native inference ended without output".into())),
                    Some(Ok(_)) => {},
                    Some(Err(error)) => return Err(scope_quota(self.family(), &ctx.progress, error)),
                    None => return Err(ProviderError::Transport("official client exited".into())),
                }
            }
        };
        // Native dispatch acknowledgement fences downstream inference; only a
        // definitive pre-output provider rejection releases that fence.
        ctx.progress.commit();
        let state = Output { receive, first: Some(first), decoder: StreamDecoder::new(native, StreamTransport::Sse),
            cancel, progress: ctx.progress, done: false, complete: false, terminal: None, protocol: native, family: self.family(), deadline: ctx.timeouts.body_deadline(), replay, binding };
        let body = stream::unfold(state, |mut state| async move {
            if state.done { return None; }
            loop {
                let value = if let Some(first) = state.first.take() { Some(Ok(first)) } else {
                    tokio::select! {
                        biased;
                        _ = state.cancel.cancelled() => Some(Err(ProviderError::Cancelled)),
                        _ = state.deadline.wait() => Some(Err(state.deadline.error())),
                        value = state.receive.recv() => value,
                    }
                };
                match value {
                    Some(Ok(mut value)) => match value.pointer("/event/type").and_then(Value::as_str) {
                        Some("sse") => {
                            if state.terminal.is_some() {
                                state.done = true;
                                return Some((Err(ProviderError::Decode("native output after terminal response".into())), state));
                            }
                            let Some(Value::String(data)) = value.pointer_mut("/event/data").map(Value::take) else {
                                state.done = true;
                                return Some((Err(ProviderError::Decode("invalid native SSE frame".into())), state));
                            };
                            let raw = Bytes::from(data);
                            state.progress.received(raw.len());
                            let mut events = if raw.len() > 64 * 1024 {
                                let mut decoder = std::mem::replace(&mut state.decoder, StreamDecoder::new(state.protocol, StreamTransport::Sse));
                                let source = raw.clone();
                                match tokio::task::spawn_blocking(move || { let events = decoder.push(&source); (decoder, events) }).await {
                                    Ok((decoder, events)) => { state.decoder = decoder; events.into_iter().collect() },
                                    Err(_) => { state.done = true; return Some((Err(ProviderError::Decode("native decoder unavailable".into())), state)); },
                                }
                            } else { state.decoder.push(&raw).into_iter().collect() };
                            if let Err(error) = state.observe(&raw, &mut events).await {
                                state.done = true;
                                return Some((Err(error), state));
                            }
                            let terminal = events.iter().any(|event| matches!(event, crate::canonical::StreamEvent::Stop(_)))
                                && !events.iter().any(|event| matches!(event, crate::canonical::StreamEvent::Error(_)));
                            let chunk = UpstreamChunk { raw, events };
                            if terminal {
                                // Responses completes on its wire before the official
                                // turn bookkeeping/result. Retain only this one bounded
                                // terminal frame: live deltas already passed through.
                                // Publishing Stop now would make the executor drop the
                                // receiver/cancel this still-active native invocation.
                                state.terminal = Some(chunk);
                                continue;
                            }
                            return Some((Ok(chunk), state));
                        }
                        Some("complete") => state.complete = true,
                        Some("quota") => observe_native_quota(&state.progress, state.family, &value),
                        _ if value.get("result").is_some() => {
                            state.done = true;
                            if !state.complete { return Some((Err(ProviderError::Decode("native inference missing completion".into())), state)); }
                            let mut events = state.decoder.finish().into_iter().collect();
                            if let Err(error) = state.observe(&Bytes::new(), &mut events).await { return Some((Err(error), state)); }
                            let mut chunk = if events.iter().any(|event| matches!(event, crate::canonical::StreamEvent::Error(_))) {
                                UpstreamChunk { raw: Bytes::new(), events: smallvec::SmallVec::new() }
                            } else {
                                state.terminal.take().unwrap_or_else(|| UpstreamChunk { raw: Bytes::new(), events: smallvec::SmallVec::new() })
                            };
                            chunk.events.extend(events);
                            return Some((Ok(chunk), state));
                        }
                        _ => {},
                    },
                    Some(Err(error)) => { state.done = true; let error = scope_quota(state.family, &state.progress, error); return Some((Err(error), state)); }
                    None => { state.done = true; return Some((Err(ProviderError::Transport("official client exited".into())), state)); }
                }
            }
        }).boxed();
        let mut headers = HeaderMap::new();
        headers.insert(http::header::CONTENT_TYPE, http::HeaderValue::from_static("text/event-stream"));
        Ok(UpstreamResponse { status: 200, headers, body })
    }
    fn classify(&self, status: u16, headers: &HeaderMap, body: &[u8]) -> ErrorClass { self.api.classify(status, headers, body) }
    fn observe_quota(&self, headers: &HeaderMap, now_ms: i64) -> Option<QuotaObservation> { self.api.observe_quota(headers, now_ms) }
    fn key_prefixes(&self) -> &'static [KeyPrefix] { self.api.key_prefixes() }
}
struct Output {
    receive: mpsc::Receiver<Result<Value, ProviderError>>,
    first: Option<Value>,
    decoder: StreamDecoder,
    cancel: CancellationToken,
    progress: crate::provider::AttemptProgress,
    done: bool,
    complete: bool,
    terminal: Option<UpstreamChunk>,
    protocol: WireProtocol,
    family: ProviderFamily,
    deadline: crate::provider::Deadline,
    replay: Arc<ReplayGuard>,
    binding: ReplayBinding,
}
impl Output {
    async fn observe(&self, raw: &Bytes, events: &mut smallvec::SmallVec<[crate::canonical::StreamEvent; 2]>) -> Result<(), ProviderError> {
        if self.family == ProviderFamily::Anthropic {
            crate::provider::anthropic::replay::observe_native(&self.replay, raw, &self.binding).await?;
            self.replay.observe_reasoning(events, &self.binding).await
        } else {
            let raw = if raw.len() > 64 * 1024 {
                let source = raw.clone();
                tokio::task::spawn_blocking(move || crate::provider::openai::stream::frame_value(&source)).await
                    .map_err(|_| ProviderError::Decode("native frame parser unavailable".into()))?
            } else { crate::provider::openai::stream::frame_value(raw) };
            self.replay.observe(events, raw.as_ref(), &self.binding).await
        }
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        // Closing only this call's receiver interrupts owned active work, not
        // another account or a successfully retained conversation worker.
        self.receive.close();
    }
}

fn observe_native_quota(progress: &crate::provider::AttemptProgress, family: ProviderFamily, value: &Value) {
    let Some(data) = value.pointer("/event/data") else { return; };
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis().min(i64::MAX as u128) as i64;
    if let Some(snapshot) = crate::quota::native::parse(family, data, at) { progress.set_quota(snapshot.observation); }
}
/// The official client's usage-limit failure carries no scope. The rejection
/// it reported just before, in this attempt, names the spent bucket: a model
/// bucket (Claude's Fable weekly limit) must not close the account to others.
fn scope_quota(family: ProviderFamily, progress: &crate::provider::AttemptProgress, error: ProviderError) -> ProviderError {
    if let ProviderError::Upstream { class: ErrorClass::QuotaExhausted { .. }, status, retry_after_ms, diagnostic } = &error
        && family == ProviderFamily::Anthropic
        && let Some(resets_ms) = progress.with_quota(|quota| {
            quota.and_then(|quota| quota.unified.as_ref()).and_then(crate::provider::anthropic::quota::native_model_rejection)
        })
    {
        return ProviderError::Upstream { class: ErrorClass::QuotaExhausted { scope: crate::canonical::QuotaScope::Model, resets_ms }, status: *status,
            retry_after_ms: *retry_after_ms, diagnostic: *diagnostic };
    }
    error
}
fn discovered_model(family: ProviderFamily, model: &Value) -> Result<DiscoveredModel, ProviderError> {
    use crate::provider::{ModelMetadata, ModelServiceTier};
    use crate::translate::effort::{EffortEncoding, EffortMapping};
    let invalid = || ProviderError::Decode("invalid native model catalog".into());
    let id = model.get("id").and_then(Value::as_str).filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)).ok_or_else(invalid)?;
    let display_name = model.get("name").and_then(Value::as_str).filter(|name| name.len() <= 512 && !name.chars().any(char::is_control)).map(str::to_owned);
    let source = &model["metadata"];
    let raw = source.get("native").unwrap_or(source);
    // Account eligibility comes exclusively from the native list. The existing
    // Claude capability feed fills facts the SDK omits, never adds model IDs.
    let baseline = (family == ProviderFamily::Anthropic).then(|| crate::provider::anthropic::models::current())
        .and_then(|catalog| catalog.model(source["resolvedModel"].as_str().unwrap_or(id)).map(|profile| profile.capabilities()));
    let controls = source.get("nativeControls").cloned().map(serde_json::from_value).transpose().map_err(|_| invalid())?;
    let native = source.get("nativeCapabilities");
    let mut caps = baseline.unwrap_or_default();
    if let Some(value) = model.get("contextWindow") { caps.context_window = Some(value.as_u64().filter(|value| *value > 0).ok_or_else(invalid)?); }
    if let Some(value) = model.get("maxOutputTokens") { caps.max_output_tokens = Some(value.as_u64().and_then(|value| u32::try_from(value).ok()).filter(|value| *value > 0).ok_or_else(invalid)?); }
    if let Some(efforts) = model.get("efforts") {
        caps.efforts = efforts.as_array().ok_or_else(invalid)?.iter().filter_map(|effort| effort.as_str().and_then(|effort| effort.parse().ok())).collect();
        caps.efforts.sort_unstable(); caps.efforts.dedup();
        if family == ProviderFamily::OpenAi || source["supportsAdaptiveThinking"] == true {
            caps.effort_mapping = (!caps.efforts.is_empty()).then(|| EffortMapping { levels: caps.efforts.iter().map(|effort| (*effort, EffortEncoding::Level(*effort))).collect(), budget_range: None });
        } else if let Some(mapping) = &mut caps.effort_mapping {
            mapping.levels.retain(|effort, _| caps.efforts.contains(effort));
        }
    }
    if let Some(value) = model.get("reasoning") { caps.reasoning = value.as_bool().ok_or_else(invalid)?; }
    if !caps.reasoning && caps.efforts.iter().all(|effort| *effort == crate::canonical::Effort::None) {
        caps.efforts.clear();
        caps.effort_mapping = None;
    }
    if let Some(value) = model.get("imageInput") { caps.image_in = value.as_bool().ok_or_else(invalid)?; }
    if let Some(controls) = controls { caps.controls = Some(controls); }
    if let Some(native) = native {
        for (key, target) in [("tools", &mut caps.tools), ("parallel_tools", &mut caps.parallel_tools), ("structured_output", &mut caps.structured_output), ("prompt_cache", &mut caps.prompt_cache)] {
            if let Some(value) = native.get(key) { *target = value.as_bool().ok_or_else(invalid)?; }
        }
        if let Some(value) = native.get("strict_tools") { caps.strict_tools = Some(value.as_bool().ok_or_else(invalid)?); }
    }
    let mut metadata = caps.metadata.take().unwrap_or_default();
    // Persist only the existing bounded public metadata schema, never a native
    // process's whole account/cache object or unrecognized provider fields.
    let text = |key: &str| raw.get(key).filter(|value| !value.is_null()).map(|value| value.as_str().map(str::to_owned).ok_or_else(invalid)).transpose();
    metadata.description = text("description")?.or(metadata.description);
    metadata.variant_of = text("variant_of")?;
    metadata.tool_mode = text("tool_mode")?;
    metadata.visibility = text("visibility")?;
    metadata.aliases = raw.get("aliases").cloned().filter(|value| !value.is_null()).map(serde_json::from_value).transpose().map_err(|_| invalid())?;
    metadata.default_effort = raw.get("default_reasoning_level").or_else(|| source.get("defaultReasoningEffort")).and_then(Value::as_str).and_then(|level| level.parse().ok())
        .or(metadata.default_effort.filter(|effort| caps.efforts.contains(effort)));
    metadata.max_context_window = raw.get("max_context_window").and_then(Value::as_u64).or(metadata.max_context_window);
    metadata.prefer_websockets = raw.get("prefer_websockets").and_then(Value::as_bool);
    metadata.use_responses_lite = raw.get("use_responses_lite").and_then(Value::as_bool);
    metadata.priority = raw.get("priority").and_then(Value::as_i64);
    if let Some(tiers) = raw.get("service_tiers").or_else(|| source.get("serviceTiers")).filter(|value| !value.is_null()) {
        metadata.service_tiers = Some(tiers.as_array().ok_or_else(invalid)?.iter().map(|tier| {
            if let Some(id) = tier.as_str() { Ok(ModelServiceTier { id: id.into(), name: None, description: None }) }
            else { serde_json::from_value(tier.clone()).map_err(|_| invalid()) }
        }).collect::<Result<_, _>>()?);
    }
    metadata.cyber_programs = raw.pointer("/available_access_programs/cyber").cloned().filter(|value| !value.is_null()).map(serde_json::from_value).transpose().map_err(|_| invalid())?;
    caps.metadata = (metadata != ModelMetadata::default()).then_some(metadata);
    let capabilities = (caps != ModelCapabilities::default()).then_some(caps);
    Ok(DiscoveredModel { id: id.to_owned(), display_name, capabilities })
}

fn native_header_betas(headers: &HeaderMap) -> Result<Vec<String>, ProviderError> {
    let mut betas = Vec::new();
    for (name, value) in headers {
        match name.as_str() {
            "anthropic-version" => {
                if value.as_bytes() != b"2023-06-01" { return Err(ProviderError::Unsupported("Anthropic protocol revision".into())); }
            }
            "anthropic-beta" => {
                let value = value.to_str().map_err(|_| ProviderError::Unsupported("invalid Anthropic beta selection".into()))?;
                for beta in value.split(',').map(str::trim).filter(|beta| !beta.is_empty()) {
                    if beta.len() > 256 || !beta.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
                        return Err(ProviderError::Unsupported("invalid Anthropic beta selection".into()));
                    }
                    betas.push(beta.to_owned());
                }
            }
            "openai-beta" if value.as_bytes() != b"responses_websockets=2026-02-06" =>
                return Err(ProviderError::Unsupported("explicit OpenAI beta selection".into())),
            // Framing, diagnostics and identity are owned by the official client.
            "openai-beta" | "user-agent" | "content-type" | "accept" | "content-length" |
            "authorization" | "x-api-key" | "proxy-authorization" | "host" | "connection" |
            "x-request-id" | "traceparent" | "tracestate" | "baggage" |
            "session_id" | "x-session-id" | "x-noli-session" => {},
            name if name.starts_with("x-stainless-") => {},
            _ => return Err(ProviderError::Unsupported("custom native request header controls".into())),
        }
    }
    Ok(betas)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::canonical::QuotaScope;

    fn rejected(info: Value) -> ProviderError {
        let progress = crate::provider::AttemptProgress::default();
        observe_native_quota(&progress, ProviderFamily::Anthropic, &json!({"event": {"type": "quota", "data": info}}));
        // The official client's in-band rate-limit failure, as host.rs maps it.
        let error = ProviderError::Upstream { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: None },
            status: 429, retry_after_ms: None, diagnostic: None };
        scope_quota(ProviderFamily::Anthropic, &progress, error)
    }
    fn class(error: ProviderError) -> ErrorClass {
        let ProviderError::Upstream { class, .. } = error else { panic!("upstream error expected") };
        class
    }

    /// #129: a spent Fable weekly bucket with extra usage off closed the whole
    /// account, so Opus found no account despite healthy shared windows.
    #[test]
    fn fable_bucket_rejection_closes_only_the_model() {
        let fable = rejected(json!({"status": "rejected", "rateLimitType": "seven_day_overage_included", "resetsAt": 1_794_563_940,
            "utilization": 1, "overageStatus": "rejected", "overageDisabledReason": "org_level_disabled", "isUsingOverage": false}));
        assert_eq!(class(fable), ErrorClass::QuotaExhausted { scope: QuotaScope::Model, resets_ms: Some(1_794_563_940_000) });
        for shared in ["five_hour", "seven_day", "overage"] {
            let error = rejected(json!({"status": "rejected", "rateLimitType": shared, "resetsAt": 1_794_563_940}));
            assert_eq!(class(error), ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: None }, "{shared}");
        }
        let warning = rejected(json!({"status": "allowed_warning", "rateLimitType": "seven_day_overage_included", "resetsAt": 1_794_563_940}));
        assert_eq!(class(warning), ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: None }, "only a reported rejection scopes it");
    }
}
