//! Sign-in operations; authorization URLs are returned to the UI, never opened.
use super::{GatewayService, auth::AuthService};
use crate::runtime::Result;
use noli_ui_api::gateway::*;

pub(super) async fn handle_providers(_service: &GatewayService) -> Result<Vec<LoginOption>> {
    Ok(AuthService::providers())
}

pub(super) async fn handle_start(
    service: &GatewayService,
    provider: LoginProvider,
    reconnect_account: Option<String>,
    sync: SyncChoice,
) -> Result<LoginView> {
    service.auth()?.login(provider, reconnect_account, sync).await
}

pub(super) async fn handle_cancel(service: &GatewayService, login_id: String) -> Result<()> {
    service.auth()?.cancel_login(&login_id);
    Ok(())
}

pub(super) async fn handle_input(service: &GatewayService, login_id: String, code: KeySecret) -> Result<()> {
    service.auth()?.login_input(&login_id, code.expose())
}
