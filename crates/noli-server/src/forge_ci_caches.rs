//! Cache metadata uses the same selected-account lease as other native reads.
use noli_forge::{ci_caches, ForgeError};
use noli_ui_api::{ForgeCiCachesRequest, ForgeCiCachesResponse, ForgeReadOwner};
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

impl Runtime {
    pub(crate) async fn forge_ci_caches_request(&self, owner: &ForgeReadOwner, request: ForgeCiCachesRequest,
        cancel: &CancellationToken) -> Result<ForgeCiCachesResponse> {
        let authority = self.forge_read_authority(owner).await?;
        let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let response = ci_caches::read(&client, &context, &request, cancel).await;
        self.ensure_forge_read_authority(owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Cache read cancelled.".into()))); }
        response.map_err(Failure::forge)
    }
}
