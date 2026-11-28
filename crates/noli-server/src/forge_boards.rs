//! Boards share the issue reader's authority lease and disposable account cache.
use std::sync::Arc;
use noli_forge::{ForgeError, boards};
use noli_ui_api::{ForgeBoardData, ForgeBoardsRequest, ForgeBoardsResponse, ForgeReadOwner, ForgeValidators};
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Board read cancelled.".into()))); }
    Ok(())
}

#[cfg(test)]
pub(super) struct CacheGate {
    pub account: noli_ui_api::ForgeAccountId,
    pub key: String,
    pub entered: tokio::sync::oneshot::Sender<()>,
    pub release: std::sync::mpsc::Receiver<()>,
}
#[cfg(test)]
pub(super) static CACHE_GATE: std::sync::LazyLock<parking_lot::Mutex<Option<CacheGate>>> = std::sync::LazyLock::new(Default::default);
/// How long a gated cache job waits for its release before going on.
#[cfg(test)]
pub(super) const CACHE_GATE_HOLD: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(test)]
fn cache_gate(context: &noli_ui_api::ForgeCacheContext, key: &str) {
    let gate = {
        let mut gate = CACHE_GATE.lock();
        if gate.as_ref().is_some_and(|gate| gate.account == context.account && gate.key == key) { gate.take() } else { None }
    };
    if let Some(gate) = gate {
        let _ = gate.entered.send(());
        let _ = gate.release.recv_timeout(CACHE_GATE_HOLD);
    }
}
impl Runtime {
    pub(crate) async fn forge_boards_request(self: &Arc<Self>, owner: &ForgeReadOwner, request: ForgeBoardsRequest, cancel: &CancellationToken) -> Result<ForgeBoardsResponse> {
        cancelled(cancel)?;
        let key = format!("boards:{}",serde_json::to_string(&request.read).map_err(|_| Failure::input("forge_board_key","Board request cannot be encoded."))?);
        if request.offline {
            let (authority, lease) = self.forge_cache_authority(owner).await?;
            let context = lease.context().clone();
            let cache_context = context.clone();
            let service = self.forge_accounts();
            let cache_cancel = cancel.clone();
            let snapshot = tokio::task::spawn_blocking(move || -> Result<_> {
                cancelled(&cache_cancel)?;
                #[cfg(test)] { cache_gate(&cache_context,&key); cancelled(&cache_cancel)?; }
                service.resource_cache().read_collection::<ForgeBoardData>(&cache_context,&key,true)?
                    .ok_or_else(|| Failure::forge(ForgeError::NotFound("No cached board observation exists for this account and repository.".into())))
            }).await.map_err(|_| Failure::forge(ForgeError::Failed("Board cache worker stopped.".into())))??;
            boards::validate_data(&context,&request.read,&snapshot.data).map_err(Failure::forge)?;
            self.ensure_forge_cache_authority(owner,&authority,&lease).await?;
            cancelled(cancel)?;
            return Ok(ForgeBoardsResponse {owner:owner.clone(),context,snapshot});
        }
        let authority = self.forge_read_authority(owner).await?;
        let service = self.forge_accounts();
        let client = service.client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let fetched = boards::read(&client,&context,&request.read,cancel).await;
        self.ensure_forge_read_authority(owner,&authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        let data = fetched.map_err(Failure::forge)?;
        boards::validate_data(&context,&request.read,&data).map_err(Failure::forge)?;
        let cache_context = context.clone();
        let cache_cancel = cancel.clone();
        let snapshot = tokio::task::spawn_blocking(move || -> Result<_> {
            cancelled(&cache_cancel)?;
            #[cfg(test)] { cache_gate(&cache_context,&key); cancelled(&cache_cancel)?; }
            Ok(service.resource_cache().store_collection_if_changed(&cache_context,&key,data,crate::reactor::now_ms(),ForgeValidators::default())?)
        }).await.map_err(|_| Failure::forge(ForgeError::Failed("Board cache worker stopped.".into())))??;
        boards::validate_data(&context,&request.read,&snapshot.data).map_err(Failure::forge)?;
        self.ensure_forge_read_authority(owner,&authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        Ok(ForgeBoardsResponse {owner:owner.clone(),context,snapshot})
    }

    pub(crate) async fn forge_metadata_request(self: &Arc<Self>, owner: &ForgeReadOwner, request: noli_ui_api::ForgeMetadataRequest, cancel: &CancellationToken) -> Result<noli_ui_api::ForgeMetadataResponse> {
        use noli_forge::metadata;
        use noli_ui_api::{ForgeMetadataData, ForgeMetadataResponse};
        cancelled(cancel)?;
        let key = format!("metadata:{}", serde_json::to_string(&request.read).map_err(|_| Failure::input("forge_metadata_key", "Metadata request cannot be encoded."))?);
        if request.offline {
            let (authority, lease) = self.forge_cache_authority(owner).await?;
            let context = lease.context().clone();
            let cache_context = context.clone();
            let service = self.forge_accounts();
            let cache_cancel = cancel.clone();
            let snapshot = tokio::task::spawn_blocking(move || -> Result<_> {
                cancelled(&cache_cancel)?;
                #[cfg(test)] { cache_gate(&cache_context,&key); cancelled(&cache_cancel)?; }
                service.resource_cache().read_collection::<ForgeMetadataData>(&cache_context, &key, true)?
                    .ok_or_else(|| Failure::forge(ForgeError::NotFound("No cached metadata exists for this account and repository.".into())))
            }).await.map_err(|_| Failure::forge(ForgeError::Failed("Metadata cache worker stopped.".into())))??;
            metadata::validate_data(&context, &request.read, &snapshot.data).map_err(Failure::forge)?;
            self.ensure_forge_cache_authority(owner, &authority, &lease).await?;
            cancelled(cancel)?;
            return Ok(ForgeMetadataResponse { owner: owner.clone(), context, snapshot });
        }
        let authority = self.forge_read_authority(owner).await?;
        let service = self.forge_accounts();
        let client = service.client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let fetched = metadata::read(&client, &context, &request.read, cancel).await;
        self.ensure_forge_read_authority(owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        let data = fetched.map_err(Failure::forge)?;
        metadata::validate_data(&context, &request.read, &data).map_err(Failure::forge)?;
        let cache_context = context.clone();
        let cache_cancel = cancel.clone();
        let snapshot = tokio::task::spawn_blocking(move || -> Result<_> {
            cancelled(&cache_cancel)?;
            #[cfg(test)] { cache_gate(&cache_context,&key); cancelled(&cache_cancel)?; }
            Ok(service.resource_cache().store_collection_if_changed(&cache_context, &key, data, crate::reactor::now_ms(), ForgeValidators::default())?)
        }).await.map_err(|_| Failure::forge(ForgeError::Failed("Metadata cache worker stopped.".into())))??;
        self.ensure_forge_read_authority(owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        Ok(ForgeMetadataResponse { owner: owner.clone(), context, snapshot })
    }

    pub(crate) async fn forge_projects_request(self: &Arc<Self>, owner: &ForgeReadOwner, request: noli_ui_api::ForgeProjectsRequest, cancel: &CancellationToken) -> Result<noli_ui_api::ForgeProjectsResponse> {
        use noli_forge::projects;
        use noli_ui_api::{ForgeProjectData, ForgeProjectsResponse};
        cancelled(cancel)?;
        let key = format!("projects:{}", serde_json::to_string(&request.read).map_err(|_| Failure::input("forge_project_key", "Project request cannot be encoded."))?);
        if request.offline {
            let (authority, lease) = self.forge_cache_authority(owner).await?;
            let context = lease.context().clone();
            let cache_context = context.clone();
            let service = self.forge_accounts();
            let cache_cancel = cancel.clone();
            let snapshot = tokio::task::spawn_blocking(move || -> Result<_> {
                cancelled(&cache_cancel)?;
                #[cfg(test)] { cache_gate(&cache_context,&key); cancelled(&cache_cancel)?; }
                service.resource_cache().read_collection::<ForgeProjectData>(&cache_context, &key, true)?
                    .ok_or_else(|| Failure::forge(ForgeError::NotFound("No cached project observation exists for this account and repository.".into())))
            }).await.map_err(|_| Failure::forge(ForgeError::Failed("Project cache worker stopped.".into())))??;
            projects::validate_data(&context, &request.read, &snapshot.data).map_err(Failure::forge)?;
            self.ensure_forge_cache_authority(owner, &authority, &lease).await?;
            cancelled(cancel)?;
            return Ok(ForgeProjectsResponse { owner: owner.clone(), context, snapshot });
        }
        let authority = self.forge_read_authority(owner).await?;
        let service = self.forge_accounts();
        let client = service.client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let fetched = projects::read(&client, &context, &request.read, cancel).await;
        self.ensure_forge_read_authority(owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        let data = fetched.map_err(Failure::forge)?;
        projects::validate_data(&context, &request.read, &data).map_err(Failure::forge)?;
        let cache_context = context.clone();
        let cache_cancel = cancel.clone();
        let snapshot = tokio::task::spawn_blocking(move || -> Result<_> {
            cancelled(&cache_cancel)?;
            #[cfg(test)] { cache_gate(&cache_context,&key); cancelled(&cache_cancel)?; }
            Ok(service.resource_cache().store_collection_if_changed(&cache_context, &key, data, crate::reactor::now_ms(), ForgeValidators::default())?)
        }).await.map_err(|_| Failure::forge(ForgeError::Failed("Project cache worker stopped.".into())))??;
        self.ensure_forge_read_authority(owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        Ok(ForgeProjectsResponse { owner: owner.clone(), context, snapshot })
    }
}
