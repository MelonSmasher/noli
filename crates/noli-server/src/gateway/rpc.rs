//! Exhaustive operation dispatch. Domain owners replace their H7 admission failures.
use super::{
    GatewayService, rpc_accounts, rpc_catalog, rpc_fleet, rpc_keys, rpc_login, rpc_policy,
    rpc_pricing, rpc_usage,
};
use crate::runtime::Result;
use noli_ui_api::gateway::*;

/// Dispatches a gateway command after scope and target-local trust admission.
pub async fn handle(service: &GatewayService, request: GatewayRequest) -> Result<GatewayResponse> {
    if !service.available() {
        return Err(crate::runtime::Failure::unavailable("gateway.unavailable"));
    }
    Ok(match request {
        GatewayRequest::CompatibleGet => GatewayResponse::CompatibleGet(super::rpc_compatible::get(service).await?),
        GatewayRequest::CompatibleSet { configuration } => {
            super::rpc_compatible::set(service, configuration).await?;
            GatewayResponse::CompatibleSet
        }
        GatewayRequest::AccountsList => {
            GatewayResponse::AccountsList(rpc_accounts::handle_list(service).await?)
        }
        GatewayRequest::AccountsUpdate {
            account_id,
            label,
            enabled,
            order,
            weight,
            sync,
        } => GatewayResponse::AccountsUpdate(
            rpc_accounts::handle_update(service, account_id, label, enabled, order, weight, sync)
                .await?,
        ),
        GatewayRequest::AccountsRemove {
            account_id,
            everywhere,
        } => {
            rpc_accounts::handle_remove(service, account_id, everywhere).await?;
            GatewayResponse::AccountsRemove
        }
        GatewayRequest::AccountsCheckNow { account_id } => {
            rpc_accounts::handle_check_now(service, account_id).await?;
            GatewayResponse::AccountsCheckNow
        }
        GatewayRequest::LoginProviders => {
            GatewayResponse::LoginProviders(rpc_login::handle_providers(service).await?)
        }
        GatewayRequest::LoginStart {
            provider,
            reconnect_account,
            sync,
        } => GatewayResponse::LoginStart(
            rpc_login::handle_start(service, provider, reconnect_account, sync).await?,
        ),
        GatewayRequest::LoginCancel { login_id } => {
            rpc_login::handle_cancel(service, login_id).await?;
            GatewayResponse::LoginCancel
        }
        GatewayRequest::LoginInput { login_id, code } => {
            rpc_login::handle_input(service, login_id, code).await?;
            GatewayResponse::LoginInput
        }
        GatewayRequest::KeysCheck {
            secret,
            provider,
            base_url,
            workspace_id,
        } => GatewayResponse::KeysCheck(
            rpc_keys::handle_check(service, secret, provider, base_url, workspace_id).await?,
        ),
        GatewayRequest::KeysAdd {
            secret,
            provider,
            label,
            base_url,
            sync,
            workspace_id,
        } => GatewayResponse::KeysAdd(
            rpc_keys::handle_add(service, secret, provider, label, base_url, sync, workspace_id).await?,
        ),
        GatewayRequest::PolicyGet { scope } => {
            GatewayResponse::PolicyGet(rpc_policy::handle_get_scoped(service, scope).await?)
        }
        GatewayRequest::PolicySet {
            expected,
            scope,
            edit,
        } => GatewayResponse::PolicySet(
            rpc_policy::handle_set(service, expected, scope, edit).await?,
        ),
        GatewayRequest::PolicyResolve { field, choose } => GatewayResponse::PolicyResolve(
            rpc_policy::handle_resolve(service, field, choose).await?,
        ),
        GatewayRequest::PolicyPreview { scope, edit } => {
            GatewayResponse::PolicyPreview(rpc_policy::handle_preview(service, scope, edit).await?)
        }
        GatewayRequest::PolicyConflicts => {
            GatewayResponse::PolicyConflicts(rpc_policy::handle_get(service).await?.conflicts)
        }
        GatewayRequest::CatalogList { scope } => {
            GatewayResponse::CatalogList(rpc_catalog::handle_list(service, scope).await?)
        }
        GatewayRequest::ModelsComparison => {
            GatewayResponse::ModelsComparison(super::rpc_comparison::handle(service).await?)
        }
        GatewayRequest::UsageOverview { query } => {
            GatewayResponse::UsageOverview(rpc_usage::handle_overview(service, query).await?)
        }
        GatewayRequest::UsageBreakdown { query, by, limit } => GatewayResponse::UsageBreakdown(
            rpc_usage::handle_breakdown(service, query, by, limit).await?,
        ),
        GatewayRequest::UsageSeries { query, bucket } => {
            GatewayResponse::UsageSeries(rpc_usage::handle_series(service, query, bucket).await?)
        }
        GatewayRequest::UsageRequests {
            query,
            before,
            limit,
        } => GatewayResponse::UsageRequests(
            rpc_usage::handle_requests(service, query, before, limit).await?,
        ),
        GatewayRequest::UsageMessages {
            thread_id,
            response_ids,
        } => GatewayResponse::UsageMessages(
            rpc_usage::handle_messages(service, thread_id, response_ids).await?,
        ),
        GatewayRequest::UsageProjects { keys } => {
            GatewayResponse::UsageProjects(rpc_usage::handle_projects(service, keys).await?)
        }
        GatewayRequest::PricingList { model } => {
            GatewayResponse::PricingList(rpc_pricing::handle_list(service, model).await?)
        }
        GatewayRequest::PricingSet {
            model,
            rates,
            effective_from_ms,
        } => GatewayResponse::PricingSet(
            rpc_pricing::handle_set(service, model, rates, effective_from_ms).await?,
        ),
        GatewayRequest::PricingRefresh => {
            GatewayResponse::PricingRefresh(rpc_pricing::handle_refresh(service).await?)
        }
        GatewayRequest::FleetGrants => {
            GatewayResponse::FleetGrants(rpc_fleet::handle_grants(service).await?)
        }
        GatewayRequest::FleetGrant { peer, domains } => {
            GatewayResponse::FleetGrant(rpc_fleet::handle_grant(service, peer, domains).await?)
        }
        GatewayRequest::FleetRevoke { peer, domains } => {
            GatewayResponse::FleetRevoke(rpc_fleet::handle_revoke(service, peer, domains).await?)
        }
        GatewayRequest::FleetReplicas => {
            GatewayResponse::FleetReplicas(rpc_fleet::handle_replicas(service).await?)
        }
        GatewayRequest::FleetReplica { peer, replicate } => {
            GatewayResponse::FleetReplica(rpc_fleet::handle_replica(service, peer, replicate).await?)
        }
    })
}

/// Exchanges durable replica pages after authenticated Mesh-only admission.
pub async fn handle_sync(
    service: &GatewayService,
    peer: &str,
    payload: GatewaySyncPayload,
) -> Result<GatewaySyncPayload> {
    if !service.available() {
        return Err(crate::runtime::Failure::unavailable("gateway.unavailable"));
    }
    service.replica()?.exchange(peer.to_owned(), payload).await
}
