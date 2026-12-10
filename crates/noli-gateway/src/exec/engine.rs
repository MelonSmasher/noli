use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, stream};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::attempt::{Attempt, Delivery};
use super::cancel::{CancelOnDrop, guarded};
use super::{ClientChunk, ClientOperation, ClientRequest, ClientStream, Executor, error};
use crate::accounts::AccountRecord;
use crate::auth::AccessProvider;
use crate::auth::lifecycle::now_ms;
use crate::caller::{CallerIdentity, CallerKind};
use crate::canonical::{ErrorClass, GatewayError, StreamEvent};
use crate::catalog::Catalog;
use crate::ids::{AccountId, AttemptId, MachineId, RequestId};
use crate::ledger::{Ledger, NewRequest, RequestOutcome, RequestStatus};
use crate::policy::RoutingPolicy;
use crate::provider::ProviderRegistry;
use crate::router::{RouteError, RouteRequest, Router};

/// One coherent view of policy and catalog for the lifetime of a request.
#[derive(Clone)]
pub struct ExecutionSnapshot {
    pub policy: Arc<RoutingPolicy>,
    pub catalog: Arc<Catalog>,
    pub accounts: BTreeMap<AccountId, AccountRecord>,
    pub providers: ProviderRegistry,
    /// Pinned to this policy/catalog generation, sharing live admission state.
    pub router: Arc<dyn Router>,
    /// Total rounds including the initial round. Production routing uses three.
    pub rounds: u32,
}

/// Blocking storage/configuration reads belong outside the executor task.
#[async_trait]
pub trait ExecutionSource: Send + Sync {
    async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError>;
    /// Charges caller limits from the ledger's finalized cost, never re-pricing.
    async fn debit(
        &self,
        caller: &Arc<CallerIdentity>,
        attempt: &AttemptId,
    ) -> Result<(), GatewayError>;
}

/// Retry/cancellation engine shared by every ingress, including the internal API.
#[derive(Clone)]
pub struct GatewayExecutor {
    /// Machine executing every local upstream attempt.
    pub origin: MachineId,
    pub source: Arc<dyn ExecutionSource>,
    pub ledger: Arc<dyn Ledger>,
    pub access: Arc<dyn AccessProvider>,
    pub images: crate::images::ImageProcessor,
    pub timeouts: super::ExecutionTimeouts,
    pub keepalive: Duration,
}

impl Executor for GatewayExecutor {
    fn run(
        &self,
        caller: Arc<CallerIdentity>,
        request: ClientRequest,
        cancel: CancellationToken,
    ) -> ClientStream {
        let engine = self.clone();
        let post_response_owner = request.termination.post_response_owner()
            .unwrap_or_else(|| crate::provider::PostResponseOwner::new(cancel.clone()));
        let cancel = cancel.child_token();
        let guard = CancelOnDrop(cancel.clone());
        let (sender, receiver) = mpsc::channel(1);
        let (terminal_tx, terminal_rx) = oneshot::channel();
        tokio::spawn(async move {
            let started = Instant::now();
            let total = (!(request.operation.stream() && matches!(request.operation, ClientOperation::Generate(_))))
                .then_some(started + engine.timeouts.total);
            let mut delivery = Delivery::new(sender, cancel, post_response_owner, started + engine.timeouts.admission, total, engine.timeouts.delivery, engine.keepalive);
            let result = engine.execute(caller, request, &mut delivery).await;
            let terminal = match result {
                Err(error) if !delivery.native_terminal => {
                    Some(ClientChunk::Event(StreamEvent::Error(error)))
                }
                _ => delivery.terminal.take(),
            };
            // A dedicated final slot cannot block upstream closure or durable
            // finalization behind a consumer that has stopped granting credit.
            let _ = terminal_tx.send(terminal);
        });
        let items = stream::unfold(
            (receiver, Some(terminal_rx), guard),
            |(mut receiver, mut terminal, guard)| async move {
                let chunk = match receiver.recv().await {
                    Some(chunk) => chunk,
                    None => terminal.take()?.await.ok().flatten()?,
                };
                Some((chunk, (receiver, terminal, guard)))
            },
        )
        .boxed();
        ClientStream { items }
    }
}

impl GatewayExecutor {

    async fn execute(
        &self,
        caller: Arc<CallerIdentity>,
        request: ClientRequest,
        delivery: &mut Delivery,
    ) -> Result<(), GatewayError> {
        // Remote remains deserializable only for legacy ledger attribution.
        // It is never accepted as a live execution identity.
        if matches!(caller.kind, CallerKind::Remote { .. }) || caller.scope.expires_ms <= now_ms() {
            return Err(GatewayError::Unauthorized);
        }
        let id = RequestId::generate();
        let requested_model = request.operation.model().unwrap_or("");
        // Do not cancel durable writes midway: the ledger may have committed even
        // when its future is dropped. Every accepted row receives a final outcome.
        self.ledger
            .begin_request(NewRequest {
                id: id.clone(),
                origin: self.origin.clone(),
                caller: (*caller).clone(),
                subagent_hint: request.subagent_hint.clone(),
                project_id: request.project_id.clone(),
                fleet_project_id: None,
                client_protocol: request.protocol,
                requested_model: requested_model.into(),
                resolved_model: None,
                created_ms: now_ms(),
            })
            .await
            .map_err(|_| GatewayError::Internal)?;
        let mut resolved = None;
        let result = self.route(&id, &caller, &request, delivery, &mut resolved).await;
        let result = match request.termination.error() {
            Some(cause) => Err(cause),
            None => result,
        };
        if let Err(error) = &result { request.termination.set(error.clone()); }
        else { request.termination.complete(); }
        let status = match &result {
            Ok(()) => RequestStatus::Succeeded,
            Err(GatewayError::Cancelled) => RequestStatus::Cancelled,
            Err(_) => RequestStatus::Failed,
        };
        self.ledger
            .finish_request(
                &id,
                RequestOutcome {
                    status,
                    resolved_model: resolved,
                    first_byte_ms: delivery.first_byte_ms,
                    finished_ms: now_ms(),
                },
            )
            .await
            .map_err(|_| GatewayError::Internal)?;
        result
    }

    async fn route(
        &self,
        id: &RequestId,
        caller: &Arc<CallerIdentity>,
        request: &ClientRequest,
        delivery: &mut Delivery,
        resolved: &mut Option<String>,
    ) -> Result<(), GatewayError> {
        if request.session.as_ref().is_some_and(|session| !session.belongs_to(caller)) {
            return Err(GatewayError::Unauthorized);
        }
        let chain = request.transport == super::ClientTransport::WebSocket
            && serde_json::from_slice::<Value>(&request.body).ok()
                .is_some_and(|value| value.get("previous_response_id").is_some_and(|id| !id.is_null()));
        let chain_account = if chain {
            Some(request.session.as_ref().and_then(|session| session.account()).ok_or_else(|| GatewayError::StaleChain {
                reason: "unknown or expired authenticated connection chain".into(),
                diagnostic: None,
            })?)
        } else { None };
        let snapshot =
            guarded(&delivery.cancel, crate::provider::Deadline::at(delivery.admission_deadline, crate::canonical::TimeoutPhase::Admission), self.source.snapshot()).await??;
        snapshot.router.bind_credentials(self.access.clone());
        if matches!(request.operation, ClientOperation::ListModels) {
            let listing = snapshot.catalog.list(&caller.scope, now_ms())?;
            let bytes = serde_json::to_vec(&listing).map_err(|_| GatewayError::Internal)?;
            return delivery
                .send(ClientChunk::Raw(Bytes::from(bytes)), None, &*self.ledger)
                .await;
        }
        // Authenticate source claims before policy selection, without making
        // their original account a routing constraint. Candidate-local shaping
        // below preserves the native source history and compatible bytes.
        let history_adapter = snapshot.providers.iter().find(|adapter| adapter.supports_history_projection(request.protocol));
        if let Some(canonical) = request.operation.canonical() {
            if let Some(adapter) = history_adapter {
                adapter.project_history(canonical, caller, None, request.protocol, request.body.clone()).await
                    .map_err(|error| error::provider(error, canonical.model.as_str()))?;
            } else if super::prepare::has_opaque_history(canonical)? {
                return Err(GatewayError::Capability {
                    model: canonical.model.clone(),
                    feature: "authenticated source history adapter unavailable".into(),
                });
            }
        }
        let needs = match &request.operation {
            ClientOperation::Images(image) => image.needs(),
            _ => crate::translate::matrix::routing_needs(
                request
                    .operation
                    .canonical()
                    .ok_or(GatewayError::Internal)?,
            )?,
        };
        let image_surface = super::prepare::image_surface(request)?;
        if let Some(surface) = image_surface {
            crate::images::check_surface(snapshot.policy.image_generation, surface)?;
        }
        // Thread titles on a Claude installation follow native `cN`: the
        // small-fast model `ub()` (the built-in catalog's `small_fast`,
        // first-party `claude-haiku-5-5`) when it is catalogued and in scope.
        // Explicit title or smol policy, pinned routes and a non-Claude
        // default role win.
        let title_request = request.route.is_none()
            && request.transport == super::ClientTransport::Internal
            && request.role.as_ref().is_some_and(|role| role.as_str() == "title")
            && matches!(&caller.kind, CallerKind::Background { component: crate::caller::Component::ThreadTitle, .. });
        let claude_only = |selector: &str, upstream: Option<&str>| snapshot.catalog.resolve(selector, &caller.scope, now_ms())
            .is_ok_and(|models| !models.is_empty() && models.iter().all(|model|
                model.family == crate::provider::ProviderFamily::Anthropic
                && upstream.is_none_or(|upstream| model.upstream_model == upstream)));
        let title_catalog = title_request.then(crate::provider::anthropic::models::current);
        let small_fast = title_catalog.as_deref().map_or("", crate::provider::anthropic::models::ClaudeCatalog::small_fast);
        let title_default = if title_request
            && !snapshot.policy.roles.keys().any(|role| matches!(role.as_str(), "title" | "smol"))
            && snapshot.policy.roles.iter().find(|(role, _)| role.as_str() == "default")
                .is_none_or(|(_, route)| claude_only(route.primary.as_str(), None))
            && snapshot.catalog.resolve(&small_fast, &caller.scope, now_ms())
                .is_ok_and(|models| !models.is_empty() && models.iter().all(|model|
                    model.family == crate::provider::ProviderFamily::Anthropic
                    && model.upstream_model == small_fast
                    && model.capabilities.efforts.contains(&crate::canonical::Effort::Medium)
                    && !model.rule.disabled_efforts.contains(&crate::canonical::Effort::Medium)
                    && model.capabilities.effort_mapping.as_ref().and_then(|mapping| mapping.levels.get(&crate::canonical::Effort::Medium))
                        == models[0].capabilities.effort_mapping.as_ref().and_then(|mapping| mapping.levels.get(&crate::canonical::Effort::Medium))))
        {
            Some(crate::policy::RoleRoute {
                primary: crate::policy::ModelRef::new(small_fast),
                effort: Some(crate::canonical::Effort::Medium), fallbacks: Vec::new(),
            })
        } else if title_request
            && request.role.as_ref().is_some_and(|role| crate::policy::resolve_role(&snapshot.policy, role, |selector|
                snapshot.catalog.resolve(selector.as_str(), &caller.scope, now_ms()).is_ok_and(|models| !models.is_empty())).is_none())
        {
            // No ready title/smol/default role and no small-fast model: like
            // native `ub()` falling back to the main model, use a listed Claude
            // model (haiku family first, then by id) rather than failing.
            snapshot.catalog.list(&caller.scope, now_ms()).ok().and_then(|list| {
                let mut ids: Vec<&str> = list.data.iter().map(|model| model.id.as_str())
                    .filter(|id| claude_only(id, Some(*id))).collect();
                ids.sort_unstable_by_key(|id| (!id.contains("haiku"), *id));
                ids.first().map(|id| crate::policy::RoleRoute {
                    primary: crate::policy::ModelRef::new(*id), effort: None, fallbacks: Vec::new(),
                })
            })
        } else { None };
        let role = match request.route.as_ref().or(title_default.as_ref()) {
            Some(route) => Some(route),
            None => request
                .role
                .as_ref()
                .map(|role| {
                    crate::policy::resolve_role(&snapshot.policy, role, |selector| {
                        snapshot
                            .catalog
                            .resolve(selector.as_str(), &caller.scope, now_ms())
                            .is_ok_and(|models| !models.is_empty())
                    })
                    .ok_or_else(|| GatewayError::ModelNotFound {
                        model: role.to_string(),
                    })
                })
                .transpose()?,
        };
        let primary = role.map_or(request.operation.model().unwrap_or(""), |role| {
            role.primary.as_str()
        });
        // A managed session's request already carries the thinking level chosen
        // in the composer; its role header selects the route, not the effort.
        let header_role = request.route.is_none() && title_default.is_none() && request.role.is_some();
        let role_effort = role.and_then(|r| r.effort).filter(|_| !(header_role && managed(caller)));
        let source_body = super::prepare::source(request, primary, role_effort)?;
        // Another model's reasoning never reaches the destination, not even as
        // the visible text OMP demotes it to after a model or provider change.
        let source_body = if managed(caller) && matches!(request.operation, ClientOperation::Generate(_)) {
            super::prepare::strip_demoted_thinking(request.protocol, source_body).await?
        } else { source_body };
        let mut models = vec![primary];
        if !chain && (!managed(caller) || request.role.is_some())
            && let Some(role) = role
        {
            models.extend(role.fallbacks.iter().map(|model| model.as_str()));
        }
        // This budget is spent only waiting for account availability; execution
        // time is excluded below, and never limits a producing stream.
        let mut patience = Duration::from_secs(snapshot.policy.patience.max_wait_s.into());
        let mut number = 0;
        let mut native_only = true;
        let mut spent_native_retry = false;
        let mut last = GatewayError::ModelNotFound {
            model: primary.into(),
        };
        // A managed session names the model its native role projection held when
        // it was built. Once accounts change, the role's current primary can be
        // another model (a Codex primary for a Claude body): it then serves as a
        // fallback does, with the body fitted to it, and is skipped when it
        // cannot take that body rather than failing the request.
        let session_model = request.operation.model().filter(|model| header_role && !model.is_empty());
        // Whether `last` holds an outcome a fallback must justify. A skipped
        // primary produced none: its fallbacks keep their turn regardless.
        let mut decided = false;
        'models: for (model_index, model) in models.iter().copied().enumerate() {
            let switched = model_index > 0 || session_model.is_some_and(|session_model| session_model != model);
            if model != primary && decided && !substitute(&last, &snapshot.policy) {
                break;
            }
            let available = match snapshot.catalog.resolve(model, &caller.scope, now_ms()) {
                Ok(models) => models,
                Err(GatewayError::Unauthorized) => return Err(GatewayError::Unauthorized),
                Err(error) => {
                    if chain {
                        return Err(GatewayError::StaleChain {
                            reason: "original model/account is no longer policy-eligible".into(),
                            diagnostic: None,
                        });
                    }
                    // A fallback that no longer resolves cannot serve: the
                    // outcome that sent the request to it stands.
                    if model_index == 0 {
                        last = error;
                        decided = true;
                    }
                    continue;
                }
            };
            let mut failures = error::Failures::default();
            let mut rejection = None;
            let mut incompatible = Vec::new();
            let mut unsupported: Vec<(&AccountId, String)> = Vec::new();
            let mut tried = Vec::new();
            // A fallback's outcome per account it tried that did not refuse
            // (`None`: lost admission), and its latest real planner blocker.
            // Every account a fallback tried has since refused or is listed.
            let mut failed: Vec<(&AccountId, Option<(GatewayError, i64)>)> = Vec::new();
            let mut blocker = None;
            let mut model_native = native_only;
            let mut model_spent = false;
            // Gateway policy owns every retry and records every attempt. Native
            // clients disable their independent retry loops.
            let rounds = snapshot.rounds.max(1);
            for round in 0..rounds {
                if round > 0 && patience.is_zero() {
                    break;
                }
                // A protocol/control mismatch cannot recover in a later round.
                tried.retain(|account| incompatible.contains(&account));
                let mut considered = 0;
                let cap = snapshot
                    .policy
                    .patience
                    .accounts_per_round
                    .unwrap_or(u32::MAX) as usize;
                while considered < cap {
                    let candidates = match snapshot.router.plan(&RouteRequest {
                        caller,
                        model,
                        needs: &needs,
                        affinity: request.affinity.clone(),
                        required_account: None,
                        tried: &tried,
                        round,
                        now_ms: now_ms(),
                    }) {
                        Ok(candidates) => candidates,
                        Err(error) => {
                            if chain {
                                return Err(GatewayError::StaleChain {
                                    reason: "original account is no longer policy-eligible or available".into(),
                                    diagnostic: None,
                                });
                            }
                            if switched {
                                // No account of this fallback can take the
                                // request (none routable, none with the needed
                                // features, or every one left refused, including
                                // any that failed before a sibling's refusal
                                // covered it): skip it.
                                if matches!(error, RouteError::Capability { .. } | RouteError::ModelNotFound)
                                    || matches!(error, RouteError::AllTried)
                                        && failed.iter().all(|(account, _)| incompatible.contains(account))
                                {
                                    // A skipped primary still names why, if nothing serves.
                                    if model_index == 0 { last = error::route(error, model, request.protocol, now_ms()); }
                                    continue 'models;
                                }
                                // Any other all-tried pool leaves an account
                                // whose own outcome is already listed.
                                if !matches!(error, RouteError::AllTried) {
                                    let now = now_ms();
                                    blocker = Some((error::route(error, model, request.protocol, now), now));
                                }
                                break;
                            }
                            let error = error::route(error, model, request.protocol, now_ms());
                            if !matches!(
                                error,
                                GatewayError::PoolExhausted { .. }
                                    | GatewayError::Upstream {
                                        class: ErrorClass::Overloaded,
                                        ..
                                    }
                            ) {
                                return Err(error);
                            }
                            if failures.is_empty() && incompatible.len() != available.len() {
                                failures.observe(error, now_ms());
                            }
                            break;
                        }
                    };
                    // Classify the eligible route before the attempt cap picks
                    // one account. An untried metered candidate can recover on
                    // a later request even if this round spends only native
                    // attempts; it must not inherit terminal native replay.
                    model_native = model_native && candidates.iter().all(|candidate| {
                        snapshot.accounts.get(&candidate.account).is_some_and(|account| {
                            crate::auth::native::supported(account.family, &candidate.channel)
                        })
                    });
                    let Some(candidate) = candidates
                        .into_iter()
                        .find(|candidate| !tried.contains(&candidate.account))
                    else {
                        if chain {
                            return Err(GatewayError::StaleChain {
                                reason: "original account is no longer policy-eligible or available".into(),
                                diagnostic: None,
                            });
                        }
                        break;
                    };
                    if chain_account.as_ref().is_some_and(|account| account != &candidate.account) {
                        return Err(GatewayError::StaleChain {
                            reason: "policy selected a new account; retry with full input".into(),
                            diagnostic: None,
                        });
                    }
                    tried.push(candidate.account.clone());
                    // Candidate eligibility precedes admission and credential access.
                    let model = available
                        .iter()
                        .find(|model| {
                            model.account == candidate.account
                                && model.upstream_model == candidate.upstream_model
                                && model.channel == candidate.channel
                        })
                        .ok_or(GatewayError::Internal)?;
                    let account = snapshot
                        .accounts
                        .get(&candidate.account)
                        .ok_or(GatewayError::Internal)?;
                    let mut projected = Ok(source_body.clone());
                    if let Some(canonical) = request.operation.canonical() {
                        let target = crate::canonical::ReasoningOrigin {
                            family: model.family,
                            account: model.account.clone(),
                            upstream_model: model.upstream_model.clone(),
                        };
                        if let Some(adapter) = history_adapter
                            && let Ok(body) = projected
                        {
                            projected = match adapter.project_history(canonical, caller, Some(&target), request.protocol, body).await
                                .map_err(|error| error::provider(error, canonical.model.as_str()))
                            {
                                // History from another origin may not project onto
                                // this fallback account; its siblings may still serve.
                                Err(error @ GatewayError::Capability { .. }) if switched => Err(error),
                                Err(error) => return Err(error),
                                Ok(body) => Ok(body),
                            };
                        }
                        if switched
                            && let Ok(mut body) = projected
                        {
                            body = super::prepare::fit_output_cap(request.protocol, body,
                                canonical.output.max_tokens, model.capabilities.max_output_tokens)?;
                            body = super::prepare::drop_transport_hints(request.protocol, model.protocol, canonical, body)?;
                            body = super::prepare::strip_plaintext_reasoning(request.protocol, body).await?;
                            if managed(caller) {
                                body = super::prepare::relax_strict_tools(request.protocol, model.protocol, body)?;
                            }
                            projected = Ok(body);
                        }
                    }
                    let prepared = projected.and_then(|projected| super::prepare::body(request, model, projected))
                        .and_then(|body| {
                            let (applicability, surface) = super::prepare::applicability(
                                &body,
                                &model.capabilities,
                                model.protocol,
                            )?;
                            if let Some(surface) = surface {
                                crate::images::check_surface(
                                    snapshot.policy.image_generation,
                                    surface,
                                )?;
                                crate::images::check_provider(
                                    surface,
                                    account,
                                    &model.capabilities,
                                    &model.upstream_model,
                                )?;
                            }
                            Ok((body, applicability, surface))
                        });
                    let (body, applicability, final_image_surface) = match prepared {
                        Ok(prepared) => prepared,
                        Err(error @ GatewayError::Capability { .. }) => {
                            incompatible.push(&model.account);
                            if let GatewayError::Capability { feature, .. } = &error { unsupported.push((&model.account, feature.clone())); }
                            rejection.get_or_insert(error);
                            if incompatible.len() == available.len() {
                                break;
                            }
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    considered += 1;
                    let permit = match snapshot.router.admit(&candidate) {
                        Ok(permit) => permit,
                        Err(_) => {
                            if switched {
                                failed.push((&model.account, None));
                            }
                            continue;
                        }
                    };
                    let adapter = snapshot
                        .providers
                        .get(account.family)
                        .ok_or(GatewayError::Internal)?;
                    number += 1;
                    let result = Attempt {
                        engine: self,
                        snapshot: &snapshot,
                        caller,
                        request,
                        model,
                        candidate: &candidate,
                        permit: &permit,
                        account,
                        adapter: &**adapter,
                        request_id: id,
                        number,
                        image_surface: final_image_surface,
                    }.run(delivery, body, applicability, &mut number, &mut model_spent).await;
                    drop(permit);
                    match result {
                        Ok(()) => {
                            *resolved = Some(candidate.upstream_model);
                            return Ok(());
                        }
                        Err(error) => {
                            if delivery.first_byte_ms.is_some()
                                || request.termination.error().is_some()
                                // Claude's native retry contract commits at
                                // accepted headers. Other protocols still allow
                                // failover on a pre-semantic SSE error/preamble.
                                || (account.family == crate::provider::ProviderFamily::Anthropic
                                    && request.termination.claude_accepted())
                                || request
                                    .client_frames
                                    .as_ref()
                                    .is_some_and(|frames| frames.consumed())
                                || delivery.input_accepted.load(std::sync::atomic::Ordering::Acquire)
                            {
                                return Err(error);
                            }
                            // A connection-local delta cannot be moved to a
                            // different account. Ask the native client to replay
                            // its full transcript before trying another account
                            // or an explicitly configured model fallback.
                            if chain && error::retryable(&error, account.family) {
                                let diagnostic = match error {
                                    GatewayError::Upstream { diagnostic, .. } => diagnostic,
                                    _ => None,
                                };
                                return Err(GatewayError::StaleChain {
                                    reason: "original account failed before accepting the continuation".into(),
                                    diagnostic,
                                });
                            }
                            if chain {
                                return Err(error);
                            }
                            // The official client refused the body itself, so
                            // every account it serves refuses the same body once
                            // shaped by the same model rule (payload rules and
                            // injected tools). Other routes keep their chance.
                            if let GatewayError::NativeRefusal { reason } = &error {
                                for other in available.iter().filter(|other| other.account == model.account
                                    || other.family == model.family && crate::auth::native::supported(other.family, &other.channel)
                                        && other.upstream_model == model.upstream_model && other.rule == model.rule)
                                {
                                    if !incompatible.contains(&&other.account) {
                                        incompatible.push(&other.account);
                                        unsupported.push((&other.account, reason.clone()));
                                    }
                                    if !tried.contains(&other.account) {
                                        // Keep the real attempt last: routing reads it as the failover source.
                                        tried.insert(tried.len().saturating_sub(1), other.account.clone());
                                    }
                                }
                                // The named refusal outranks an earlier generic capability miss.
                                rejection = Some(error);
                                if incompatible.len() == available.len() {
                                    break;
                                }
                                continue;
                            }
                            // Adapter eligibility may be stricter than discovery.
                            // Invalid/forbidden upstream responses remain fatal.
                            if matches!(error, GatewayError::Capability { .. }) {
                                incompatible.push(&model.account);
                                if let GatewayError::Capability { feature, .. } = &error { unsupported.push((&model.account, feature.clone())); }
                                rejection.get_or_insert(error);
                                if incompatible.len() == available.len() {
                                    break;
                                }
                                continue;
                            }
                            if !error::retryable(&error, account.family) {
                                return Err(error);
                            }
                            if switched {
                                failed.push((&model.account, Some((error, now_ms()))));
                            } else {
                                failures.observe(error, now_ms());
                            }
                        }
                    }
                }
                if incompatible.len() == available.len() {
                    break;
                }
                if round + 1 < rounds && !patience.is_zero() {
                    if switched {
                        failures = fallback_failures(&failed, &incompatible, blocker.as_ref());
                    }
                    let outcome = failures.outcome(model, request.protocol, now_ms());
                    let wait = Duration::from_millis(
                        error::retry_ms(&outcome, now_ms()).unwrap_or(10).max(1),
                    );
                    let remaining = patience;
                    // Do not spend account-wait patience on a primary that
                    // cannot recover before a fallback can run.
                    if !managed(caller)
                        && model_index + 1 < models.len()
                        && substitute(&outcome, &snapshot.policy)
                        && wait > remaining
                    {
                        break;
                    }
                    let waiting = Instant::now();
                    let wake = waiting + wait.min(remaining);
                    guarded(
                        &delivery.cancel,
                        delivery.bounded(waiting + remaining, crate::canonical::TimeoutPhase::Admission),
                        tokio::time::sleep_until(wake),
                    )
                    .await?;
                    patience = patience.saturating_sub(waiting.elapsed());
                }
            }
            // A fallback cannot serve this request when every account refused
            // it, or when only refusals happened: no planner blocker, and every
            // account that failed or lost admission has since refused (its
            // outcome stands for that refusal). The outcome that sent the
            // request here stands, and later fallbacks keep their turn.
            if switched {
                if incompatible.len() == available.len()
                    || blocker.is_none() && failed.iter().all(|(account, _)| incompatible.contains(account))
                {
                    if model_index == 0 && let Some(rejection) = rejection { last = rejection; }
                    continue;
                }
                failures = fallback_failures(&failed, &incompatible, blocker.as_ref());
            }
            native_only = model_native;
            spent_native_retry = spent_native_retry || model_spent;
            last = match rejection {
                // Every account now refuses this body, including any that failed
                // earlier for another reason: the refusal is the real answer.
                Some(refusal @ GatewayError::NativeRefusal { .. }) if incompatible.len() == available.len() => refusal,
                // A fallback reports its own availability, never a sibling's refusal.
                rejection if failures.is_empty() && !switched =>
                    rejection.unwrap_or_else(|| failures.outcome(model, request.protocol, now_ms())),
                _ => failures.outcome(model, request.protocol, now_ms()),
            };
            if let GatewayError::PoolExhausted { accounts, .. } = &mut last {
                *accounts = blocked_accounts(&snapshot, caller, model, &needs, available, &unsupported, now_ms());
            }
            decided = true;
        }
        // Only dispatched official inference can spend the native retry budget.
        // Local setup/auth repairs and short cooldowns must remain retryable on
        // a later request. Accepted input/post-output failures return above.
        if spent_native_retry && native_only && error::native_retry_terminal(&last) {
            request.termination.set_native_retry_exhausted();
        }
        Err(last)
    }
}

fn managed(caller: &CallerIdentity) -> bool {
    matches!(caller.kind, CallerKind::ManagedSession { .. })
}
/// A fallback's own outcome: the failures of accounts that have not refused
/// the request since, else its latest real planner blocker. A failure on an
/// account a sibling's refusal later covered stands for that refusal, so it
/// neither hides nor colours the rest.
fn fallback_failures(
    failed: &[(&AccountId, Option<(GatewayError, i64)>)],
    incompatible: &[&AccountId],
    blocker: Option<&(GatewayError, i64)>,
) -> error::Failures {
    let mut failures = error::Failures::default();
    for (error, at) in failed.iter()
        .filter(|(account, _)| !incompatible.contains(account))
        .filter_map(|(_, outcome)| outcome.as_ref())
    {
        failures.observe(error.clone(), *at);
    }
    if failures.is_empty()
        && let Some((error, at)) = blocker
    {
        failures.observe(error.clone(), *at);
    }
    failures
}
/// Why each account offering `model` could not take this request, so an
/// exhausted pool names its real cause instead of "all accounts" (#366):
/// a turned-off account, a spent allowance, a stale sign-in.
fn blocked_accounts(
    snapshot: &ExecutionSnapshot,
    caller: &CallerIdentity,
    model: &str,
    needs: &crate::canonical::CapabilityNeeds,
    available: &[crate::catalog::ResolvedModel],
    unsupported: &[(&AccountId, String)],
    now: i64,
) -> Vec<crate::canonical::AccountBlock> {
    use crate::canonical::{AccountBlock, AccountBlockCause};
    let ready = available.iter().filter_map(|candidate| {
        let cause = match unsupported.iter().find(|(account, _)| **account == candidate.account) {
            Some((_, feature)) => AccountBlockCause::Unsupported { feature: feature.clone() },
            None => snapshot.router.blocked(&candidate.account, &candidate.upstream_model, needs, now)?,
        };
        Some(AccountBlock { account: candidate.account_label.clone(), cause })
    });
    let unavailable = crate::catalog::resolve::allowed(&caller.scope, model)
        .then(|| snapshot.catalog.unavailable.get(model))
        .flatten()
        .into_iter()
        .flatten()
        .map(|candidate| AccountBlock {
            account: candidate.account_label.clone(),
            cause: match (&candidate.unavailable_reason, candidate.enabled) {
                (_, false) => AccountBlockCause::TurnedOff,
                (Some(reason), true) => AccountBlockCause::Unavailable { reason: reason.clone() },
                (None, true) => AccountBlockCause::Unavailable { reason: "model capabilities are incomplete".into() },
            },
        });
    ready.chain(unavailable).collect()
}
fn substitute(error: &GatewayError, policy: &RoutingPolicy) -> bool {
    match error::class(error) {
        Some(ErrorClass::RateLimited | ErrorClass::QuotaExhausted { .. }) => {
            policy.switch_models_when.limit_reached
        }
        Some(ErrorClass::Overloaded) => policy.switch_models_when.overloaded,
        Some(
            ErrorClass::Transient
            | ErrorClass::NotFound
            | ErrorClass::AuthExpired
            | ErrorClass::AuthRevoked,
        ) => policy.switch_models_when.unavailable,
        _ => false,
    }
}

impl std::fmt::Debug for ExecutionSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutionSnapshot")
            .field("accounts", &self.accounts.len())
            .field("rounds", &self.rounds)
            .finish_non_exhaustive()
    }
}
impl std::fmt::Debug for GatewayExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayExecutor")
            .field("origin", &self.origin)
            .field("timeouts", &self.timeouts)
            .field("keepalive", &self.keepalive)
            .finish_non_exhaustive()
    }
}
