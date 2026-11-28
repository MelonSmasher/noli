//! Release observations share repository/account fences and the disposable collection cache.
use std::sync::Arc;
use noli_forge::{ForgeError, releases};
use noli_ui_api::{ForgeReleaseData, ForgeReleasesRequest, ForgeReleasesResponse, ForgeReadOwner, ForgeValidators};
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};
fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Release read cancelled.".into()))); }
    Ok(())
}
impl Runtime {
    pub(crate) async fn forge_releases_request(self: &Arc<Self>, owner: &ForgeReadOwner, request: ForgeReleasesRequest, cancel: &CancellationToken) -> Result<ForgeReleasesResponse> {
        cancelled(cancel)?;
        if request.offline {
            let (authority,lease)=self.forge_cache_authority(owner).await?;
            let context=lease.context();
            let key=format!("releases:{}",serde_json::to_string(&request.read).map_err(|_|Failure::input("forge_release_key","Release request cannot be encoded."))?);
            let snapshot=self.forge_accounts().resource_cache().read_collection::<ForgeReleaseData>(context,&key,true)?
                .ok_or_else(||Failure::forge(ForgeError::NotFound("No cached release observation exists for this account and repository.".into())))?;
            releases::validate_data(context,&request.read,&snapshot.data).map_err(Failure::forge)?;
            self.ensure_forge_cache_authority(owner,&authority,&lease).await?;
            cancelled(cancel)?;
            return Ok(ForgeReleasesResponse {owner:owner.clone(),context:context.clone(),snapshot});
        }
        let authority=self.forge_read_authority(owner).await?;
        let service=self.forge_accounts();
        let client=service.client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let key=format!("releases:{}",serde_json::to_string(&request.read).map_err(|_|Failure::input("forge_release_key","Release request cannot be encoded."))?);
        let cache=service.resource_cache();
        let fetched=releases::read(&client,&context,&request.read,cancel).await;
        self.ensure_forge_read_authority(owner,&authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        let data=fetched.map_err(Failure::forge)?;
        releases::validate_data(&context,&request.read,&data).map_err(Failure::forge)?;
        let snapshot=cache.store_collection(&context,&key,data,crate::reactor::now_ms(),ForgeValidators::default())?;
        releases::validate_data(&context,&request.read,&snapshot.data).map_err(Failure::forge)?;
        self.ensure_forge_read_authority(owner,&authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        Ok(ForgeReleasesResponse {owner:owner.clone(),context,snapshot})
    }
}

impl Runtime {
    pub(crate) async fn forge_release_assets_request(self:&Arc<Self>,owner:&ForgeReadOwner,caller:&crate::rpc::Caller,
        request:noli_ui_api::ForgeReleaseAssetRequest,cancel:&CancellationToken)->Result<noli_ui_api::ForgeReleaseAssetResponse> {
        use noli_ui_api::{ForgeReleaseAssetRequest as Request,ForgeReleaseAssetResponse as Response,Scope};
        if caller.session_id.is_empty() || !caller.scopes.contains(&Scope::Operate) || caller.connection_lifetime().is_none() {
            return Err(Failure::forge(ForgeError::PermissionDenied("Asset selection requires a live authenticated session.".into())));
        }
        cancelled(cancel)?;
        if let Request::Handover {selection_id}=&request {return self.handover_release_file(caller,owner,selection_id,cancel).await;}
        let (authority,lease)=self.forge_cache_authority(owner).await?;
        let context=lease.context().clone();
        let storage=self.release_storage.clone();
        let session=noli_ui_api::ForgeMutationOwner::Rpc {session_id:caller.session_id.clone()};
        if matches!(&request,Request::Handovers) {
            self.ensure_forge_cache_authority(owner,&authority,&lease).await?;
            let assets=self.release_handovers.entries.lock().values().filter(|consent|consent.source_owner==session && consent.read_owner==*owner
                && consent.lease.context()==&context && consent.created.elapsed()<HANDOVER_LIFETIME && consent.authority.permits_dispatch().is_ok())
                .map(|consent|consent.asset.clone()).collect();
            return Ok(Response::Handovers {assets});
        }
        if let Request::RevokeHandover {selection_id}=&request {
            self.ensure_forge_cache_authority(owner,&authority,&lease).await?;
            self.revoke_release_handover(selection_id,owner,&session,&context).await?;
            return Ok(Response::Discarded);
        }
        if let Request::Download {tag,asset_id}=&request {
            let client=self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
            if client.cache_context(&authority.repository).await.map_err(Failure::forge)?!=context {return Err(Failure::forge(ForgeError::Conflict("Asset account context changed.".into())));}
            let _admission=storage.admit_download(cancel).await.map_err(Failure::forge)?;
            let file=storage.stage().await.map_err(Failure::forge)?;
            let (downloaded,provenance)=releases::download(&client,&context,tag,asset_id,file,cancel).await.map_err(Failure::forge)?;
            self.ensure_forge_read_authority(owner,&authority).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            cancelled(cancel)?;
            if caller.connection_lifetime().is_none() {return Err(Failure::forge(ForgeError::Cancelled("Asset session ended.".into())));}
            let (ticket,provenance)=tokio::task::spawn_blocking(move ||storage.install_download(downloaded.file.into_inner(),&context,&session,provenance)).await
                .map_err(|_|Failure::forge(ForgeError::Failed("Asset storage worker stopped.".into())))?.map_err(Failure::forge)?;
            self.ensure_forge_read_authority(owner,&authority).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            cancelled(cancel)?;
            if caller.connection_lifetime().is_none() {return Err(Failure::forge(ForgeError::Cancelled("Asset session ended.".into())));}
            return Ok(Response::Downloaded {ticket,provenance});
        }
        self.ensure_forge_cache_authority(owner,&authority,&lease).await?;
        cancelled(cancel)?;
        if caller.connection_lifetime().is_none() {return Err(Failure::forge(ForgeError::Cancelled("Asset session ended.".into())));}
        let result=match request {
            Request::Begin {name,size,content_type}=>storage.begin(&context,&session,name,size,content_type).await.map(|selection_id|Response::Staging {selection_id,received:0}),
            Request::Append {selection_id,offset,bytes}=>storage.append(&selection_id,&context,&session,offset,bytes).await.map(|received|Response::Staging {selection_id,received}),
            Request::Seal {selection_id}=>storage.seal(&selection_id,&context,&session).await.map(|asset|Response::Selected {asset}),
            Request::Discard {selection_id,confirmed}=>tokio::task::spawn_blocking(move ||storage.discard(&selection_id,&context,&session,confirmed)).await
                .map_err(|_|ForgeError::Failed("Asset storage worker stopped.".into())).flatten().map(|()|Response::Discarded),
            Request::Download {..}|Request::Handover {..}|Request::RevokeHandover {..}|Request::Handovers=>Err(ForgeError::Input("Use the guarded download or file handover route.".into())),
        }.map_err(Failure::forge)?;
        self.ensure_forge_cache_authority(owner,&authority,&lease).await?;
        cancelled(cancel)?;
        Ok(result)
    }
}

impl Runtime {
    pub(super) async fn prepare_issue_attachment_request(&self,client:&super::forge_mutations::ScopedClient<'_>,identity:&noli_ui_api::ForgeMutationIdentity,cancel:&CancellationToken)->Result<noli_forge::transport::ApiRequest> {
        use noli_ui_api::{ForgeMutationPayload,ForgeIssueMutation};
        let ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::UploadAttachment {asset}} = &identity.payload else {return Err(selection_denied());};
        let consent = self.native_release_upload_consent(identity).await?;
        if consent.is_none() {return Err(selection_denied());}
        let storage = self.release_storage.clone(); let selected = asset.clone(); let context = identity.context.clone(); let owner = identity.owner.clone();
        let bytes = tokio::task::spawn_blocking(move ||storage.bytes(&selected,&context,&owner)).await.map_err(|_|Failure::forge(ForgeError::Failed("Attachment storage worker stopped.".into())))?.map_err(Failure::forge)?;
        let request = noli_forge::issue_attachments::prepare(client,identity,Some(bytes),cancel).await.map_err(Failure::forge)?;
        if let Some(consent) = consent {self.ensure_native_release_file_consent(&consent).await?;}
        Ok(request)
    }
    pub(super) async fn prepare_release_request(&self,client:&super::forge_mutations::ScopedClient<'_>,identity:&noli_ui_api::ForgeMutationIdentity,cancel:&CancellationToken)->Result<noli_forge::transport::ApiRequest> {
        use noli_ui_api::{ForgeMutationPayload,ForgeReleaseWrite};
        let ForgeMutationPayload::Release {operation}=&identity.payload else {return Err(Failure::input("forge_release_operation","Select a typed release operation."));};
        let asset=match operation {ForgeReleaseWrite::UploadAsset {asset,..}|ForgeReleaseWrite::GitlabPackageUpload {asset,..}=>Some(asset),_=>None};
        let consent=self.native_release_upload_consent(identity).await?;
        let bytes=if let Some(selected)=asset {
            let storage=self.release_storage.clone();let selected=selected.clone();let context=identity.context.clone();let owner=identity.owner.clone();
            Some(tokio::task::spawn_blocking(move ||storage.bytes(&selected,&context,&owner)).await.map_err(|_|Failure::forge(ForgeError::Failed("Asset storage worker stopped.".into())))?.map_err(Failure::forge)?)
        } else {None};
        let prepared=releases::prepare(client,&identity.context,operation,bytes,cancel).await.map_err(Failure::forge)?;
        if let Some(consent)=consent {self.ensure_native_release_file_consent(&consent).await?;}
        Ok(prepared.into_request())
    }
    /// Capture only the workspace already authorized by the scoped thread client.
    /// A caller may request capture, but cannot supply a different path or signer.
    pub(super) async fn capture_local_release_precondition(&self,client:&super::forge_mutations::ScopedClient<'_>,
        subject:&noli_ui_api::ForgeApprovalSubject,requested:noli_ui_api::ForgeMutationPrecondition,cancel:&CancellationToken)->Result<noli_ui_api::ForgeMutationPrecondition> {
        use noli_ui_api::ForgeMutationPrecondition;
        let thread=subject.thread_id().ok_or_else(||Failure::input("forge_release_workspace","Local tags require an actual thread."))?;
        if !matches!(&requested,ForgeMutationPrecondition::Create|ForgeMutationPrecondition::ReleaseLocal {..}) {
            return Err(Failure::input("forge_release_workspace","Select the local tag workspace and signer capture."));
        }
        client.ensure_current(cancel).await?;
        let workspace_path=self.summary(thread)?.workspace.path;
        let signing_configuration_digest=noli_forge::release_tags::signing_configuration_digest(&self.runner(),&workspace_path,cancel).await.map_err(Failure::forge)?;
        client.ensure_current(cancel).await?;
        if self.summary(thread)?.workspace.path!=workspace_path {
            return Err(Failure::forge(ForgeError::Conflict("The local tag workspace changed during capture.".into())));
        }
        let captured=ForgeMutationPrecondition::ReleaseLocal {workspace_path,signing_configuration_digest};
        if requested!=ForgeMutationPrecondition::Create && requested!=captured {
            return Err(Failure::forge(ForgeError::Conflict("The local tag workspace or signing configuration changed.".into())));
        }
        Ok(captured)
    }
    pub(super) async fn prepare_local_release(&self,client:&super::forge_mutations::ScopedClient<'_>,identity:&noli_ui_api::ForgeMutationIdentity,cancel:&CancellationToken)->Result<noli_forge::release_tags::PreparedLocalTag> {
        use noli_ui_api::{ForgeMutationPayload,ForgeMutationPrecondition,ForgeReleaseWrite};
        use noli_forge::transport::ForgeRequester;
        let ForgeMutationPayload::Release {operation}=&identity.payload else {return Err(Failure::input("forge_release_operation","Select a local tag operation."));};
        let ForgeMutationPrecondition::ReleaseLocal {workspace_path,signing_configuration_digest}=&identity.precondition else {return Err(Failure::input("forge_release_workspace","Capture the local workspace and signer before approval."));};
        let thread=identity.subject.thread_id().ok_or_else(||Failure::input("forge_release_workspace","Local tags require an actual thread."))?;
        if self.summary(thread)?.workspace.path!=*workspace_path || noli_forge::release_tags::signing_configuration_digest(&self.runner(),workspace_path,cancel).await.map_err(Failure::forge)?!=*signing_configuration_digest {
            return Err(Failure::forge(ForgeError::Conflict("The local tag workspace or signing configuration changed.".into())));
        }
        if let ForgeReleaseWrite::PushTag {remote,remote_url,..}=operation {
            let observed=noli_forge::identity_from_url(remote,remote_url,std::slice::from_ref(client.origin())).ok_or_else(||Failure::input("forge_release_remote","Push remote does not identify this forge."))?;
            if observed.origin.as_ref()!=Some(&identity.context.repository.origin) {return Err(Failure::forge(ForgeError::Conflict("Tag push remote belongs to another forge origin.".into())));}
            let resolved=noli_forge::origins::resolve_repository(client,noli_forge::origins::RepositorySelector::Path(observed.path),cancel).await.map_err(Failure::forge)?;
            if resolved.repository.repository!=identity.context.repository {return Err(Failure::forge(ForgeError::Conflict("Tag push remote belongs to another repository.".into())));}
        }
        let prepared=noli_forge::release_tags::prepare(&self.runner(),workspace_path,operation,cancel).await.map_err(Failure::forge)?;
        client.ensure_current(cancel).await?;
        Ok(prepared)
    }
}

const HANDOVER_LIFETIME:std::time::Duration=std::time::Duration::from_secs(30*60);
pub(super) struct NativeReleaseFileConsent {
    authority:Arc<super::forge_approvals::ForgeApprovalAuthority>,
    source_owner:noli_ui_api::ForgeMutationOwner,
    read_owner:ForgeReadOwner,
    read_authority:super::forge_reads::ForgeReadAuthority,
    lease:crate::forge_accounts::ForgeCacheLease,
    asset:noli_ui_api::ForgeSelectedReleaseAsset,
    created:std::time::Instant,
    attachment_operation:parking_lot::Mutex<Option<String>>,
}
#[derive(Default)]
pub(super) struct ReleaseHandovers {
    entries:parking_lot::Mutex<std::collections::HashMap<String,Arc<NativeReleaseFileConsent>>>,
}
pub(crate) struct ReleaseFileConsentGuard<'a> {
    _entries:Option<parking_lot::MutexGuard<'a,std::collections::HashMap<String,Arc<NativeReleaseFileConsent>>>>,
}
pub(crate) struct NativeReleaseFilesReadGuard {
    authority:super::forge_approvals::ForgeApprovalAuthority,
    read_owner:ForgeReadOwner,
    read_authority:super::forge_reads::ForgeReadAuthority,
    lease:crate::forge_accounts::ForgeCacheLease,
    consents:Vec<Arc<NativeReleaseFileConsent>>,
}
impl NativeReleaseFilesReadGuard {
    pub(crate) fn context(&self)->&noli_ui_api::ForgeCacheContext {self.lease.context()}
    pub(crate) fn owner(&self)->&noli_ui_api::ForgeMutationOwner {&self.authority.owner().principal}
}
fn selection_denied()->Failure {
    Failure::forge(ForgeError::PermissionDenied("The selected file is expired, revoked or belongs to another thread, account or native session.".into()))
}
fn bind_attachment_operation(bound:&mut Option<String>,operation_id:&str)->Result<()> {
    match bound {
        Some(existing) if existing != operation_id => Err(selection_denied()),
        Some(_) => Ok(()),
        None => {*bound=Some(operation_id.into());Ok(())},
    }
}
fn upload_selection(identity:&noli_ui_api::ForgeMutationIdentity)->Option<&noli_ui_api::ForgeSelectedReleaseAsset> {
    use noli_ui_api::{ForgeMutationPayload as Payload,ForgeReleaseWrite as Write,ForgeMutationOwner};
    if !matches!(&identity.owner,ForgeMutationOwner::Native {..}) {return None;}
    match &identity.payload {
        Payload::Release {operation:Write::UploadAsset {asset,..}|Write::GitlabPackageUpload {asset,..}}=>Some(asset),
        Payload::Distribution {operation:noli_ui_api::ForgeDistributionWrite::CreateSecureFile {file}|noli_ui_api::ForgeDistributionWrite::UploadPackage {file,..}}=>Some(file),
        Payload::Issue {mutation:noli_ui_api::ForgeIssueMutation::UploadAttachment {asset}} => Some(asset),
        _=>None,
    }
}
fn selected_content_id(identity:&noli_ui_api::ForgeMutationIdentity)->Option<&str> {
    if let noli_ui_api::ForgeMutationPayload::Variables {operation}=&identity.payload {
        return operation.selection_id();
    }
    upload_selection(identity).map(|asset|asset.selection_id.as_str())
}
impl Runtime {
    pub(crate) async fn native_release_selection_bytes(&self,guard:&NativeReleaseFilesReadGuard,selected:&noli_ui_api::ForgeSelectedReleaseAsset)->Result<bytes::Bytes> {
        self.ensure_native_release_files_read(guard).await?;
        if !guard.consents.iter().any(|consent|consent.asset==*selected) {return Err(selection_denied());}
        let storage=self.release_storage.clone();let selected=selected.clone();
        let context=guard.context().clone();let owner=guard.owner().clone();
        let bytes=tokio::task::spawn_blocking(move ||storage.bytes(&selected,&context,&owner)).await
            .map_err(|_|Failure::forge(ForgeError::Failed("Asset storage worker stopped.".into())))?.map_err(Failure::forge)?;
        self.ensure_native_release_files_read(guard).await?;
        Ok(bytes)
    }
    pub(crate) async fn native_release_selection_digest(&self,guard:&NativeReleaseFilesReadGuard,selected:&noli_ui_api::ForgeSelectedReleaseAsset)->Result<String> {
        self.ensure_native_release_files_read(guard).await?;
        if !guard.consents.iter().any(|consent|consent.asset==*selected) {return Err(selection_denied());}
        let storage=self.release_storage.clone();let selected=selected.clone();
        let context=guard.context().clone();let owner=guard.owner().clone();
        let digest=tokio::task::spawn_blocking(move ||storage.selected_digest(&selected,&context,&owner)).await
            .map_err(|_|Failure::forge(ForgeError::Failed("Asset digest worker stopped.".into())))?.map_err(Failure::forge)?;
        self.ensure_native_release_files_read(guard).await?;
        Ok(digest)
    }
    async fn handover_release_file(self:&Arc<Self>,caller:&crate::rpc::Caller,owner:&ForgeReadOwner,id:&str,cancel:&CancellationToken)->Result<noli_ui_api::ForgeReleaseAssetResponse> {
        let ForgeReadOwner::Thread {thread_id}=owner else {return Err(Failure::input("forge_release_thread","Choose the actual open thread workspace before handing over a file."));};
        cancelled(cancel)?;
        let (read_authority,lease)=self.forge_cache_authority(owner).await?;
        let context=lease.context().clone();
        let source_owner=noli_ui_api::ForgeMutationOwner::Rpc {session_id:caller.session_id.clone()};
        let authority=Arc::new(self.capture_native_forge_file_authority(thread_id,caller,cancel).await?);
        self.ensure_forge_cache_authority(owner,&read_authority,&lease).await?;
        let consent=self.with_native_forge_file_owner(&authority,&context,|native_owner| {
            cancelled(cancel)?;
            let mut entries=self.release_handovers.entries.lock();
            entries.retain(|_,consent|consent.created.elapsed()<HANDOVER_LIFETIME && consent.authority.permits_dispatch().is_ok()
                && self.release_storage.ensure_selection(&consent.asset,consent.lease.context(),&consent.authority.owner().principal).is_ok());
            if entries.len()>=16 {return Err(Failure::input("forge_release_files_full","Revoke a handed-over file before selecting another."));}
            let asset=self.release_storage.handover(id,&context,&source_owner,native_owner).map_err(Failure::forge)?;
            let consent=Arc::new(NativeReleaseFileConsent {authority:authority.clone(),source_owner,read_owner:owner.clone(),read_authority,lease,asset,created:std::time::Instant::now(),attachment_operation:parking_lot::Mutex::new(None)});
            entries.insert(consent.asset.selection_id.clone(),consent.clone());
            Ok(consent)
        }).await?;
        let current=async {
            cancelled(cancel)?;
            self.ensure_native_release_file_consent(&consent).await
        }.await;
        if let Err(error)=current {
            self.release_handovers.entries.lock().remove(&consent.asset.selection_id);
            let storage=self.release_storage.clone();let cleanup=consent.clone();
            let _=tokio::task::spawn_blocking(move ||storage.discard(&cleanup.asset.selection_id,cleanup.lease.context(),&cleanup.authority.owner().principal,true)).await;
            return Err(error);
        }
        Ok(noli_ui_api::ForgeReleaseAssetResponse::HandedOver {asset:consent.asset.clone(),thread_id:thread_id.clone()})
    }
    async fn revoke_release_handover(&self,id:&str,owner:&ForgeReadOwner,source:&noli_ui_api::ForgeMutationOwner,context:&noli_ui_api::ForgeCacheContext)->Result<()> {
        let consent={
            let mut entries=self.release_handovers.entries.lock();
            let consent=entries.get(id).ok_or_else(selection_denied)?;
            if consent.source_owner!=*source || consent.read_owner!=*owner || consent.lease.context()!=context {return Err(selection_denied());}
            entries.remove(id).ok_or_else(selection_denied)?
        };
        let storage=self.release_storage.clone();
        tokio::task::spawn_blocking(move ||storage.discard(&consent.asset.selection_id,consent.lease.context(),&consent.authority.owner().principal,true)).await
            .map_err(|_|Failure::forge(ForgeError::Failed("Asset storage worker stopped.".into())))?.map_err(Failure::forge)
    }
    pub(super) async fn ensure_native_release_file_consent(&self,consent:&Arc<NativeReleaseFileConsent>)->Result<()> {
        if consent.created.elapsed()>=HANDOVER_LIFETIME {return Err(selection_denied());}
        self.ensure_forge_cache_authority(&consent.read_owner,&consent.read_authority,&consent.lease).await?;
        self.with_native_forge_file_owner(&consent.authority,consent.lease.context(),|owner| {
            let entries=self.release_handovers.entries.lock();
            if entries.get(&consent.asset.selection_id).is_none_or(|current|!Arc::ptr_eq(current,consent)) {return Err(selection_denied());}
            self.release_storage.ensure_selection(&consent.asset,consent.lease.context(),owner).map_err(Failure::forge)
        }).await
    }
    pub(super) async fn native_release_upload_consent(&self,identity:&noli_ui_api::ForgeMutationIdentity)->Result<Option<Arc<NativeReleaseFileConsent>>> {
        let Some(selection_id)=selected_content_id(identity) else {return Ok(None);};
        let consent=self.release_handovers.entries.lock().get(selection_id).cloned().ok_or_else(selection_denied)?;
        if consent.authority.owner().principal!=identity.owner || consent.authority.owner().subject!=identity.subject || consent.lease.context()!=&identity.context
            || upload_selection(identity).is_some_and(|asset|consent.asset!=*asset) {return Err(selection_denied());}
        self.ensure_native_release_file_consent(&consent).await?;
        Ok(Some(consent))
    }
    /// Acquire only inside the common supervisor/Core final-send fence. No Core calls or file IO.
    pub(crate) fn release_file_consent_guard(&self,identity:&noli_ui_api::ForgeMutationIdentity)->Result<ReleaseFileConsentGuard<'_>> {
        let Some(selection_id)=selected_content_id(identity) else {return Ok(ReleaseFileConsentGuard {_entries:None});};
        let entries=self.release_handovers.entries.lock();
        let consent=entries.get(selection_id).ok_or_else(selection_denied)?;
        consent.authority.permits_dispatch()?;
        if consent.created.elapsed()>=HANDOVER_LIFETIME || consent.authority.owner().principal!=identity.owner || consent.authority.owner().subject!=identity.subject || consent.lease.context()!=&identity.context
            || upload_selection(identity).is_some_and(|asset|consent.asset!=*asset) {return Err(selection_denied());}
        self.release_storage.ensure_selection(&consent.asset,&identity.context,&identity.owner).map_err(Failure::forge)?;
        if matches!(&identity.payload,noli_ui_api::ForgeMutationPayload::Issue {mutation:noli_ui_api::ForgeIssueMutation::UploadAttachment {..}}) {
            bind_attachment_operation(&mut consent.attachment_operation.lock(),&identity.operation_id)?;
        }
        Ok(ReleaseFileConsentGuard {_entries:Some(entries)})
    }
    /// Resolve only an already handed-over immutable selection. The value never enters an intent.
    pub(super) async fn selected_variable_bytes(&self,identity:&noli_ui_api::ForgeMutationIdentity)->Result<Option<axum::body::Bytes>> {
        let Some(consent)=self.native_release_upload_consent(identity).await? else {return Ok(None);};
        if consent.asset.size>48*1024 {return Err(Failure::input("forge_variable_size","Variable values are limited to 48 KiB."));}
        let storage=self.release_storage.clone();
        let asset=consent.asset.clone();let context=identity.context.clone();let owner=identity.owner.clone();
        let bytes=tokio::task::spawn_blocking(move ||storage.bytes(&asset,&context,&owner)).await
            .map_err(|_|Failure::input("forge_variable_storage","Selected value storage worker stopped."))?.map_err(Failure::forge)?;
        self.ensure_native_release_file_consent(&consent).await?;
        Ok(Some(bytes))
    }
    pub(super) async fn ensure_variable_selection(&self,identity:&noli_ui_api::ForgeMutationIdentity)->Result<()> {
        self.native_release_upload_consent(identity).await.map(|_|())
    }
    pub(crate) async fn native_release_files_read(self:&Arc<Self>,thread:&str,supervisor:Arc<super::Supervisor>,session:&noli_protocol::NativeSessionId,cancel:&CancellationToken)->Result<(noli_ui_api::ForgeReleaseSelectedFiles,NativeReleaseFilesReadGuard)> {
        cancelled(cancel)?;
        let authority=self.native_forge_approval_authority(thread,supervisor,session,cancel).await?;
        let read_owner=ForgeReadOwner::Thread {thread_id:thread.into()};
        let (read_authority,lease)=self.forge_cache_authority(&read_owner).await?;
        let consents=self.release_handovers.entries.lock().values().filter(|consent|consent.created.elapsed()<HANDOVER_LIFETIME
            && consent.authority.owner().principal==authority.owner().principal && consent.read_owner==read_owner && consent.read_authority==read_authority
            && consent.lease.context()==lease.context() && consent.authority.permits_dispatch().is_ok()
            && self.release_storage.ensure_selection(&consent.asset,lease.context(),&authority.owner().principal).is_ok()).cloned().collect::<Vec<_>>();
        let guard=NativeReleaseFilesReadGuard {authority,read_owner,read_authority,lease,consents};
        self.ensure_native_release_files_read(&guard).await?;
        let mut assets=guard.consents.iter().map(|consent|consent.asset.clone()).collect::<Vec<_>>();
        assets.sort_unstable_by(|left,right|left.selection_id.cmp(&right.selection_id));
        cancelled(cancel)?;
        Ok((noli_ui_api::ForgeReleaseSelectedFiles {context:guard.context().clone(),assets},guard))
    }
    pub(crate) async fn ensure_native_release_files_read(&self,guard:&NativeReleaseFilesReadGuard)->Result<()> {
        self.check_forge_approval_authority(&guard.authority).await?;
        self.ensure_forge_cache_authority(&guard.read_owner,&guard.read_authority,&guard.lease).await?;
        for consent in &guard.consents {self.ensure_native_release_file_consent(consent).await?;}
        Ok(())
    }
}

pub(crate) struct NativeReleaseDownloadReadGuard {
    authority:super::forge_approvals::ForgeApprovalAuthority,
    read_owner:ForgeReadOwner,
    read_authority:super::forge_reads::ForgeReadAuthority,
    lease:crate::forge_accounts::ForgeCacheLease,
    ticket:String,
}
impl Runtime {
    async fn native_release_download_guard(self:&Arc<Self>,thread:&str,supervisor:Arc<super::Supervisor>,session:&noli_protocol::NativeSessionId,
        requester:Option<&noli_protocol::NativeRequester>,ticket:String,cancel:&CancellationToken)->Result<NativeReleaseDownloadReadGuard> {
        let requester=match requester {
            None=>None,
            Some(noli_protocol::NativeRequester::Child {agent_id})=>Some(agent_id.clone()),
            Some(noli_protocol::NativeRequester::Advisor)=>return Err(super::forge_status::read_only_requester()),
        };
        let authority=self.native_forge_approval_authority_as(thread,supervisor,session,requester,cancel).await?;
        let read_owner=ForgeReadOwner::Thread {thread_id:thread.into()};
        let (read_authority,lease)=self.forge_cache_authority(&read_owner).await?;
        Ok(NativeReleaseDownloadReadGuard {authority,read_owner,read_authority,lease,ticket})
    }
    pub(crate) async fn ensure_native_release_download(&self,guard:&NativeReleaseDownloadReadGuard)->Result<()> {
        self.check_forge_approval_authority(&guard.authority).await?;
        self.ensure_forge_cache_authority(&guard.read_owner,&guard.read_authority,&guard.lease).await?;
        self.release_storage.ensure_download(&guard.ticket,guard.lease.context(),&guard.authority.owner().principal).map_err(Failure::forge)
    }
    pub(crate) async fn native_release_download(self:&Arc<Self>,thread:&str,supervisor:Arc<super::Supervisor>,session:&noli_protocol::NativeSessionId,
        requester:Option<&noli_protocol::NativeRequester>,tag:&str,asset_id:&str,cancel:&CancellationToken)->Result<(noli_ui_api::ForgeReleaseAssetResponse,NativeReleaseDownloadReadGuard)> {
        cancelled(cancel)?;
        let mut guard=self.native_release_download_guard(thread,supervisor,session,requester,String::new(),cancel).await?;
        let context=guard.lease.context().clone();
        let owner=guard.authority.owner().principal.clone();
        let client=self.forge_accounts().client_for_repository(&guard.read_authority.repository).await.map_err(Failure::forge)?;
        if client.cache_context(&guard.read_authority.repository).await.map_err(Failure::forge)?!=context {return Err(selection_denied());}
        let storage=self.release_storage.clone();
        let _admission=storage.admit_download(cancel).await.map_err(Failure::forge)?;
        let file=storage.stage().await.map_err(Failure::forge)?;
        let (downloaded,provenance)=releases::download(&client,&context,tag,asset_id,file,cancel).await.map_err(Failure::forge)?;
        self.check_forge_approval_authority(&guard.authority).await?;
        self.ensure_forge_cache_authority(&guard.read_owner,&guard.read_authority,&guard.lease).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        let install_context=context.clone();let install_owner=owner.clone();
        let (ticket,provenance)=tokio::task::spawn_blocking(move ||storage.install_download(downloaded.file.into_inner(),&install_context,&install_owner,provenance)).await
            .map_err(|_|Failure::forge(ForgeError::Failed("Asset storage worker stopped.".into())))?.map_err(Failure::forge)?;
        guard.ticket=ticket.clone();
        let current=async {
            self.ensure_native_release_download(&guard).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            cancelled(cancel)
        }.await;
        if let Err(error)=current {
            let storage=self.release_storage.clone();let cleanup=ticket.clone();
            let _=tokio::task::spawn_blocking(move ||storage.discard(&cleanup,&context,&owner,true)).await;
            return Err(error);
        }
        Ok((noli_ui_api::ForgeReleaseAssetResponse::Downloaded {ticket,provenance},guard))
    }
    pub(crate) async fn native_release_file_read(self:&Arc<Self>,thread:&str,supervisor:Arc<super::Supervisor>,session:&noli_protocol::NativeSessionId,
        requester:Option<&noli_protocol::NativeRequester>,ticket:&str,offset:u64,length:u32,cancel:&CancellationToken)->Result<(noli_ui_api::ForgeReleaseFileChunk,NativeReleaseDownloadReadGuard)> {
        if ticket.len()!=64 || !ticket.bytes().all(|byte|byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()) {return Err(selection_denied());}
        let guard=self.native_release_download_guard(thread,supervisor,session,requester,ticket.into(),cancel).await?;
        self.ensure_native_release_download(&guard).await?;
        let storage=self.release_storage.clone();let ticket=ticket.to_owned();
        let context=guard.lease.context().clone();let owner=guard.authority.owner().principal.clone();
        let chunk=tokio::task::spawn_blocking(move ||storage.read_download(&ticket,&context,&owner,offset,length)).await
            .map_err(|_|Failure::forge(ForgeError::Failed("Asset storage worker stopped.".into())))?.map_err(Failure::forge)?;
        self.ensure_native_release_download(&guard).await?;
        cancelled(cancel)?;
        Ok((chunk,guard))
    }
}
#[cfg(test)]
mod attachment_selection_tests {
    use super::bind_attachment_operation;
    #[test]
    fn one_handover_cannot_send_duplicate_attachment_operations() {
        let mut bound=None;
        assert!(bind_attachment_operation(&mut bound,"first").is_ok());
        assert!(bind_attachment_operation(&mut bound,"first").is_ok());
        assert!(bind_attachment_operation(&mut bound,"second").is_err());
        assert_eq!(bound.as_deref(),Some("first"));
    }
}
