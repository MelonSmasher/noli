//! Human-readable domain grants; RPC admission owns target-local trust checks.
use super::GatewayService;
use crate::runtime::Result;
use noli_ui_api::gateway::*;

pub(super) async fn handle_grants(service: &GatewayService) -> Result<Vec<FleetGrantView>> {
    service.replica()?.grants().await
}

pub(super) async fn handle_grant(
    service: &GatewayService,
    peer: String,
    domains: Vec<GatewayDomain>,
) -> Result<FleetGrantView> {
    let view = service.replica()?.set_grants(peer, domains, true).await?;
    service.publish(GatewayItem::Fleet(service.replica()?.grants().await?));
    Ok(view)
}

pub(super) async fn handle_revoke(
    service: &GatewayService,
    peer: String,
    domains: Vec<GatewayDomain>,
) -> Result<FleetGrantView> {
    let view = service.replica()?.set_grants(peer, domains, false).await?;
    service.publish(GatewayItem::Fleet(service.replica()?.grants().await?));
    Ok(view)
}

pub(super) async fn handle_replicas(service: &GatewayService) -> Result<Vec<FleetReplicaView>> {
    service.replica()?.replicas().await
}

/// RPC admission refuses Mesh callers first: only this host decides.
pub(super) async fn handle_replica(
    service: &GatewayService,
    peer: String,
    replicate: bool,
) -> Result<Vec<FleetReplicaView>> {
    let views = service.replica()?.set_replica(peer, replicate).await?;
    service.publish(GatewayItem::Fleet(service.replica()?.grants().await?));
    Ok(views)
}
