//! Selected-file issue uploads. Models can name captured selections, never file paths or bytes.
use noli_ui_api::*;
use serde_json::{Value,json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, issue_writes, mutations::{self,Reconciliation}, transport::{ApiRequest,ApiResponse,ForgeRequester,MutationMethod,NativeAccountEvidence,PageLimits,paginate_rest}};
type Result<T,E = ForgeError> = std::result::Result<T,E>;
fn input(s:&str)->ForgeError {ForgeError::Input(s.into())}
fn conflict(s:&str)->ForgeError {ForgeError::Conflict(s.into())}
fn id(v:&Value)->Result<String> {v.as_u64().filter(|n|*n>0).map(|n|n.to_string()).ok_or_else(||input("Missing native upload identity."))}
fn validate(op:&ForgeMutationIdentity)->Result<&ForgeIssueMutation> {
    let ForgeMutationPayload::Issue {mutation:mutation @ (ForgeIssueMutation::UploadAttachment {..}|ForgeIssueMutation::DeleteOwnAttachment {..})} = &op.payload else {return Err(input("Select a typed issue attachment operation."));};
    mutation.validate().map_err(input)?;
    if mutations::payload_digest(&op.payload)? != op.payload_digest || op.target.kind != ForgeResourceKind::Issue || op.actor.account != op.context.account || op.actor.origin != op.context.repository.origin || op.actor.authorization_generation != op.context.authorization_generation || op.actor.binding_generation != op.context.binding_generation || op.actor.user_id.is_empty() {return Err(input("Attachment authority or payload differs from its approval."));}
    Ok(mutation)
}
async fn inventory(client:&(impl ForgeRequester+?Sized),base:&str,cancel:&CancellationToken)->Result<Vec<Value>> {
    let page=paginate_rest(client,ApiRequest::get(format!("{base}/uploads")),"",PageLimits {max_pages:20,max_items:1000},cancel).await?;
    if page.truncation.is_some() {return Err(conflict("Project upload inventory exceeds its bound. No duplicate or deletion check can be completed."));}
    Ok(page.items)
}
fn github_host(origin:&ForgeOrigin)->Result<String> {
    let web=url::Url::parse(&origin.web_base).map_err(|_|input("Invalid GitHub deployment."))?;
    let host=web.host_str().ok_or_else(||input("Missing GitHub deployment host."))?;
    if web.scheme() != "https" || (host != "github.com" && !host.strip_suffix(".ghe.com").is_some_and(|tenant| !tenant.is_empty() && !tenant.contains('.'))) {
        return Err(ForgeError::Unsupported("Issue attachments are not supported on GitHub Enterprise Server. GitHub.com and ghe.com residency tenants are supported.".into()));
    }
    Ok(host.into())
}
async fn github_permission(client:&(impl ForgeRequester+?Sized),op:&ForgeMutationIdentity,cancel:&CancellationToken)->Result<()> {
    github_host(client.origin())?;
    let Some(NativeAccountEvidence::Verified(account)) = client.native_account_evidence(&op.context)? else {return Err(ForgeError::PermissionDenied("Attachment upload requires a verified native user credential, not an installation token or unknown credential type.".into()));};
    if account.id != op.context.account || account.user_id != op.actor.user_id || account.origin != op.context.repository.origin || account.authorization_generation != op.context.authorization_generation {return Err(conflict("Native attachment user authority changed."));}
    // Noli enrolls scoped tokens and App device user-to-server grants through GET /user.
    // App installation tokens cannot enroll as a native user account.
    let StableRepositoryId::Github {repository_id,node_id} = &op.context.repository.id else {return Err(input("Select a native GitHub repository."));};
    let request=ApiRequest::graphql_query("query NoliIssueAttachmentPermission($id: ID!) { node(id:$id) { ... on Repository { id databaseId viewerPermission } } }",json!({"id":node_id}),1)?;
    let value:Value=client.request(request,cancel).await?.json()?;
    if value["errors"].as_array().is_some_and(|v|!v.is_empty()) || value["data"]["node"]["id"].as_str() != Some(node_id) || id(&value["data"]["node"]["databaseId"])? != *repository_id {return Err(conflict("GitHub upload repository or permission evidence is incomplete."));}
    if !matches!(value["data"]["node"]["viewerPermission"].as_str(),Some("WRITE"|"MAINTAIN"|"ADMIN")) {return Err(ForgeError::PermissionDenied("Attaching files requires WRITE, MAINTAIN or ADMIN permission on this repository.".into()));}
    Ok(())
}
pub async fn prepare(client:&(impl ForgeRequester+?Sized),op:&ForgeMutationIdentity,selected_bytes:Option<bytes::Bytes>,cancel:&CancellationToken)->Result<ApiRequest> {
    let mutation=validate(op)?;
    let base=issue_writes::base(client,&op.context,cancel).await?;
    let value=issue_writes::current(client,&op.context,&base,&op.target,cancel).await?;
    if !matches!(&op.precondition,ForgeMutationPrecondition::UpdatedAt {value:expected} if value["updated_at"].as_str() == Some(expected)) {return Err(conflict("Issue changed before its attachment operation. Review and approve again."));}
    match mutation {
        ForgeIssueMutation::UploadAttachment {asset} => {
            let bytes=selected_bytes.ok_or_else(||input("The private selected attachment is unavailable."))?;
            let github=client.origin().provider == ForgeKind::Github;
            if github {
                github_permission(client,op,cancel).await?;
                if !["image/png","image/jpeg","image/gif","image/webp","video/mp4","video/webm","video/quicktime"].contains(&asset.content_type.as_str()) {return Err(ForgeError::Unsupported("GitHub issue attachments accept supported images or videos, not arbitrary release files.".into()));}
            }
            let asset=asset.clone();let repository_id=op.context.repository.id.provider_id().to_owned();
            tokio::task::spawn_blocking(move || if github {ApiRequest::github_issue_attachment_upload(&repository_id,&asset,bytes)} else {ApiRequest::gitlab_issue_attachment_upload(&repository_id,&asset,bytes)}).await.map_err(|_|input("Private attachment construction worker stopped."))?
        },
        ForgeIssueMutation::DeleteOwnAttachment {attachment_id,expected_sha256,confirmed:true} => {
            if client.origin().provider != ForgeKind::Gitlab {return Err(ForgeError::Unsupported("GitHub exposes no native user-attachment deletion endpoint. Noli never substitutes deleting a comment or a release asset.".into()));}
            let uploads=inventory(client,&base,cancel).await?;
            let mut matches=uploads.iter().filter(|v|id(&v["id"]).is_ok_and(|id|id == *attachment_id));
            let selected=matches.next().ok_or_else(||conflict("The selected project upload no longer exists."))?;
            if matches.next().is_some() {return Err(conflict("The upload identity is duplicated."));}
            if id(&selected["uploaded_by"]["id"])? != op.actor.user_id {return Err(ForgeError::PermissionDenied("Only uploads owned by the acting account can be deleted.".into()));}
            let size=selected["size"].as_u64().filter(|n|*n <= 32*1024*1024).ok_or_else(||input("Upload size exceeds its deletion verification bound."))?;
            let file=tokio::task::spawn_blocking(tempfile::NamedTempFile::new).await.map_err(|_|input("Upload verification worker stopped."))?.map_err(|_|input("Cannot create a private upload verification file."))?;
            let mut download=crate::transport::download::fetch(client,format!("{base}/uploads/{attachment_id}"),crate::transport::download::ByteSelection::Archive,file,cancel).await?;
            if download.receipt.status != 200 || download.receipt.truncated || download.receipt.bytes != size {return Err(conflict("Selected upload bytes changed or are incomplete."));}
            let digest=tokio::task::spawn_blocking(move ||crate::release_storage::file_digest(download.file.as_file_mut(),size)).await.map_err(|_|input("Upload verification worker stopped."))??;
            if digest != *expected_sha256 {return Err(conflict("Selected upload digest changed before deletion."));}
            Ok(ApiRequest::mutation(MutationMethod::Delete,format!("{base}/uploads/{attachment_id}"),None))
        },
        _ => Err(input("Confirm deletion of this exact owned upload.")),
    }
}
pub async fn reconcile(client:&(impl ForgeRequester+?Sized),op:&ForgeMutationIdentity,cancel:&CancellationToken)->Result<Reconciliation> {
    let mutation=validate(op)?;
    match mutation {
        ForgeIssueMutation::UploadAttachment {..} => Ok(Reconciliation::Unknown("The upload receipt is unavailable. No upload is replayed or guessed from a filename.".into())),
        ForgeIssueMutation::DeleteOwnAttachment {attachment_id,expected_sha256,..} => {
            if client.origin().provider != ForgeKind::Gitlab {return Err(ForgeError::Unsupported("GitHub exposes no native attachment deletion endpoint.".into()));}
            let base=issue_writes::base(client,&op.context,cancel).await?;
            if inventory(client,&base,cancel).await?.iter().any(|v|id(&v["id"]).is_ok_and(|id|id == *attachment_id)) {return Ok(Reconciliation::Unknown("Upload is still present. Deletion was not repeated.".into()));}
            Ok(Reconciliation::Acknowledged(ForgeMutationEvidence::Issue {evidence:ForgeIssueWriteEvidence::AttachmentDeleted {attachment_id:attachment_id.clone(),sha256:expected_sha256.clone()}}))
        },
        _ => Err(input("Select a typed attachment operation.")),
    }
}
pub fn receipt(origin:&ForgeOrigin,op:&ForgeMutationIdentity,response:&ApiResponse)->Result<Option<ForgeMutationEvidence>> {
    let ForgeIssueMutation::UploadAttachment {asset} = validate(op)? else {return Ok(None);};
    if !matches!(response.status,200|201) {return Err(input("Attachment upload requires a complete native creation receipt."));}
    let value:Value=response.json()?;
    let url=value["url"].as_str().ok_or_else(||input("Upload receipt has no asset URL."))?;
    let attachment=if origin.provider == ForgeKind::Gitlab {
        if !url.starts_with("/uploads/") || url.contains("..") || url.contains(['\r','\n','?','#']) || url.len() > 2048 {return Err(input("Invalid GitLab upload destination."));}
        let markdown=value["markdown"].as_str().filter(|s|s.contains(url) && s.len() <= 4096).ok_or_else(||input("Missing project upload Markdown."))?;
        ForgeIssueAttachment {id:id(&value["id"])?,url:url.into(),markdown:markdown.into(),name:asset.name.clone()}
    } else {
        let host=github_host(origin)?;
        let destination=url::Url::parse(url).map_err(|_|input("Invalid GitHub asset URL."))?;
        if destination.scheme() != "https" || destination.host_str() != Some(host.as_str()) || !destination.username().is_empty() || destination.password().is_some() || destination.query().is_some() || destination.fragment().is_some() {return Err(input("Asset URL leaves its selected GitHub deployment."));}
        let native=destination.path().strip_prefix("/user-attachments/assets/").filter(|s|!s.is_empty() && s.len() <= 128 && s.bytes().all(|b|b.is_ascii_alphanumeric() || b == b'-')).ok_or_else(||input("GitHub returned an invalid asset identity."))?;
        let markdown=if asset.content_type.starts_with("image/") {format!("![{}]({url})",asset.name)} else {url.into()};
        ForgeIssueAttachment {id:native.into(),url:url.into(),markdown,name:asset.name.clone()}
    };
    Ok(Some(ForgeMutationEvidence::Issue {evidence:ForgeIssueWriteEvidence::AttachmentUploaded {attachment,sha256:asset.sha256.clone()}}))
}
