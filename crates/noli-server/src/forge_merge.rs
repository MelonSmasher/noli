//! Uncached exact-merge preview. Common approval routing owns every write.
use noli_forge::{ForgeError, transport::{ApiRequest, ApiResponse, ForgeRequester}};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::{forge_accounts::AuthorizedForgeClient, runtime::{Failure, Result, Runtime}};
use super::forge_reads::ForgeReadAuthority;

struct MergeReader<'a> {
    runtime: &'a Runtime,
    owner: &'a ForgeReadOwner,
    authority: ForgeReadAuthority,
    client: AuthorizedForgeClient,
    priority: noli_forge::transport::Priority,
}
impl MergeReader<'_> {
    async fn ensure_current(&self, cancel: &CancellationToken) -> Result<()> {
        if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Merge preview cancelled.".into()))); }
        self.runtime.ensure_forge_read_authority_with_priority(self.owner,&self.authority,self.priority,cancel).await?;
        self.client.ensure_current().await.map_err(Failure::forge)
    }
}
impl ForgeRequester for MergeReader<'_> {
    fn origin(&self) -> &ForgeOrigin { self.client.origin() }
    fn native_account_evidence(&self, context: &noli_ui_api::ForgeCacheContext) -> std::result::Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>, ForgeError> {
        self.client.native_account_evidence(context)
    }
    async fn request(&self, request: ApiRequest, cancel: &CancellationToken) -> std::result::Result<ApiResponse,ForgeError> {
        if request.is_mutation() {return Err(ForgeError::PermissionDenied("A merge preview cannot send writes.".into()));}
        self.ensure_current(cancel).await.map_err(|_|ForgeError::Conflict("Merge preview authority changed.".into()))?;
        let reader=crate::runtime::forge_reads::PriorityRequester::new(&self.client,self.priority);
        let response=reader.request(request,cancel).await?;
        self.ensure_current(cancel).await.map_err(|_|ForgeError::Conflict("Merge preview authority changed.".into()))?;
        Ok(response)
    }
}
impl Runtime {
    /// Read-only task attention evidence under the same live repository/account owner.
    pub async fn forge_merge_readiness(&self, owner: &ForgeReadOwner, target: &ForgeResourceHandle, expected_head: &str, expected_target: &str, cancel: &CancellationToken) -> Result<ForgeMergeReadiness> {
        self.forge_merge_readiness_with_priority(owner,target,expected_head,expected_target,noli_forge::transport::Priority::Interactive,cancel).await
    }
    pub(crate) async fn forge_merge_readiness_with_priority(&self, owner: &ForgeReadOwner, target: &ForgeResourceHandle, expected_head: &str, expected_target: &str, priority: noli_forge::transport::Priority, cancel: &CancellationToken) -> Result<ForgeMergeReadiness> {
        let authority=self.forge_read_authority_with_priority(owner,priority,cancel).await?;
        let client=self.forge_accounts().client_for_repository_with_priority(&authority.repository,priority,cancel).await.map_err(Failure::forge)?;
        let reader=MergeReader{runtime:self,owner,authority,client,priority};
        reader.ensure_current(cancel).await?;
        let context=reader.client.cache_context(&reader.authority.repository).await.map_err(Failure::forge)?;
        let readiness=noli_forge::merge::readiness(&reader,&context,target,expected_head,expected_target,cancel).await;
        reader.ensure_current(cancel).await?;
        if reader.client.cache_context(&reader.authority.repository).await.map_err(Failure::forge)?!=context {return Err(Failure::conflict("forge_merge_changed","The merge account or repository changed."));}
        Ok(readiness)
    }
    pub async fn forge_merge_preview(&self, owner: &ForgeReadOwner, request: ForgeMergePreviewRequest, cancel: &CancellationToken) -> Result<ForgeMergePreview> {
        let authority=self.forge_read_authority(owner).await?;
        let client=self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let reader=MergeReader{runtime:self,owner,authority,client,priority:noli_forge::transport::Priority::Interactive};
        reader.ensure_current(cancel).await?;
        let context=reader.client.cache_context(&reader.authority.repository).await.map_err(Failure::forge)?;
        let preview=noli_forge::merge::inspect(&reader,&context,&request.target,&request.action,cancel).await.map_err(Failure::forge)?;
        reader.ensure_current(cancel).await?;
        if reader.client.cache_context(&reader.authority.repository).await.map_err(Failure::forge)?!=context {return Err(Failure::conflict("forge_merge_changed","The merge account or repository changed."));}
        Ok(preview)
    }
}
