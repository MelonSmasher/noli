//! Optional project avatars through the selected native repository actor.
use noli_ui_api::{ForgeCacheContext, ForgeKind, StableRepositoryId};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::{ApiRequest, ForgeRequester}};

fn project(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext) -> Result<String, ForgeError> {
    let origin = client.origin();
    crate::origins::validate_origin(origin)?;
    if context.repository.origin != origin.id || context.origin_revision != origin.revision || context.ca_policy != origin.ca_policy {
        return Err(ForgeError::Conflict("Avatar authorization context changed.".into()));
    }
    match &context.repository.id {
        StableRepositoryId::Gitlab { project_id } if origin.provider == ForgeKind::Gitlab => Ok(format!("projects/{}", crate::lookup::encode_component(project_id))),
        _ => Err(ForgeError::Unsupported("This provider has no project avatar endpoint.".into())),
    }
}

pub async fn repository_avatar(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext,
    cancel: &CancellationToken) -> Result<Option<String>, ForgeError> {
    let response = client.request(ApiRequest::get(project(client, context)?), cancel).await?;
    let value: serde_json::Value = response.json()?;
    let resolved = crate::origins::parse_repository_response(client.origin(),
        &crate::origins::RepositorySelector::Stable(context.repository.id.clone()), &value, 0)?;
    if resolved.repository.repository != context.repository { return Err(ForgeError::Conflict("Avatar belongs to another repository.".into())); }
    let avatar = value.get("avatar_url").filter(|value| !value.is_null()).map(|value| value.as_str()
        .ok_or_else(|| ForgeError::Failed("Invalid project avatar metadata.".into()))).transpose()?;
    Ok(avatar.filter(|value| !value.is_empty()).map(str::to_owned))
}

/// Avatar metadata is display-only. Its URL never becomes credential authority.
/// The fixed project endpoint uses the same native TLS, redirect and byte bounds.
pub async fn gitlab_avatar_bytes(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext,
    limit: usize, cancel: &CancellationToken) -> Result<Vec<u8>, ForgeError> {
    let mut request = ApiRequest::get(format!("{}/avatar", project(client, context)?));
    request.max_bytes = limit;
    let response = client.request(request, cancel).await?;
    if response.status != 200 || response.truncation.is_some() || response.body.bytes()?.len() > limit {
        return Err(ForgeError::Failed("Project avatar is incomplete or too large.".into()));
    }
    response.body.into_bytes()
}
