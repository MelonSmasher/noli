//! Bounded downloads are verified before a private ticket is installed.
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::{ApiRequest, ForgeRequester}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn fail() -> ForgeError {ForgeError::Conflict("The distribution file identity or checksum changed.".into())}
fn enc(s: &str)->String {crate::releases::encode(s)}
fn number(s: &str)->Result<()> {if s.parse::<u64>().ok().filter(|n|*n>0).is_none() {return Err(fail());} Ok(())}
fn hash(s: &str)->bool {s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit() && !b.is_ascii_uppercase())}
async fn metadata(client:&(impl ForgeRequester+?Sized),path:String,cancel:&CancellationToken)->Result<serde_json::Value> {
    let response=client.request(ApiRequest::get(path),cancel).await?;
    if response.status!=200 {return Err(fail());}response.json()
}
pub async fn download(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,file:&ForgeDistributionFile,staging:tempfile::NamedTempFile,cancel:&CancellationToken)->Result<(crate::transport::download::PrivateTempFile,String)> {
    let origin=client.origin();
    if context.repository.origin!=origin.id || context.origin_revision!=origin.revision || context.ca_policy!=origin.ca_policy {return Err(fail());}
    // GitHub Packages does not expose arbitrary package-manager downloads through REST.
    // Container blobs use OCI authentication, not the forge API bearer credential.
    let StableRepositoryId::Gitlab {project_id}=&context.repository.id else {return Err(ForgeError::Unsupported("Use the approved native npm retrieval for GitHub package downloads.".into()));};
    let resolved=crate::origins::resolve_repository(client,crate::origins::RepositorySelector::Stable(context.repository.id.clone()),cancel).await?;
    if resolved.repository.repository!=context.repository {return Err(fail());}
    let (path,name,expected)=match file {
        ForgeDistributionFile::SecureFile {id,name,sha256}=>{
            number(id)?;crate::releases::validate_filename(name)?;if !hash(sha256){return Err(fail());}
            let value=metadata(client,format!("projects/{project_id}/secure_files/{id}"),cancel).await?;
            if value["id"].as_u64().map(|n|n.to_string()).as_deref()!=Some(id) || value["name"].as_str()!=Some(name) || value["checksum"].as_str()!=Some(sha256) || value["checksum_algorithm"].as_str()!=Some("sha256") {return Err(fail());}
            (format!("projects/{project_id}/secure_files/{id}/download"),name.clone(),sha256.clone())
        },
        ForgeDistributionFile::Package {package_id,file_id,name,version,filename,sha256}=>{
            number(package_id)?;number(file_id)?;for value in [name,version,filename]{crate::releases::validate_filename(value)?;}if !hash(sha256){return Err(fail());}
            let package=metadata(client,format!("projects/{project_id}/packages/{package_id}"),cancel).await?;
            if package["name"].as_str()!=Some(name) || package["version"].as_str()!=Some(version) || package["package_type"].as_str()!=Some("generic"){return Err(fail());}
            let page=crate::transport::request_rest_page_with_limits::<serde_json::Value>(client,ApiRequest::get(format!("projects/{project_id}/packages/{package_id}/package_files")),"",1,100,20,cancel).await?;
            let exact=page.items.iter().find(|v|v["id"].as_u64().map(|n|n.to_string()).as_deref()==Some(file_id));
            if !exact.is_some_and(|v|v["file_name"].as_str()==Some(filename) && v["file_sha256"].as_str()==Some(sha256)) {return Err(fail());}
            (format!("projects/{project_id}/packages/generic/{}/{}/{}",enc(name),enc(version),enc(filename)),filename.clone(),sha256.clone())
        },
        ForgeDistributionFile::ContainerBlob {..}=>return Err(ForgeError::Unsupported("Container blobs require native OCI registry authentication, not a forge API download.".into())),
    };
    let downloaded=crate::transport::download::fetch_selected_file(client,path,staging,cancel).await?;
    if downloaded.receipt.status!=200 || downloaded.receipt.truncated {return Err(ForgeError::Failed("The distribution download was incomplete or exceeded 16 MiB.".into()));}
    let checked=tokio::task::spawn_blocking(move || {
        let mut file=downloaded.file;
        if crate::release_storage::file_digest(file.as_file_mut(),downloaded.receipt.bytes)?!=expected {return Err(fail());}
        Ok(file)
    }).await.map_err(|_|ForgeError::Failed("Distribution checksum worker stopped.".into()))??;
    Ok((checked,name))
}
