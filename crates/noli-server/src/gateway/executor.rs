//! Production execution reads one routing generation and debits finalized ledger cost.
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use noli_gateway::accounts::AccountStore;
use noli_gateway::caller::CallerIdentity;
use noli_gateway::canonical::GatewayError;
use noli_gateway::exec::{ExecutionSnapshot, ExecutionSource, GatewayExecutor};
use noli_gateway::ids::AttemptId;
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::store::StoreError;

use super::{GatewayService, tokens::CallerTokens};
use crate::runtime::Runtime;

struct Source {
    runtime: Weak<Runtime>,
    store: Arc<GatewayStore>,
    tokens: Arc<CallerTokens>,
}

#[async_trait]
impl ExecutionSource for Source {
    async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> {
        let runtime = self.runtime.upgrade().ok_or(GatewayError::Cancelled)?;
        tokio::task::spawn_blocking(move || {
            let service = &runtime.gateway;
            let router = service.router().map_err(|_| GatewayError::Internal)?;
            let config = router.config();
            let providers = service
                .catalog()
                .map_err(|_| GatewayError::Internal)?
                .providers();
            let accounts = service
                .store()
                .map_err(|_| GatewayError::Internal)?
                .list()
                .into_iter()
                .map(|account| (account.id.clone(), account))
                .collect();
            Ok(ExecutionSnapshot {
                policy: config.policy.clone(),
                catalog: config.catalog.clone(),
                accounts,
                providers,
                router: router.for_config(config.clone()),
                rounds: config.rounds,
            })
        })
        .await
        .map_err(|_| GatewayError::Internal)?
    }

    async fn debit(
        &self,
        identity: &Arc<CallerIdentity>,
        attempt: &AttemptId,
    ) -> Result<(), GatewayError> {
        let cost = finalized_cost(&self.store, attempt).await?;
        if let Some(cost) = cost
            && let Some(caller) = self.tokens.caller(identity)
        {
            caller.debit(cost);
        }
        Ok(())
    }
}

async fn finalized_cost(
    store: &GatewayStore,
    attempt: &AttemptId,
) -> Result<Option<u64>, GatewayError> {
    let attempt = attempt.clone();
    store
        .write(move |conn| {
            let cost: Option<i64> = conn
                .query_row(
                    "SELECT cost_micros FROM attempts WHERE id=?1 AND status!='open'",
                    [attempt.as_str()],
                    |row| row.get(0),
                )
                .map_err(|_| StoreError::Database("finalized attempt cost unavailable".into()))?;
            cost.map(|cost| {
                u64::try_from(cost)
                    .map_err(|_| StoreError::Corrupt("negative finalized cost".into()))
            })
            .transpose()
        })
        .await
        .map_err(|_| GatewayError::Internal)
}

/// Runtime attachment precedes start. Standalone services may install an explicit
/// executor for tests, but production never silently substitutes a fake router.
pub(super) fn install(service: &GatewayService) -> crate::runtime::Result<()> {
    let Some(runtime) = service.runtime.get() else {
        return Ok(());
    };
    let store = service
        .store()
        .map_err(|_| super::auth::unavailable())?
        .clone();
    let access = service.auth()?.accounts.access.clone();
    let source = Arc::new(Source {
        runtime: runtime.clone(),
        store: store.clone(),
        tokens: service.tokens.clone(),
    });
    let images = noli_gateway::images::ImageProcessor::new(store.clone(), Default::default())
        .map_err(|_| super::auth::unavailable())?;
    let maintenance = images.clone();
    let cancel = service.cancellation();
    tokio::spawn(async move {
        if maintenance.maintenance(cancel).await.is_err() {
            tracing::error!("Gateway image maintenance failed");
        }
    });
    service.executor.install(Arc::new(GatewayExecutor { origin: service.machine()?.clone(),
    source,
    ledger: store,
    access,
    images, timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(300)), keepalive: Duration::from_secs(15), }));
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use noli_gateway::caller::{CallerKind, Component, TokenRegistry, TokenScope};
    use noli_gateway::ids::{AccountId, MachineId, RequestId};
    use noli_gateway::ledger::{AttemptOutcome, AttemptStatus, Ledger, NewAttempt, NewRequest};
    use noli_gateway::pricing::{
        Pricing, Rates,
        normalize::{Applicability, UsageApplicability, account},
    };
    use noli_gateway::provider::{Channel, ProviderFamily};
    use noli_gateway::{UsageReport, WireProtocol};
    use serde_json::json;

    #[tokio::test]
    async fn caller_budget_uses_ledger_pinned_cost_and_rejects_open_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        Pricing::new(store.clone())
            .set(
                "openai/model".into(),
                Rates {
                    input: Some(1.0),
                    output: Some(2.0),
                    cache_read: Some(0.1),
                    ..Default::default()
                },
                0,
                0,
            )
            .unwrap();
        let tokens = Arc::new(CallerTokens::default());
        let identity = CallerIdentity {
            machine: MachineId::new("local"),
            kind: CallerKind::Background {
                component: Component::ThreadTitle,
                task_id: "title".into(),
            },
            scope: TokenScope {
                models: None,
                budget_usd_micros: Some(100),
                expires_ms: i64::MAX,
            },
        };
        let token = tokens.mint(identity);
        let caller = tokens.authenticate(token.secret.as_str()).unwrap();
        let source = Source {
            runtime: Weak::new(),
            store: store.clone(),
            tokens,
        };
        let request = store
            .begin_request(NewRequest {
                id: RequestId::generate(),
                origin: MachineId::new("local"),
                caller: (*caller.identity).clone(),
                subagent_hint: None,
                project_id: None,
                fleet_project_id: None,
                client_protocol: WireProtocol::OpenAiResponses,
                requested_model: "model".into(),
                resolved_model: None,
                created_ms: 1,
            })
            .await
            .unwrap();
        let attempt = store
            .begin_attempt(NewAttempt {
                id: AttemptId::generate(),
                request,
                n: 1,
                account: AccountId::new("account"),
                provider: ProviderFamily::OpenAi,
                channel: Channel::ApiKey { workspace_id: None },
                upstream_model: "model".into(),
                upstream_protocol: WireProtocol::OpenAiResponses,
                route_reason: noli_gateway::ReasonCode::ColdPick(
                    noli_gateway::ScheduleMode::Balanced,
                ),
                started_ms: 2,
                injected_tools: Vec::new(),
            })
            .await
            .unwrap();
        assert!(finalized_cost(&store, &attempt).await.is_err());
        let app = UsageApplicability {
            cache_read: Applicability::Applicable,
            cache_write_5m: Applicability::NotApplicable,
            cache_write_1h: Applicability::NotApplicable,
            reasoning: Applicability::Applicable,
            images: Applicability::NotApplicable,
            web_search_calls: Applicability::NotApplicable,
            observed_output_images: None,
        };
        store
            .finish_attempt(
                &attempt,
                AttemptOutcome { failure: None, status: AttemptStatus::Succeeded,
                http_status: Some(200), error_class: None, retry_after_ms: None,
                upstream_response_id: None,
                usage: UsageReport::default(),
                accounting: account(
                    ProviderFamily::OpenAi,
                    WireProtocol::OpenAiResponses,
                    Some(&json!({"input_tokens":100,"output_tokens":20})),
                    &app,
                ),
                finished_ms: 3, },
            )
            .await
            .unwrap();
        assert_eq!(finalized_cost(&store, &attempt).await.unwrap(), Some(140));
        assert!(caller.check(None).is_ok());
        source.debit(&caller.identity, &attempt).await.unwrap();
        assert!(matches!(
            caller.check(None),
            Err(super::super::tokens::AdmissionError::Budget)
        ));
    }
}
