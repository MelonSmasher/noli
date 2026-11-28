//! Owner-side resolution of the model's write forms to one exact proposal before approval.
//! Numbers and branches are looked up in the selected repository only; approval, the
//! journal and the send carry the resolved native handle and payload.
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, origins::{resolve_repository, RepositorySelector}, resources::{resource_handle, resolve_review, ResourceFetch}, transport::{ApiRequest, ForgeRequester}};

type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(message: impl Into<String>) -> ForgeError { ForgeError::Input(message.into()) }
/// A missing number, branch or repository is the model's input, not a provider fault.
fn named(error: ForgeError, message: impl FnOnce() -> String) -> ForgeError {
    match error { ForgeError::NotFound(_) => input(message()), error => error }
}
fn enc(value: &str) -> String { percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string() }

/// Exact forms keep their handle and precondition; the number and branch forms are resolved here.
pub async fn resolve(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext,
    proposal: ForgeWriteToolProposal, cancel: &CancellationToken) -> Result<ForgeWriteProposal> {
    let ForgeWriteToolProposal { target, payload, precondition } = proposal;
    match payload {
        ForgeWriteToolPayload::Issue { mutation, number: Some(number) } => {
            if target.is_some() { return Err(input("Name the issue by `number` or by `target`, not both.")); }
            if matches!(mutation, ForgeIssueMutation::Create { .. }) || matches!(&mutation,ForgeIssueMutation::Gitlab {mutation} if mutation.creates()) { return Err(input("Issue creation takes no issue number.")); }
            let (target, current) = crate::issue_writes::resolve_issue(client, context, &number, cancel).await?;
            let precondition = precondition.unwrap_or_else(|| match &mutation {
                ForgeIssueMutation::Comment { .. } => ForgeMutationPrecondition::Metadata,
                ForgeIssueMutation::AddLabels { .. } | ForgeIssueMutation::RemoveLabel { .. } => ForgeMutationPrecondition::Labels { values: current.labels },
                ForgeIssueMutation::Assignees { .. } => ForgeMutationPrecondition::Assignees { values: current.assignees },
                _ => ForgeMutationPrecondition::UpdatedAt { value: current.updated_at },
            });
            Ok(ForgeWriteProposal { target, payload: ForgeMutationPayload::Issue { mutation }, precondition })
        },
        ForgeWriteToolPayload::Issue { mutation, number: None } => exact(target, ForgeMutationPayload::Issue { mutation }, precondition),
        ForgeWriteToolPayload::WorkItem { mutation } => exact(target, ForgeMutationPayload::WorkItem { mutation }, precondition),
        ForgeWriteToolPayload::Board { mutation } => exact(target, ForgeMutationPayload::Board { mutation }, precondition),
        ForgeWriteToolPayload::Metadata { mutation } => exact(target, ForgeMutationPayload::Metadata { mutation }, precondition),
        ForgeWriteToolPayload::Projects { operation } => exact(target, ForgeMutationPayload::Projects { operation }, precondition),
        // The precondition of a merge is always replaced by owner-captured protection and CI evidence.
        ForgeWriteToolPayload::Merge { number: Some(number), method, mode, action: None } => {
            if target.is_some() { return Err(input("Name the pull/merge request by `number` or by `target`, not both.")); }
            let fetched = resolve_review(client, context, &number, cancel).await
                .map_err(|error| named(error, || format!("No pull/merge request #{number} exists in this repository.")))?;
            let ResourceFetch::Modified { resource, .. } = fetched else { return Err(input("Review resolution returned no observation.")); };
            let ForgeResourceData::Review(review) = resource.data else { return Err(input("The number does not identify a pull/merge request.")); };
            let head_sha = review.head_sha.ok_or_else(|| input(format!("Pull/merge request #{number} has no head commit yet.")))?;
            Ok(ForgeWriteProposal { target: resource.handle, payload: ForgeMutationPayload::Merge { action: ForgeMergeAction {
                head_sha, target_ref: review.target_ref,
                method: method.unwrap_or(ForgeMergeMethod::Merge), mode: mode.unwrap_or(ForgeMergeMode::Merge),
            } }, precondition: precondition.unwrap_or(ForgeMutationPrecondition::Ci) })
        },
        ForgeWriteToolPayload::Merge { number: None, method: None, mode: None, action: Some(action) } =>
            exact(target, ForgeMutationPayload::Merge { action }, Some(precondition.unwrap_or(ForgeMutationPrecondition::Ci))),
        ForgeWriteToolPayload::Merge { .. } => Err(input("A merge takes either `number` (with optional `method` and `mode`) or an exact `action` with a review `target`.")),
        ForgeWriteToolPayload::CreateReview { title, body, source_branch, target_branch, draft, head_repository } => {
            let selected = resolve_repository(client, RepositorySelector::Stable(context.repository.id.clone()), cancel).await?.repository;
            if selected.repository != context.repository { return Err(ForgeError::Conflict("Resolved repository does not match the selected repository.".into())); }
            let head = match head_repository {
                None => selected.clone(),
                Some(id) => resolve_repository(client, RepositorySelector::Stable(id), cancel).await
                    .map_err(|error| named(error, || "The head repository does not exist or is not visible to this account.".into()))?.repository,
            };
            branch(client, &head, &source_branch, cancel).await?;
            branch(client, &selected, &target_branch, cancel).await?;
            let target = match target {
                Some(target) => target,
                None => {
                    let resource = match &selected.repository.id {
                        StableRepositoryId::Github { repository_id, node_id } => ForgeResourceId::Github { id: repository_id.clone(), node_id: Some(node_id.clone()), number: None },
                        StableRepositoryId::Gitlab { project_id } => ForgeResourceId::Gitlab { id: project_id.clone(), number: None },
                    };
                    resource_handle(client.origin(), &context.account, &selected.repository.id, ForgeResourceKind::Repository, resource, selected.web_url)?
                },
            };
            Ok(ForgeWriteProposal { target, payload: ForgeMutationPayload::CreateReview {
                title, body, head_repository: head.repository.id, head_ref: source_branch, base_ref: target_branch, draft,
            }, precondition: precondition.unwrap_or(ForgeMutationPrecondition::Create) })
        },
        ForgeWriteToolPayload::Review { action } => exact(target, ForgeMutationPayload::Review { action }, precondition),
        ForgeWriteToolPayload::Ci { action } => exact(target, ForgeMutationPayload::Ci { action }, precondition),
        ForgeWriteToolPayload::Release { operation } => exact(target, ForgeMutationPayload::Release { operation }, precondition),
        ForgeWriteToolPayload::Variables { operation } => {
            if precondition.as_ref().is_some_and(|value| *value != ForgeMutationPrecondition::Variables) {
                return Err(input("Variable writes require the variable precondition."));
            }
            let target = match target {
                Some(target) => target,
                None => {
                    let selected = resolve_repository(client, RepositorySelector::Stable(context.repository.id.clone()), cancel).await?.repository;
                    let resource = match &selected.repository.id {
                        StableRepositoryId::Github { repository_id, node_id } => ForgeResourceId::Github { id: repository_id.clone(), node_id: Some(node_id.clone()), number: None },
                        StableRepositoryId::Gitlab { project_id } => ForgeResourceId::Gitlab { id: project_id.clone(), number: None },
                    };
                    resource_handle(client.origin(), &context.account, &selected.repository.id, ForgeResourceKind::Repository, resource, selected.web_url)?
                },
            };
            Ok(ForgeWriteProposal { target, payload: ForgeMutationPayload::Variables { operation }, precondition: ForgeMutationPrecondition::Variables })
        },
        ForgeWriteToolPayload::RepositoryAdmin { operation } => {
            let selected = resolve_repository(client, RepositorySelector::Stable(context.repository.id.clone()), cancel).await?.repository;
            let resource = match &context.repository.id {
                StableRepositoryId::Github { repository_id, node_id } => ForgeResourceId::Github { id: repository_id.clone(), node_id: Some(node_id.clone()), number: None },
                StableRepositoryId::Gitlab { project_id } => ForgeResourceId::Gitlab { id: project_id.clone(), number: None },
            };
            let captured = resource_handle(client.origin(), &context.account, &context.repository.id, ForgeResourceKind::Repository, resource, selected.web_url)?;
            if target.as_ref().is_some_and(|target| !target.same_resource(&captured)) { return Err(input("Repository administration must target this thread's selected repository.")); }
            Ok(ForgeWriteProposal { target: captured, payload: ForgeMutationPayload::RepositoryAdmin { operation }, precondition: ForgeMutationPrecondition::Create })
        },
        ForgeWriteToolPayload::Distribution { operation } => exact(target, ForgeMutationPayload::Distribution { operation }, precondition),
        ForgeWriteToolPayload::Decompose { batch } => exact(target, ForgeMutationPayload::Decompose { batch }, precondition),
    }
}

fn exact(target: Option<ForgeResourceHandle>, payload: ForgeMutationPayload, precondition: Option<ForgeMutationPrecondition>) -> Result<ForgeWriteProposal> {
    let target = target.ok_or_else(|| input("This write needs the exact `target` handle from a scoped read, or a `number`."))?;
    let precondition = precondition.ok_or_else(|| input("This write needs its exact `precondition` from a scoped read."))?;
    Ok(ForgeWriteProposal { target, payload, precondition })
}

/// The branch must exist in that repository under exactly this name.
async fn branch(client: &(impl ForgeRequester + ?Sized), repository: &ForgeRepository, name: &str, cancel: &CancellationToken) -> Result<()> {
    if name.is_empty() || name.chars().any(char::is_control) { return Err(input("Branch names must be non-empty and printable.")); }
    let missing = || format!("No branch {name:?} exists in {}.", repository.path);
    let path = match &repository.repository.id {
        StableRepositoryId::Github { .. } => {
            let (owner, project) = repository.path.split_once('/').filter(|(_, project)| !project.contains('/')).ok_or_else(|| input("Invalid native GitHub repository path."))?;
            format!("repos/{}/{}/branches/{}", enc(owner), enc(project), enc(name))
        },
        StableRepositoryId::Gitlab { project_id } => format!("projects/{project_id}/repository/branches/{}", enc(name)),
    };
    let value = client.request(ApiRequest::get(path), cancel).await.map_err(|error| named(error, missing))?.json::<serde_json::Value>()?;
    if value["name"].as_str() != Some(name) { return Err(input(missing())); }
    Ok(())
}
