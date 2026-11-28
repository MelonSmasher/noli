//! Local read-only comparison; never fetches remote gateways or recalculates client-side metrics.
use super::GatewayService;
use crate::runtime::{Failure, Result};
use noli_ui_api::gateway::ModelComparison;

pub(super) async fn handle(service: &GatewayService) -> Result<ModelComparison> {
    let runtime = service.runtime().ok_or_else(|| Failure::unavailable("gateway.runtime"))?;
    tokio::task::spawn_blocking(move || crate::auto_model::model_comparison(&runtime.gateway))
        .await.map_err(|_| Failure::unavailable("models.comparison"))?
}
