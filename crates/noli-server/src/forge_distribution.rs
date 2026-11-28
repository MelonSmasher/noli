//! Distribution reads and selected-file writes retain the common authority fences.
use std::sync::Arc;
use noli_forge::{distribution, ForgeError};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};
impl Runtime {
    pub(crate) async fn forge_distribution_request(self: &Arc<Self>, owner: &ForgeReadOwner, principal: &ForgeMutationOwner, request: ForgeDistributionRead, cancel: &CancellationToken) -> Result<ForgeDistributionResponse> {
        if cancel.is_cancelled() {return Err(Failure::forge(ForgeError::Cancelled("Distribution read cancelled.".into())));}
        let authority=self.forge_read_authority(owner).await?;
        let client=self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let data=if let ForgeDistributionRead::Download {file}=&request {
            let storage=self.release_storage.clone();
            let _admission=storage.admit_download(cancel).await.map_err(Failure::forge)?;
            let staging=storage.stage().await.map_err(Failure::forge)?;
            let (downloaded,name)=noli_forge::distribution_download::download(&client,&context,file,staging,cancel).await.map_err(Failure::forge)?;
            self.ensure_forge_read_authority(owner,&authority).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            let bound_context=context.clone();let bound_owner=principal.clone();
            let selected=tokio::task::spawn_blocking(move ||storage.install_readonly_file(downloaded.into_inner(),&bound_context,&bound_owner,name)).await
                .map_err(|_|Failure::forge(ForgeError::Failed("Private distribution file worker stopped.".into())))?.map_err(Failure::forge)?;
            let fetched_ms=crate::reactor::now_ms();
            ForgeDistributionData::Downloaded {file:ForgeDistributionDownload {ticket:selected.selection_id,source:file.clone(),sha256:selected.sha256,bytes:selected.size,fetched_ms,expires_ms:fetched_ms+30*60*1000}}
        } else {distribution::read(&client,&context,&request,cancel).await.map_err(Failure::forge)?};
        self.ensure_forge_read_authority(owner,&authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if cancel.is_cancelled() {return Err(Failure::forge(ForgeError::Cancelled("Distribution read cancelled.".into())));}
        Ok(ForgeDistributionResponse {context,checked_ms:crate::reactor::now_ms(),data})
    }
    pub(super) async fn prepare_distribution_request(&self, client: &super::forge_mutations::ScopedClient<'_>, identity: &ForgeMutationIdentity, cancel: &CancellationToken) -> Result<noli_forge::transport::ApiRequest> {
        let ForgeMutationPayload::Distribution {operation}=&identity.payload else {return Err(Failure::input("forge_distribution_operation","Select a typed distribution operation."));};
        noli_forge::mutations::validate_distribution_identity(client,identity).map_err(Failure::forge)?;
        distribution::validate_write(operation).map_err(Failure::forge)?;
        let file=match operation {ForgeDistributionWrite::CreateSecureFile {file}|ForgeDistributionWrite::UploadPackage {file,..}=>Some(file),_=>None};
        let consent=self.native_release_upload_consent(identity).await?;
        let bytes=if let Some(file)=file {
            let file=file.clone();let storage=self.release_storage.clone();let context=identity.context.clone();let owner=identity.owner.clone();
            Some(tokio::task::spawn_blocking(move ||storage.bytes(&file,&context,&owner)).await.map_err(|_|Failure::forge(ForgeError::Failed("Private file worker stopped.".into())))?.map_err(Failure::forge)?)
        } else {None};
        let request=distribution::prepare(client,&identity.context,operation,bytes,cancel).await.map_err(Failure::forge)?;
        if let Some(consent)=consent {self.ensure_native_release_file_consent(&consent).await?;}
        Ok(request)
    }
}
