//! Repository reads reuse the selected thread's account leases and cache provenance.
use std::sync::Arc;
use noli_forge::{ForgeError, repository_content};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure,Result,Runtime};
fn cancelled(cancel:&CancellationToken)->Result<()> {
    if cancel.is_cancelled() {return Err(Failure::forge(ForgeError::Cancelled("Repository read cancelled.".into())));}Ok(())
}
fn content_snapshot(cache:&noli_core::forge_cache::ForgeResourceCache,context:&ForgeCacheContext,key:&str,data:ForgeRepositoryContentData,fetched_ms:i64)->Result<ForgeCollectionSnapshot<ForgeRepositoryContentData>> {
    // Archives can encode to almost 3 MiB, beyond the collection cache's 1 MiB row limit.
    // Return them directly; caller authority is fenced before and after this worker.
    if matches!(&data.value,ForgeRepositoryContentValue::Archive {..}) {
        return Ok(ForgeCollectionSnapshot {data,fetched_ms,freshness:ForgeFreshness::Fresh {checked_ms:fetched_ms},validators:ForgeValidators::default()});
    }
    Ok(cache.store_collection(context,key,data,fetched_ms,ForgeValidators::default())?)
}
impl Runtime {
    pub(crate) async fn forge_repository_content_request(self:&Arc<Self>,owner:&ForgeReadOwner,request:ForgeRepositoryContentRequest,cancel:&CancellationToken)->Result<ForgeRepositoryContentResponse> {
        cancelled(cancel)?;
        repository_content::validate_read(&request.read).map_err(Failure::forge)?;
        if request.offline && matches!(&request.read,ForgeRepositoryContentRead::Archive {..}) {
            return Err(Failure::forge(ForgeError::Unsupported("Repository archives are downloaded online and are not retained in the collection cache.".into())));
        }
        let key=format!("repository-content:{}",serde_json::to_string(&request.read).map_err(|_|Failure::input("forge_repository_key","Repository request cannot be encoded."))?);
        if request.offline {
            let (authority,lease)=self.forge_cache_authority(owner).await?;let context=lease.context().clone();
            let service=self.forge_accounts();let cached_context=context.clone();let read=request.read;
            let worker_cancel=cancel.clone();
            let snapshot=tokio::task::spawn_blocking(move || {
                cancelled(&worker_cancel)?;
                let snapshot=service.resource_cache().read_collection::<ForgeRepositoryContentData>(&cached_context,&key,true)?
                    .ok_or_else(||Failure::forge(ForgeError::NotFound("No cached content exists for this pinned request and account.".into())))?;
                repository_content::validate_data(&cached_context,&read,&snapshot.data).map_err(Failure::forge)?;
                Ok::<_,Failure>(snapshot)
            }).await.map_err(|_|Failure::internal("forge_repository_worker","Repository cache worker stopped."))??;
            self.ensure_forge_cache_authority(owner,&authority,&lease).await?;cancelled(cancel)?;
            return Ok(ForgeRepositoryContentResponse {owner:owner.clone(),context,snapshot});
        }
        let authority=self.forge_read_authority(owner).await?;let service=self.forge_accounts();
        let client=service.client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let fetched=repository_content::read(&client,&context,&request.read,cancel).await;
        self.ensure_forge_read_authority(owner,&authority).await?;client.ensure_current().await.map_err(Failure::forge)?;cancelled(cancel)?;
        let data=fetched.map_err(Failure::forge)?;let cache_service=service.clone();let cached_context=context.clone();
        let worker_cancel=cancel.clone();
        let snapshot=tokio::task::spawn_blocking(move || {cancelled(&worker_cancel)?;content_snapshot(cache_service.resource_cache(),&cached_context,&key,data,crate::reactor::now_ms())})
            .await.map_err(|_|Failure::internal("forge_repository_worker","Repository cache worker stopped."))??;
        self.ensure_forge_read_authority(owner,&authority).await?;client.ensure_current().await.map_err(Failure::forge)?;cancelled(cancel)?;
        Ok(ForgeRepositoryContentResponse {owner:owner.clone(),context,snapshot})
    }
}

impl Runtime {
    pub(crate) async fn forge_repository_discovery_request(self:&Arc<Self>,owner:&ForgeReadOwner,request:ForgeRepositoryDiscoveryRequest,cancel:&CancellationToken)->Result<ForgeRepositoryDiscoveryResponse> {
        cancelled(cancel)?;
        noli_forge::repository_discovery::validate_read(&request.read).map_err(Failure::forge)?;
        let key=format!("repository-discovery:{}",serde_json::to_string(&request.read).map_err(|_|Failure::input("forge_repository_key","Repository discovery cannot be encoded."))?);
        if request.offline {
            let (authority,lease)=self.forge_cache_authority(owner).await?;let context=lease.context().clone();
            let service=self.forge_accounts();let cached_context=context.clone();let read=request.read;
            let worker_cancel=cancel.clone();
            let snapshot=tokio::task::spawn_blocking(move || {
                cancelled(&worker_cancel)?;
                let snapshot=service.resource_cache().read_collection::<ForgeRepositoryDiscoveryData>(&cached_context,&key,true)?
                    .ok_or_else(||Failure::forge(ForgeError::NotFound("No cached discovery exists for this scope and account.".into())))?;
                noli_forge::repository_discovery::validate_data(&cached_context,&read,&snapshot.data).map_err(Failure::forge)?;
                Ok::<_,Failure>(snapshot)
            }).await.map_err(|_|Failure::internal("forge_repository_worker","Discovery cache worker stopped."))??;
            self.ensure_forge_cache_authority(owner,&authority,&lease).await?;cancelled(cancel)?;
            return Ok(ForgeRepositoryDiscoveryResponse {owner:owner.clone(),context,snapshot});
        }
        let authority=self.forge_read_authority(owner).await?;let service=self.forge_accounts();
        let client=service.client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let fetched=noli_forge::repository_discovery::read(&client,&context,&request.read,cancel).await;
        self.ensure_forge_read_authority(owner,&authority).await?;client.ensure_current().await.map_err(Failure::forge)?;cancelled(cancel)?;
        let data=fetched.map_err(Failure::forge)?;let cache_service=service.clone();let cached_context=context.clone();
        let worker_cancel=cancel.clone();
        let snapshot=tokio::task::spawn_blocking(move || {cancelled(&worker_cancel)?;Ok::<_,Failure>(cache_service.resource_cache().store_collection(&cached_context,&key,data,crate::reactor::now_ms(),ForgeValidators::default())?)})
            .await.map_err(|_|Failure::internal("forge_repository_worker","Discovery cache worker stopped."))??;
        self.ensure_forge_read_authority(owner,&authority).await?;client.ensure_current().await.map_err(Failure::forge)?;cancelled(cancel)?;
        Ok(ForgeRepositoryDiscoveryResponse {owner:owner.clone(),context,snapshot})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use sha2::{Digest,Sha256};
    fn context()->ForgeCacheContext {
        ForgeCacheContext {repository:ForgeRepositoryRef {origin:ForgeOriginId("gitlab-fixture".into()),id:StableRepositoryId::Gitlab {project_id:"17".into()}},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None}
    }
    #[test]
    fn archives_above_collection_limit_return_in_full_without_cache_rows() {
        let dir=tempfile::tempdir().unwrap();let cache=noli_core::forge_cache::ForgeResourceCache::open(dir.path()).unwrap();
        let context=context();cache.reauthorize(&context.account,1).unwrap();
        for size in [800*1024,2*1024*1024] {
            let bytes=vec![0;size];let content=base64::engine::general_purpose::STANDARD.encode(&bytes);
            let data=ForgeRepositoryContentData {context:context.clone(),value:ForgeRepositoryContentValue::Archive {commit_sha:"1".repeat(40),format:ForgeRepositoryArchiveFormat::Zip,size:size as u64,encoding:"base64".into(),content,sha256:format!("{:x}",Sha256::digest(&bytes))}};
            assert!(serde_json::to_vec(&data).unwrap().len()>noli_core::forge_cache::MAX_RESOURCE_BYTES);
            let key="repository-content:archive-fixture";
            let snapshot=content_snapshot(&cache,&context,key,data,100).unwrap();
            assert!(matches!(snapshot.freshness,ForgeFreshness::Fresh {checked_ms:100}));
            let ForgeRepositoryContentValue::Archive {content,size:actual,..}=snapshot.data.value else {panic!("Expected archive")};
            assert_eq!(actual,size as u64);assert_eq!(base64::engine::general_purpose::STANDARD.decode(content).unwrap(),bytes);
            assert!(cache.read_collection::<ForgeRepositoryContentData>(&context,key,false).unwrap().is_none());
        }
    }
    #[test]
    fn repository_content_and_discovery_namespaces_support_offline_cache_reads() {
        let dir=tempfile::tempdir().unwrap();let cache=noli_core::forge_cache::ForgeResourceCache::open(dir.path()).unwrap();
        let context=context();cache.reauthorize(&context.account,1).unwrap();
        let data=ForgeRepositoryContentData {context:context.clone(),value:ForgeRepositoryContentValue::Ref {git_ref:"main".into(),commit_sha:"1".repeat(40)}};
        let key="repository-content:fixture";
        let snapshot=content_snapshot(&cache,&context,key,data,100).unwrap();
        let restored=cache.read_collection::<ForgeRepositoryContentData>(&context,key,true).unwrap().unwrap();
        assert_eq!(restored.data,snapshot.data);assert!(matches!(restored.freshness,ForgeFreshness::Stale {reason:ForgeStaleReason::Offline,..}));
        let key="repository-discovery:fixture";
        let data=ForgeRepositoryDiscoveryData {context:context.clone(),read:ForgeRepositoryDiscoveryRead::Organizations {page:0},items:ForgeRepositoryDiscoveryItems::Organizations(vec![]),next_page:None,truncated:false};
        let snapshot=cache.store_collection(&context,key,data,100,ForgeValidators::default()).unwrap();
        let restored=cache.read_collection::<ForgeRepositoryDiscoveryData>(&context,key,true).unwrap().unwrap();
        assert_eq!(restored.data,snapshot.data);assert!(matches!(restored.freshness,ForgeFreshness::Stale {reason:ForgeStaleReason::Offline,..}));
    }
}
