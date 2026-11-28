//! Bounded native repository reads. Provider text and archive bytes are untrusted, never executed.
use base64::{Engine, engine::general_purpose::STANDARD};
use noli_ui_api::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::{ApiRequest, ForgeRequester, request_rest_page}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
const FILE_MAX: usize = 512 * 1024;
const ARCHIVE_MAX: usize = 2 * 1024 * 1024;
fn input(s: &str) -> ForgeError { ForgeError::Input(s.into()) }
fn invalid(s: &str) -> ForgeError { ForgeError::Failed(s.into()) }
fn enc(s: &str) -> String { crate::releases::encode(s) }
fn sha(s: &str) -> Result<()> { if crate::releases::sha(s) { Ok(()) } else { Err(input("Use an exact lowercase commit or object SHA.")) } }
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> { v[key].as_str().ok_or_else(||invalid("Repository response omitted a required text field.")) }
fn path(s: &str, root: bool) -> Result<()> {
    if s.len()>4096 || (!root && s.is_empty()) || s.starts_with('/') || s.contains('\\') || s.chars().any(char::is_control)
        || s.split('/').count()>32 || (!s.is_empty() && s.split('/').any(|p| p.is_empty() || p=="." || p=="..")) { return Err(input("Use a bounded repository-relative path without traversal and at most 32 components.")); }
    Ok(())
}
fn page(n: u32) -> Result<()> { if (1..=20).contains(&n) {Ok(())} else {Err(input("Repository pages range from 1 to 20."))} }
pub fn validate_read(read: &ForgeRepositoryContentRead) -> Result<()> {
    use ForgeRepositoryContentRead::*;
    match read {
        ResolveRef {git_ref} => { if git_ref.is_empty() || git_ref.len()>1024 || git_ref.chars().any(char::is_control) {return Err(input("Use a bounded explicit Git ref."));} },
        Directory {commit_sha,path:p,page:n} => {sha(commit_sha)?;path(p,true)?;page(*n)?;},
        File {commit_sha,path:p} => {sha(commit_sha)?;path(p,false)?;},
        History {commit_sha,path:p,page:n} => {sha(commit_sha)?;if let Some(p)=p {path(p,false)?;}page(*n)?;},
        Archive {commit_sha,..} => sha(commit_sha)?,
        Changelog {from_sha,to_sha,version} => {sha(from_sha)?;sha(to_sha)?;if version.is_empty() || version.len()>128 || version.chars().any(char::is_control) {return Err(input("Use a bounded changelog version."));}},
    }
    Ok(())
}
pub(crate) async fn repository(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<(String,String)> {
    let origin=client.origin();
    if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Repository read cancelled.".into()));}
    if context.repository.origin!=origin.id || context.origin_revision!=origin.revision || context.ca_policy!=origin.ca_policy || context.repository.id.provider()!=origin.provider {
        return Err(ForgeError::Conflict("Repository account or deployment context changed.".into()));
    }
    // Account services reject foreign accounts/generations here, before any provider request.
    if client.native_account_evidence(context)?.is_none() {return Err(ForgeError::PermissionDenied("Repository reads require the selected native account, not a public or unbound client.".into()));}
    let selected=crate::origins::resolve_repository(client,crate::origins::RepositorySelector::Stable(context.repository.id.clone()),cancel).await?.repository;
    if selected.repository!=context.repository {return Err(ForgeError::Conflict("Stable repository identity changed.".into()));}
    let api=match &context.repository.id {
        StableRepositoryId::Gitlab {project_id}=>format!("projects/{project_id}"),
        StableRepositoryId::Github {..}=>{let (owner,name)=selected.path.split_once('/').filter(|(_,name)| !name.contains('/')).ok_or_else(||invalid("Invalid GitHub repository path."))?;format!("repos/{}/{}",enc(owner),enc(name))},
    };
    Ok((api,selected.web_url))
}
pub(crate) async fn blocking<T:Send+'static>(cancel:&CancellationToken,work:impl FnOnce()->Result<T>+Send+'static)->Result<T> {
    let cancel=cancel.clone();
    tokio::task::spawn_blocking(move || {
        if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Repository worker cancelled.".into()));}
        let value=work()?;
        if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Repository worker cancelled.".into()));}
        Ok(value)
    }).await.map_err(|_|invalid("Repository worker stopped."))?
}
async fn get(client: &(impl ForgeRequester+?Sized), request: ApiRequest, cancel: &CancellationToken) -> Result<Value> {
    let response=client.request(request,cancel).await?;
    if response.status!=200 || response.truncation.is_some() {return Err(invalid("Repository read needs a complete response."));}
    blocking(cancel,move ||response.json()).await
}
fn request(api: &str, suffix: &str, query: Vec<(String,String)>) -> ApiRequest {
    let mut r=ApiRequest::get(format!("{api}/{suffix}"));r.query=query;r.max_bytes=1024*1024;r
}
fn query(k: &str, v: &str) -> Vec<(String,String)> {vec![(k.into(),v.into())]}
fn checked_sha(v: &Value, field: &str) -> Result<String> {let s=text(v,field)?;sha(s)?;Ok(s.into())}
async fn github_tree(client: &(impl ForgeRequester+?Sized), api: &str, commit: &str, directory: &str, cancel: &CancellationToken) -> Result<(Vec<Value>,bool)> {
    let commit_value=get(client,request(api,&format!("git/commits/{commit}"),vec![]),cancel).await?;
    if text(&commit_value,"sha")?!=commit {return Err(ForgeError::Conflict("Commit identity changed.".into()));}
    let mut tree=checked_sha(&commit_value["tree"],"sha")?;
    for component in directory.split('/').filter(|p| !p.is_empty()) {
        let value=get(client,request(api,&format!("git/trees/{tree}"),vec![]),cancel).await?;
        if text(&value,"sha")?!=tree {return Err(ForgeError::Conflict("Tree identity changed.".into()));}
        if value["truncated"].as_bool()!=Some(false) {return Err(invalid("Repository tree is incomplete; narrow the requested directory."));}
        let entries=value["tree"].as_array().ok_or_else(||invalid("Tree has no entries."))?;
        let entry=entries.iter().find(|e| e["path"].as_str()==Some(component) && e["type"].as_str()==Some("tree")).ok_or_else(||ForgeError::NotFound("Repository directory does not exist.".into()))?;
        tree=checked_sha(entry,"sha")?;
    }
    let mut value=get(client,request(api,&format!("git/trees/{tree}"),vec![]),cancel).await?;
    if text(&value,"sha")?!=tree {return Err(ForgeError::Conflict("Tree identity changed.".into()));}
    let truncated=value["truncated"].as_bool().ok_or_else(||invalid("Tree completeness is unknown."))?;
    let entries=value["tree"].as_array_mut().map(std::mem::take).ok_or_else(||invalid("Tree has no entries."))?;
    Ok((entries,truncated))
}
fn entry(v: &Value, github: bool, directory: &str) -> Result<ForgeRepositoryEntry> {
    let p=text(v,"path")?;
    let full=if github && !directory.is_empty() {format!("{directory}/{p}")} else {p.into()};path(&full,false)?;
    let kind=match text(v,"mode")? {"040000"|"40000"=>ForgeRepositoryEntryKind::Directory,"120000"=>ForgeRepositoryEntryKind::Symlink,"160000"=>ForgeRepositoryEntryKind::Submodule,"100644"|"100755"=>ForgeRepositoryEntryKind::File,_=>return Err(invalid("Unknown repository entry mode."))};
    Ok(ForgeRepositoryEntry {path:full,object_sha:checked_sha(v,if github {"sha"}else{"id"})?,kind,size:v["size"].as_u64()})
}
fn bytes(content: &str, size: u64) -> Result<Vec<u8>> {
    if size>FILE_MAX as u64 || content.len()>FILE_MAX*2 {return Err(invalid("File exceeds the 512 KiB content limit."));}
    let compact: String=content.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let data=STANDARD.decode(compact).map_err(|_|invalid("File has invalid base64 content."))?;
    if data.len() as u64!=size {return Err(invalid("File content is incomplete."));}Ok(data)
}
fn digest(data: &[u8]) -> String {format!("{:x}",Sha256::digest(data))}
pub async fn read(client: &(impl ForgeRequester+?Sized), context: &ForgeCacheContext, read: &ForgeRepositoryContentRead, cancel: &CancellationToken) -> Result<ForgeRepositoryContentData> {
    use ForgeRepositoryContentRead as R;use ForgeRepositoryContentValue as D;
    validate_read(read)?;
    if matches!(read,R::Changelog {..}) && client.origin().provider==ForgeKind::Github {return Err(ForgeError::Unsupported("GitHub has no GitLab changelog-generation endpoint.".into()));}
    let (api,web)=repository(client,context,cancel).await?;let github=client.origin().provider==ForgeKind::Github;
    let value=match read {
        R::ResolveRef {git_ref}=>{let v=get(client,request(&api,&format!("{}/{}",if github {"commits"}else{"repository/commits"},enc(git_ref)),vec![]),cancel).await?;D::Ref {git_ref:git_ref.clone(),commit_sha:checked_sha(&v,if github {"sha"}else{"id"})?}},
        R::Directory {commit_sha,path:p,page:n}=>{
            let (items,next_page,truncated)=if github {
                let (values,incomplete)=github_tree(client,&api,commit_sha,p,cancel).await?;
                let start=(*n as usize-1)*50;
                let items=values.iter().skip(start).take(50).map(|v|entry(v,true,p)).collect::<Result<Vec<_>>>()?;
                let more=values.len()>start+50; (items,if more && *n<20 {Some(n+1)}else{None},incomplete || (more && *n==20))
            } else {
                let mut q=query("ref",commit_sha);q.push(("path".into(),p.clone()));q.push(("recursive".into(),"false".into()));
                let page=request_rest_page::<Value>(client,request(&api,"repository/tree",q),"",*n,50,cancel).await?;
                (page.items.iter().map(|v|entry(v,false,p)).collect::<Result<Vec<_>>>()?,page.next_page,page.truncated)
            };
            D::Directory {commit_sha:commit_sha.clone(),path:p.clone(),items,next_page,truncated}
        },
        R::File {commit_sha,path:p}=>{
            let v=if github {
                let (directory,name)=p.rsplit_once('/').unwrap_or(("",p.as_str()));let (entries,incomplete)=github_tree(client,&api,commit_sha,directory,cancel).await?;
                let selected=entries.iter().find(|e|e["path"].as_str()==Some(name)).ok_or_else(||if incomplete {invalid("Incomplete tree cannot resolve the file.")}else{ForgeError::NotFound("Repository file does not exist.".into())})?;
                if !matches!(selected["mode"].as_str(),Some("100644"|"100755")) {return Err(input("File reads do not follow symlinks or submodules."));}
                let blob=checked_sha(selected,"sha")?;let v=get(client,request(&api,&format!("git/blobs/{blob}"),vec![]),cancel).await?;
                if text(&v,"sha")?!=blob {return Err(ForgeError::Conflict("Blob identity changed.".into()));}v
            }else {get(client,request(&api,&format!("repository/files/{}",enc(p)),query("ref",commit_sha)),cancel).await?};
            if !github && (text(&v,"commit_id")?!=commit_sha || text(&v,"file_path")?!=p) {return Err(ForgeError::Conflict("File path or commit changed.".into()));}
            if text(&v,"encoding")?!="base64" {return Err(invalid("File encoding is unsupported."));}
            let commit_sha=commit_sha.clone();let p=p.clone();
            blocking(cancel,move || {
                let size=v["size"].as_u64().ok_or_else(||invalid("File size is missing."))?;let data=bytes(text(&v,"content")?,size)?;
                Ok::<_,ForgeError>(D::File {commit_sha,path:p,object_sha:checked_sha(&v,if github {"sha"}else{"blob_id"})?,size,encoding:"base64".into(),content:STANDARD.encode(&data),sha256:digest(&data)})
            }).await?
        },
        R::History {commit_sha,path:p,page:n}=>{
            let mut q=query(if github {"sha"}else{"ref_name"},commit_sha);if let Some(p)=p {q.push(("path".into(),p.clone()));}
            let page=request_rest_page::<Value>(client,request(&api,if github {"commits"}else{"repository/commits"},q),"",*n,50,cancel).await?;
            let items=page.items.iter().map(|v|{
                let commit=if github {&v["commit"]}else{v};let hash=checked_sha(v,if github {"sha"}else{"id"})?;
                let parents=if github {v["parents"].as_array().ok_or_else(||invalid("Commit parents missing."))?.iter().map(|p|checked_sha(p,"sha")).collect::<Result<Vec<_>>>()?}else{v["parent_ids"].as_array().ok_or_else(||invalid("Commit parents missing."))?.iter().map(|p|{let s=p.as_str().ok_or_else(||invalid("Invalid parent SHA."))?;sha(s)?;Ok(s.into())}).collect::<Result<Vec<_>>>()?};
                let message=text(commit,"message")?.to_owned();if message.len()>128*1024 {return Err(invalid("Commit message exceeds bound."));}
                Ok(ForgeRepositoryCommit {sha:hash.clone(),parents,message,author_name:if github {text(&commit["author"],"name")?}else{text(commit,"author_name")?}.into(),authored_at:if github {text(&commit["author"],"date")?}else{text(commit,"authored_date")?}.into(),web_url:format!("{}/{}/{hash}",web.trim_end_matches('/'),if github {"commit"}else{"-/commit"})})
            }).collect::<Result<Vec<_>>>()?;
            D::History {commit_sha:commit_sha.clone(),path:p.clone(),items,next_page:page.next_page,truncated:page.truncated}
        },
        R::Archive {commit_sha,format}=>{
            let extension=match format {ForgeRepositoryArchiveFormat::Zip=>"zip",ForgeRepositoryArchiveFormat::TarGz=>"tar.gz"};
            let suffix=if github {format!("{}/{commit_sha}",if *format==ForgeRepositoryArchiveFormat::Zip {"zipball"}else{"tarball"})}else{format!("repository/archive.{extension}")};
            let mut r=request(&api,&suffix,if github {vec![]}else{query("sha",commit_sha)});r.max_bytes=ARCHIVE_MAX;
            let web_origin=url::Url::parse(&client.origin().web_base).map_err(|_|invalid("Invalid archive deployment URL."))?.origin().ascii_serialization();
            let mut allowed_origins=vec![web_origin];
            if github && client.origin().id.0=="https://github.com" {allowed_origins.push("https://codeload.github.com".into());}
            r.redirects=crate::transport::RedirectPolicy::SignedDownload {allowed_origins};
            let response=client.request(r,cancel).await?;if response.status!=200 || response.truncation.is_some() {return Err(invalid("Archive exceeds the 2 MiB limit or is incomplete."));}
            let data=response.body.into_bytes()?;if data.len()>ARCHIVE_MAX {return Err(invalid("Archive exceeds the 2 MiB limit."));}
            let commit_sha=commit_sha.clone();let format=*format;
            blocking(cancel,move || Ok(D::Archive {commit_sha,format,size:data.len() as u64,encoding:"base64".into(),sha256:digest(&data),content:STANDARD.encode(&data)})).await?
        },
        R::Changelog {from_sha,to_sha,version}=>{let v=get(client,request(&api,"repository/changelog",vec![("from".into(),from_sha.clone()),("to".into(),to_sha.clone()),("version".into(),version.clone())]),cancel).await?;let notes=text(&v,"notes")?;if notes.len()>512*1024 {return Err(invalid("Changelog exceeds 512 KiB."));}D::Changelog {from_sha:from_sha.clone(),to_sha:to_sha.clone(),version:version.clone(),notes:notes.into()}},
    };
    client.native_account_evidence(context)?;
    if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Repository read cancelled.".into()));}
    Ok(ForgeRepositoryContentData {context:context.clone(),value})
}
pub fn validate_data(context: &ForgeCacheContext, read: &ForgeRepositoryContentRead, data: &ForgeRepositoryContentData) -> Result<()> {
    validate_read(read)?;if &data.context!=context {return Err(ForgeError::Conflict("Cached content belongs to another account, repository or authorization generation.".into()));}
    use ForgeRepositoryContentRead as R;use ForgeRepositoryContentValue as D;
    let matches=match (read,&data.value) {
        (R::ResolveRef {git_ref:a},D::Ref {git_ref:b,commit_sha})=>{sha(commit_sha)?;a==b},
        (R::Directory {commit_sha:a,path:p,..},D::Directory {commit_sha:b,path:q,items,next_page,..})=>a==b && p==q && items.len()<=50 && next_page.is_none_or(|n|(2..=20).contains(&n)),
        (R::File {commit_sha:a,path:p},D::File {commit_sha:b,path:q,size,encoding,content,sha256,..})=>{let raw=bytes(content,*size)?;a==b && p==q && encoding=="base64" && digest(&raw)==*sha256},
        (R::History {commit_sha:a,path:p,..},D::History {commit_sha:b,path:q,items,next_page,..})=>a==b && p==q && items.len()<=50 && next_page.is_none_or(|n|(2..=20).contains(&n)),
        (R::Archive {commit_sha:a,format:f},D::Archive {commit_sha:b,format:g,size,encoding,content,sha256})=>{let raw=STANDARD.decode(content).map_err(|_|invalid("Cached archive encoding is invalid."))?;a==b && f==g && *size==raw.len() as u64 && raw.len()<=ARCHIVE_MAX && encoding=="base64" && digest(&raw)==*sha256},
        (R::Changelog {from_sha:a,to_sha:b,version:c},D::Changelog {from_sha:x,to_sha:y,version:z,notes})=>a==x && b==y && c==z && notes.len()<=512*1024,
        _=>false,
    };if !matches {return Err(ForgeError::Conflict("Cached repository content does not match this pinned request.".into()));}Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cancelled_cpu_work_does_not_run_after_admission() {
        use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
        let cancel=CancellationToken::new();cancel.cancel();
        let ran=Arc::new(AtomicBool::new(false));let work=ran.clone();
        let result=blocking(&cancel,move || {work.store(true,Ordering::SeqCst);Ok(())}).await;
        assert!(matches!(result,Err(ForgeError::Cancelled(_))));
        assert!(!ran.load(Ordering::SeqCst));
    }
}
