//! Metadata-only variable reads and handover-bound writes through the native transport.
use std::sync::Arc;
use noli_forge::{ForgeError, variables};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Variable read cancelled.".into()))); }
    Ok(())
}
impl Runtime {
    pub(crate) async fn forge_variables_request(self: &Arc<Self>, owner: &ForgeReadOwner, request: ForgeVariablesRequest, cancel: &CancellationToken) -> Result<ForgeVariablesResponse> {
        cancelled(cancel)?;
        let key = format!("variables:{}", serde_json::to_string(&request.read)
            .map_err(|_| Failure::input("forge_variable_key", "Variable request cannot be encoded."))?);
        if request.offline {
            let (authority, lease) = self.forge_cache_authority(owner).await?;
            let context = lease.context().clone();
            let cache_context = context.clone();
            let service = self.forge_accounts();
            let cache_cancel = cancel.clone();
            let snapshot = tokio::task::spawn_blocking(move || -> Result<_> {
                cancelled(&cache_cancel)?;
                service.resource_cache().read_collection::<ForgeVariableData>(&cache_context, &key, true)?
                    .ok_or_else(|| Failure::forge(ForgeError::NotFound("No cached variable metadata exists for this account and repository.".into())))
            }).await.map_err(|_| Failure::forge(ForgeError::Failed("Variable metadata cache worker stopped.".into())))??;
            self.ensure_forge_cache_authority(owner, &authority, &lease).await?;
            cancelled(cancel)?;
            return Ok(ForgeVariablesResponse { owner: owner.clone(), context, snapshot });
        }
        let authority = self.forge_read_authority(owner).await?;
        let service = self.forge_accounts();
        let client = service.client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let fetched = variables::read(&client, &context, &request.read, cancel).await;
        self.ensure_forge_read_authority(owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        let data = fetched.map_err(Failure::forge)?;
        let cache_context = context.clone();
        let cache_cancel = cancel.clone();
        let snapshot = tokio::task::spawn_blocking(move || -> Result<_> {
            cancelled(&cache_cancel)?;
            Ok(service.resource_cache().store_collection_if_changed(&cache_context, &key, data, crate::reactor::now_ms(), ForgeValidators::default())?)
        }).await.map_err(|_| Failure::forge(ForgeError::Failed("Variable metadata cache worker stopped.".into())))??;
        self.ensure_forge_read_authority(owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        Ok(ForgeVariablesResponse { owner: owner.clone(), context, snapshot })
    }
    pub(super) async fn prepare_variable_request(&self, client: &super::forge_mutations::ScopedClient<'_>, identity: &ForgeMutationIdentity, cancel: &CancellationToken) -> Result<noli_forge::transport::ApiRequest> {
        let bytes = self.selected_variable_bytes(identity).await?;
        let prepared = noli_forge::mutations::prepare_variables(client, identity, bytes.as_deref(), cancel).await.map_err(Failure::forge)?;
        self.ensure_variable_selection(identity).await?;
        Ok(prepared.into_request())
    }
}
