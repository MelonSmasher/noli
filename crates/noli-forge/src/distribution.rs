//! Repository-scoped package, container and GitLab secure-file metadata.
//! Provider payloads are reduced to typed public metadata, never returned verbatim.
use noli_ui_api::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::{ApiRequest, ForgeRequester, MutationMethod, request_rest_page}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(s: &str) -> ForgeError { ForgeError::Input(s.into()) }
fn malformed() -> ForgeError { ForgeError::Failed("The registry returned incomplete or mismatched metadata.".into()) }
fn conflict() -> ForgeError { ForgeError::Conflict("The selected distribution resource changed. Read it again before approval.".into()) }
fn unsupported() -> ForgeError { ForgeError::Unsupported("This distribution operation is not supported by the selected provider and package format.".into()) }
fn enc(s: &str) -> String { crate::releases::encode(s) }
fn name(s: &str) -> Result<()> {
    if s.is_empty() || s.len()>512 || s.chars().any(char::is_control) || s.contains('\\') || s.split('/').any(|p| p.is_empty() || p=="." || p=="..") { return Err(input("Use a bounded package name without traversal or control characters.")); }
    Ok(())
}
fn number(s: &str) -> Result<()> { if s.parse::<u64>().ok().filter(|n| *n>0).is_none() {return Err(input("Select a positive native resource ID."));} Ok(()) }
fn hash(s: &str) -> bool { s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) }
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {v[key].as_str().filter(|s|s.len()<=4096 && !s.chars().any(char::is_control)).ok_or_else(malformed)}
fn id(v: &Value) -> Result<String> {v["id"].as_u64().filter(|n|*n>0).map(|n|n.to_string()).ok_or_else(malformed)}
fn kind_name(kind: ForgePackageKind, github: bool) -> Result<&'static str> {
    use ForgePackageKind::*;
    match (kind,github) { (Generic,false)=>Ok("generic"),(Container,true)=>Ok("container"),(Npm,_)=>Ok("npm"),(Maven,_)=>Ok("maven"),(Pypi,false)=>Ok("pypi"),(Nuget,_)=>Ok("nuget"),(Rubygems,_)=>Ok("rubygems"),(Cargo,false)=>Ok("cargo"),_=>Err(unsupported()) }
}
struct Repo { api: String, packages: String, github: bool, repository_id: String }
async fn get(client: &(impl ForgeRequester+?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    let mut request=ApiRequest::get(path);request.max_bytes=256*1024;
    let response=client.request(request,cancel).await?;
    if response.status!=200 {return Err(malformed());} response.json()
}
async fn repo(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<Repo> {
    let origin=client.origin();
    if origin.id!=context.repository.origin || origin.revision!=context.origin_revision || origin.ca_policy!=context.ca_policy || origin.provider!=context.repository.id.provider() {return Err(conflict());}
    let resolved=crate::origins::resolve_repository(client,crate::origins::RepositorySelector::Stable(context.repository.id.clone()),cancel).await?;
    if resolved.repository.repository!=context.repository {return Err(conflict());}
    match &context.repository.id {
        StableRepositoryId::Gitlab {project_id}=>Ok(Repo {api:format!("projects/{project_id}"),packages:format!("projects/{project_id}/packages"),github:false,repository_id:project_id.clone()}),
        StableRepositoryId::Github {repository_id,..}=>{
            let (owner,repository)=resolved.repository.path.split_once('/').filter(|(_,r)|!r.contains('/')).ok_or_else(malformed)?;
            let api=format!("repos/{}/{}",enc(owner),enc(repository));
            let metadata=get(client,api.clone(),cancel).await?;
            if id(&metadata)?!=*repository_id {return Err(conflict());}
            let scope=match metadata["owner"]["type"].as_str() {Some("Organization")=>"orgs",Some("User")=>"users",_=>return Err(malformed())};
            Ok(Repo {api,packages:format!("{scope}/{}/packages",enc(owner)),github:true,repository_id:repository_id.clone()})
        }
    }
}
fn bound_package(repo: &Repo, value: &Value) -> Result<()> {
    if repo.github && value["repository"]["id"].as_u64().map(|n|n.to_string()).as_ref()!=Some(&repo.repository_id) {return Err(ForgeError::PermissionDenied("The package is not associated with this thread's repository.".into()));} Ok(())
}
fn item(value: &Value, kind: ForgePackageKind, secure: bool) -> Result<ForgeDistributionItem> {
    let sha256=if secure {Some(text(value,"checksum")?.to_owned())} else {value["file_sha256"].as_str().map(str::to_owned)};
    if sha256.as_ref().is_some_and(|s|!hash(s)) {return Err(malformed());}
    if secure && value["checksum_algorithm"].as_str()!=Some("sha256") {return Err(malformed());}
    let name=if kind==ForgePackageKind::Container && value.get("path").is_some(){text(value,"path")?}else{text(value,if value.get("file_name").is_some(){"file_name"}else{"name"})?};
    Ok(ForgeDistributionItem {id:id(value)?,name:name.into(),version:value["version"].as_str().map(str::to_owned),kind,sha256,size:value["size"].as_u64(),web_url:None,tags:tags(value)?})
}
fn tags(value:&Value)->Result<Vec<String>> {
    let Some(tags)=value["metadata"]["container"]["tags"].as_array() else {return Ok(Vec::new());};
    if tags.len()>100 {return Err(malformed());}
    tags.iter().map(|value|value.as_str().filter(|tag|tag.len()<=256 && !tag.chars().any(char::is_control)).map(str::to_owned).ok_or_else(malformed)).collect()
}
fn revision(value: &Value) -> Result<String> {serde_json::to_vec(value).map(|bytes|format!("{:x}",Sha256::digest(bytes))).map_err(|_|malformed())}
fn detail(value: Value, kind: ForgePackageKind, secure: bool) -> Result<ForgeDistributionData> {Ok(ForgeDistributionData::Item {item:item(&value,kind,secure)?,revision:revision(&value)?})}
async fn list(client: &(impl ForgeRequester+?Sized), request: ApiRequest, page: u32, kind: ForgePackageKind, secure: bool, repo: &Repo, packages: bool, cancel: &CancellationToken) -> Result<ForgeDistributionData> {
    let mut request=request;request.max_bytes=256*1024;
    let result=request_rest_page::<Value>(client,request,"",page,20,cancel).await?;
    let mut items=Vec::with_capacity(result.items.len());
    for value in result.items {
        // Account-level GitHub package listings must never disclose another repository's packages.
        if packages && repo.github && bound_package(repo,&value).is_err() {continue;}
        items.push(item(&value,kind,secure)?);
    }
    Ok(ForgeDistributionData::Items {items,next_page:result.next_page,truncated:result.truncated})
}
fn package_path(repo: &Repo, kind: ForgePackageKind, package: &str) -> Result<String> {
    name(package)?;
    Ok(if repo.github {format!("{}/{}/{}",repo.packages,kind_name(kind,true)?,enc(package))}else{number(package)?;format!("{}/{}",repo.packages,package)})
}
async fn github_package(client: &(impl ForgeRequester+?Sized), repo: &Repo, kind: ForgePackageKind, package: &str, cancel: &CancellationToken) -> Result<String> {
    let path=package_path(repo,kind,package)?;
    let metadata=get(client,path.clone(),cancel).await?;bound_package(repo,&metadata)?;Ok(path)
}
async fn gitlab_container(client:&(impl ForgeRequester+?Sized),repo:&Repo,repository_id:&str,cancel:&CancellationToken)->Result<Value> {
    number(repository_id)?;
    let value=get(client,format!("registry/repositories/{repository_id}"),cancel).await?;
    if id(&value)?!=repository_id || value["project_id"].as_u64().map(|id|id.to_string()).as_ref()!=Some(&repo.repository_id) {return Err(conflict());}
    Ok(value)
}
/// Each read is one bounded page or exact detail. No per-item metadata fan-out.
pub async fn read(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, request: &ForgeDistributionRead, cancel: &CancellationToken) -> Result<ForgeDistributionData> {
    use ForgeDistributionRead::*;
    let repo=repo(client,context,cancel).await?;
    match request {
        ArtifactRegistryAccess {}=>{
            let user=match client.native_account_evidence(context)? {
                Some(crate::transport::NativeAccountEvidence::Verified(account))=>account.user_id.as_str(),
                _=>return Err(ForgeError::Auth("Artifact Registry access requires verified native account identity.".into())),
            };
            match crate::artifact_registry::exchange(client,user,cancel).await {
                Ok(credential)=>Ok(ForgeDistributionData::ArtifactRegistryAccess {status:credential.status}),
                Err(ForgeError::Unsupported(reason))=>Ok(ForgeDistributionData::Unsupported {reason}),
                Err(ForgeError::PermissionDenied(_))=>Ok(ForgeDistributionData::Access {allowed:false,reason:Some("The selected native account cannot exchange Artifact Registry credentials.".into())}),
                Err(error)=>Err(error),
            }
        },
        Access {kind}=>{
            let path=if *kind==ForgePackageKind::Container && !repo.github {format!("{}/registry/repositories",repo.api)} else {repo.packages.clone()};
            if !(*kind==ForgePackageKind::Container && !repo.github) {kind_name(*kind,repo.github)?;}
            let mut request=ApiRequest::get(path);request.query.push(("per_page".into(),"1".into()));
            request.query.push(("package_type".into(),kind_name(*kind,repo.github).unwrap_or("container").into()));
            match client.request(request,cancel).await {Ok(response) if response.status==200=>Ok(ForgeDistributionData::Access {allowed:true,reason:None}),Err(ForgeError::PermissionDenied(_))=>Ok(ForgeDistributionData::Access {allowed:false,reason:Some("The selected account lacks registry access.".into())}),Ok(_)=>Err(malformed()),Err(error)=>Err(error)}
        },
        Packages {kind,page}=>{let mut request=ApiRequest::get(&repo.packages);request.query.push(("package_type".into(),kind_name(*kind,repo.github)?.into()));list(client,request,*page,*kind,false,&repo,true,cancel).await},
        Package {kind,name:package,version}=>{
            name(package)?;name(version)?;
            if repo.github {
                number(version)?;
                let path=github_package(client,&repo,*kind,package,cancel).await?;
                detail(get(client,format!("{path}/versions/{version}"),cancel).await?,*kind,false)
            }else{
                let mut request=ApiRequest::get(&repo.packages);request.query=vec![("package_name".into(),package.clone()),("package_version".into(),version.clone()),("package_type".into(),kind_name(*kind,false)?.into())];
                let page=request_rest_page::<Value>(client,request,"",1,20,cancel).await?;
                let mut matches=page.items.into_iter().filter(|v|v["name"].as_str()==Some(package) && v["version"].as_str()==Some(version));
                let value=matches.next().ok_or_else(||ForgeError::NotFound("The exact package version was not found.".into()))?;
                if matches.next().is_some() || page.next_page.is_some() || page.truncated {return Err(conflict());}
                detail(get(client,package_path(&repo,*kind,&id(&value)?)?,cancel).await?,*kind,false)
            }
        },
        PackageVersions {kind,name:package,page}=>{
            if !repo.github {let mut request=ApiRequest::get(&repo.packages);name(package)?;request.query=vec![("package_name".into(),package.clone()),("package_type".into(),kind_name(*kind,false)?.into())];return list(client,request,*page,*kind,false,&repo,true,cancel).await;}
            let path=github_package(client,&repo,*kind,package,cancel).await?;
            list(client,ApiRequest::get(format!("{path}/versions")),*page,*kind,false,&repo,false,cancel).await
        },
        PackageFiles {package_id,page}=>{if repo.github {return Err(unsupported());}number(package_id)?;list(client,ApiRequest::get(format!("{}/{package_id}/package_files",repo.packages)),*page,ForgePackageKind::Generic,false,&repo,false,cancel).await},
        Containers {page}=>{
            let mut request=ApiRequest::get(if repo.github {repo.packages.clone()}else{format!("{}/registry/repositories",repo.api)});
            if repo.github {request.query.push(("package_type".into(),"container".into()));}
            list(client,request,*page,ForgePackageKind::Container,false,&repo,repo.github,cancel).await
        },
        Container {repository_id}=>{
            let value=if repo.github {let path=github_package(client,&repo,ForgePackageKind::Container,repository_id,cancel).await?;get(client,path,cancel).await?}else{gitlab_container(client,&repo,repository_id,cancel).await?};
            detail(value,ForgePackageKind::Container,false)
        },
        ContainerTags {repository_id,page}=>{
            let path=if repo.github {format!("{}/versions",github_package(client,&repo,ForgePackageKind::Container,repository_id,cancel).await?)} else {number(repository_id)?;format!("{}/registry/repositories/{repository_id}/tags",repo.api)};
            let result=request_rest_page::<Value>(client,ApiRequest::get(path),"",*page,20,cancel).await?;
            let mut items=Vec::with_capacity(result.items.len());
            for value in result.items {items.push(container_tag(&value,repo.github)?);}
            Ok(ForgeDistributionData::Items {items,next_page:result.next_page,truncated:result.truncated})
        },
        ContainerTag {repository_id,tag}=>{
            name(tag)?;
            let path=if repo.github {number(tag)?;format!("{}/versions/{tag}",github_package(client,&repo,ForgePackageKind::Container,repository_id,cancel).await?)}else{number(repository_id)?;format!("{}/registry/repositories/{repository_id}/tags/{}",repo.api,enc(tag))};
            let value=get(client,path,cancel).await?;
            Ok(ForgeDistributionData::Item {item:container_tag(&value,repo.github)?,revision:revision(&value)?})
        },
        SecureFiles {page}=>{if repo.github {return Err(unsupported());}list(client,ApiRequest::get(format!("{}/secure_files",repo.api)),*page,ForgePackageKind::Generic,true,&repo,false,cancel).await},
        SecureFile {id}=>{if repo.github {return Err(unsupported());}number(id)?;detail(get(client,format!("{}/secure_files/{id}",repo.api),cancel).await?,ForgePackageKind::Generic,true)},
        Download {..}=>Err(input("Distribution downloads require a private file ticket destination.")),
    }
}
fn container_tag(value: &Value, github: bool) -> Result<ForgeDistributionItem> {
    let name=text(value,"name")?.to_owned();
    let digest=if github {name.as_str()}else{value["digest"].as_str().unwrap_or("")};
    let sha256=digest.strip_prefix("sha256:").filter(|s|hash(s)).map(str::to_owned);
    Ok(ForgeDistributionItem {id:if github {id(value)?}else{name.clone()},tags:if github {tags(value)?}else{vec![name.clone()]},name,version:None,kind:ForgePackageKind::Container,sha256,size:value["total_size"].as_u64(),web_url:None})
}
/// Validate before touching the network or selected bytes.
pub fn validate_write(operation: &ForgeDistributionWrite) -> Result<()> {
    use ForgeDistributionWrite::*;
    match operation {
        DeletePackage {package_id,name:package,version,expected_digest,confirmed,..}=>{name(package)?;name(version)?;number(package_id)?;if !confirmed || !hash(expected_digest){return Err(input("Confirm deletion of the exact observed package revision."));}},
        DeleteContainer {repository_id,expected_digest,confirmed}=>{name(repository_id)?;if !confirmed || !hash(expected_digest){return Err(input("Confirm deletion of the exact observed image repository."));}},
        DeleteContainerTag {repository_id,tag,digest,confirmed}=>{name(repository_id)?;name(tag)?;if !confirmed || !hash(digest.strip_prefix("sha256:").unwrap_or(digest)){return Err(input("Confirm deletion of the exact image digest."));}},
        CreateSecureFile {file}=>{crate::releases::validate_filename(&file.name)?;if file.size>5*1024*1024 || !hash(&file.sha256) || !hash(&file.selection_id){return Err(input("Select a private secure file of at most 5 MiB."));}},
        FetchPackage {manager,package,version} | FetchArtifactPackage {manager,package,version}=>{
            if *manager!=ForgePackageManager::Npm {return Err(unsupported());}
            name(package)?;
            if !package.starts_with('@') || package.split('/').count()!=2 || package[1..].bytes().any(|b|!b.is_ascii_alphanumeric() && !b"-._/".contains(&b))
                || version.len()>128 || semver::Version::parse(version).is_err() {
                return Err(input("Choose one scoped npm package and an exact numeric version, not a URL, range or tag."));
            }
        },
        DeleteSecureFile {id,name:file,sha256,confirmed}=>{number(id)?;name(file)?;if !confirmed || !hash(sha256){return Err(input("Confirm deletion of the exact secure file checksum."));}},
        UploadPackage {kind,name:package,version,file}=>{if *kind!=ForgePackageKind::Generic {return Err(unsupported());}crate::releases::validate_filename(package)?;crate::releases::validate_filename(version)?;crate::releases::validate_filename(&file.name)?;if !hash(&file.sha256) || !hash(&file.selection_id) || file.size>32*1024*1024 {return Err(input("Select a bounded private package file."));}},
        DeletePackageFile {file,confirmed}=>{if !confirmed {return Err(input("Confirm deletion of this exact package file."));}let ForgeDistributionFile::Package {package_id,file_id,sha256,..}=file else{return Err(unsupported());};number(package_id)?;number(file_id)?;if !hash(sha256){return Err(input("Capture the package file checksum."));}},
        UploadContainer {..}=>return Err(unsupported()),
    }
    Ok(())
}
/// Called again after transport admission. Every deletion re-observes its exact revision.
pub async fn prepare(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, operation: &ForgeDistributionWrite, bytes: Option<bytes::Bytes>, cancel: &CancellationToken) -> Result<ApiRequest> {
    validate_write(operation)?;
    let repo=repo(client,context,cancel).await?;
    use ForgeDistributionWrite::*;
    let path=match operation {
        DeletePackage {kind,package_id,name,version,expected_digest,..}=>{
            let path=if repo.github {format!("{}/versions/{package_id}",github_package(client,&repo,*kind,name,cancel).await?)}else{package_path(&repo,*kind,package_id)?};
            let value=get(client,path.clone(),cancel).await?;
            if id(&value)?!=*package_id || revision(&value)?!=*expected_digest || (repo.github && text(&value,"name")?!=version) || (!repo.github && (text(&value,"name")?!=name || text(&value,"version")?!=version)) {return Err(conflict());}path
        },
        DeleteContainer {repository_id,expected_digest,..}=>{
            let (path,value)=if repo.github {let path=github_package(client,&repo,ForgePackageKind::Container,repository_id,cancel).await?;let value=get(client,path.clone(),cancel).await?;(path,value)}else{let value=gitlab_container(client,&repo,repository_id,cancel).await?;(format!("{}/registry/repositories/{repository_id}",repo.api),value)};
            if revision(&value)?!=*expected_digest {return Err(conflict());}path
        },
        DeleteContainerTag {repository_id,tag,digest,..}=>{
            let path=if repo.github {number(tag)?;format!("{}/versions/{tag}",github_package(client,&repo,ForgePackageKind::Container,repository_id,cancel).await?)}else{number(repository_id)?;format!("{}/registry/repositories/{repository_id}/tags/{}",repo.api,enc(tag))};
            let value=get(client,path.clone(),cancel).await?;
            let item=container_tag(&value,repo.github)?;
            if item.sha256.as_deref()!=Some(digest.strip_prefix("sha256:").unwrap_or(digest)) {return Err(conflict());}path
        },
        DeleteSecureFile {id,name,sha256,..}=>{
            if repo.github {return Err(unsupported());}
            let path=format!("{}/secure_files/{id}",repo.api);let value=get(client,path.clone(),cancel).await?;
            if text(&value,"name")?!=name || text(&value,"checksum")?!=sha256 {return Err(conflict());}path
        },
        CreateSecureFile {file}=>{
            let StableRepositoryId::Gitlab {project_id}=&context.repository.id else{return Err(unsupported());};
            let project_id=project_id.clone();let file=file.clone();let bytes=bytes.ok_or_else(||input("Use a private file handed to this native session."))?;
            return tokio::task::spawn_blocking(move ||ApiRequest::gitlab_secure_file_upload(&project_id,&file,bytes)).await.map_err(|_|malformed())?;
        },
        UploadPackage {name,version,file,..}=>{
            let StableRepositoryId::Gitlab {project_id}=&context.repository.id else{return Err(unsupported());};
            let project_id=project_id.clone();let file=file.clone();let name=name.clone();let version=version.clone();let bytes=bytes.ok_or_else(||input("Use a private file handed to this native session."))?;
            return tokio::task::spawn_blocking(move ||ApiRequest::gitlab_package_upload(&project_id,&name,&version,&file,bytes)).await.map_err(|_|malformed())?;
        },
        DeletePackageFile {file,..}=>{
            if repo.github {return Err(unsupported());}
            let ForgeDistributionFile::Package {package_id,file_id,name,version,filename,sha256}=file else{return Err(unsupported());};
            let metadata=get(client,format!("{}/{package_id}",repo.packages),cancel).await?;
            if text(&metadata,"name")?!=name || text(&metadata,"version")?!=version {return Err(conflict());}
            // A bounded page must contain the exact file. Never infer absence from a partial page.
            let page=crate::transport::request_rest_page_with_limits::<Value>(client,ApiRequest::get(format!("{}/{package_id}/package_files",repo.packages)),"",1,100,20,cancel).await?;
            let found=page.items.iter().find(|v|id(v).ok().as_deref()==Some(file_id));
            if !found.is_some_and(|v|v["file_name"].as_str()==Some(filename) && v["file_sha256"].as_str()==Some(sha256)) {return Err(conflict());}
            format!("{}/{package_id}/package_files/{file_id}",repo.packages)
        },
        UploadContainer {..}=>return Err(unsupported()),
        FetchPackage {..} | FetchArtifactPackage {..}=>return Err(input("Private package-manager invocations use the approved host execution route.")),
    };
    Ok(ApiRequest::mutation(MutationMethod::Delete,path,None))
}
/// Exact successful HTTP receipts can acknowledge a delete. Ambiguous sends remain unknown.
pub fn acknowledge(operation: &ForgeDistributionWrite, response: &crate::transport::ApiResponse) -> Result<ForgeDistributionEvidence> {
    let deleted=!matches!(operation,ForgeDistributionWrite::CreateSecureFile {..}|ForgeDistributionWrite::UploadPackage {..}|ForgeDistributionWrite::UploadContainer {..}|ForgeDistributionWrite::FetchPackage {..}|ForgeDistributionWrite::FetchArtifactPackage {..});
    if deleted {
        if !matches!(response.status,200|202|204) || response.truncation.is_some() {return Err(malformed());}
        return Ok(ForgeDistributionEvidence {operation:operation.clone(),native_id:None,deleted:true,file:None});
    }
    if let ForgeDistributionWrite::CreateSecureFile {file}=operation {
        if response.status!=201 {return Err(malformed());}
        let value:Value=response.json()?;
        if text(&value,"name")?!=file.name || text(&value,"checksum")?!=file.sha256 {return Err(conflict());}
        return Ok(ForgeDistributionEvidence {operation:operation.clone(),native_id:Some(id(&value)?),deleted:false,file:None});
    }
    if matches!(operation,ForgeDistributionWrite::UploadPackage {..}) && response.status==201 {
        return Ok(ForgeDistributionEvidence {operation:operation.clone(),native_id:None,deleted:false,file:None});
    }
    Err(malformed())
}
