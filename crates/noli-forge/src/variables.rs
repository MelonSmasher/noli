//! Metadata-only CI variable adapters. Selected values exist only in private request bodies.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use noli_ui_api::*;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::{ApiRequest, ApiResponse, ForgeRequester, MutationMethod}};

type Result<T, E = ForgeError> = std::result::Result<T, E>;
const GITHUB_LIMIT: usize = 48 * 1024;
const GITLAB_LIMIT: usize = 10_000;
fn input(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn malformed() -> ForgeError { ForgeError::Failed("Variable provider metadata is incomplete or invalid.".into()) }
fn conflict() -> ForgeError { ForgeError::Conflict("Variable target or metadata changed; request a fresh approval.".into()) }
fn encode(value: &str) -> String {
    const COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    percent_encoding::utf8_percent_encode(value, COMPONENT).to_string()
}

/// Apply at the actual send boundary too: provider and transport messages can echo values.
/// Preserve error classification, never its provider-controlled diagnostic text.
pub fn sanitize_error(error: ForgeError) -> ForgeError {
    let message = "Variable provider request failed; private provider diagnostics were withheld.".to_owned();
    match error {
        ForgeError::Input(_) => ForgeError::Input(message),
        ForgeError::Auth(_) => ForgeError::Auth(message),
        ForgeError::PermissionDenied(_) => ForgeError::PermissionDenied(message),
        ForgeError::Unsupported(_) => ForgeError::Unsupported(message),
        ForgeError::Conflict(_) => ForgeError::Conflict(message),
        ForgeError::MergeState(state) => ForgeError::MergeState(state),
        ForgeError::UnknownOutcome(_) => ForgeError::UnknownOutcome(message),
        ForgeError::NotFound(_) => ForgeError::NotFound(message),
        ForgeError::RateLimited { retry_after_ms, .. } => ForgeError::RateLimited { message, retry_after_ms },
        ForgeError::Cancelled(_) => ForgeError::Cancelled(message),
        ForgeError::Failed(_) => ForgeError::Failed(message),
        ForgeError::Unavailable(_) => ForgeError::Unavailable(message),
    }
}
fn status(status: u16) -> ForgeError {
    sanitize_error(match status {
        401 => ForgeError::Auth(String::new()),
        403 => ForgeError::PermissionDenied(String::new()),
        404 => ForgeError::NotFound(String::new()),
        409 | 422 => ForgeError::Conflict(String::new()),
        429 => ForgeError::RateLimited { message: String::new(), retry_after_ms: None },
        _ => ForgeError::Failed(String::new()),
    })
}
async fn get(client: &(impl ForgeRequester + ?Sized), request: ApiRequest, cancel: &CancellationToken) -> Result<ApiResponse> {
    let response = client.request(request, cancel).await.map_err(sanitize_error)?;
    if response.status != 200 { return Err(status(response.status)); }
    if response.truncation.is_some() { return Err(malformed()); }
    Ok(response)
}
fn native_id(value: &Value) -> Result<String> {
    let id = match value { Value::Number(n) => n.as_u64().map(|n| n.to_string()), Value::String(s) => Some(s.clone()), _ => None }.ok_or_else(malformed)?;
    if id.is_empty() || id.len() > 20 || id.starts_with('0') || !id.bytes().all(|b| b.is_ascii_digit()) { return Err(malformed()); }
    Ok(id)
}
struct Root { base: String, github: bool, organization_id: Option<String> }
async fn root(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, scope: &ForgeVariableScope, cancel: &CancellationToken) -> Result<Root> {
    let origin = client.origin();
    if context.repository.origin != origin.id || context.origin_revision != origin.revision || context.ca_policy != origin.ca_policy || context.repository.id.provider() != origin.provider {
        return Err(conflict());
    }
    let github = origin.provider == ForgeKind::Github;
    if scope.provider() != origin.provider {
        return Err(input("Variable scope does not match the selected provider."));
    }
    let selector = crate::origins::RepositorySelector::Stable(context.repository.id.clone());
    let endpoint = crate::origins::repository_endpoint(origin.provider, &selector).map_err(sanitize_error)?;
    let response = get(client, ApiRequest::get(endpoint), cancel).await?;
    let value: Value = response.json().map_err(sanitize_error)?;
    let resolved = crate::origins::parse_repository_response(origin, &selector, &value, 0).map_err(sanitize_error)?;
    if resolved.repository.repository != context.repository { return Err(conflict()); }
    let organization_id = if let ForgeVariableScope::GithubOrganization { organization } = scope {
        let owner = value["owner"]["login"].as_str().ok_or_else(malformed)?;
        let path_owner = resolved.repository.path.split_once('/').map(|(owner, _)| owner).ok_or_else(malformed)?;
        if value["owner"]["type"].as_str() != Some("Organization") || !owner.eq_ignore_ascii_case(organization) || !path_owner.eq_ignore_ascii_case(owner) {
            return Err(ForgeError::PermissionDenied("Organization variables must belong to the selected repository's organization.".into()));
        }
        Some(native_id(&value["owner"]["id"])?)
    } else { None };
    let base = match scope {
        ForgeVariableScope::GitlabProject => format!("projects/{}", context.repository.id.provider_id()),
        ForgeVariableScope::GitlabInstance => {
            let user: Value = get(client, ApiRequest::get("user"), cancel).await?.json().map_err(sanitize_error)?;
            if user["is_admin"].as_bool() != Some(true) {
                return Err(ForgeError::PermissionDenied("Instance variables require the selected account to be an instance administrator.".into()));
            }
            "admin/ci".into()
        },
        ForgeVariableScope::GitlabGroup {group_id} => {
            // Start from the selected project's verified namespace and follow native parent IDs.
            // A caller-supplied group ID never establishes authority on its own.
            if value["namespace"]["kind"].as_str() != Some("group") { return Err(ForgeError::PermissionDenied("The selected project has no group namespace.".into())); }
            let mut current = native_id(&value["namespace"]["id"])?;
            let mut seen = std::collections::HashSet::new();
            let mut found = false;
            for _ in 0..32 {
                if !seen.insert(current.clone()) { return Err(malformed()); }
                let response = get(client, ApiRequest::get(format!("groups/{}", encode(&current))), cancel).await?;
                let group: Value = response.json().map_err(sanitize_error)?;
                if native_id(&group["id"])? != current { return Err(conflict()); }
                if &current == group_id { found = true; break; }
                if group.get("parent_id").is_none() { return Err(malformed()); }
                if group["parent_id"].is_null() { break; }
                current = native_id(&group["parent_id"])?;
            }
            if !found { return Err(ForgeError::PermissionDenied("Variable group is not the selected project's namespace or an ancestor.".into())); }
            format!("groups/{}", encode(group_id))
        },
        ForgeVariableScope::GithubOrganization { organization } => {
            // The native owner ID and type were bound to this repository above.
            format!("orgs/{}/actions", encode(organization))
        },
        ForgeVariableScope::GithubRepository | ForgeVariableScope::GithubEnvironment {..} => {
            let (owner, name) = resolved.repository.path.split_once('/').filter(|(_, name)| !name.contains('/')).ok_or_else(malformed)?;
            let base = format!("repos/{}/{}", encode(owner), encode(name));
            if let ForgeVariableScope::GithubEnvironment {environment} = scope { format!("{base}/environments/{}", encode(environment)) } else { format!("{base}/actions") }
        },
    };
    Ok(Root {base, github, organization_id})
}
fn collection(root: &Root, kind: ForgeVariableKind) -> String {
    format!("{}/{}", root.base, if root.github && kind == ForgeVariableKind::Secret {"secrets"} else {"variables"})
}
fn detail_request(root: &Root, target: &ForgeVariableTarget, environment_scope: Option<&str>) -> ApiRequest {
    let mut request = ApiRequest::get(format!("{}/{}", collection(root, target.kind), encode(&target.key)));
    if !root.github && !matches!(target.scope, ForgeVariableScope::GitlabInstance) {
        if let Some(scope) = environment_scope { request.query.push(("filter[environment_scope]".into(), scope.into())); }
    }
    request.max_bytes = 128 * 1024;
    request
}

// No `value` member and no Debug/Serialize implementation. Unknown fields, including
// provider-returned plaintext values, are discarded during deserialization.
#[derive(Deserialize)]
struct Metadata {
    key: Option<String>, name: Option<String>, protected: Option<bool>, masked: Option<bool>,
    hidden: Option<bool>, raw: Option<bool>, environment_scope: Option<String>, description: Option<String>,
    updated_at: Option<String>, visibility: Option<String>,
}
fn metadata(value: Metadata, scope: &ForgeVariableScope, kind: ForgeVariableKind, github: bool) -> Result<ForgeVariableMetadata> {
    let flags = if github {
        let visibility = if matches!(scope, ForgeVariableScope::GithubOrganization { .. }) {
            Some(match value.visibility.as_deref() {
                Some("all") => ForgeVariableVisibility::All,
                Some("private") => ForgeVariableVisibility::Private,
                Some("selected") => ForgeVariableVisibility::Selected,
                _ => return Err(malformed()),
            })
        } else { None };
        ForgeVariableFlags { protected: false, visibility, selected_repository_ids: Vec::new(), masked:false, hidden:false, raw:false, environment_scope:"*".into(), description:None }
    } else {
        ForgeVariableFlags { protected: value.protected.ok_or_else(malformed)?, visibility: None, selected_repository_ids: Vec::new(), masked:value.masked.ok_or_else(malformed)?, hidden:value.hidden.unwrap_or(false), raw:value.raw.ok_or_else(malformed)?, environment_scope:if matches!(scope, ForgeVariableScope::GitlabInstance) {"*".into()} else {value.environment_scope.ok_or_else(malformed)?}, description:value.description }
    };
    let target = ForgeVariableTarget {scope:scope.clone(), kind:if github {kind} else if flags.masked || flags.hidden {ForgeVariableKind::Secret} else {ForgeVariableKind::Variable}, key:if github {value.name} else {value.key}.ok_or_else(malformed)?};
    target.validate().map_err(|_| malformed())?;
    flags.validate_for(&target).map_err(|_| malformed())?;
    // Only actual timestamp/visibility metadata is accepted, never free-form provider diagnostics.
    let updated_at = value.updated_at.map(|stamp| {
        if stamp.len() > 64 || stamp.parse::<jiff::Timestamp>().is_err() { Err(malformed()) } else { Ok(stamp) }
    }).transpose()?;
    let visibility = value.visibility.map(|visibility| {
        if matches!(visibility.as_str(), "all" | "private" | "selected") { Ok(visibility) } else { Err(malformed()) }
    }).transpose()?;
    Ok(ForgeVariableMetadata {target, flags, updated_at, visibility})
}
async fn selected_repositories(client: &(impl ForgeRequester + ?Sized), root: &Root, item: &mut ForgeVariableMetadata, cancel: &CancellationToken) -> Result<()> {
    if item.flags.visibility != Some(ForgeVariableVisibility::Selected) { return Ok(()); }
    #[derive(Deserialize)]
    struct Repository { id: Value, owner: OrganizationOwner }
    #[derive(Deserialize)]
    struct Inventory { total_count: u64, repositories: Vec<Repository> }
    let mut request = ApiRequest::get(format!("{}/{}/repositories", collection(root,item.target.kind), encode(&item.target.key)));
    request.query = vec![("per_page".into(),"100".into()),("page".into(),"1".into())];
    request.max_bytes = 1024 * 1024;
    let response = get(client, request, cancel).await?;
    let inventory: Inventory = response.json().map_err(sanitize_error)?;
    if inventory.total_count > 100 || inventory.repositories.len() > 100 || response.headers.contains_key("link") || response.headers.get("x-next-page").is_some_and(|value| !value.as_bytes().is_empty()) {
        return Err(ForgeError::Unsupported("Organization repository selection exceeds one complete page of 100 repositories.".into()));
    }
    if inventory.total_count != inventory.repositories.len() as u64 { return Err(malformed()); }
    let mut ids = Vec::with_capacity(inventory.repositories.len());
    for repository in inventory.repositories {
        validate_owner(root, &item.target.scope, &repository.owner)?;
        ids.push(native_id(&repository.id)?);
    }
    ids.sort();
    item.flags.selected_repository_ids = ids;
    item.flags.validate_for(&item.target).map_err(|_|malformed())?;
    Ok(())
}

#[derive(Deserialize)]
struct OrganizationOwner { id: Value, login: String, #[serde(rename = "type")] kind: String }
fn validate_owner(root: &Root, scope: &ForgeVariableScope, owner: &OrganizationOwner) -> Result<()> {
    let ForgeVariableScope::GithubOrganization { organization } = scope else { return Err(conflict()); };
    if owner.kind != "Organization" || !owner.login.eq_ignore_ascii_case(organization) || root.organization_id.as_deref() != Some(native_id(&owner.id)?.as_str()) {
        return Err(ForgeError::PermissionDenied("Selected repository does not belong to the authorized organization.".into()));
    }
    Ok(())
}
async fn detail(client: &(impl ForgeRequester + ?Sized), root: &Root, target: &ForgeVariableTarget, environment_scope: Option<&str>, cancel: &CancellationToken) -> Result<ForgeVariableMetadata> {
    let response = get(client, detail_request(root, target, environment_scope), cancel).await?;
    let mut item = metadata(response.json().map_err(sanitize_error)?, &target.scope, target.kind, root.github)?;
    selected_repositories(client, root, &mut item, cancel).await?;
    let same_target = if root.github {
        item.target.scope == target.scope && item.target.kind == target.kind && item.target.key.eq_ignore_ascii_case(&target.key)
    } else { item.target.scope == target.scope && item.target.key == target.key };
    if !same_target || environment_scope.is_some_and(|scope| !root.github && scope != item.flags.environment_scope) { return Err(conflict()); }
    Ok(item)
}

pub async fn read(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, request: &ForgeVariableRead, cancel: &CancellationToken) -> Result<ForgeVariableData> {
    let (scope, kind) = match request {
        ForgeVariableRead::List {scope, kind, page} => {
            if !(1..=100).contains(page) { return Err(input("Variable page must be between 1 and 100.")); }
            // Validate scope even for an empty result.
            ForgeVariableTarget {scope:scope.clone(), kind:*kind, key:"NOLI_VALIDATION".into()}.validate().map_err(input)?;
            (scope, *kind)
        },
        ForgeVariableRead::Get {target, environment_scope} => {
            target.validate().map_err(input)?;
            if let Some(scope) = environment_scope {
                if target.scope.provider() == ForgeKind::Github || matches!(target.scope, ForgeVariableScope::GitlabInstance) || scope.is_empty() || scope.len() > 255 || scope.chars().any(char::is_control) {
                    return Err(input("Environment filters require a bounded GitLab environment scope."));
                }
            }
            (&target.scope, target.kind)
        },
    };
    let root = root(client, context, scope, cancel).await?;
    match request {
        ForgeVariableRead::Get {target, environment_scope} => Ok(ForgeVariableData::Detail(detail(client, &root, target, environment_scope.as_deref(), cancel).await?)),
        ForgeVariableRead::List {page, ..} => {
            let pointer = if !root.github {""} else if kind == ForgeVariableKind::Secret {"/secrets"} else {"/variables"};
            let page_size = if matches!(scope, ForgeVariableScope::GithubOrganization { .. }) && kind == ForgeVariableKind::Variable {30} else {50};
            let result = crate::transport::request_rest_page_with_limits::<Metadata>(client, ApiRequest::get(collection(&root, kind)), pointer, *page, page_size, 100, cancel).await.map_err(sanitize_error)?;
            if result.truncated { return Err(ForgeError::Unsupported("Variable inventory exceeds the bounded metadata read.".into())); }
            let mut items = Vec::with_capacity(result.items.len());
            for value in result.items {
                let mut item = metadata(value, scope, kind, root.github)?;
                if item.target.kind == kind {
                    // GitHub omits selected IDs from inventory metadata. Resolve only
                    // selected entries through their fixed native metadata endpoint.
                    selected_repositories(client, &root, &mut item, cancel).await?;
                    items.push(item);
                }
            }
            Ok(ForgeVariableData::List {items, next_page:result.next_page})
        },
    }
}

async fn checked(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, operation: &ForgeVariableWrite, cancel: &CancellationToken) -> Result<Root> {
    operation.validate().map_err(input)?;
    let target = operation.target();
    let root = root(client, context, &target.scope, cancel).await?;
    if matches!(target.scope, ForgeVariableScope::GithubOrganization { .. }) && !matches!(operation, ForgeVariableWrite::Delete { .. }) {
        for id in &operation.flags().selected_repository_ids {
            if id.is_empty() || id.len() > 20 || id.starts_with('0') || !id.bytes().all(|byte| byte.is_ascii_digit()) { return Err(input("Selected repositories require canonical native IDs.")); }
            #[derive(Deserialize)]
            struct Repository { id: Value, owner: OrganizationOwner }
            let repository: Repository = get(client, ApiRequest::get(format!("repositories/{}", encode(id))), cancel).await?.json().map_err(sanitize_error)?;
            if native_id(&repository.id)? != *id { return Err(conflict()); }
            validate_owner(&root, &target.scope, &repository.owner)?;
        }
    }
    let existing = detail(client, &root, target, Some(&operation.flags().environment_scope), cancel).await;
    match (operation, existing) {
        (ForgeVariableWrite::Create {..}, Err(ForgeError::NotFound(_))) => {},
        (ForgeVariableWrite::Create {..}, Ok(_)) => return Err(conflict()),
        (ForgeVariableWrite::Update {..} | ForgeVariableWrite::Delete {..}, Ok(current)) => {
            // Environment scope identifies a GitLab variable; flags are the approved
            // replacement on update, but the exact observed flags on delete.
            if matches!(operation, ForgeVariableWrite::Delete {..}) && current.flags != *operation.flags() { return Err(conflict()); }
            if !root.github && current.flags.hidden != operation.flags().hidden { return Err(input("GitLab hidden state is immutable; create a new variable instead.")); }
        },
        (_, Err(error)) => return Err(error),
    }
    Ok(root)
}
/// Rechecks final-send authority without re-encrypting or touching selected plaintext.
pub async fn preflight(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, operation: &ForgeVariableWrite, cancel: &CancellationToken) -> Result<()> {
    checked(client, context, operation, cancel).await.map(|_| ())
}
/// Produces one private request; only the approval-bound dispatcher may send it.
pub async fn prepare(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, operation: &ForgeVariableWrite, value: Option<&[u8]>, cancel: &CancellationToken) -> Result<ApiRequest> {
    operation.validate().map_err(input)?;
    let github = operation.target().scope.provider() == ForgeKind::Github;
    let value = match operation {
        ForgeVariableWrite::Delete {..} => {
            if value.is_some() { return Err(input("Deletion cannot contain a selected value.")); }
            None
        },
        _ => {
            let value = value.ok_or_else(|| input("Select a local file for this variable operation."))?;
            if value.len() > if github {GITHUB_LIMIT} else {GITLAB_LIMIT * 4} { return Err(input("Selected variable file exceeds the provider limit.")); }
            let value = std::str::from_utf8(value).map_err(|_| input("Selected variable file must be UTF-8."))?;
            if !github && value.chars().count() > GITLAB_LIMIT { return Err(input("GitLab variable values cannot exceed 10,000 characters.")); }
            if value.contains('\0') { return Err(input("Selected variable file contains a NUL byte.")); }
            Some(value)
        },
    };
    let root = checked(client, context, operation, cancel).await?;
    let target = operation.target();
    let flags = operation.flags();
    let create = matches!(operation, ForgeVariableWrite::Create {..});
    let delete = matches!(operation, ForgeVariableWrite::Delete {..});
    let path = if create && (!github || target.kind == ForgeVariableKind::Variable) {collection(&root, target.kind)} else {format!("{}/{}", collection(&root, target.kind), encode(&target.key))};
    let mut body = if delete {None} else if github && target.kind == ForgeVariableKind::Secret {
        let response = get(client, ApiRequest::get(format!("{}/public-key", collection(&root, target.kind))), cancel).await?;
        #[derive(Deserialize)]
        struct PublicKey {key_id:String, key:String}
        let key: PublicKey = response.json().map_err(sanitize_error)?;
        if key.key_id.is_empty() || key.key_id.len() > 128 || !key.key_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') || key.key.len() > 128 { return Err(malformed()); }
        let bytes = STANDARD.decode(key.key).map_err(|_| malformed())?;
        let key_bytes: [u8; 32] = bytes.try_into().map_err(|_| malformed())?;
        let public = crypto_box::PublicKey::from(key_bytes);
        let encrypted = public.seal(&mut crypto_box::aead::OsRng, value.ok_or_else(malformed)?.as_bytes()).map_err(|_| malformed())?;
        Some(json!({"key_id":key.key_id, "encrypted_value":STANDARD.encode(encrypted)}))
    } else if github {
        Some(json!({"name":target.key, "value":value.ok_or_else(malformed)?}))
    } else {
        let mut body = json!({"key":target.key, "value":value.ok_or_else(malformed)?, "protected":flags.protected, "masked":flags.masked, "raw":flags.raw, "environment_scope":flags.environment_scope, "description":flags.description});
        if matches!(target.scope, ForgeVariableScope::GitlabInstance) { body.as_object_mut().ok_or_else(malformed)?.remove("environment_scope"); }
        // `hidden` is response metadata; creation uses masked_and_hidden and
        // GitLab cannot change hidden state on update. Omit variable_type so an
        // existing file variable is not silently converted to an env_var.
        if create && flags.hidden { body["masked_and_hidden"] = json!(true); }
        Some(body)
    };
    if let Some(body) = body.as_mut() {
        if matches!(target.scope, ForgeVariableScope::GithubOrganization { .. }) {
            body["visibility"] = serde_json::to_value(flags.visibility.ok_or_else(malformed)?).map_err(|_| malformed())?;
            if flags.visibility == Some(ForgeVariableVisibility::Selected) {
                let ids = flags.selected_repository_ids.iter().map(|id| id.parse::<u64>().map_err(|_| malformed())).collect::<Result<Vec<_>>>()?;
                body["selected_repository_ids"] = json!(ids);
            }
        }
    }
    let method = if delete {MutationMethod::Delete} else if github && target.kind == ForgeVariableKind::Secret {MutationMethod::Put} else if create {MutationMethod::Post} else if github {MutationMethod::Patch} else {MutationMethod::Put};
    let mut request = ApiRequest::mutation(method, path, body.map(|body| serde_json::to_vec(&body).map_err(|_| malformed())).transpose()?);
    if !github && !create && !matches!(target.scope, ForgeVariableScope::GitlabInstance) { request.query.push(("filter[environment_scope]".into(), flags.environment_scope.clone())); }
    request.max_bytes = 128 * 1024;
    Ok(request)
}

/// Receipts are target-only. A provider mutation body may contain plaintext and
/// is deliberately never decoded, serialized, logged, or included in evidence.
pub fn receipt(operation: &ForgeVariableWrite, response: &ApiResponse) -> Result<ForgeMutationEvidence> {
    operation.validate().map_err(input)?;
    let github = operation.target().scope.provider() == ForgeKind::Github;
    let expected = match operation {
        ForgeVariableWrite::Delete {..} => 204,
        ForgeVariableWrite::Create {..} => 201,
        ForgeVariableWrite::Update {..} if github => 204,
        ForgeVariableWrite::Update {..} => 200,
    };
    if response.status != expected || response.truncation.is_some() { return Err(status(response.status)); }
    Ok(ForgeMutationEvidence::Variable {target:operation.target().clone()})
}
