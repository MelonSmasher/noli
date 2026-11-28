//! Account lifecycle after scope and target-local credential admission.
use super::{
    GatewayService,
    auth::{account_failure, scope},
};
use crate::runtime::Result;
use noli_gateway::{auth::lifecycle::AccountUpdate, ids::AccountId};
use noli_ui_api::gateway::*;

pub(super) async fn handle_list(service: &GatewayService) -> Result<Vec<AccountView>> {
    service.auth()?.list().await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_update(
    service: &GatewayService,
    account_id: String,
    label: Option<String>,
    enabled: Option<bool>,
    order: Option<u32>,
    weight: Option<u32>,
    sync: Option<SyncChoice>,
) -> Result<AccountView> {
    let auth = service.auth()?;
    let record = auth
        .accounts
        .update(
            &AccountId::new(account_id),
            AccountUpdate {
                label,
                enabled,
                order,
                weight,
                sync: sync.map(scope),
            },
        )
        .await
        .map_err(account_failure)?;
    let view = auth.account_view(record).await?;
    auth.publish_accounts().await?;
    super::rpc_policy::refresh(service).await?;
    Ok(view)
}

pub(super) async fn handle_remove(
    service: &GatewayService,
    account_id: String,
    everywhere: bool,
) -> Result<()> {
    let auth = service.auth()?;
    auth.accounts
        .remove(&AccountId::new(account_id), everywhere)
        .await
        .map_err(account_failure)?;
    auth.publish_accounts().await?;
    super::rpc_policy::refresh(service).await
}

/// "Check now" on a usage-limited Claude account (see `Telemetry::check_now`).
pub(super) async fn handle_check_now(service: &GatewayService, account_id: String) -> Result<()> {
    use noli_gateway::accounts::AccountStore;
    let auth = service.auth()?;
    let record = auth.accounts.accounts.get(&AccountId::new(account_id))
        .ok_or_else(|| crate::runtime::Failure::input("gateway.account", "Account not found."))?;
    let telemetry = service.replica()?.telemetry.get().and_then(std::sync::Weak::upgrade)
        .ok_or_else(|| crate::runtime::Failure::unavailable("gateway.telemetry_unavailable"))?;
    telemetry.check_now(&record).await
}
