//! Native release reads and exact-target publication checks. Reads never execute assets.
use noli_ui_api::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::{ApiRequest, ForgeRequester, MutationMethod, request_rest_page}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(s: &str) -> ForgeError { ForgeError::Input(s.into()) }
fn conflict(s: &str) -> ForgeError { ForgeError::Conflict(s.into()) }
fn malformed(s: &str) -> ForgeError { ForgeError::Failed(s.into()) }
pub(crate) fn encode(s: &str) -> String { percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string() }
pub(crate) fn sha(s: &str) -> bool { matches!(s.len(),40|64) && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) }
fn digest(s: &str) -> bool { s.len()==64 && sha(s) }
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> { v[key].as_str().ok_or_else(|| malformed("Native release field is missing.")) }
fn id(v: &Value) -> Result<String> {
    v.as_u64().filter(|n| *n>0).map(|n| n.to_string()).ok_or_else(|| malformed("Native release ID is not a positive integer."))
}
pub fn validate_tag(name: &str) -> Result<()> {
    if name.is_empty() || name.len()>255 || name.starts_with('-') || name.starts_with('/') || name.ends_with('/') || name.ends_with('.')
        || name.contains("..") || name.contains("@{") || name.contains("//")
        || name.split('/').any(|part| part.starts_with('.') || part.ends_with(".lock"))
        || name.chars().any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c)) {
        return Err(input("Choose a valid Git tag name."));
    }
    Ok(())
}
pub fn validate_filename(name: &str) -> Result<()> {
    let stem=name.split('.').next().unwrap_or("").to_ascii_uppercase();
    if name.is_empty() || name.len()>180 || name.starts_with('.') || name.ends_with('.') || name.ends_with(' ')
        || name.chars().any(|c| !c.is_ascii_alphanumeric() && !"-_. ".contains(c))
        || ["CON","PRN","AUX","NUL","COM1","COM2","COM3","COM4","COM5","COM6","COM7","COM8","COM9","LPT1","LPT2","LPT3","LPT4","LPT5","LPT6","LPT7","LPT8","LPT9"].contains(&stem.as_str()) {
        return Err(input("Choose a plain asset filename without paths or reserved names."));
    }
    Ok(())
}
pub(crate) fn valid_asset_content_type(value:&str)->bool {
    ["application/octet-stream","application/zip","application/gzip","application/pdf","text/plain","image/png","image/jpeg","image/gif","image/webp","video/mp4","video/webm","video/quicktime"].contains(&value)
}
fn validate_asset(asset: &ForgeSelectedReleaseAsset) -> Result<()> {
    validate_filename(&asset.name)?;
    if !digest(&asset.selection_id)
        || asset.size>32*1024*1024 || !digest(&asset.sha256)
        || !valid_asset_content_type(&asset.content_type) {
        return Err(input("Select a bounded local asset with verified content and content type."));
    }
    Ok(())
}
fn validate_link_url(value: &str) -> Result<()> {
    let url = url::Url::parse(value).map_err(|_| input("Choose an absolute HTTPS asset link."))?;
    if value.len() > 4096 || url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(input("Asset links require bounded HTTPS destinations without embedded credentials or fragments."));
    }
    Ok(())
}
fn validate_options(options: &ForgeReleaseOptions) -> Result<()> {
    if options.discussion_category.as_ref().is_some_and(|value|value.trim().is_empty() || value.len()>128 || value.chars().any(char::is_control)) {
        return Err(input("Choose a bounded discussion category name."));
    }
    if let Some(milestones)=&options.milestones {
        let mut names=std::collections::HashSet::new();
        if milestones.len()>100 || milestones.iter().any(|name|name.trim().is_empty() || name.len()>255 || name.chars().any(char::is_control) || !names.insert(name)) {
            return Err(input("Choose at most 100 distinct milestone titles."));
        }
    }
    if options.released_at.as_ref().is_some_and(|value|value.len()>64 || value.parse::<jiff::Timestamp>().is_err()) {
        return Err(input("Release time must be an RFC 3339 timestamp with an explicit offset."));
    }
    Ok(())
}
fn validate_provider_options(content:&ForgeReleaseContent,github:bool)->Result<()> {
    let Some(options)=&content.options else {return Ok(());};
    if github {
        if options.milestones.is_some() || options.released_at.is_some() {return Err(ForgeError::Unsupported("GitHub releases have no milestone or released-at fields.".into()));}
        if options.make_latest==Some(ForgeReleaseLatest::True) && (content.draft || content.prerelease) {return Err(input("Drafts and prereleases cannot select the latest release."));}
    } else if options.make_latest.is_some() || options.discussion_category.is_some() {
        return Err(ForgeError::Unsupported("GitLab selects its latest release by release time and has no GitHub discussion association.".into()));
    }
    Ok(())
}
fn content_payload(content: &ForgeReleaseContent, github: bool) -> Result<Value> {
    validate_provider_options(content,github)?;
    let mut payload=if github {json!({"name":content.name,"body":content.body,"prerelease":content.prerelease})}
        else {json!({"name":content.name,"description":content.body})};
    if let Some(options)=&content.options {
        validate_options(options)?;
        if github {
            if let Some(latest)=options.make_latest {
                payload["make_latest"]=json!(match latest {ForgeReleaseLatest::True=>"true",ForgeReleaseLatest::False=>"false"});
            }
            if let Some(category)=&options.discussion_category {payload["discussion_category_name"]=json!(category);}
        } else {
            if let Some(milestones)=&options.milestones {payload["milestones"]=json!(milestones);}
            if let Some(released_at)=&options.released_at {payload["released_at"]=json!(released_at);}
        }
    }
    Ok(payload)
}
pub fn validate_write(operation: &ForgeReleaseWrite) -> Result<()> {
    use ForgeReleaseWrite::*;
    let (tag,target)=match operation {
        Create {tag,target_sha,..}|Edit {tag,target_sha,..}|Publish {tag,target_sha,..}|UploadAsset {tag,target_sha,..}
        |DeleteAsset {tag,target_sha,..}|DeleteRelease {tag,target_sha,..}|GitlabReleaseLink {tag,target_sha,..}|GitlabPackageUpload {tag,target_sha,..} => (tag,target_sha),
        GitlabAssetLink {tag,target_sha,..} => (tag,target_sha),
        ServerUnsignedTag {name,target_sha}|DeleteTag {name,target_sha,..}|LocalTag {name,target_sha,..}|PushTag {name,target_sha,..} => (name,target_sha),
    };
    validate_tag(tag)?;
    if !sha(target) { return Err(input("An exact lowercase commit SHA is required.")); }
    match operation {
        DeleteRelease {confirmed:false,..}|DeleteTag {confirmed:false,..} => return Err(input("Explicit confirmation is required for deletion.")),
        Create {content,..}|Edit {content,..} => {
            if content.name.trim().is_empty() || content.name.len()>256 || content.name.chars().any(char::is_control) || content.body.len()>128*1024 || content.body.contains('\0') {
                return Err(input("Release name or text exceeds its bound."));
            }
            if let Some(options)=&content.options {validate_options(options)?;}
        },
        Publish {assets,..}|DeleteRelease {assets,..} => {
            if assets.len()>1000 { return Err(input("Select at most 1000 release assets.")); }
            let mut names=std::collections::HashSet::new();
            for asset in assets {
                validate_filename(&asset.name)?;
                if !digest(&asset.sha256) || asset.size>32*1024*1024 || !names.insert(asset.name.to_lowercase()) {return Err(input("Publication requires unique asset names and verified bounded sizes and digests."));}
            }
        },
        UploadAsset {asset,..}|GitlabPackageUpload {asset,..} => validate_asset(asset)?,
        DeleteAsset {confirmed,sha256,name,..} => { if !confirmed || !digest(sha256) { return Err(input("Confirm deletion of this exact asset and digest.")); } validate_filename(name)?; },
        LocalTag {message,..} if message.trim().is_empty() || message.len()>16*1024 || message.contains('\0') => return Err(input("A bounded annotation is required for a local tag.")),
        _ => {},
    }
    match operation {
        Edit {expected_digest,..}|Publish {expected_digest,..}|DeleteRelease {expected_digest,..} if !digest(expected_digest) => return Err(input("Capture the release revision before editing or publishing.")),
        DeleteTag {object_sha,..}|PushTag {object_sha,..} if !sha(object_sha) => return Err(input("Capture the exact tag object before pushing or deleting.")),
        GitlabReleaseLink {name,package_name,package_version,filename,sha256,..} => {
            validate_filename(name)?; validate_filename(package_name)?; validate_filename(package_version)?; validate_filename(filename)?;
            if !digest(sha256) { return Err(input("Capture the package digest before linking.")); }
        },
        GitlabPackageUpload {package_name,package_version,..} => { validate_filename(package_name)?; validate_filename(package_version)?; },
        GitlabAssetLink {name,url,direct_asset_path,..} => {
            validate_filename(name)?; validate_link_url(url)?;
            if let Some(path)=direct_asset_path {
                if path.len()>1024 || !path.starts_with('/') || path.split('/').skip(1).any(|part|validate_filename(part).is_err()) {
                    return Err(input("Direct asset paths must contain plain filename segments under the release."));
                }
            }
        },
        _=>{},
    }
    Ok(())
}
struct Repository { api: String, web: String, account: ForgeAccountId, id: StableRepositoryId }
async fn repository(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<Repository> {
    let origin=client.origin();
    if context.repository.origin!=origin.id || context.origin_revision!=origin.revision || context.ca_policy!=origin.ca_policy || context.repository.id.provider()!=origin.provider {
        return Err(conflict("Release account or deployment context changed."));
    }
    let resolved=crate::origins::resolve_repository(client,crate::origins::RepositorySelector::Stable(context.repository.id.clone()),cancel).await?;
    if resolved.repository.repository!=context.repository { return Err(conflict("Stable release repository changed.")); }
    let api=match &context.repository.id {
        StableRepositoryId::Gitlab {project_id} => format!("projects/{project_id}"),
        StableRepositoryId::Github {..} => {
            let (owner,name)=resolved.repository.path.split_once('/').filter(|(_,name)| !name.contains('/')).ok_or_else(|| malformed("Invalid GitHub repository path."))?;
            format!("repos/{}/{}",encode(owner),encode(name))
        },
    };
    Ok(Repository {api,web:resolved.repository.web_url,account:context.account.clone(),id:context.repository.id.clone()})
}
fn tag_handle(client:&(impl ForgeRequester+?Sized),repo:&Repository,name:&str)->Result<ForgeResourceHandle> {
    let github=client.origin().provider==ForgeKind::Github;
    let resource=if github {ForgeResourceId::GithubTag {name:name.into()}}else{ForgeResourceId::GitlabTag {name:name.into()}};
    let web=format!("{}/{}/{}",repo.web.trim_end_matches('/'),if github {"releases/tag"}else{"-/tags"},encode(name));
    crate::resources::resource_handle(client.origin(),&repo.account,&repo.id,ForgeResourceKind::Tag,resource,web)
}
fn destination(repository: &Repository, value: &str) -> Result<String> {
    let base=url::Url::parse(&repository.web).map_err(|_| malformed("Invalid repository URL."))?;
    let url=url::Url::parse(value).map_err(|_| malformed("Invalid release URL."))?;
    if base.origin()!=url.origin() || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some()
        || !url.path().starts_with(&format!("{}/",base.path().trim_end_matches('/'))) { return Err(input("Release destination leaves its repository.")); }
    Ok(value.into())
}
async fn get(client: &(impl ForgeRequester+?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    let response=client.request(ApiRequest::get(path),cancel).await?;
    if response.status!=200 { return Err(malformed("Release read requires a complete response.")); }
    response.json()
}
async fn tag_at(client: &(impl ForgeRequester+?Sized), repo: &Repository, name: &str, cancel: &CancellationToken) -> Result<ForgeReleaseTag> {
    validate_tag(name)?;
    if client.origin().provider==ForgeKind::Gitlab {
        let value=get(client,format!("{}/repository/tags/{}",repo.api,encode(name)),cancel).await?;
        if text(&value,"name")?!=name { return Err(conflict("Tag name changed.")); }
        let target=text(&value["commit"],"id")?;
        let object=text(&value,"target")?;
        if !sha(target) || !sha(object) { return Err(malformed("Tag has no exact object and commit SHA.")); }
        let signature=match get(client,format!("{}/repository/tags/{}/signature",repo.api,encode(name)),cancel).await {
            Ok(signature) => if signature["verification_status"].as_str()==Some("verified") {ForgeTagSignature::Verified} else {ForgeTagSignature::Unverified},
            Err(ForgeError::NotFound(_)) => ForgeTagSignature::Unsigned,
            Err(ForgeError::Unsupported(_)) => ForgeTagSignature::Unknown,
            Err(error) => return Err(error),
        };
        return Ok(ForgeReleaseTag {name:name.into(),object_sha:object.into(),target_sha:target.into(),signature,protected:value["protected"].as_bool(),may_create:value["can_create"].as_bool(),handle:tag_handle(client,repo,name)?});
    }
    let value=get(client,format!("{}/git/ref/tags/{}",repo.api,encode(name)),cancel).await?;
    if text(&value,"ref")?!=format!("refs/tags/{name}") { return Err(conflict("Tag ref changed.")); }
    let mut object=value["object"].clone();
    let object_sha=text(&object,"sha")?.to_owned();
    let mut signature=ForgeTagSignature::Unsigned;
    for depth in 0..8 {
        let hash=text(&object,"sha")?;
        if !sha(hash) { return Err(malformed("Tag has no exact object SHA.")); }
        match text(&object,"type")? {
            "commit" => return Ok(ForgeReleaseTag {name:name.into(),object_sha,target_sha:hash.into(),signature,protected:None,may_create:None,handle:tag_handle(client,repo,name)?}),
            "tag" => {
                let annotated=get(client,format!("{}/git/tags/{hash}",repo.api),cancel).await?;
                if text(&annotated,"sha")?!=hash { return Err(conflict("Annotated tag object changed.")); }
                if depth==0 { signature=if annotated["verification"]["verified"].as_bool()==Some(true) {ForgeTagSignature::Verified}
                    else if annotated["verification"]["reason"].as_str()==Some("unsigned") {ForgeTagSignature::Unsigned}
                    else if annotated["verification"].is_object() {ForgeTagSignature::Unverified} else {ForgeTagSignature::Unknown}; }
                object=annotated["object"].clone();
            },
            _ => return Err(conflict("Tag does not resolve to a commit.")),
        }
    }
    Err(malformed("Tag dereference exceeded eight objects."))
}
fn asset(repo: &Repository, value: &Value, github: bool) -> Result<ForgeReleaseAsset> {
    let name=text(value,"name")?.to_owned();
    // Provider names remain display text. Only selected local storage names must pass validate_filename.
    if name.len()>1024 { return Err(malformed("Asset name exceeds its bound.")); }
    let sha256=if github { value["digest"].as_str().and_then(|s| s.strip_prefix("sha256:")).filter(|s| digest(s)).map(str::to_owned) } else {None};
    Ok(ForgeReleaseAsset {id:id(&value["id"])?,name,size:if github {value["size"].as_u64()} else {None},sha256,
        web_url:if github {destination(repo,text(value,"browser_download_url")?)?} else {
            let value=value["direct_asset_url"].as_str().or_else(||value["url"].as_str()).ok_or_else(||malformed("Release asset link has no URL."))?;
            if destination(repo,value).is_err() {validate_link_url(value)?;} value.into()
        },
        kind:if github {ForgeReleaseAssetKind::GithubAsset} else {ForgeReleaseAssetKind::GitlabLink}})
}
async fn release(client: &(impl ForgeRequester+?Sized), repo: &Repository, value: &Value, cancel: &CancellationToken) -> Result<ForgeRelease> {
    let github=client.origin().provider==ForgeKind::Github;
    let tag=text(value,"tag_name")?;
    let target=tag_at(client,repo,tag,cancel).await?;
    if !github && text(&value["commit"],"id")?!=target.target_sha { return Err(conflict("Release commit and tag target disagree.")); }
    let values=if github {value["assets"].as_array()} else {value["assets"]["links"].as_array()}.ok_or_else(|| malformed("Release assets are missing."))?;
    let assets=values.iter().take(50).map(|v| asset(repo,v,github)).collect::<Result<Vec<_>>>()?;
    let web=destination(repo,if github {text(value,"html_url")?} else {text(&value["_links"],"self")?})?;
    let resource=if github {ForgeResourceId::Github {id:id(&value["id"])?,node_id:value["node_id"].as_str().map(str::to_owned),number:None}}else{ForgeResourceId::GitlabRelease {tag_name:tag.into()}};
    let handle=crate::resources::resource_handle(client.origin(),&repo.account,&repo.id,ForgeResourceKind::Release,resource,web.clone())?;
    Ok(ForgeRelease {id:if github {id(&value["id"])?} else {tag.into()},tag:tag.into(),target_sha:target.target_sha,
        name:text(value,"name")?.into(),body:value[if github {"body"} else {"description"}].as_str().unwrap_or("").into(),
        draft:if github {value["draft"].as_bool().ok_or_else(|| malformed("Release draft state is missing."))?} else {false},
        prerelease:if github {value["prerelease"].as_bool().ok_or_else(|| malformed("Release prerelease state is missing."))?} else {false},
        web_url:web,
        author_id:value["author"].get("id").map(id).transpose()?,created_at:text(value,"created_at")?.into(),
        released_at:value["released_at"].as_str().map(str::to_owned),
        milestones:value["milestones"].as_array().map(|items|items.iter().take(100).map(|item|text(item,"title").map(str::to_owned)).collect::<Result<Vec<_>>>()).transpose()?.unwrap_or_default(),
        discussion_url:value["discussion_url"].as_str().map(|value|destination(repo,value)).transpose()?,
        assets_complete:values.len()<50 && (github || value["assets"]["count"].as_u64().is_some_and(|count| count==values.len() as u64 + value["assets"]["sources"].as_array().map_or(0,|sources|sources.len() as u64))),assets,handle})
}
fn release_path(repo: &Repository, tag: &str, github: bool) -> String { format!("{}/releases/{}{}",repo.api,if github {"tags/"} else {""},encode(tag)) }
async fn detail(client: &(impl ForgeRequester+?Sized), repo: &Repository, tag: &str, cancel: &CancellationToken) -> Result<ForgeRelease> {
    validate_tag(tag)?;
    let value=get(client,release_path(repo,tag,client.origin().provider==ForgeKind::Github),cancel).await?;
    if text(&value,"tag_name")?!=tag { return Err(conflict("Release tag changed.")); }
    release(client,repo,&value,cancel).await
}
pub async fn read(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, request: &ForgeReleaseRead, cancel: &CancellationToken) -> Result<ForgeReleaseData> {
    let repo=repository(client,context,cancel).await?;
    let github=client.origin().provider==ForgeKind::Github;
    match request {
        ForgeReleaseRead::Capabilities => {
            let metadata=get(client,repo.api.clone(),cancel).await?;
            let allowed=if github {metadata["permissions"]["push"].as_bool()} else {
                let levels=[metadata["permissions"]["project_access"]["access_level"].as_u64(),metadata["permissions"]["group_access"]["access_level"].as_u64()];
                levels.into_iter().flatten().max().map(|level|level>=30)
            };
            let permission=match allowed {Some(true)=>ForgeAccountPermission::Allowed,Some(false)=>ForgeAccountPermission::Denied {reason:"The selected account cannot publish releases.".into()},None=>ForgeAccountPermission::Unknown {reason:"Native write permission has not been confirmed.".into()}};
            use ForgeReleaseCapability::*;
            let capabilities=[LocalTag,LocalSignedTag,PushTag,ServerUnsignedTag,ProtectedTag,Create,Edit,Draft,Publish,UploadAsset,DeleteAsset,DeleteRelease,DeleteTag,GitlabReleaseLink,GitlabPackageUpload,GitlabAssetLink].into_iter().map(|capability| {
                let supported=if github {!matches!(capability,GitlabReleaseLink|GitlabPackageUpload|GitlabAssetLink)}else{!matches!(capability,Draft|Publish|UploadAsset)};
                let support=if supported {ForgeFeatureSupport::Supported}else{ForgeFeatureSupport::Unsupported {reason:if github {"GitLab package operation.".into()}else{"GitLab publishes releases at creation and uses package uploads with release links.".into()}}};
                let permission=if matches!(capability,ProtectedTag) {ForgeAccountPermission::Unknown {reason:"Protection is enforced by the provider for each exact tag; no bypass permission is granted.".into()}}
                    else if matches!(capability,LocalTag|LocalSignedTag|PushTag) {ForgeAccountPermission::Unknown {reason:"Select an actual thread workspace and approve its local Git operation.".into()}} else {permission.clone()};
                ForgeReleaseAccess {capability,support,permission}
            }).collect();
            let resource=match &context.repository.id {StableRepositoryId::Github {repository_id,node_id}=>ForgeResourceId::Github {id:repository_id.clone(),node_id:Some(node_id.clone()),number:None},StableRepositoryId::Gitlab {project_id}=>ForgeResourceId::Gitlab {id:project_id.clone(),number:None}};
            let repository=crate::resources::resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::Repository,resource,repo.web)?;
            Ok(ForgeReleaseData::Capabilities {repository,capabilities})
        },
        ForgeReleaseRead::Detail {tag} => Ok(ForgeReleaseData::Detail(detail(client,&repo,tag,cancel).await?)),
        ForgeReleaseRead::Tag {name} => Ok(ForgeReleaseData::Tag(tag_at(client,&repo,name,cancel).await?)),
        ForgeReleaseRead::Latest => {
            let value=get(client,format!("{}/releases/{}",repo.api,if github {"latest"} else {"permalink/latest"}),cancel).await?;
            Ok(ForgeReleaseData::Detail(release(client,&repo,&value,cancel).await?))
        },
        ForgeReleaseRead::GeneratedNotes {tag,target_sha,previous_tag} => {
            if !github {return Err(ForgeError::Unsupported("GitLab has no native generated-release-notes endpoint.".into()));}
            validate_tag(tag)?;
            if !sha(target_sha) {return Err(input("Generated notes require an exact commit SHA."));}
            let (_,path)=repo.api.split_once('/').ok_or_else(||input("Invalid repository path."))?;
            let (owner,name)=path.split_once('/').ok_or_else(||input("Invalid repository path."))?;
            let owner=percent_encoding::percent_decode_str(owner).decode_utf8().map_err(|_|input("Invalid repository owner."))?;
            let name=percent_encoding::percent_decode_str(name).decode_utf8().map_err(|_|input("Invalid repository name."))?;
            let response=client.request(ApiRequest::github_release_notes(&owner,&name,tag,target_sha,previous_tag.as_deref())?,cancel).await?;
            if response.status!=200 {return Err(malformed("Generated notes require a complete native response."));}
            let value:Value=response.json()?;
            let name=text(&value,"name")?; let body=text(&value,"body")?;
            if name.len()>256 || body.len()>128*1024 {return Err(malformed("Generated release notes exceed their bound."));}
            Ok(ForgeReleaseData::GeneratedNotes {name:name.into(),body:body.into()})
        },
        ForgeReleaseRead::List {page} => {
            let result=request_rest_page::<Value>(client,ApiRequest::get(format!("{}/releases",repo.api)),"",*page,20,cancel).await?;
            let mut items=Vec::with_capacity(result.items.len());
            for value in result.items { items.push(release(client,&repo,&value,cancel).await?); }
            Ok(ForgeReleaseData::List(ForgeReleasePage {items,next_page:result.next_page,truncated:result.truncated}))
        },
        ForgeReleaseRead::Tags {page} => {
            let result=request_rest_page::<Value>(client,ApiRequest::get(format!("{}/{}tags",repo.api,if github {""} else {"repository/"})),"",*page,20,cancel).await?;
            let mut items=Vec::with_capacity(result.items.len());
            for value in result.items { items.push(tag_at(client,&repo,text(&value,"name")?,cancel).await?); }
            Ok(ForgeReleaseData::Tags(ForgeReleasePage {items,next_page:result.next_page,truncated:result.truncated}))
        },
        ForgeReleaseRead::Assets {tag,page} => {
            let (release,mut inventory)=asset_inventory(client,&repo,tag,*page,cancel).await?;
            verify_asset_digests(client,&repo,&release,&mut inventory.items,cancel).await?;
            Ok(ForgeReleaseData::Assets(inventory))
        },
    }
}
pub fn validate_data(context:&ForgeCacheContext, request: &ForgeReleaseRead, data: &ForgeReleaseData) -> Result<()> {
    let release_valid=|value:&ForgeRelease| value.handle.kind==ForgeResourceKind::Release && value.handle.validate_for(context).is_ok() && value.handle.web_url==value.web_url && sha(&value.target_sha)
        && match &value.handle.resource {ForgeResourceId::Github {id,..}=>id==&value.id,ForgeResourceId::GitlabRelease {tag_name}=>tag_name==&value.tag && value.id==value.tag,_=>false};
    let tag_valid=|value:&ForgeReleaseTag| value.handle.kind==ForgeResourceKind::Tag && value.handle.validate_for(context).is_ok() && sha(&value.target_sha) && sha(&value.object_sha)
        && match &value.handle.resource {ForgeResourceId::GithubTag {name}|ForgeResourceId::GitlabTag {name}=>name==&value.name,_=>false};
    let valid=match (request,data) {
        (ForgeReleaseRead::Capabilities,ForgeReleaseData::Capabilities {repository,capabilities}) => repository.kind==ForgeResourceKind::Repository && repository.validate_for(context).is_ok() && capabilities.len()==16,
        (ForgeReleaseRead::List {..},ForgeReleaseData::List(page)) => page.items.len()<=20 && page.items.iter().all(release_valid),
        (ForgeReleaseRead::Tags {..},ForgeReleaseData::Tags(page)) => page.items.len()<=20 && page.items.iter().all(tag_valid),
        (ForgeReleaseRead::Detail {tag},ForgeReleaseData::Detail(value)) => tag==&value.tag && release_valid(value),
        (ForgeReleaseRead::Tag {name},ForgeReleaseData::Tag(value)) => name==&value.name && tag_valid(value),
        (ForgeReleaseRead::Latest,ForgeReleaseData::Detail(value)) => release_valid(value),
        (ForgeReleaseRead::GeneratedNotes {..},ForgeReleaseData::GeneratedNotes {name,body}) => name.len()<=256 && body.len()<=128*1024,
        (ForgeReleaseRead::Assets {..},ForgeReleaseData::Assets(page)) => page.items.len()<=50,
        _=>false,
    };
    if !valid { return Err(conflict("Cached release observation does not match the selected read.")); }
    Ok(())
}
pub fn release_digest(release: &ForgeRelease) -> Result<String> {
    let bytes=serde_json::to_vec(release).map_err(|_|input("Cannot encode release revision."))?;
    Ok(format!("{:x}",Sha256::digest(bytes)))
}

/// A single native request. Only the journal dispatcher may consume this after final admission.
pub struct PreparedRelease { request: ApiRequest }
impl PreparedRelease { pub fn into_request(self) -> ApiRequest { self.request } }

async fn require_write(client: &(impl ForgeRequester+?Sized), repo: &Repository, cancel: &CancellationToken) -> Result<()> {
    let value=get(client,repo.api.clone(),cancel).await?;
    let allowed=if client.origin().provider==ForgeKind::Github {value["permissions"]["push"].as_bool()==Some(true)} else {
        ["project_access","group_access"].iter().any(|key|value["permissions"][key]["access_level"].as_u64().is_some_and(|level|level>=30))
    };
    if !allowed { return Err(ForgeError::PermissionDenied("The selected account has no confirmed release write permission.".into())); }
    Ok(())
}
async fn exact_target(client: &(impl ForgeRequester+?Sized), repo: &Repository, tag: &str, target: &str, cancel: &CancellationToken) -> Result<ForgeReleaseTag> {
    let observed=tag_at(client,repo,tag,cancel).await?;
    if observed.target_sha!=target { return Err(conflict("Tag target changed. Publication is blocked.")); }
    Ok(observed)
}
async fn exact_release(client: &(impl ForgeRequester+?Sized), repo: &Repository, tag: &str, target: &str, release_id: &str, revision: Option<&str>, cancel: &CancellationToken) -> Result<ForgeRelease> {
    let release=detail(client,repo,tag,cancel).await?;
    if release.id!=release_id || release.target_sha!=target || revision.is_some_and(|expected|release_digest(&release).as_deref()!=Ok(expected)) {
        return Err(conflict("Release identity, target or revision changed. Refresh before approving another operation."));
    }
    Ok(release)
}
fn request(method: MutationMethod, path: String, body: Option<Value>) -> Result<PreparedRelease> {
    Ok(PreparedRelease {request:ApiRequest::mutation(method,path,body.map(|body|serde_json::to_vec(&body)).transpose().map_err(|_|input("Cannot encode release payload."))?)})
}
fn numeric(value: &str) -> Result<&str> {
    if value.is_empty() || value.len()>20 || value.starts_with('0') || !value.bytes().all(|b|b.is_ascii_digit()) { return Err(input("An exact native release or asset ID is required.")); }
    Ok(value)
}
async fn asset_inventory(client:&(impl ForgeRequester+?Sized),repo:&Repository,tag:&str,page:u32,cancel:&CancellationToken)->Result<(ForgeRelease,ForgeReleasePage<ForgeReleaseAsset>)> {
    let release=detail(client,repo,tag,cancel).await?;
    let github=client.origin().provider==ForgeKind::Github;
    let path=if github {format!("{}/releases/{}/assets",repo.api,numeric(&release.id)?)} else {format!("{}/releases/{}/assets/links",repo.api,encode(tag))};
    let result=request_rest_page::<Value>(client,ApiRequest::get(path),"",page,50,cancel).await?;
    let items=result.items.iter().map(|value|asset(repo,value,github)).collect::<Result<Vec<_>>>()?;
    Ok((release,ForgeReleasePage {items,next_page:result.next_page,truncated:result.truncated}))
}
/// Raw bounded metadata for a verifier that will download and hash each asset.
/// This deliberately does not fetch bytes merely to fill missing provider digests.
pub async fn attestation_assets(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,tag:&str,page:u32,cancel:&CancellationToken)->Result<ForgeReleasePage<ForgeReleaseAsset>> {
    let repo=repository(client,context,cancel).await?;
    Ok(asset_inventory(client,&repo,tag,page,cancel).await?.1)
}
async fn observed_assets(client: &(impl ForgeRequester+?Sized), repo: &Repository, release: &ForgeRelease, cancel: &CancellationToken) -> Result<Vec<ForgeReleaseAsset>> {
    let github=client.origin().provider==ForgeKind::Github;
    let path=if github {format!("{}/releases/{}/assets",repo.api,numeric(&release.id)?)} else {format!("{}/releases/{}/assets/links",repo.api,encode(&release.tag))};
    let result=crate::transport::paginate_rest::<Value>(client,ApiRequest::get(path),"",crate::transport::PageLimits {max_items:1000,max_pages:20},cancel).await?;
    if result.truncation.is_some() { return Err(conflict("Asset inventory is incomplete; publication cannot be verified.")); }
    result.items.iter().map(|value|asset(repo,value,github)).collect()
}
async fn all_assets(client: &(impl ForgeRequester+?Sized), repo: &Repository, release: &ForgeRelease, cancel: &CancellationToken) -> Result<Vec<ForgeReleaseAsset>> {
    let mut assets=observed_assets(client,repo,release,cancel).await?;
    verify_asset_digests(client,repo,release,&mut assets,cancel).await?;
    Ok(assets)
}
fn package_url(client:&(impl ForgeRequester+?Sized),repo:&Repository,package:&str,version:&str,filename:&str)->Result<url::Url> {
    let mut root=url::Url::parse(&client.origin().rest_base).map_err(|_|input("Invalid GitLab API base."))?;
    if !root.path().ends_with('/') {root.set_path(&format!("{}/",root.path()));}
    root.join(&format!("{}/packages/generic/{}/{}/{}",repo.api,encode(package),encode(version),encode(filename))).map_err(|_|input("Invalid package URL."))
}
async fn fetch_asset(client:&(impl ForgeRequester+?Sized),repo:&Repository,tag:&str,selected:&ForgeReleaseAsset,file:tempfile::NamedTempFile,cancel:&CancellationToken)->Result<crate::transport::download::DownloadedFile> {
    use crate::transport::download::{fetch,fetch_public,ByteSelection};
    if client.origin().provider==ForgeKind::Github {return fetch(client,format!("{}/releases/assets/{}",repo.api,numeric(&selected.id)?),ByteSelection::Archive,file,cancel).await;}
    let link=get(client,format!("{}/releases/{}/assets/links/{}",repo.api,encode(tag),numeric(&selected.id)?),cancel).await?;
    let current=asset(repo,&link,false)?;
    if current!=*selected {return Err(conflict("Release asset link changed."));}
    let prefix=format!("{}/-/releases/",repo.web.trim_end_matches('/'));
    if let Some((observed_tag,suffix))=selected.web_url.strip_prefix(&prefix).and_then(|path|path.split_once("/downloads/")) {
        let observed_tag=percent_encoding::percent_decode_str(observed_tag).decode_utf8().map_err(|_|input("Invalid asset tag."))?;
        if observed_tag!=tag {return Err(conflict("Direct asset link belongs to another release."));}
        let mut encoded=Vec::new();
        for segment in suffix.split('/') {
            let segment=percent_encoding::percent_decode_str(segment).decode_utf8().map_err(|_|input("Invalid asset filename."))?;
            validate_filename(&segment)?;
            encoded.push(encode(&segment));
        }
        return fetch(client,format!("{}/releases/{}/downloads/{}",repo.api,encode(tag),encoded.join("/")),ByteSelection::Archive,file,cancel).await;
    }
    // An arbitrary asset link delegates anonymous retrieval only. The selected
    // account's bearer never travels to the linked host, including same-origin links.
    fetch_public(client,selected.web_url.clone(),ByteSelection::Archive,file,cancel).await
}
async fn verification_file(create:impl FnOnce()->std::io::Result<tempfile::NamedTempFile>+Send+'static)->Result<tempfile::NamedTempFile> {
    tokio::task::spawn_blocking(create).await.map_err(|_|malformed("Asset storage worker stopped."))?
        .map_err(|_|malformed("Cannot create private asset verification file."))
}
async fn verify_asset_digests(client:&(impl ForgeRequester+?Sized),repo:&Repository,release:&ForgeRelease,assets:&mut [ForgeReleaseAsset],cancel:&CancellationToken)->Result<()> {
    for asset in assets {
        if asset.sha256.is_some() && asset.size.is_some() {continue;}
        let file=verification_file(tempfile::NamedTempFile::new).await?;
        let mut downloaded=fetch_asset(client,repo,&release.tag,asset,file,cancel).await?;
        let expected_size=asset.size;
        let (size,digest)=tokio::task::spawn_blocking(move || -> Result<(u64,String)> {
            let size=downloaded.receipt.bytes;
            if downloaded.receipt.status!=200 || downloaded.receipt.truncated || expected_size.is_some_and(|expected|expected!=size) {
                return Err(conflict("Asset bytes are incomplete or changed."));
            }
            let digest=crate::release_storage::file_digest(downloaded.file.as_file_mut(),size)?;
            Ok((size,digest))
        }).await.map_err(|_|malformed("Asset digest task failed."))??;
        if asset.sha256.as_ref().is_some_and(|expected|expected!=&digest) {return Err(conflict("Asset digest changed."));}
        asset.sha256=Some(digest); asset.size=Some(size);
    }
    Ok(())
}
fn compare_assets(selected: &[ForgeReleaseAssetDigest], observed: &[ForgeReleaseAsset]) -> Result<()> {
    if selected.len()!=observed.len() { return Err(conflict("Release assets differ from the exact approved selection.")); }
    for expected in selected {
        let mut matches=observed.iter().filter(|asset|asset.name==expected.name);
        let actual=matches.next().ok_or_else(||conflict("An approved asset is missing."))?;
        if matches.next().is_some() || actual.size!=Some(expected.size) || actual.sha256.as_deref()!=Some(expected.sha256.as_str()) {
            return Err(conflict("Asset name, size or digest differs. Publication is blocked."));
        }
    }
    Ok(())
}
/// `selected_bytes` comes only from the captured private selection, never a renderer/model path.
pub async fn prepare(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, operation: &ForgeReleaseWrite,
    selected_bytes: Option<bytes::Bytes>, cancel: &CancellationToken) -> Result<PreparedRelease> {
    validate_write(operation)?;
    let repo=repository(client,context,cancel).await?;
    require_write(client,&repo,cancel).await?;
    let github=client.origin().provider==ForgeKind::Github;
    use ForgeReleaseWrite::*;
    use MutationMethod::{Post,Put,Patch,Delete};
    match operation {
        Create {tag,target_sha,content} => {
            exact_target(client,&repo,tag,target_sha,cancel).await?;
            match detail(client,&repo,tag,cancel).await {Err(ForgeError::NotFound(_))=>{},Ok(_)=>return Err(conflict("This tag already has a release.")),Err(error)=>return Err(error)}
            if !github && (content.draft || content.prerelease) { return Err(ForgeError::Unsupported("GitLab has no draft or prerelease release flag. Creating this release publishes it.".into())); }
            let mut payload=content_payload(content,github)?;
            payload["tag_name"]=json!(tag);
            if github {payload["target_commitish"]=json!(target_sha);payload["draft"]=json!(content.draft);}
            request(Post,format!("{}/releases",repo.api),Some(payload))
        },
        Edit {release_id,tag,target_sha,expected_digest,content} => {
            let current=exact_release(client,&repo,tag,target_sha,release_id,Some(expected_digest),cancel).await?;
            if content.draft!=current.draft { return Err(conflict("Use the separate publication operation to change draft state.")); }
            if !github && (content.draft || content.prerelease) { return Err(ForgeError::Unsupported("GitLab has no draft or prerelease release flag.".into())); }
            request(if github {Patch}else{Put},format!("{}/releases/{}",repo.api,if github {numeric(release_id)?.into()} else {encode(tag)}),Some(content_payload(content,github)?))
        },
        Publish {release_id,tag,target_sha,expected_digest,assets} => {
            if !github { return Err(ForgeError::Unsupported("GitLab release creation is publication; it has no separate draft publish API.".into())); }
            let release=exact_release(client,&repo,tag,target_sha,release_id,Some(expected_digest),cancel).await?;
            if !release.draft { return Err(conflict("This release is already published.")); }
            compare_assets(assets,&all_assets(client,&repo,&release,cancel).await?)?;
            exact_target(client,&repo,tag,target_sha,cancel).await?;
            request(Patch,format!("{}/releases/{}",repo.api,numeric(release_id)?),Some(json!({"draft":false})))
        },
        UploadAsset {release_id,tag,target_sha,asset:selected} => {
            if !github { return Err(ForgeError::Unsupported("GitLab assets use separate package upload and release link operations.".into())); }
            let release=exact_release(client,&repo,tag,target_sha,release_id,None,cancel).await?;
            if all_assets(client,&repo,&release,cancel).await?.iter().any(|asset|asset.name.eq_ignore_ascii_case(&selected.name)) { return Err(conflict("An asset with this name already exists. Reconcile or explicitly delete it before preparing another upload.")); }
            let metadata=get(client,format!("{}/releases/{}",repo.api,numeric(release_id)?),cancel).await?;
            if id(&metadata["id"])?!=*release_id || text(&metadata,"tag_name")?!=tag { return Err(conflict("Release upload identity changed.")); }
            let (_,path)=repo.api.split_once('/').ok_or_else(||input("Invalid GitHub API path."))?;
            let (owner,name)=path.split_once('/').ok_or_else(||input("Invalid GitHub API path."))?;
            let owner=percent_encoding::percent_decode_str(owner).decode_utf8().map_err(|_|input("Invalid repository owner."))?;
            let name=percent_encoding::percent_decode_str(name).decode_utf8().map_err(|_|input("Invalid repository name."))?;
            let request=ApiRequest::github_release_asset_upload(&owner,&name,release_id,text(&metadata,"upload_url")?,selected,selected_bytes.ok_or_else(||input("Selected asset is no longer available."))?)?;
            Ok(PreparedRelease {request})
        },
        DeleteAsset {release_id,tag,target_sha,asset_id,name,sha256,..} => {
            // GitLab deletes only the release link, never its underlying package.
            let release=exact_release(client,&repo,tag,target_sha,release_id,None,cancel).await?;
            let assets=all_assets(client,&repo,&release,cancel).await?;
            if !assets.iter().any(|asset|asset.id==*asset_id && asset.name==*name && asset.sha256.as_deref()==Some(sha256)) { return Err(conflict("The exact confirmed asset is no longer present.")); }
            request(Delete,if github {format!("{}/releases/assets/{}",repo.api,numeric(asset_id)?)} else {format!("{}/releases/{}/assets/links/{}",repo.api,encode(tag),numeric(asset_id)?)},None)
        },
        DeleteRelease {release_id,tag,target_sha,expected_digest,assets,..} => {
            let release=exact_release(client,&repo,tag,target_sha,release_id,Some(expected_digest),cancel).await?;
            compare_assets(assets,&all_assets(client,&repo,&release,cancel).await?)?;
            exact_target(client,&repo,tag,target_sha,cancel).await?;
            request(Delete,format!("{}/releases/{}",repo.api,if github {numeric(release_id)?.into()}else{encode(tag)}),None)
        },
        ServerUnsignedTag {name,target_sha} => {
            match tag_at(client,&repo,name,cancel).await {Err(ForgeError::NotFound(_))=>{},Ok(_)=>return Err(conflict("The tag already exists.")),Err(error)=>return Err(error)}
            let commit=get(client,format!("{}/{}/{}",repo.api,if github {"commits"}else{"repository/commits"},target_sha),cancel).await?;
            if text(&commit,if github {"sha"}else{"id"})?!=target_sha { return Err(conflict("Tag target commit changed.")); }
            request(Post,format!("{}/{}",repo.api,if github {"git/refs"}else{"repository/tags"}),Some(if github {json!({"ref":format!("refs/tags/{name}"),"sha":target_sha})}else{json!({"tag_name":name,"ref":target_sha})}))
        },
        DeleteTag {name,target_sha,object_sha,..} => {
            let current=exact_target(client,&repo,name,target_sha,cancel).await?;
            if current.object_sha!=*object_sha { return Err(conflict("Tag object changed before deletion.")); }
            request(Delete,format!("{}/{}/{}",repo.api,if github {"git/refs/tags"}else{"repository/tags"},encode(name)),None)
        },
        GitlabPackageUpload {tag,target_sha,package_name,package_version,asset} => {
            if github { return Err(ForgeError::Unsupported("Generic package uploads require GitLab.".into())); }
            exact_target(client,&repo,tag,target_sha,cancel).await?;
            let StableRepositoryId::Gitlab {project_id}=&context.repository.id else {return Err(input("Select a GitLab project."));};
            // The provider can allow duplicate package versions. Refuse an occupied exact file before send.
            let path=format!("{}/packages/generic/{}/{}/{}",repo.api,encode(package_name),encode(package_version),encode(&asset.name));
            match client.request(ApiRequest::get(path),cancel).await {Err(ForgeError::NotFound(_))=>{},Ok(_)=>return Err(conflict("This package filename already exists. Reconcile instead of uploading again.")),Err(error)=>return Err(error)}
            Ok(PreparedRelease {request:ApiRequest::gitlab_package_upload(project_id,package_name,package_version,asset,selected_bytes.ok_or_else(||input("Selected asset is no longer available."))?)?})
        },
        GitlabReleaseLink {tag,target_sha,name,package_name,package_version,filename,sha256} => {
            if github { return Err(ForgeError::Unsupported("Release package links require GitLab.".into())); }
            exact_target(client,&repo,tag,target_sha,cancel).await?;
            let release=detail(client,&repo,tag,cancel).await?;
            if observed_assets(client,&repo,&release,cancel).await?.iter().any(|asset|asset.name==*name) { return Err(conflict("A release link with this name already exists.")); }
            verify_package(client,&repo,package_name,package_version,filename,sha256,cancel).await?;
            let destination=package_url(client,&repo,package_name,package_version,filename)?;
            request(Post,format!("{}/releases/{}/assets/links",repo.api,encode(tag)),Some(json!({"name":name,"url":destination.as_str(),"direct_asset_path":format!("/{filename}"),"link_type":"package"})))
        },
        GitlabAssetLink {tag,target_sha,name,url,link_type,direct_asset_path} => {
            if github {return Err(ForgeError::Unsupported("GitHub releases do not accept arbitrary asset links.".into()));}
            exact_target(client,&repo,tag,target_sha,cancel).await?;
            let release=detail(client,&repo,tag,cancel).await?;
            if observed_assets(client,&repo,&release,cancel).await?.iter().any(|asset|asset.name==*name) {return Err(conflict("A release link with this name already exists."));}
            let mut payload=json!({"name":name,"url":url,"link_type":link_type});
            if let Some(path)=direct_asset_path {payload["direct_asset_path"]=json!(path);}
            request(Post,format!("{}/releases/{}/assets/links",repo.api,encode(tag)),Some(payload))
        },
        LocalTag {..}|PushTag {..} => Err(input("Local signing and Git push require the approved local Git dispatcher, not a server tag API.")),
    }
}

async fn verify_package(client: &(impl ForgeRequester+?Sized), repo: &Repository, package: &str, version: &str, filename: &str, expected: &str, cancel: &CancellationToken) -> Result<()> {
    let mut request=ApiRequest::get(format!("{}/packages",repo.api));
    request.query=vec![("package_type".into(),"generic".into()),("package_name".into(),package.into()),("package_version".into(),version.into())];
    let packages=crate::transport::paginate_rest::<Value>(client,request,"",crate::transport::PageLimits {max_items:1000,max_pages:20},cancel).await?;
    if packages.truncation.is_some() {return Err(conflict("Package inventory is incomplete."));}
    let mut found=0;
    for candidate in packages.items.iter().filter(|value|value["name"].as_str()==Some(package) && value["version"].as_str()==Some(version)) {
        let files=crate::transport::paginate_rest::<Value>(client,ApiRequest::get(format!("{}/packages/{}/package_files",repo.api,id(&candidate["id"])?)),"",crate::transport::PageLimits {max_items:1000,max_pages:20},cancel).await?;
        if files.truncation.is_some() {return Err(conflict("Package file inventory is incomplete."));}
        for file in files.items.iter().filter(|value|value["file_name"].as_str()==Some(filename)) {
            if file["file_sha256"].as_str()!=Some(expected) {return Err(conflict("Package filename exists with a different digest."));}
            found+=1;
        }
    }
    if found!=1 {return Err(conflict("Exactly one package file with the approved name and digest must be observed."));}
    Ok(())
}

async fn options_match(client:&(impl ForgeRequester+?Sized),repo:&Repository,release:&ForgeRelease,options:&ForgeReleaseOptions,cancel:&CancellationToken)->Result<bool> {
    if let Some(expected)=&options.milestones {
        let mut expected=expected.clone();let mut observed=release.milestones.clone();
        expected.sort();observed.sort();
        if expected!=observed {return Ok(false);}
    }
    if let Some(expected)=&options.released_at {
        let expected=expected.parse::<jiff::Timestamp>().map_err(|_|input("Invalid release timestamp."))?;
        if release.released_at.as_ref().and_then(|value|value.parse::<jiff::Timestamp>().ok())!=Some(expected) {return Ok(false);}
    }
    if let Some(expected)=options.make_latest {
        let latest=match get(client,format!("{}/releases/latest",repo.api),cancel).await {
            Ok(latest)=>Some(id(&latest["id"])?),
            Err(ForgeError::NotFound(_))=>None,
            Err(error)=>return Err(error),
        };
        if (latest.as_deref()==Some(release.id.as_str()))!=(expected==ForgeReleaseLatest::True) {return Ok(false);}
    }
    if let Some(expected)=&options.discussion_category {
        let Some(discussion)=&release.discussion_url else {return Ok(false);};
        let prefix=format!("{}/discussions/",repo.web.trim_end_matches('/'));
        let number=discussion.strip_prefix(&prefix).ok_or_else(||conflict("Release discussion leaves its repository."))?;
        numeric(number)?;
        let (_,path)=repo.api.split_once('/').ok_or_else(||input("Invalid repository path."))?;
        let (owner,name)=path.split_once('/').ok_or_else(||input("Invalid repository path."))?;
        let owner=percent_encoding::percent_decode_str(owner).decode_utf8().map_err(|_|input("Invalid repository owner."))?;
        let name=percent_encoding::percent_decode_str(name).decode_utf8().map_err(|_|input("Invalid repository name."))?;
        let number=number.parse::<u32>().map_err(|_|input("Invalid discussion number."))?;
        let query="query ReleaseDiscussion($owner:String!,$name:String!,$number:Int!) {repository(owner:$owner,name:$name) {id discussion(number:$number) {url category {name}}}}";
        let response=client.request(ApiRequest::graphql_query(query,json!({"owner":owner,"name":name,"number":number}),1)?,cancel).await?;
        let value:Value=response.json()?;
        let StableRepositoryId::Github {node_id,..}=&repo.id else {return Err(input("Discussion association requires GitHub."));};
        if value["data"]["repository"]["id"].as_str()!=Some(node_id.as_str()) {return Err(conflict("Discussion repository identity changed."));}
        let observed=&value["data"]["repository"]["discussion"];
        if observed["url"].as_str()!=Some(discussion.as_str()) || observed["category"]["name"].as_str()!=Some(expected.as_str()) {return Ok(false);}
    }
    Ok(true)
}

/// Read-only reconciliation never repeats an upload, signer, tag push or publication.
pub async fn reconcile(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, operation: &ForgeReleaseWrite, actor_id: &str, cancel: &CancellationToken) -> Result<Option<ForgeReleaseEvidence>> {
    validate_write(operation)?;
    let repo=repository(client,context,cancel).await?;
    use ForgeReleaseWrite::*;
    let evidence=|id:String,tag:&str,target:&str,name:Option<String>,sha256:Option<String>,result:Option<ForgeResourceHandle>| Some(ForgeReleaseEvidence {native_id:id,tag:tag.into(),target_sha:target.into(),asset_name:name,sha256,result});
    match operation {
        ServerUnsignedTag {name,target_sha} => {
            let observed=match tag_at(client,&repo,name,cancel).await {Ok(value)=>value,Err(ForgeError::NotFound(_))=>return Ok(None),Err(error)=>return Err(error)};
            if observed.target_sha!=*target_sha || observed.signature!=ForgeTagSignature::Unsigned || observed.object_sha!=*target_sha {return Err(conflict("Observed tag is not the exact unsigned server tag."));}
            Ok(evidence(observed.object_sha,name,target_sha,None,None,Some(observed.handle)))
        },
        DeleteTag {name,target_sha,..} => match tag_at(client,&repo,name,cancel).await {Err(ForgeError::NotFound(_))=>Ok(evidence(name.clone(),name,target_sha,None,None,None)),Ok(_)=>Ok(None),Err(error)=>Err(error)},
        DeleteRelease {release_id,tag,target_sha,..} => match detail(client,&repo,tag,cancel).await {Err(ForgeError::NotFound(_))=>Ok(evidence(release_id.clone(),tag,target_sha,None,None,None)),Ok(_)=>Ok(None),Err(error)=>Err(error)},
        Create {tag,target_sha,content}|Edit {tag,target_sha,content,..} => {
            let release=match detail(client,&repo,tag,cancel).await {Ok(value)=>value,Err(ForgeError::NotFound(_))=>return Ok(None),Err(error)=>return Err(error)};
            if release.target_sha!=*target_sha {return Err(conflict("Release tag target differs from approval."));}
            if let Edit {release_id,..}=operation {if release.id!=*release_id {return Err(conflict("Release identity changed."));}}
            if release.name!=content.name || release.body!=content.body || release.draft!=content.draft || release.prerelease!=content.prerelease {return Ok(None);}
            if matches!(operation,Create {..}) && release.author_id.as_deref()!=Some(actor_id) {return Ok(None);}
            if let Some(options)=&content.options {
                validate_provider_options(content,client.origin().provider==ForgeKind::Github)?;
                if !options_match(client,&repo,&release,options,cancel).await? {return Ok(None);}
            }
            Ok(evidence(release.id,tag,target_sha,None,None,Some(release.handle)))
        },
        Publish {release_id,tag,target_sha,assets,..} => {
            let release=exact_release(client,&repo,tag,target_sha,release_id,None,cancel).await?;
            if release.draft {return Ok(None);}
            compare_assets(assets,&all_assets(client,&repo,&release,cancel).await?)?;
            Ok(evidence(release.id,tag,target_sha,None,None,Some(release.handle)))
        },
        UploadAsset {release_id,tag,target_sha,asset:selected} => {
            let release=exact_release(client,&repo,tag,target_sha,release_id,None,cancel).await?;
            let assets=all_assets(client,&repo,&release,cancel).await?;
            let mut found=assets.iter().filter(|asset|asset.name==selected.name);
            let Some(asset)=found.next() else {return Ok(None);};
            if found.next().is_some() || asset.size!=Some(selected.size) || asset.sha256.as_deref()!=Some(selected.sha256.as_str()) {return Err(conflict("Upload name exists with different or unverifiable bytes. Do not retry or delete without confirmation."));}
            Ok(evidence(asset.id.clone(),tag,target_sha,Some(asset.name.clone()),asset.sha256.clone(),Some(release.handle)))
        },
        DeleteAsset {release_id,tag,target_sha,asset_id,name,sha256,..} => {
            let release=exact_release(client,&repo,tag,target_sha,release_id,None,cancel).await?;
            let assets=all_assets(client,&repo,&release,cancel).await?;
            if assets.iter().any(|asset|asset.id==*asset_id || asset.name==*name) {return Ok(None);}
            Ok(evidence(asset_id.clone(),tag,target_sha,Some(name.clone()),Some(sha256.clone()),None))
        },
        GitlabPackageUpload {tag,target_sha,package_name,package_version,asset} => {
            exact_target(client,&repo,tag,target_sha,cancel).await?;
            verify_package(client,&repo,package_name,package_version,&asset.name,&asset.sha256,cancel).await?;
            Ok(evidence(format!("{package_name}/{package_version}/{}",asset.name),tag,target_sha,Some(asset.name.clone()),Some(asset.sha256.clone()),None))
        },
        GitlabReleaseLink {tag,target_sha,name,package_name,package_version,filename,sha256} => {
            exact_target(client,&repo,tag,target_sha,cancel).await?;
            verify_package(client,&repo,package_name,package_version,filename,sha256,cancel).await?;
            let release=detail(client,&repo,tag,cancel).await?;
            let assets=observed_assets(client,&repo,&release,cancel).await?;
            let mut found=assets.iter().filter(|asset|asset.name==*name);
            let Some(asset)=found.next() else {return Ok(None);};
            if found.next().is_some() {return Err(conflict("Release link name is ambiguous."));}
            let link=get(client,format!("{}/releases/{}/assets/links/{}",repo.api,encode(tag),numeric(&asset.id)?),cancel).await?;
            let expected=package_url(client,&repo,package_name,package_version,filename)?;
            if id(&link["id"])?!=asset.id || text(&link,"name")?!=name || text(&link,"url")?!=expected.as_str() || text(&link,"link_type")?!="package" {return Err(conflict("Release link does not identify the exact approved package."));}
            Ok(evidence(asset.id.clone(),tag,target_sha,Some(name.clone()),Some(sha256.clone()),Some(release.handle)))
        },
        GitlabAssetLink {tag,target_sha,name,url,link_type,direct_asset_path} => {
            if client.origin().provider!=ForgeKind::Gitlab {return Err(ForgeError::Unsupported("GitHub releases do not accept arbitrary asset links.".into()));}
            let release=detail(client,&repo,tag,cancel).await?;
            if release.target_sha!=*target_sha {return Err(conflict("Release target differs from approval."));}
            let assets=observed_assets(client,&repo,&release,cancel).await?;
            let mut found=assets.iter().filter(|asset|asset.name==*name);
            let Some(asset)=found.next() else {return Ok(None);};
            if found.next().is_some() {return Err(conflict("Release link name is ambiguous."));}
            let link=get(client,format!("{}/releases/{}/assets/links/{}",repo.api,encode(tag),numeric(&asset.id)?),cancel).await?;
            if id(&link["id"])?!=asset.id || text(&link,"name")?!=name || text(&link,"url")?!=url || link["link_type"]!=json!(link_type) {return Err(conflict("Release link differs from the exact approved destination."));}
            if let Some(path)=direct_asset_path {
                let expected=format!("{}/-/releases/{}/downloads{}",repo.web.trim_end_matches('/'),encode(tag),path);
                if text(&link,"direct_asset_url")?!=expected {return Err(conflict("Direct release asset path differs from approval."));}
            }
            Ok(evidence(asset.id.clone(),tag,target_sha,Some(name.clone()),None,Some(release.handle)))
        },
        LocalTag {..}|PushTag {..}=>Err(input("Reconcile local tags using the original Git workspace.")),
    }
}

pub async fn download(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, tag: &str, asset_id: &str,
    file: tempfile::NamedTempFile, cancel: &CancellationToken) -> Result<(crate::transport::download::DownloadedFile,ForgeReleaseAssetProvenance)> {
    let repo=repository(client,context,cancel).await?;
    let release=detail(client,&repo,tag,cancel).await?;
    let assets=observed_assets(client,&repo,&release,cancel).await?;
    let selected=assets.iter().find(|asset|asset.id==asset_id).ok_or_else(||conflict("Asset is no longer attached to this release."))?;
    let downloaded=fetch_asset(client,&repo,tag,selected,file,cancel).await?;
    if downloaded.receipt.status!=200 || downloaded.receipt.truncated || selected.size.is_some_and(|size|size!=downloaded.receipt.bytes) {
        return Err(conflict("Asset download is incomplete, expired or changed."));
    }
    let observed=detail(client,&repo,tag,cancel).await?;
    if observed.id!=release.id || observed.target_sha!=release.target_sha {return Err(conflict("Release changed during asset download."));}
    let current=observed_assets(client,&repo,&observed,cancel).await?;
    if current.iter().find(|asset|asset.id==asset_id)!=Some(selected) {return Err(conflict("Asset changed during download."));}
    let bytes=downloaded.receipt.bytes;
    let provenance=ForgeReleaseAssetProvenance {context:context.clone(),tag:tag.into(),target_sha:release.target_sha,
        asset_id:asset_id.into(),asset_name:selected.name.clone(),sha256:selected.sha256.clone().unwrap_or_default(),bytes,
        fetched_ms:std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_|input("Invalid system clock."))?.as_millis().try_into().map_err(|_|input("System clock exceeds its bound."))?};
    Ok((downloaded,provenance))
}

#[cfg(test)]
#[allow(clippy::unwrap_used,clippy::panic)]
mod verification_worker_tests {
    use super::*;
    #[tokio::test(flavor="current_thread")]
    async fn private_verification_file_creation_keeps_the_current_thread_responsive() {
        use std::sync::{Arc,atomic::{AtomicBool,Ordering},mpsc};
        let entered=Arc::new(tokio::sync::Notify::new());let started=entered.clone();
        let timed_out=Arc::new(AtomicBool::new(false));let worker_timeout=timed_out.clone();
        let (release,wait)=mpsc::channel();
        let mut pending=tokio::spawn(verification_file(move || {
            started.notify_one();
            if wait.recv_timeout(std::time::Duration::from_secs(5)).is_err() {worker_timeout.store(true,Ordering::SeqCst);}
            tempfile::NamedTempFile::new()
        }));
        tokio::select! {
            _=entered.notified()=>{},
            result=&mut pending=>panic!("File creation did not remain suspended on its worker: {}",result.is_ok()),
        }
        let progressed=tokio::spawn(async {tokio::task::yield_now().await;true}).await.unwrap();
        assert!(progressed);assert!(!timed_out.load(Ordering::SeqCst));
        release.send(()).unwrap();
        let file=pending.await.unwrap().unwrap();
        tokio::task::spawn_blocking(move ||drop(file)).await.unwrap();
    }
}
