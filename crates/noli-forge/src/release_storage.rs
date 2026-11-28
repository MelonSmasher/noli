//! Private release selection/download storage. No provider filename becomes a disk path.
//! Disk work (create, write, fsync, hash, read) never runs under the metadata mutex
//! (PERFORMANCE.md sections 3 and 4). An entry's `busy` flag admits one write or seal at
//! a time, and `received` advances only after a chunk lands, so append order and
//! seal-once hold without holding the mutex across I/O.
use std::{collections::HashMap, fs::File, io::Write, path::Path, sync::Arc, time::{Duration, Instant}};
use noli_platform::io::PositionalExt;
use noli_ui_api::{ForgeCacheContext, ForgeMutationOwner, ForgeSelectedReleaseAsset, ForgeReleaseAssetProvenance};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use crate::ForgeError;
type Result<T, E = ForgeError> = std::result::Result<T, E>;
const MAX_BYTES:u64=32*1024*1024;
const TOTAL_BYTES:u64=128*1024*1024;
const RETENTION:Duration=Duration::from_secs(30*60);
struct Entry { file:Arc<NamedTempFile>, context:ForgeCacheContext, owner:ForgeMutationOwner, selected:ForgeSelectedReleaseAsset, received:u64, sealed:bool, busy:bool, readonly:bool, stored:Instant, provenance:Option<ForgeReleaseAssetProvenance> }
pub struct ReleaseStorage {
    root:TempDir, _lease:File, files:Mutex<HashMap<String,Entry>>, downloads:Arc<tokio::sync::Semaphore>,
    /// One-shot test hook: announces disk work, then waits for release.
    #[cfg(test)] gate:Mutex<Option<(std::sync::mpsc::Sender<()>,std::sync::mpsc::Receiver<()>)>>,
}
fn storage(_:std::io::Error)->ForgeError {ForgeError::Failed("Private release asset storage failed.".into())}
fn denied()->ForgeError {ForgeError::PermissionDenied("Asset selection expired or belongs to a different account, repository or session.".into())}
fn out_of_order()->ForgeError {ForgeError::Conflict("Asset chunk is out of order or exceeds the captured file size.".into())}
async fn blocking<T:Send+'static>(work:impl FnOnce()->Result<T>+Send+'static)->Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_|ForgeError::Failed("Asset storage worker stopped.".into()))?
}
/// Removes expired entries under the lock; the caller drops (unlinks) them after releasing it.
fn expire(files:&mut HashMap<String,Entry>)->Vec<Entry> {files.extract_if(|_,entry|entry.stored.elapsed()>=RETENTION).map(|(_,entry)|entry).collect()}
fn admits(files:&HashMap<String,Entry>,size:u64)->bool {files.len()<16 && files.values().map(|entry|entry.selected.size).sum::<u64>().saturating_add(size)<=TOTAL_BYTES}
impl ReleaseStorage {
    pub fn new(data_dir:&Path)->Result<Self> {
        let metadata=std::fs::symlink_metadata(data_dir).map_err(storage)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {return Err(ForgeError::Input("Release storage requires a private directory, not a symlink.".into()));}
        for entry in std::fs::read_dir(data_dir).map_err(storage)? {
            let entry=entry.map_err(storage)?;
            if !entry.file_name().to_string_lossy().starts_with("release-private-") || !entry.file_type().map_err(storage)?.is_dir() {continue;}
            let path=entry.path().join("lease");
            let Ok(metadata)=std::fs::symlink_metadata(&path) else {continue;};
            if !metadata.is_file() || metadata.file_type().is_symlink() {continue;}
            let lease=noli_platform::fs::open_options().read(true).write(true).open(path).map_err(storage)?;
            match lease.try_lock() {
                Ok(())=>std::fs::remove_dir_all(entry.path()).map_err(storage)?,
                Err(std::fs::TryLockError::WouldBlock)=>{},
                Err(std::fs::TryLockError::Error(error))=>return Err(storage(error)),
            }
        }
        let root=tempfile::Builder::new().prefix("release-private-").tempdir_in(data_dir).map_err(storage)?;
        let lease_path=root.path().join("lease");
        let lease=noli_platform::fs::open_options().create_new(true).read(true).write(true).open(&lease_path).map_err(storage)?;
        lease.try_lock().map_err(|_|denied())?;
        if !lease_path.exists() {return Err(denied());}
        Ok(Self {root,_lease:lease,files:Mutex::new(HashMap::new()),downloads:Arc::new(tokio::sync::Semaphore::new(2)),#[cfg(test)] gate:Mutex::new(None)})
    }
    pub async fn admit_download(&self,cancel:&tokio_util::sync::CancellationToken)->Result<tokio::sync::OwnedSemaphorePermit> {
        tokio::select! {biased;
            _=cancel.cancelled()=>Err(ForgeError::Cancelled("Release download cancelled.".into())),
            permit=self.downloads.clone().acquire_owned()=>permit.map_err(|_|denied()),
        }
    }
    /// Creates a private staging file on the blocking pool.
    pub async fn stage(self:&Arc<Self>)->Result<NamedTempFile> {let this=self.clone();blocking(move ||this.create()).await}
    fn create(&self)->Result<NamedTempFile> {self.gate();tempfile::Builder::new().prefix("asset-").tempfile_in(self.root.path()).map_err(storage)}
    fn gate(&self) {
        #[cfg(test)] {
            let gate=self.gate.lock().take();
            if let Some((entered,release))=gate {let _=entered.send(());let _=release.recv();}
        }
    }
    fn ticket(&self,file:&NamedTempFile,context:&ForgeCacheContext,owner:&ForgeMutationOwner)->Result<String> {
        let encoded=serde_json::to_vec(&(context,owner,file.path().file_name().and_then(|name|name.to_str()))).map_err(|_|denied())?;
        Ok(format!("{:x}",Sha256::digest(encoded)))
    }
    pub async fn begin(self:&Arc<Self>,context:&ForgeCacheContext,owner:&ForgeMutationOwner,name:String,size:u64,content_type:String)->Result<String> {
        crate::releases::validate_filename(&name)?;
        if size>MAX_BYTES || !crate::releases::valid_asset_content_type(&content_type) {return Err(ForgeError::Input("Asset exceeds 32 MiB or has an unsupported content type.".into()));}
        let (this,context,owner)=(self.clone(),context.clone(),owner.clone());
        blocking(move ||{
            let file=this.create()?;
            let ticket=this.ticket(&file,&context,&owner)?;
            let mut files=this.files.lock();
            let expired=expire(&mut files);
            let admitted=admits(&files,size);
            if admitted {files.insert(ticket.clone(),Entry {file:Arc::new(file),context,owner,selected:ForgeSelectedReleaseAsset {selection_id:ticket.clone(),name,size,sha256:String::new(),content_type},received:0,sealed:false,busy:false,readonly:false,stored:Instant::now(),provenance:None});}
            drop(files);
            drop(expired);
            if admitted {Ok(ticket)} else {Err(ForgeError::Input("Release storage is full. Discard a selection before adding another file.".into()))}
        }).await
    }
    fn entry<'a>(files:&'a mut HashMap<String,Entry>,id:&str,context:&ForgeCacheContext,owner:&ForgeMutationOwner)->Result<&'a mut Entry> {
        let entry=files.get_mut(id).ok_or_else(denied)?;
        if entry.context!=*context || entry.owner!=*owner || entry.stored.elapsed()>=RETENTION {return Err(denied());}
        Ok(entry)
    }
    /// Re-finds the entry a `busy` operation reserved and clears the reservation. Denied when it
    /// was discarded or expired meanwhile; its file then unlinks with the caller's handle.
    fn release<'a>(files:&'a mut HashMap<String,Entry>,id:&str,file:&Arc<NamedTempFile>)->Result<&'a mut Entry> {
        let entry=files.get_mut(id).filter(|entry|Arc::ptr_eq(&entry.file,file)).ok_or_else(denied)?;
        entry.busy=false;
        Ok(entry)
    }
    pub async fn append(self:&Arc<Self>,id:&str,context:&ForgeCacheContext,owner:&ForgeMutationOwner,offset:u64,bytes:Vec<u8>)->Result<u64> {
        let (this,id,context,owner)=(self.clone(),id.to_owned(),context.clone(),owner.clone());
        // The whole append runs on the blocking pool, so a dropped caller cannot strand `busy`.
        blocking(move ||{
            let file={
                let mut files=this.files.lock();
                let entry=Self::entry(&mut files,&id,&context,&owner)?;
                if entry.sealed || entry.busy || bytes.is_empty() || bytes.len()>256*1024 || offset!=entry.received || offset.checked_add(bytes.len() as u64).is_none_or(|end|end>entry.selected.size) {return Err(out_of_order());}
                entry.busy=true;
                entry.file.clone()
            };
            this.gate();
            // Positional, so a failed chunk retried at the same offset overwrites its partial bytes.
            let written=file.as_file().write_all_at(&bytes,offset).map_err(storage);
            let mut files=this.files.lock();
            let entry=Self::release(&mut files,&id,&file)?;
            written?;
            entry.received+=bytes.len() as u64;
            Ok(entry.received)
        }).await
    }
    pub async fn seal(self:&Arc<Self>,id:&str,context:&ForgeCacheContext,owner:&ForgeMutationOwner)->Result<ForgeSelectedReleaseAsset> {
        let (this,id,context,owner)=(self.clone(),id.to_owned(),context.clone(),owner.clone());
        blocking(move ||{
            let (file,size)={
                let mut files=this.files.lock();
                let entry=Self::entry(&mut files,&id,&context,&owner)?;
                if entry.received!=entry.selected.size {return Err(ForgeError::Conflict("Asset selection is incomplete.".into()));}
                if entry.busy {return Err(ForgeError::Conflict("Asset selection is still being written or sealed.".into()));}
                entry.busy=true;
                (entry.file.clone(),entry.selected.size)
            };
            this.gate();
            let digest=file.as_file().sync_all().map_err(storage).and_then(|()|file_digest(file.as_file(),size));
            let mut files=this.files.lock();
            let entry=Self::release(&mut files,&id,&file)?;
            let digest=digest?;
            if entry.sealed && digest!=entry.selected.sha256 {return Err(ForgeError::Conflict("Selected asset changed after it was sealed.".into()));}
            entry.selected.sha256=digest;
            entry.sealed=true;
            Ok(entry.selected.clone())
        }).await
    }
    /// Materialize once into an immutable request body after checking the exact approved metadata.
    /// Blocking: call from the blocking pool.
    pub fn bytes(&self,selected:&ForgeSelectedReleaseAsset,context:&ForgeCacheContext,owner:&ForgeMutationOwner)->Result<bytes::Bytes> {
        let file={
            let mut files=self.files.lock();
            let entry=Self::entry(&mut files,&selected.selection_id,context,owner)?;
            if !entry.sealed || entry.busy || entry.selected!=*selected || entry.readonly {return Err(denied());}
            entry.file.clone()
        };
        let changed=||ForgeError::Conflict("Asset bytes changed after approval.".into());
        if selected.size>MAX_BYTES || file.as_file().metadata().map_err(storage)?.len()!=selected.size {return Err(changed());}
        let mut bytes=vec![0;selected.size as usize];
        file.as_file().read_exact_at(&mut bytes,0).map_err(|error|if error.kind()==std::io::ErrorKind::UnexpectedEof {changed()} else {storage(error)})?;
        if format!("{:x}",Sha256::digest(&bytes))!=selected.sha256 {return Err(changed());}
        self.ensure_selection(selected,context,owner)?;
        Ok(bytes.into())
    }
    /// Hash a consent-bound immutable selection in constant memory, without sharing seek offsets.
    pub fn selected_digest(&self,selected:&ForgeSelectedReleaseAsset,context:&ForgeCacheContext,owner:&ForgeMutationOwner)->Result<String> {
        let file={
            let mut files=self.files.lock();
            let entry=Self::entry(&mut files,&selected.selection_id,context,owner)?;
            if !entry.sealed || entry.selected!=*selected || entry.readonly {return Err(denied());}
            entry.file.as_file().try_clone().map_err(storage)?
        };
        if file.metadata().map_err(storage)?.len()!=selected.size {return Err(ForgeError::Conflict("Selected asset size changed.".into()));}
        let mut hash=Sha256::new();let mut offset=0;let mut buffer=[0u8;64*1024];
        while offset<selected.size {
            let length=usize::try_from((selected.size-offset).min(buffer.len() as u64)).map_err(|_|denied())?;
            file.read_exact_at(&mut buffer[..length],offset).map_err(storage)?;
            hash.update(&buffer[..length]);offset+=length as u64;
        }
        let digest=format!("{:x}",hash.finalize());
        if digest!=selected.sha256 || file.metadata().map_err(storage)?.len()!=selected.size {return Err(ForgeError::Conflict("Selected asset bytes changed.".into()));}
        self.ensure_selection(selected,context,owner)?;
        Ok(digest)
    }
    /// Move one sealed selection to a trusted captured native owner. No bytes are copied.
    pub fn handover(&self,id:&str,context:&ForgeCacheContext,source:&ForgeMutationOwner,destination:&ForgeMutationOwner)->Result<ForgeSelectedReleaseAsset> {
        if !matches!(source,ForgeMutationOwner::Rpc {..}) || !matches!(destination,ForgeMutationOwner::Native {..}) {return Err(denied());}
        let mut files=self.files.lock();
        let entry=Self::entry(&mut files,id,context,source)?;
        if !entry.sealed || entry.busy || entry.readonly {return Err(denied());}
        let next=self.ticket(&entry.file,context,destination)?;
        if next==id || files.contains_key(&next) {return Err(denied());}
        let mut entry=files.remove(id).ok_or_else(denied)?;
        entry.owner=destination.clone();entry.selected.selection_id=next.clone();entry.stored=Instant::now();
        let selected=entry.selected.clone();
        files.insert(next,entry);
        Ok(selected)
    }
    /// Metadata-only check, suitable inside the common final-send authority fence.
    pub fn ensure_selection(&self,selected:&ForgeSelectedReleaseAsset,context:&ForgeCacheContext,owner:&ForgeMutationOwner)->Result<()> {
        let mut files=self.files.lock();
        let entry=Self::entry(&mut files,&selected.selection_id,context,owner)?;
        if !entry.sealed || entry.readonly || entry.selected!=*selected {return Err(denied());}
        Ok(())
    }
    /// Blocking (unlinks the file after releasing the mutex): call from the blocking pool.
    pub fn discard(&self,id:&str,context:&ForgeCacheContext,owner:&ForgeMutationOwner,confirmed:bool)->Result<()> {
        if !confirmed {return Err(ForgeError::Input("Confirm removal of this stored asset.".into()));}
        let removed={
            let mut files=self.files.lock();
            Self::entry(&mut files,id,context,owner)?;
            files.remove(id)
        };
        drop(removed);
        Ok(())
    }
    fn prune(&self) {
        // Drop expired private files after releasing the metadata lock.
        let expired:Vec<_>={
            let mut files=self.files.lock();
            files.extract_if(|_,entry|entry.stored.elapsed()>=RETENTION).map(|(_,entry)|entry).collect()
        };
        drop(expired);
    }
    pub fn install_download(&self,file:NamedTempFile,context:&ForgeCacheContext,owner:&ForgeMutationOwner,mut provenance:ForgeReleaseAssetProvenance)->Result<(String,ForgeReleaseAssetProvenance)> {
        self.prune();
        if file.path().parent()!=Some(self.root.path()) || provenance.context!=*context || provenance.bytes>MAX_BYTES {return Err(denied());}
        let observed=file_digest(file.as_file(),provenance.bytes)?;
        if !provenance.sha256.is_empty() && observed!=provenance.sha256 {return Err(ForgeError::Conflict("Downloaded asset digest does not match the provider observation.".into()));}
        provenance.sha256=observed.clone();
        let ticket=self.ticket(&file,context,owner)?;
        let mut files=self.files.lock();
        let expired=expire(&mut files);
        let admitted=admits(&files,provenance.bytes);
        if admitted {files.insert(ticket.clone(),Entry {file:Arc::new(file),context:context.clone(),owner:owner.clone(),selected:ForgeSelectedReleaseAsset {selection_id:ticket.clone(),name:provenance.asset_name.clone(),size:provenance.bytes,sha256:observed,content_type:"application/octet-stream".into()},received:provenance.bytes,sealed:true,busy:false,readonly:true,stored:Instant::now(),provenance:Some(provenance.clone())});}
        drop(files);
        drop(expired);
        if admitted {Ok((ticket,provenance))} else {Err(ForgeError::Input("Release storage is full.".into()))}
    }
    /// Provider-fetched bundles and registry files share the bounded private store,
    /// but cannot become user-selected uploads or claim release provenance.
    pub fn install_readonly(&self,body:bytes::Bytes,context:&ForgeCacheContext,owner:&ForgeMutationOwner,name:String)->Result<ForgeSelectedReleaseAsset> {
        crate::releases::validate_filename(&name)?;
        if body.len() as u64>MAX_BYTES {return Err(ForgeError::Input("Private download exceeds 32 MiB.".into()));}
        self.prune();
        let size=body.len() as u64;
        let sha256=format!("{:x}",Sha256::digest(&body));
        let mut file=self.create()?;
        file.as_file_mut().write_all(&body).map_err(storage)?;
        file.as_file().sync_all().map_err(storage)?;
        let ticket=self.ticket(&file,context,owner)?;
        let selected=ForgeSelectedReleaseAsset {selection_id:ticket.clone(),name,size,sha256,content_type:"application/octet-stream".into()};
        let mut files=self.files.lock();
        if files.len()>=16 || files.values().map(|entry|entry.selected.size).sum::<u64>().saturating_add(size)>TOTAL_BYTES {return Err(ForgeError::Input("Release storage is full.".into()));}
        files.insert(ticket,Entry {file:Arc::new(file),context:context.clone(),owner:owner.clone(),selected:selected.clone(),received:size,sealed:true,busy:false,readonly:true,stored:Instant::now(),provenance:None});
        Ok(selected)
    }
    /// Register a native streamed package without copying its bytes into memory.
    pub fn install_readonly_file(&self,file:NamedTempFile,context:&ForgeCacheContext,owner:&ForgeMutationOwner,name:String)->Result<ForgeSelectedReleaseAsset> {
        crate::releases::validate_filename(&name)?;
        if file.path().parent()!=Some(self.root.path()) {return Err(denied());}
        let size=file.as_file().metadata().map_err(storage)?.len();
        if size>MAX_BYTES {return Err(ForgeError::Input("Private download exceeds 32 MiB.".into()));}
        let sha256=file_digest(file.as_file(),size)?;
        file.as_file().sync_all().map_err(storage)?;
        self.prune();
        let ticket=self.ticket(&file,context,owner)?;
        let selected=ForgeSelectedReleaseAsset {selection_id:ticket.clone(),name,size,sha256,content_type:"application/octet-stream".into()};
        let mut files=self.files.lock();
        if files.len()>=16 || files.values().map(|entry|entry.selected.size).sum::<u64>().saturating_add(size)>TOTAL_BYTES {return Err(ForgeError::Input("Release storage is full.".into()));}
        files.insert(ticket,Entry {file:Arc::new(file),context:context.clone(),owner:owner.clone(),selected:selected.clone(),received:size,sealed:true,busy:false,readonly:true,stored:Instant::now(),provenance:None});
        Ok(selected)
    }
    pub fn ensure_download(&self,id:&str,context:&ForgeCacheContext,owner:&ForgeMutationOwner)->Result<()> {
        let mut files=self.files.lock();
        let entry=Self::entry(&mut files,id,context,owner)?;
        if !entry.sealed || !entry.readonly {return Err(denied());}
        Ok(())
    }
    pub fn read_download(&self,id:&str,context:&ForgeCacheContext,owner:&ForgeMutationOwner,offset:u64,length:u32)->Result<noli_ui_api::ForgeReleaseFileChunk> {
        use base64::Engine;
        if length==0 || length>32*1024 {return Err(ForgeError::Input("Choose a file window between 1 and 32768 bytes.".into()));}
        let (file,selected,provenance)={
            let mut files=self.files.lock();
            let entry=Self::entry(&mut files,id,context,owner)?;
            if !entry.sealed || !entry.readonly || offset>entry.selected.size {return Err(denied());}
            // Duplicate only the descriptor under the metadata lock. Positional reads
            // do not change the shared cursor and run after releasing the lock.
            (entry.file.as_file().try_clone().map_err(storage)?,entry.selected.clone(),entry.provenance.clone())
        };
        let count=(selected.size-offset).min(u64::from(length)) as usize;
        let mut bytes=vec![0u8;count];
        file.read_exact_at(&mut bytes,offset).map_err(storage)?;
        self.ensure_download(id,context,owner)?;
        Ok(noli_ui_api::ForgeReleaseFileChunk {ticket:id.into(),name:selected.name,offset,total_bytes:selected.size,
            base64:base64::engine::general_purpose::STANDARD.encode(bytes),eof:offset+count as u64==selected.size,sha256:selected.sha256,provenance})
    }
}
/// Positional reads, so concurrent readers of one file never share a cursor.
pub(crate) fn file_digest(file:&File,size:u64)->Result<String> {
    if size>MAX_BYTES || file.metadata().map_err(storage)?.len()!=size {return Err(ForgeError::Conflict("Stored asset size changed.".into()));}
    let mut hash=Sha256::new();
    let mut buffer=[0u8;64*1024];
    let mut total=0;
    loop {let count=file.read_at(&mut buffer,total).map_err(storage)?;if count==0 {break;}total+=count as u64;if total>size {return Err(ForgeError::Conflict("Stored asset grew while reading.".into()));}hash.update(&buffer[..count]);}
    if total!=size {return Err(ForgeError::Conflict("Stored asset shrank while reading.".into()));}
    Ok(format!("{:x}",hash.finalize()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod download_ticket_tests {
    use super::*;
    use noli_ui_api::{ForgeAccountId,ForgeOriginId,ForgeRepositoryRef,StableRepositoryId};
    #[test]
    fn expired_download_tickets_deny_reads_and_release_their_storage_slot() {
        let root=tempfile::tempdir().unwrap();let storage=ReleaseStorage::new(root.path()).unwrap();
        let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:ForgeOriginId("https://forge.example.test".into()),id:StableRepositoryId::Gitlab {project_id:"17".into()}},
            account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None};
        let owner=ForgeMutationOwner::Rpc {session_id:"download-session".into()};
        let selected=storage.install_readonly(bytes::Bytes::from_static(b"private"),&context,&owner,"asset.bin".into()).unwrap();
        storage.files.lock().get_mut(&selected.selection_id).unwrap().stored=Instant::now().checked_sub(RETENTION+Duration::from_secs(1)).unwrap();
        assert!(matches!(storage.ensure_download(&selected.selection_id,&context,&owner),Err(ForgeError::PermissionDenied(_))));
        assert!(matches!(storage.read_download(&selected.selection_id,&context,&owner,0,1),Err(ForgeError::PermissionDenied(_))));
        let next=storage.install_readonly(bytes::Bytes::new(),&context,&owner,"next.bin".into()).unwrap();
        let files=storage.files.lock();assert_eq!(files.len(),1);assert!(files.contains_key(&next.selection_id));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod selected_digest_tests {
    use super::*;
    use noli_ui_api::{ForgeAccountId, ForgeOriginId, ForgeRepositoryRef, StableRepositoryId};
    #[tokio::test]
    async fn selected_digest_is_positional_concurrent_tamper_checked_and_owner_fenced() {
        use std::io::{Seek, SeekFrom};
        let directory=tempfile::tempdir().unwrap();let storage=Arc::new(ReleaseStorage::new(directory.path()).unwrap());
        let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:ForgeOriginId("https://forge.example.test".into()),id:StableRepositoryId::Gitlab {project_id:"17".into()}},
            account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None};
        let owner=ForgeMutationOwner::Rpc {session_id:"fixture".into()};let body=vec![42u8;64*1024+17];
        let id=storage.begin(&context,&owner,"artifact.zip".into(),body.len() as u64,"application/zip".into()).await.unwrap();
        storage.append(&id,&context,&owner,0,body).await.unwrap();let selected=storage.seal(&id,&context,&owner).await.unwrap();
        let mut descriptor=storage.files.lock().get(&id).unwrap().file.as_file().try_clone().unwrap();descriptor.seek(SeekFrom::Start(123)).unwrap();
        std::thread::scope(|scope| {
            let first=scope.spawn(||storage.selected_digest(&selected,&context,&owner).unwrap());
            let second=scope.spawn(||storage.selected_digest(&selected,&context,&owner).unwrap());
            assert_eq!(first.join().unwrap(),selected.sha256);assert_eq!(second.join().unwrap(),selected.sha256);
        });
        // pread leaves the shared cursor alone; Windows positional reads move it
        // (see noli_platform::io), which the digest never relies on.
        #[cfg(unix)]
        assert_eq!(descriptor.stream_position().unwrap(),123);
        assert!(storage.selected_digest(&selected,&context,&ForgeMutationOwner::Rpc {session_id:"other".into()}).is_err());
        descriptor.write_all_at(&[43],0).unwrap();assert!(storage.selected_digest(&selected,&context,&owner).is_err());
        storage.discard(&id,&context,&owner,true).unwrap();assert!(storage.selected_digest(&selected,&context,&owner).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noli_ui_api::{ForgeAccountId, ForgeKind, ForgeRepositoryRef, StableRepositoryId};
    use std::sync::{atomic::{AtomicU64, Ordering}, mpsc};
    fn fixture()->(tempfile::TempDir,Arc<ReleaseStorage>,ForgeCacheContext,ForgeMutationOwner) {
        let root=tempfile::tempdir().unwrap();let storage=Arc::new(ReleaseStorage::new(root.path()).unwrap());
        let origin=crate::origins::default_origin(ForgeKind::Github,"https://forge.fixture.invalid").unwrap();
        let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
        (root,storage,context,ForgeMutationOwner::Rpc {session_id:"session".into()})
    }
    /// Arms the one-shot disk-work gate. Returns (entered, release).
    fn gate(storage:&ReleaseStorage)->(mpsc::Receiver<()>,mpsc::Sender<()>) {
        let (entered_tx,entered)=mpsc::channel();let (release,release_rx)=mpsc::channel();
        *storage.gate.lock()=Some((entered_tx,release_rx));
        (entered,release)
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn gated_write_leaves_another_uploads_metadata_responsive() {
        let (_root,storage,context,owner)=fixture();
        let slow=storage.begin(&context,&owner,"slow.zip".into(),3,"application/zip".into()).await.unwrap();
        let other=storage.begin(&context,&owner,"other.zip".into(),0,"application/zip".into()).await.unwrap();
        let other=storage.seal(&other,&context,&owner).await.unwrap();
        let (entered,release)=gate(&storage);
        let write={let (storage,slow,context,owner)=(storage.clone(),slow.clone(),context.clone(),owner.clone());tokio::spawn(async move {storage.append(&slow,&context,&owner,0,b"abc".to_vec()).await})};
        tokio::task::spawn_blocking(move ||entered.recv_timeout(Duration::from_secs(5))).await.unwrap().expect("the write reached disk");
        // A plain thread, so a mutex held across the write shows up as a timeout rather than a hang.
        let (done_tx,done)=mpsc::channel();
        {let (storage,context,owner)=(storage.clone(),context.clone(),owner.clone());std::thread::spawn(move ||{
            let _=done_tx.send(storage.ensure_selection(&other,&context,&owner).and_then(|()|storage.discard(&other.selection_id,&context,&owner,true)));
        });}
        let metadata=done.recv_timeout(Duration::from_secs(2));
        // The in-flight chunk keeps its place: a duplicate is refused and `received` has not moved.
        let duplicate=tokio::time::timeout(Duration::from_secs(2),storage.append(&slow,&context,&owner,0,b"abc".to_vec())).await;
        let early=tokio::time::timeout(Duration::from_secs(2),storage.seal(&slow,&context,&owner)).await;
        release.send(()).unwrap();
        assert!(matches!(metadata,Ok(Ok(()))),"another upload's metadata waited behind a gated write: {metadata:?}");
        assert!(matches!(duplicate,Ok(Err(ForgeError::Conflict(_)))),"duplicate chunk: {duplicate:?}");
        assert!(matches!(early,Ok(Err(ForgeError::Conflict(_)))),"seal before the chunk landed: {early:?}");
        assert_eq!(write.await.unwrap().unwrap(),3);
        assert!(matches!(storage.append(&slow,&context,&owner,3,b"d".to_vec()).await,Err(ForgeError::Conflict(_))));
        let sealed=storage.seal(&slow,&context,&owner).await.unwrap();
        assert_eq!(sealed.sha256,format!("{:x}",Sha256::digest(b"abc")));
        assert_eq!(storage.seal(&slow,&context,&owner).await.unwrap(),sealed,"sealing again verifies the same bytes");
        assert!(matches!(storage.append(&slow,&context,&owner,0,b"abc".to_vec()).await,Err(ForgeError::Conflict(_))),"a sealed selection takes no chunks");
        assert_eq!(storage.bytes(&sealed,&context,&owner).unwrap().as_ref(),b"abc");
    }
    /// Runs `work` while its disk step is gated for 300 ms; returns how often a 5 ms ticker advanced.
    async fn ticks_during<T>(storage:&ReleaseStorage,ticks:&AtomicU64,work:impl Future<Output=T>)->(T,u64) {
        let (entered,release)=gate(storage);
        let holder=std::thread::spawn(move ||{if entered.recv_timeout(Duration::from_secs(5)).is_ok() {std::thread::sleep(Duration::from_millis(300));}let _=release.send(());});
        let before=ticks.load(Ordering::Relaxed);
        let value=work.await;
        let progressed=ticks.load(Ordering::Relaxed)-before;
        holder.join().unwrap();
        (value,progressed)
    }
    #[tokio::test(flavor="current_thread")]
    async fn gated_create_append_and_seal_keep_a_current_thread_runtime_progressing() {
        let (_root,storage,context,owner)=fixture();
        let ticks=Arc::new(AtomicU64::new(0));
        let ticker={let ticks=ticks.clone();tokio::spawn(async move {loop {tokio::time::sleep(Duration::from_millis(5)).await;ticks.fetch_add(1,Ordering::Relaxed);}})};
        let (staged,created)=ticks_during(&storage,&ticks,storage.begin(&context,&owner,"app.zip".into(),3,"application/zip".into())).await;
        let id=staged.unwrap();
        let (received,appended)=ticks_during(&storage,&ticks,storage.append(&id,&context,&owner,0,b"abc".to_vec())).await;
        assert_eq!(received.unwrap(),3);
        let (sealed,sealing)=ticks_during(&storage,&ticks,storage.seal(&id,&context,&owner)).await;
        sealed.unwrap();
        let (download,staging)=ticks_during(&storage,&ticks,storage.stage()).await;
        download.unwrap();
        ticker.abort();
        for (step,progressed) in [("create",created),("append",appended),("seal",sealing),("stage",staging)] {
            assert!(progressed>=10,"gated {step} stalled the current-thread runtime ({progressed} ticks in 300 ms)");
        }
    }
}
