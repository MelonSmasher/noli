//! Review collections share account leases, owner fencing and the native resource cache.
use std::sync::Arc;
use noli_forge::{ForgeError, reviews};
use noli_ui_api::{ForgeReadOwner, ForgeReviewData, ForgeReviewRead, ForgeReviewsRequest, ForgeReviewsResponse, ForgeValidators};
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};
fn cancelled(cancel:&CancellationToken)->Result<()> {
    if cancel.is_cancelled(){return Err(Failure::forge(ForgeError::Cancelled("Review read cancelled.".into())));}
    Ok(())
}
impl Runtime {
    pub(crate) async fn forge_reviews_request(self:&Arc<Self>,owner:&ForgeReadOwner,request:ForgeReviewsRequest,cancel:&CancellationToken)->Result<ForgeReviewsResponse> {
        self.forge_reviews_request_with_priority(owner,request,noli_forge::transport::Priority::Interactive,cancel).await
    }
    pub(crate) async fn forge_reviews_request_with_priority(self:&Arc<Self>,owner:&ForgeReadOwner,request:ForgeReviewsRequest,priority:noli_forge::transport::Priority,cancel:&CancellationToken)->Result<ForgeReviewsResponse> {
        cancelled(cancel)?;
        let service=self.forge_accounts();
        if let ForgeReviewRead::Files{page,..}|ForgeReviewRead::Threads{page,..}=&request.read {
            if !(1..=20).contains(page){return Err(Failure::input("forge_review_page","Choose a page between 1 and 20."));}
        }
        let key=format!("reviews:{}",serde_json::to_string(&request.read).map_err(|_|Failure::input("forge_review_key","Review request cannot be encoded."))?);
        let cache=service.resource_cache();
        if request.offline {
            let (authority,lease)=self.forge_cache_authority(owner).await?;
            let context=lease.context();
            if let Some(handle)=request.read.handle() { handle.validate_for(context).map_err(|e|Failure::input("forge_review_handle",e))?; }
            cancelled(cancel)?;
            let snapshot=cache.read_collection::<ForgeReviewData>(context,&key,true)?.ok_or_else(||Failure::forge(ForgeError::NotFound("No cached review exists for this account, repository and revision.".into())))?;
            reviews::validate_data(context,&request.read,&snapshot.data).map_err(Failure::forge)?;
            self.ensure_forge_cache_authority(owner,&authority,&lease).await?;
            cancelled(cancel)?;
            return Ok(ForgeReviewsResponse{owner:owner.clone(),context:context.clone(),snapshot});
        }
        let authority=self.forge_read_authority_with_priority(owner,priority,cancel).await?;
        let client=service.client_for_repository_with_priority(&authority.repository,priority,cancel).await.map_err(Failure::forge)?;
        let context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let reader=crate::runtime::forge_reads::PriorityRequester::new(&client,priority);
        if let Some(handle)=request.read.handle() { handle.validate_for(&context).map_err(|e|Failure::input("forge_review_handle",e))?; }
        let snapshot={
            let fetched=reviews::read(&reader,&context,&request.read,cancel).await;
            self.ensure_forge_read_authority_with_priority(owner,&authority,priority,cancel).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            cancelled(cancel)?;
            let data=fetched.map_err(Failure::forge)?;
            reviews::validate_data(&context,&request.read,&data).map_err(Failure::forge)?;
            cache.store_collection(&context,&key,data,crate::reactor::now_ms(),ForgeValidators::default())?
        };
        reviews::validate_data(&context,&request.read,&snapshot.data).map_err(Failure::forge)?;
        self.ensure_forge_read_authority_with_priority(owner,&authority,priority,cancel).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        Ok(ForgeReviewsResponse{owner:owner.clone(),context,snapshot})
    }
}
