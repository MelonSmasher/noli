//! Typed native writes and read-only reconciliation. No operation is replayed here.
use crate::{
    ForgeError,
    transport::{ApiRequest, ForgeRequester, MutationMethod, PageLimits, paginate_rest},
};
use noli_ui_api::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
type Result<T, E = ForgeError> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Reconciliation {
    Acknowledged(ForgeMutationEvidence),
    Conflict(String),
    Unknown(String),
}
/// Opaque send intent constructed only after typed identity and precondition checks.
pub struct PreparedMutation {
    request: ApiRequest,
    sensitive: bool,
}
impl PreparedMutation {
    pub fn into_request(self) -> ApiRequest {
        self.request
    }
}
fn input(message: &str) -> ForgeError {
    ForgeError::Input(message.into())
}
fn conflict(message: &str) -> ForgeError {
    ForgeError::Conflict(message.into())
}
fn unknown(message: &str) -> Reconciliation {
    Reconciliation::Unknown(message.into())
}
fn enc(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}
fn decimal(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 40
        && !value.starts_with('0')
        && value.bytes().all(|c| c.is_ascii_digit())
}
fn native_integer(value: &str) -> Result<u64> {
    if !decimal(value) {
        return Err(input("Native IDs must be positive decimal integers."));
    }
    value
        .parse()
        .map_err(|_| input("Native ID exceeds the provider's unsigned 64-bit integer range."))
}
fn native_id(value: &Value) -> Option<String> {
    value
        .as_u64()
        .filter(|id| *id > 0)
        .map(|id| id.to_string())
        .or_else(|| {
            value
                .as_str()
                .filter(|id| decimal(id))
                .and_then(|id| id.parse::<u64>().ok())
                .map(|id| id.to_string())
        })
}
fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}
fn sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn sorted(values: &[String]) -> Vec<String> {
    let mut values = values.to_vec();
    values.sort();
    values.dedup();
    values
}
pub fn canonical_payload(mut payload: ForgeMutationPayload) -> Result<ForgeMutationPayload> {
    match &mut payload {
        ForgeMutationPayload::Issue { mutation } => {
            match mutation {
                ForgeIssueMutation::AddLabels { labels } => {
                    labels.sort();
                    labels.dedup();
                }
                ForgeIssueMutation::Assignees { users } => {
                    users.sort();
                    users.dedup();
                }
                ForgeIssueMutation::Gitlab {
                    mutation:
                        ForgeGitlabIssueMutation::Create { fields, .. }
                        | ForgeGitlabIssueMutation::Update { fields, .. },
                } => {
                    if let Some(labels) = &mut fields.labels {
                        labels.sort();
                        labels.dedup();
                    }
                    if let Some(users) = &mut fields.assignee_ids {
                        users.sort();
                        users.dedup();
                    }
                }
                _ => {}
            }
            mutation.validate().map_err(input)?;
        }
        ForgeMutationPayload::Board { mutation } => mutation.validate().map_err(input)?,
        ForgeMutationPayload::Metadata { mutation } => mutation.validate().map_err(input)?,
        ForgeMutationPayload::Projects { operation } => operation.validate().map_err(input)?,
        ForgeMutationPayload::RepositoryAdmin { operation } => {
            operation.validate().map_err(input)?
        }
        ForgeMutationPayload::WorkItem { mutation } => mutation.validate().map_err(input)?,
        ForgeMutationPayload::Review { action } => {
            *action = crate::reviews::canonical_action(action.clone())?;
        }
        ForgeMutationPayload::Variables { operation } => operation.validate().map_err(input)?,
        ForgeMutationPayload::Decompose { batch } => batch.validate().map_err(input)?,
        ForgeMutationPayload::SetLabels { labels } => {
            labels.sort();
            labels.dedup();
        }
        ForgeMutationPayload::SetAssignees { users } => {
            users.sort();
            users.dedup();
        }
        _ => {}
    }
    let encoded = serde_json::to_vec(&payload).map_err(|_| input("Invalid mutation payload."))?;
    if encoded.len() > 256 * 1024 {
        return Err(input("Mutation payload exceeds 256 KiB."));
    }
    Ok(payload)
}
pub fn payload_digest(payload: &ForgeMutationPayload) -> Result<String> {
    if let ForgeMutationPayload::Review { action } = payload {
        if crate::reviews::canonical_action(action.clone())? != *action {
            return Err(input("Review action must be canonical."));
        }
    }
    if let ForgeMutationPayload::Variables { operation } = payload {
        operation.validate().map_err(input)?;
    }
    let values = match payload {
        ForgeMutationPayload::SetLabels { labels } => Some(labels),
        ForgeMutationPayload::SetAssignees { users } => Some(users),
        _ => None,
    };
    if values.is_some_and(|v| v.windows(2).any(|p| p[0] >= p[1])) {
        return Err(input("Set payload must be canonically sorted and unique."));
    }
    let bytes = serde_json::to_vec(payload).map_err(|_| input("Invalid mutation payload."))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
pub fn marker(identity: &ForgeMutationIdentity) -> String {
    format!(
        "<!-- noli-op:{}:{} -->",
        identity.operation_id, identity.payload_digest
    )
}
fn marked(body: &str, identity: &ForgeMutationIdentity) -> String {
    format!("{body}\n\n{}", marker(identity))
}

fn validate(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity) -> Result<()> {
    crate::resources::validate_handle(client.origin(), &op.context, &op.target)?;
    if op.actor.origin != op.target.origin
        || op.actor.account != op.target.account
        || op.actor.user_id.is_empty()
        || op.actor.authorization_generation != op.context.authorization_generation
        || op.actor.binding_generation != op.context.binding_generation
        || op.payload_digest != payload_digest(&op.payload)?
        || op.operation_id.len() != 36
        || !op
            .operation_id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        return Err(input(
            "Mutation identity or payload digest does not match its captured authority.",
        ));
    }
    use ForgeMutationPayload::*;
    let kind = op.target.kind;
    let valid = match &op.payload {
        Issue { mutation } => {
            mutation.validate().is_ok()
                && matches!(
                    kind,
                    ForgeResourceKind::Repository | ForgeResourceKind::Issue
                )
        }
        WorkItem { mutation } => {
            mutation.validate().is_ok()
                && op.target.repository.provider() == ForgeKind::Gitlab
                && matches!(
                    kind,
                    ForgeResourceKind::Repository | ForgeResourceKind::WorkItem
                )
        }
        Board { mutation } => {
            mutation.validate().is_ok()
                && match mutation {
                    ForgeBoardMutation::ProjectField { .. } => {
                        kind == ForgeResourceKind::ProjectItem
                            && op.target.repository.provider() == ForgeKind::Github
                    }
                    ForgeBoardMutation::Move { .. } => {
                        kind == ForgeResourceKind::Issue
                            && op.target.repository.provider() == ForgeKind::Gitlab
                    }
                }
        }
        Metadata { mutation } => {
            kind == ForgeResourceKind::Repository && mutation.validate().is_ok()
        }
        Projects { operation } => {
            kind == ForgeResourceKind::Repository && operation.validate().is_ok()
        }
        Review { action } => {
            kind == ForgeResourceKind::Review
                && crate::reviews::canonical_action(action.clone())? == *action
        }
        Release { operation } => {
            kind == ForgeResourceKind::Repository
                && crate::releases::validate_write(operation).is_ok()
        }
        Variables { operation } => {
            kind == ForgeResourceKind::Repository
                && operation.validate().is_ok()
                && operation.target().validate_for(&op.context).is_ok()
                && matches!(op.precondition, ForgeMutationPrecondition::Variables)
        }
        RepositoryAdmin { operation } => {
            kind == ForgeResourceKind::Repository && operation.validate().is_ok()
        }
        Distribution { operation } => {
            kind == ForgeResourceKind::Repository
                && crate::distribution::validate_write(operation).is_ok()
        }
        Decompose { batch } => kind == ForgeResourceKind::Issue && batch.validate().is_ok(),
        Comment { body } => {
            matches!(kind, ForgeResourceKind::Issue | ForgeResourceKind::Review)
                && !body.contains("noli-op:")
        }
        CreateIssue { body, title } => {
            kind == ForgeResourceKind::Repository && !title.is_empty() && !body.contains("noli-op:")
        }
        CreateReview {
            body,
            title,
            head_ref,
            base_ref,
            head_repository,
            ..
        } => {
            kind == ForgeResourceKind::Repository
                && !body.contains("noli-op:")
                && !title.is_empty()
                && !head_ref.is_empty()
                && !base_ref.is_empty()
                && head_repository.provider() == op.target.repository.provider()
        }
        SetLabels { labels } => {
            matches!(kind, ForgeResourceKind::Issue | ForgeResourceKind::Review)
                && labels.iter().all(|v| !v.is_empty() && !v.contains(','))
        }
        SetAssignees { users } => {
            matches!(kind, ForgeResourceKind::Issue | ForgeResourceKind::Review)
                && users.iter().all(|v| !v.is_empty())
        }
        SetFields { title, body } => {
            matches!(kind, ForgeResourceKind::Issue | ForgeResourceKind::Review)
                && (title.is_some() || body.is_some())
        }
        Merge { action } => {
            kind == ForgeResourceKind::Review
                && sha(&action.head_sha)
                && !action.target_ref.is_empty()
        }
        Ci {
            action: ForgeCiAction::DeleteCache { cache },
        } => kind == ForgeResourceKind::Repository && op.target.same_resource(&cache.repository),
        Ci { action } => action.job().map_or_else(
            || {
                action
                    .run()
                    .map_or(kind == ForgeResourceKind::Repository, |run| {
                        op.target.same_resource(&run.handle)
                    })
            },
            |job| op.target.same_resource(&job.handle),
        ),
    };
    if !valid {
        return Err(input(
            "Mutation payload is not valid for this typed target.",
        ));
    }
    Ok(())
}

/// Distribution writes retain common handle, actor, digest and revision validation,
/// including host-owned package-manager invocations that have no HTTP send intent.
pub fn validate_distribution_identity(
    client: &(impl ForgeRequester + ?Sized),
    op: &ForgeMutationIdentity,
) -> Result<()> {
    validate(client, op)?;
    if !matches!(
        (&op.payload, &op.precondition),
        (
            ForgeMutationPayload::Distribution { .. },
            ForgeMutationPrecondition::Distribution
        )
    ) {
        return Err(input(
            "Distribution writes require their exact typed precondition.",
        ));
    }
    Ok(())
}
async fn base(
    client: &(impl ForgeRequester + ?Sized),
    op: &ForgeMutationIdentity,
    cancel: &CancellationToken,
) -> Result<String> {
    validate(client, op)?;
    match &op.target.repository {
        StableRepositoryId::Gitlab { project_id } if decimal(project_id) => {
            Ok(format!("projects/{project_id}"))
        }
        StableRepositoryId::Github { .. } => {
            let resolved = crate::origins::resolve_repository(
                client,
                crate::origins::RepositorySelector::Stable(op.target.repository.clone()),
                cancel,
            )
            .await?;
            if resolved.repository.repository != op.target.repository_ref() {
                return Err(conflict(
                    "Stable repository changed during mutation resolution.",
                ));
            }
            let (owner, name) = resolved
                .repository
                .path
                .split_once('/')
                .filter(|(_, n)| !n.contains('/'))
                .ok_or_else(|| input("Invalid native repository path."))?;
            Ok(format!("repos/{}/{}", enc(owner), enc(name)))
        }
        _ => Err(input("Invalid stable repository ID.")),
    }
}
fn number(op: &ForgeMutationIdentity) -> Result<&str> {
    match &op.target.resource {
        ForgeResourceId::Github {
            number: Some(n), ..
        }
        | ForgeResourceId::Gitlab {
            number: Some(n), ..
        } if decimal(n) => Ok(n),
        _ => Err(input(
            "The target needs its native positive resource number.",
        )),
    }
}
fn resource_path(base: &str, op: &ForgeMutationIdentity, github: bool) -> Result<String> {
    let collection = if op.target.kind == ForgeResourceKind::Review {
        if github { "pulls" } else { "merge_requests" }
    } else {
        "issues"
    };
    Ok(format!("{base}/{collection}/{}", number(op)?))
}
async fn get(
    client: &(impl ForgeRequester + ?Sized),
    path: String,
    cancel: &CancellationToken,
) -> Result<Value> {
    client.request(ApiRequest::get(path), cancel).await?.json()
}
async fn current(
    client: &(impl ForgeRequester + ?Sized),
    base: &str,
    op: &ForgeMutationIdentity,
    cancel: &CancellationToken,
) -> Result<Value> {
    let value = get(
        client,
        resource_path(base, op, client.origin().provider == ForgeKind::Github)?,
        cancel,
    )
    .await?;
    let expected = match &op.target.resource {
        ForgeResourceId::Github { id, .. } | ForgeResourceId::Gitlab { id, .. } => id,
        _ => return Err(input("Target has no numeric native identity.")),
    };
    if native_id(&value["id"]).as_ref() != Some(expected) {
        return Err(conflict(
            "Native resource number no longer identifies the captured target.",
        ));
    }
    if let ForgeResourceId::Github {
        node_id: Some(expected),
        ..
    } = &op.target.resource
    {
        if field(&value, "node_id").is_some_and(|observed| observed != expected) {
            return Err(conflict(
                "Native node identity differs from the captured target.",
            ));
        }
    }
    Ok(value)
}
fn labels(value: &Value) -> Option<Vec<String>> {
    value["labels"]
        .as_array()?
        .iter()
        .map(|v| v.as_str().or_else(|| field(v, "name")).map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .map(|mut values| {
            values.sort();
            values.dedup();
            values
        })
}
fn assignees(value: &Value, github: bool) -> Option<Vec<String>> {
    value["assignees"]
        .as_array()?
        .iter()
        .map(|v| {
            if github {
                field(v, "login").map(str::to_owned)
            } else {
                native_id(&v["id"])
            }
        })
        .collect::<Option<Vec<_>>>()
        .map(|mut values| {
            values.sort();
            values.dedup();
            values
        })
}

/// CI inputs come from human settings, never the proposal. The common server uses
/// this path both before approval and after asynchronous transport admission.
pub async fn prepare_ci(
    client: &(impl ForgeRequester + ?Sized),
    op: &ForgeMutationIdentity,
    policy: &ForgeCiInputPolicy,
    cancel: &CancellationToken,
) -> Result<PreparedMutation> {
    validate(client, op)?;
    let (ForgeMutationPayload::Ci { action }, ForgeMutationPrecondition::Ci) =
        (&op.payload, &op.precondition)
    else {
        return Err(input("CI action requires its exact typed precondition."));
    };
    let request =
        crate::ci_actions::prepare_action(client, &op.context, &op.target, action, policy, cancel)
            .await?;
    Ok(PreparedMutation {
        request,
        sensitive: matches!(action, ForgeCiAction::PlaySchedule { .. }),
    })
}

/// Selected bytes are resolved by the server only after operation-bound human approval.
/// The durable identity and evidence never contain the selected content or its digest.
pub async fn prepare_variables(
    client: &(impl ForgeRequester + ?Sized),
    op: &ForgeMutationIdentity,
    value: Option<&[u8]>,
    cancel: &CancellationToken,
) -> Result<PreparedMutation> {
    validate(client, op)?;
    let (ForgeMutationPayload::Variables { operation }, ForgeMutationPrecondition::Variables) =
        (&op.payload, &op.precondition)
    else {
        return Err(input(
            "Variable writes require their exact typed precondition.",
        ));
    };
    if operation.selection_id().is_some() != value.is_some() {
        return Err(input(
            "Variable content must come from the approved server-held selected file; deletion accepts no content.",
        ));
    }
    let request = crate::variables::prepare(client, &op.context, operation, value, cancel).await?;
    Ok(PreparedMutation {
        request,
        sensitive: true,
    })
}

/// Private token material is resolved by the human-side owner after validating the
/// serialized action, and never becomes part of its approval identity or journal.
pub async fn prepare_ci_private(
    client: &(impl ForgeRequester + ?Sized),
    op: &ForgeMutationIdentity,
    policy: &ForgeCiInputPolicy,
    trigger_id: &str,
    token: &str,
    cancel: &CancellationToken,
) -> Result<PreparedMutation> {
    validate(client, op)?;
    let (ForgeMutationPayload::Ci { action }, ForgeMutationPrecondition::Ci) =
        (&op.payload, &op.precondition)
    else {
        return Err(input("CI action requires its exact typed precondition."));
    };
    let request = crate::ci_actions::prepare_private_trigger(
        client,
        &op.context,
        &op.target,
        action,
        policy,
        trigger_id,
        &op.actor.user_id,
        token,
        cancel,
    )
    .await?;
    Ok(PreparedMutation {
        request,
        sensitive: true,
    })
}

/// Reads and checks happen before the journal claims dispatch. The returned intent sends once.
pub async fn prepare(
    client: &(impl ForgeRequester + ?Sized),
    op: &ForgeMutationIdentity,
    cancel: &CancellationToken,
) -> Result<PreparedMutation> {
    validate(client, op)?;
    match &op.payload {
        ForgeMutationPayload::Issue { mutation } => {
            return Ok(PreparedMutation {
                request: crate::issue_writes::prepare(client, op, mutation, cancel).await?,
                sensitive: false,
            });
        }
        ForgeMutationPayload::Board { mutation } => {
            return Ok(PreparedMutation {
                request: crate::boards::prepare(client, op, mutation, cancel).await?,
                sensitive: false,
            });
        }
        ForgeMutationPayload::WorkItem { mutation } => {
            return Ok(PreparedMutation {
                request: crate::work_items::prepare(client, op, mutation, cancel).await?,
                sensitive: false,
            });
        }
        ForgeMutationPayload::Metadata { mutation } => {
            return Ok(PreparedMutation {
                request: crate::metadata::prepare(client, op, mutation, cancel).await?,
                sensitive: false,
            });
        }
        ForgeMutationPayload::Projects { operation } => {
            return Ok(PreparedMutation {
                request: crate::projects::prepare(client, op, operation, cancel).await?,
                sensitive: false,
            });
        }
        ForgeMutationPayload::Review { .. } => {
            return Ok(PreparedMutation {
                request: crate::reviews::prepare(client, op, cancel).await?,
                sensitive: false,
            });
        }
        ForgeMutationPayload::RepositoryAdmin { .. } => {
            return Ok(PreparedMutation {
                request: crate::repository_admin::prepare(client, op, cancel).await?,
                sensitive: false,
            });
        }
        ForgeMutationPayload::Merge { action } => {
            let ForgeMutationPrecondition::ExactMerge { snapshot } = &op.precondition else {
                return Err(conflict("Exact merge protection evidence is missing."));
            };
            if snapshot.actor_id != op.actor.user_id {
                return Err(conflict("The approved merge actor changed."));
            }
            return Ok(PreparedMutation {
                request: crate::merge::prepare(
                    client,
                    &op.context,
                    &op.target,
                    action,
                    snapshot,
                    cancel,
                )
                .await?,
                sensitive: false,
            });
        }
        ForgeMutationPayload::Release { operation } => {
            return crate::releases::prepare(client, &op.context, operation, None, cancel)
                .await
                .map(|prepared| PreparedMutation {
                    request: prepared.into_request(),
                    sensitive: false,
                });
        }
        ForgeMutationPayload::Distribution { operation } => {
            return crate::distribution::prepare(client, &op.context, operation, None, cancel)
                .await
                .map(|request| PreparedMutation {
                    request,
                    sensitive: true,
                });
        }
        ForgeMutationPayload::Ci { .. } => {
            return Err(input("CI sends require server-captured input policy."));
        }
        ForgeMutationPayload::Variables { .. } => {
            return Err(input(
                "Variable sends require operation-bound human approval and server-held selected content.",
            ));
        }
        ForgeMutationPayload::Decompose { .. } => {
            return Err(input(
                "A decomposition sends only its approval-derived child operations.",
            ));
        }
        _ => {}
    }
    let base = base(client, op, cancel).await?;
    let github = client.origin().provider == ForgeKind::Github;
    use ForgeMutationPayload::*;
    use MutationMethod::{Patch, Post, Put};
    let current = if !matches!(&op.payload, Board { .. } | Issue { .. })
        && matches!(
            op.target.kind,
            ForgeResourceKind::Issue | ForgeResourceKind::Review
        ) {
        Some(current(client, &base, op, cancel).await?)
    } else {
        None
    };
    let precondition_ok = match (&op.payload, &op.precondition, current.as_ref()) {
        (Board { .. } | Issue { .. }, _, _) => true, // Providers validate exact native preconditions.
        (
            Comment { .. } | SetFields { .. },
            ForgeMutationPrecondition::UpdatedAt { value },
            Some(v),
        ) => field(v, "updated_at")
            .is_some_and(|current| crate::changes::same_timestamp(current, value)),
        (SetLabels { .. }, ForgeMutationPrecondition::Labels { values }, Some(v)) => {
            labels(v) == Some(sorted(values))
        }
        (SetAssignees { .. }, ForgeMutationPrecondition::Assignees { values }, Some(v)) => {
            assignees(v, github) == Some(sorted(values))
        }
        (
            CreateReview {
                head_repository,
                head_ref,
                ..
            },
            ForgeMutationPrecondition::ReviewCreation { selection },
            None,
        ) => {
            selection.head.stable.as_ref() == Some(head_repository)
                && selection.branch == *head_ref
                && selection.target.repository_ref().as_ref() == Some(&op.context.repository)
        }
        (CreateIssue { .. } | CreateReview { .. }, ForgeMutationPrecondition::Create, None) => true,
        _ => false,
    };
    if !precondition_ok {
        return Err(conflict("Expected native precondition no longer holds."));
    }
    let (method, path, body) = match &op.payload {
        Issue { mutation } => {
            return Ok(PreparedMutation {
                request: crate::issue_writes::prepare(client, op, mutation, cancel).await?,
                sensitive: false,
            });
        }
        Board { mutation } => {
            return Ok(PreparedMutation {
                request: crate::boards::prepare(client, op, mutation, cancel).await?,
                sensitive: false,
            });
        }
        Comment { body } => (
            Post,
            if github {
                format!("{base}/issues/{}/comments", number(op)?)
            } else {
                format!("{}/notes", resource_path(&base, op, false)?)
            },
            json!({"body":marked(body, op)}),
        ),
        CreateIssue { title, body } => (
            Post,
            format!("{base}/issues"),
            if github {
                json!({"title":title,"body":marked(body,op)})
            } else {
                json!({"title":title,"description":marked(body,op)})
            },
        ),
        CreateReview {
            title,
            body,
            head_repository,
            head_ref,
            base_ref,
            draft,
        } => {
            let head = crate::origins::resolve_repository(
                client,
                crate::origins::RepositorySelector::Stable(head_repository.clone()),
                cancel,
            )
            .await?;
            if head.repository.repository.id != *head_repository {
                return Err(conflict("Review head repository changed."));
            }
            if github {
                let (owner, repo) = head
                    .repository
                    .path
                    .split_once('/')
                    .ok_or_else(|| input("Invalid head repository path."))?;
                (
                    Post,
                    format!("{base}/pulls"),
                    json!({"title":title,"body":marked(body,op),"head":format!("{owner}:{head_ref}"),"head_repo":repo,"base":base_ref,"draft":draft}),
                )
            } else {
                let StableRepositoryId::Gitlab { project_id: source } = head_repository else {
                    return Err(input("Invalid review head provider."));
                };
                let StableRepositoryId::Gitlab { project_id: target } = &op.target.repository
                else {
                    return Err(input("Invalid review target provider."));
                };
                (
                    Post,
                    format!("projects/{source}/merge_requests"),
                    json!({"title":if *draft { format!("Draft: {title}") } else {title.clone()},"description":marked(body,op),"source_branch":head_ref,"target_branch":base_ref,"target_project_id":native_integer(target)?}),
                )
            }
        }
        SetLabels { labels } => (
            Put,
            if github {
                format!("{base}/issues/{}/labels", number(op)?)
            } else {
                resource_path(&base, op, false)?
            },
            if github {
                json!({"labels":labels})
            } else {
                json!({"labels":labels.join(",")})
            },
        ),
        SetAssignees { users } => {
            if github {
                (
                    Patch,
                    format!("{base}/issues/{}", number(op)?),
                    json!({"assignees":users}),
                )
            } else {
                let ids = users
                    .iter()
                    .map(|value| native_integer(value))
                    .collect::<Result<Vec<_>>>()?;
                (
                    Put,
                    resource_path(&base, op, false)?,
                    json!({"assignee_ids":ids}),
                )
            }
        }
        SetFields { title, body } => {
            let mut fields = serde_json::Map::new();
            if let Some(title) = title {
                fields.insert("title".into(), json!(title));
            }
            if let Some(body) = body {
                fields.insert(
                    if github { "body" } else { "description" }.into(),
                    json!(body),
                );
            }
            (
                if github { Patch } else { Put },
                resource_path(&base, op, github)?,
                Value::Object(fields),
            )
        }
        _ => return Err(input("This feature uses its typed native dispatcher.")),
    };
    Ok(PreparedMutation {
        request: ApiRequest::mutation(
            method,
            path,
            Some(serde_json::to_vec(&body).map_err(|_| input("Cannot encode native mutation."))?),
        ),
        sensitive: false,
    })
}
/// A transport error is not evidence of rejection. The journal coordinator retains unknown.
pub async fn dispatch(
    client: &(impl ForgeRequester + ?Sized),
    prepared: PreparedMutation,
    cancel: &CancellationToken,
) -> Result<()> {
    client
        .request(prepared.request, cancel)
        .await
        .map_err(|error| {
            if prepared.sensitive {
                crate::variables::sanitize_error(error)
            } else {
                error
            }
        })?;
    Ok(())
}

async fn scan(
    client: &(impl ForgeRequester + ?Sized),
    path: String,
    query: Vec<(String, String)>,
    cancel: &CancellationToken,
) -> Result<Option<Vec<Value>>> {
    let mut request = ApiRequest::get(path);
    request.query = query;
    request.query.push(("per_page".into(), "100".into()));
    let page = paginate_rest(
        client,
        request,
        "",
        PageLimits {
            max_items: 10000,
            max_pages: 100,
        },
        cancel,
    )
    .await?;
    Ok(if page.truncation.is_some() {
        None
    } else {
        Some(page.items)
    })
}
fn text_evidence(
    origin: &ForgeOrigin,
    op: &ForgeMutationIdentity,
    values: &[Value],
    github: bool,
) -> Reconciliation {
    use ForgeMutationPayload::*;
    let (body, creation) = match &op.payload {
        Comment { body } => (body, false),
        CreateIssue { body, .. } | CreateReview { body, .. } => (body, true),
        _ => return unknown("Not a text creation."),
    };
    let marker = marker(op);
    let expected = marked(body, op);
    let key = if github || !creation {
        "body"
    } else {
        "description"
    };
    let mut candidates = values
        .iter()
        .filter(|v| field(v, key).is_some_and(|s| s.contains(&op.operation_id)));
    let Some(value) = candidates.next() else {
        return unknown("No operation marker exists; no write was retried.");
    };
    if candidates.next().is_some() {
        return unknown("The operation marker is ambiguous; no write was retried.");
    }
    let author = if github {
        &value["user"]
    } else {
        &value["author"]
    };
    if field(value, key) != Some(expected.as_str())
        || native_id(&author["id"]).as_deref() != Some(op.actor.user_id.as_str())
    {
        return unknown("The marker, author or payload was edited or does not match.");
    }
    match &op.payload {
        CreateIssue { title, .. } => {
            if field(value, "title") != Some(title) {
                return unknown("Created issue title changed.");
            }
            if github && value.get("pull_request").is_some() {
                return unknown("The marker belongs to a pull request, not the requested issue.");
            }
        }
        CreateReview {
            title,
            head_repository,
            head_ref,
            base_ref,
            draft,
            ..
        } => {
            let expected_title = if !github && *draft {
                format!("Draft: {title}")
            } else {
                title.clone()
            };
            let matches = if github {
                let head_id = native_id(&value["head"]["repo"]["id"]);
                let base_id = native_id(&value["base"]["repo"]["id"]);
                let (
                    StableRepositoryId::Github {
                        repository_id: head,
                        ..
                    },
                    StableRepositoryId::Github {
                        repository_id: base,
                        ..
                    },
                ) = (head_repository, &op.target.repository)
                else {
                    return unknown("Review repository provider differs.");
                };
                head_id.as_ref() == Some(head)
                    && base_id.as_ref() == Some(base)
                    && field(&value["head"], "ref") == Some(head_ref)
                    && field(&value["base"], "ref") == Some(base_ref)
                    && value["draft"].as_bool() == Some(*draft)
            } else {
                let (
                    StableRepositoryId::Gitlab { project_id: head },
                    StableRepositoryId::Gitlab { project_id: base },
                ) = (head_repository, &op.target.repository)
                else {
                    return unknown("Review repository provider differs.");
                };
                native_id(&value["source_project_id"]).as_ref() == Some(head)
                    && native_id(&value["target_project_id"]).as_ref() == Some(base)
                    && field(value, "source_branch") == Some(head_ref)
                    && field(value, "target_branch") == Some(base_ref)
                    && value["draft"].as_bool() == Some(*draft)
            };
            if !matches || field(value, "title") != Some(expected_title.as_str()) {
                return unknown("Review head, target, draft or title changed.");
            }
        }
        _ => {}
    }
    let Some(id) = native_id(&value["id"]) else {
        return unknown("Created text has no native ID.");
    };
    let result = if matches!(op.payload, CreateReview { .. }) {
        let Some(number) = native_id(&value[if github { "number" } else { "iid" }]) else {
            return unknown("Created review has no native number.");
        };
        let Some(url) = field(value, if github { "html_url" } else { "web_url" }) else {
            return unknown("Created review has no canonical web URL.");
        };
        let resource = if github {
            let Some(node_id) = field(value, "node_id").filter(|id| !id.is_empty()) else {
                return unknown("Created review has no native node ID.");
            };
            ForgeResourceId::Github {
                id: id.clone(),
                node_id: Some(node_id.into()),
                number: Some(number),
            }
        } else {
            ForgeResourceId::Gitlab {
                id: id.clone(),
                number: Some(number),
            }
        };
        let Ok(handle) = crate::resources::resource_handle(
            origin,
            &op.context.account,
            &op.context.repository.id,
            ForgeResourceKind::Review,
            resource,
            url.into(),
        ) else {
            return unknown("Created review handle differs from the selected deployment.");
        };
        if handle.validate_for(&op.context).is_err() {
            return unknown("Created review handle differs from the captured context.");
        }
        Some(handle)
    } else {
        None
    };
    Reconciliation::Acknowledged(ForgeMutationEvidence::Text {
        native_id: id,
        author_id: op.actor.user_id.clone(),
        marker,
        result,
    })
}

/// Read-only after restart, timeout or lost acknowledgment. Absence never authorizes retry.
pub async fn reconcile(
    client: &(impl ForgeRequester + ?Sized),
    op: &ForgeMutationIdentity,
    cancel: &CancellationToken,
) -> Result<Reconciliation> {
    if matches!(&op.payload, ForgeMutationPayload::Variables { .. }) {
        validate(client, op)?;
        return Ok(unknown(
            "Variable metadata cannot establish the exact approved content or attribute a deletion. No write was retried.",
        ));
    }
    if matches!(&op.payload, ForgeMutationPayload::RepositoryAdmin { .. }) {
        validate(client, op)?;
        return crate::repository_admin::reconcile(client, op, cancel).await;
    }
    let base = base(client, op, cancel).await?;
    let github = client.origin().provider == ForgeKind::Github;
    use ForgeMutationPayload::*;
    let evidence = match &op.payload {
        Issue { mutation } => {
            return crate::issue_writes::reconcile(client, op, mutation, cancel).await;
        }
        WorkItem { mutation } => {
            return crate::work_items::reconcile(client, op, mutation, cancel).await;
        }
        Board { mutation } => {
            return match crate::boards::reconcile(client, op, mutation, cancel).await {
                Ok(Some(value)) => Ok(Reconciliation::Acknowledged(ForgeMutationEvidence::Board {
                    value,
                })),
                Ok(None) => Ok(unknown("The exact board outcome has not been observed.")),
                Err(ForgeError::Conflict(detail)) => Ok(Reconciliation::Conflict(detail)),
                Err(error) => Err(error),
            };
        }
        Metadata { mutation } => {
            return match crate::metadata::reconcile(client, op, mutation, cancel).await {
                Ok(Some(evidence)) => Ok(Reconciliation::Acknowledged(
                    ForgeMutationEvidence::Metadata { evidence },
                )),
                Ok(None) => Ok(unknown(
                    "The exact metadata outcome has not been observed. No write was retried.",
                )),
                Err(ForgeError::Conflict(detail)) => Ok(Reconciliation::Conflict(detail)),
                Err(error) => Err(error),
            };
        }
        Projects { operation } => {
            return match crate::projects::reconcile(client, op, operation, cancel).await {
                Ok(Some(evidence)) => Ok(Reconciliation::Acknowledged(
                    ForgeMutationEvidence::Projects { evidence },
                )),
                Ok(None) => Ok(unknown(
                    "The exact project outcome has not been observed. No write was retried.",
                )),
                Err(ForgeError::Conflict(detail)) => Ok(Reconciliation::Conflict(detail)),
                Err(error) => Err(error),
            };
        }
        Review { .. } => return crate::reviews::reconcile(client, op, cancel).await,
        Merge { .. } => {
            let ForgeMutationPrecondition::ExactMerge { snapshot } = &op.precondition else {
                return Ok(unknown(
                    "Exact merge evidence is missing; no replay is permitted.",
                ));
            };
            return Ok(
                match crate::merge::reconcile(client, &op.context, &op.target, snapshot, cancel)
                    .await?
                {
                    crate::merge::MergeReconciliation::Acknowledged(receipt) => {
                        Reconciliation::Acknowledged(ForgeMutationEvidence::ExactMerge { receipt })
                    }
                    crate::merge::MergeReconciliation::Conflict(detail) => {
                        Reconciliation::Conflict(detail)
                    }
                    crate::merge::MergeReconciliation::Unknown(detail) => {
                        Reconciliation::Unknown(detail)
                    }
                },
            );
        }
        Distribution { .. } => {
            return Ok(unknown(
                "Distribution mutations require an exact provider receipt. An interrupted upload or deletion is never replayed.",
            ));
        }
        Release { operation } => {
            return match crate::releases::reconcile(
                client,
                &op.context,
                operation,
                &op.actor.user_id,
                cancel,
            )
            .await
            {
                Ok(Some(evidence)) => Ok(Reconciliation::Acknowledged(
                    ForgeMutationEvidence::ReleaseOperation(evidence),
                )),
                Ok(None) => Ok(unknown(
                    "The exact release outcome has not been observed. No write was retried.",
                )),
                Err(ForgeError::Conflict(detail)) => Ok(Reconciliation::Conflict(detail)),
                Err(error) => Err(error),
            };
        }
        Ci { .. } => {
            return Err(input(
                "CI reconciliation requires the durable dispatch time.",
            ));
        }
        Variables { .. } => {
            return Ok(unknown(
                "Variable content cannot be reconciled from metadata. No write was retried.",
            ));
        }
        RepositoryAdmin { .. } => {
            return crate::repository_admin::reconcile(client, op, cancel).await;
        }
        Decompose { .. } => {
            return Err(input("Reconcile the durable decomposition child records."));
        }
        Comment { .. } | CreateIssue { .. } | CreateReview { .. } => {
            let path = match &op.payload {
                Comment { .. } => {
                    current(client, &base, op, cancel).await?;
                    if github {
                        format!("{base}/issues/{}/comments", number(op)?)
                    } else {
                        format!("{}/notes", resource_path(&base, op, false)?)
                    }
                }
                CreateIssue { .. } => format!("{base}/issues"),
                _ => format!("{base}/{}", if github { "pulls" } else { "merge_requests" }),
            };
            let query = if matches!(&op.payload, Comment { .. }) {
                vec![]
            } else {
                vec![
                    ("state".into(), "all".into()),
                    ("scope".into(), "all".into()),
                ]
            };
            let Some(values) = scan(client, path, query, cancel).await? else {
                return Ok(unknown("Marker scan was incomplete."));
            };
            return Ok(text_evidence(client.origin(), op, &values, github));
        }
        SetLabels { labels: desired } => {
            let value = current(client, &base, op, cancel).await?;
            if labels(&value).as_deref() != Some(desired.as_slice()) {
                return Ok(unknown(
                    "Current labels do not equal the desired set; recompute a new intent explicitly.",
                ));
            }
            ForgeMutationEvidence::Labels {
                values: desired.clone(),
            }
        }
        SetAssignees { users } => {
            let value = current(client, &base, op, cancel).await?;
            if assignees(&value, github).as_deref() != Some(users.as_slice()) {
                return Ok(unknown(
                    "Current assignees differ; recompute a new intent explicitly.",
                ));
            }
            ForgeMutationEvidence::Assignees {
                values: users.clone(),
            }
        }
        SetFields { title, body } => {
            let value = current(client, &base, op, cancel).await?;
            if title
                .as_ref()
                .is_some_and(|v| field(&value, "title") != Some(v))
                || body.as_ref().is_some_and(|v| {
                    field(&value, if github { "body" } else { "description" }) != Some(v)
                })
            {
                return Ok(unknown("Current fields differ from the desired values."));
            }
            ForgeMutationEvidence::Fields {
                title: title.clone(),
                body: body.clone(),
            }
        }
    };
    Ok(Reconciliation::Acknowledged(evidence))
}

#[cfg(test)]
mod variable_tests {
    use super::*;
    use crate::transport::ApiResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PRIVATE_VALUE: &str = "private-selected-variable-content";
    struct Provider {
        origin: ForgeOrigin,
        calls: AtomicUsize,
    }
    impl ForgeRequester for Provider {
        fn origin(&self) -> &ForgeOrigin {
            &self.origin
        }
        async fn request(&self, _: ApiRequest, _: &CancellationToken) -> Result<ApiResponse> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Err(ForgeError::Input(format!(
                "Provider echoed {PRIVATE_VALUE}"
            )))
        }
    }
    fn fixture(github: bool, action: &str) -> Result<(Provider, ForgeMutationIdentity)> {
        let provider = if github {
            ForgeKind::Github
        } else {
            ForgeKind::Gitlab
        };
        let web = "https://forge.example";
        let origin = ForgeOrigin {
            id: ForgeOriginId(web.into()),
            provider,
            web_base: web.into(),
            rest_base: format!("{web}/api/{}", if github { "v3" } else { "v4" }),
            graphql_base: None,
            artifact_registry_base: None,
            ca_policy: None,
            revision: 1,
        };
        let repository = if github {
            StableRepositoryId::Github {
                repository_id: "71".into(),
                node_id: "R71".into(),
            }
        } else {
            StableRepositoryId::Gitlab {
                project_id: "71".into(),
            }
        };
        let account = ForgeAccountId("0199d3a0-0000-7000-8000-000000000171".into());
        let context = ForgeCacheContext {
            repository: ForgeRepositoryRef {
                origin: origin.id.clone(),
                id: repository.clone(),
            },
            account: account.clone(),
            authorization_generation: 1,
            binding_generation: Some(1),
            origin_revision: 1,
            ca_policy: None,
        };
        let variable = ForgeVariableTarget {
            scope: if github {
                ForgeVariableScope::GithubRepository
            } else {
                ForgeVariableScope::GitlabProject
            },
            kind: ForgeVariableKind::Secret,
            key: "DEPLOY_TOKEN".into(),
        };
        let flags = ForgeVariableFlags {
            protected: false,
            visibility: None,
            selected_repository_ids: Vec::new(),
            masked: !github,
            hidden: false,
            raw: false,
            environment_scope: "*".into(),
            description: None,
        };
        let operation = match action {
            "create" => ForgeVariableWrite::Create {
                target: variable,
                flags,
                selection_id: "selected-file".into(),
            },
            "update" => ForgeVariableWrite::Update {
                target: variable,
                flags,
                selection_id: "selected-file".into(),
            },
            _ => ForgeVariableWrite::Delete {
                target: variable,
                flags,
            },
        };
        let payload = ForgeMutationPayload::Variables { operation };
        let target = ForgeResourceHandle {
            origin: origin.id.clone(),
            account: account.clone(),
            repository,
            kind: ForgeResourceKind::Repository,
            resource: if github {
                ForgeResourceId::Github {
                    id: "71".into(),
                    node_id: Some("R71".into()),
                    number: None,
                }
            } else {
                ForgeResourceId::Gitlab {
                    id: "71".into(),
                    number: None,
                }
            },
            web_url: format!("{web}/group/repo"),
        };
        let identity = ForgeMutationIdentity {
            operation_id: "0199d3a0-0000-7000-8000-000000000171".into(),
            command_id: "command".into(),
            subject: ForgeApprovalSubject::Thread {
                thread_id: "thread".into(),
            },
            owner: ForgeMutationOwner::Rpc {
                session_id: "session".into(),
            },
            actor: ForgeActingIdentity {
                origin: origin.id.clone(),
                account,
                user_id: "19".into(),
                login: "actor".into(),
                authorization_generation: 1,
                binding_generation: Some(1),
            },
            context,
            target,
            payload_digest: payload_digest(&payload)?,
            payload,
            precondition: ForgeMutationPrecondition::Variables,
        };
        Ok((
            Provider {
                origin,
                calls: AtomicUsize::new(0),
            },
            identity,
        ))
    }
    #[tokio::test]
    async fn variables_require_selected_content_and_cannot_reconcile_from_metadata() -> Result<()> {
        for github in [false, true] {
            for action in ["create", "update", "delete"] {
                let (client, operation) = fixture(github, action)?;
                let cancel = CancellationToken::new();
                validate(&client, &operation)?;
                assert!(prepare(&client, &operation, &cancel).await.is_err());
                let wrong_content = if action == "delete" {
                    Some(PRIVATE_VALUE.as_bytes())
                } else {
                    None
                };
                assert!(
                    prepare_variables(&client, &operation, wrong_content, &cancel)
                        .await
                        .is_err()
                );
                assert!(matches!(
                    reconcile(&client, &operation, &cancel).await?,
                    Reconciliation::Unknown(_)
                ));
                assert_eq!(client.calls.load(Ordering::Relaxed), 0);
                let mut wrong_precondition = operation.clone();
                wrong_precondition.precondition = ForgeMutationPrecondition::Create;
                assert!(validate(&client, &wrong_precondition).is_err());
                let mut wrong_provider = operation;
                if let ForgeMutationPayload::Variables { operation } = &mut wrong_provider.payload {
                    let target = operation.target().clone();
                    let mut flags = operation.flags().clone();
                    flags.masked = github;
                    wrong_provider.payload = ForgeMutationPayload::Variables {
                        operation: ForgeVariableWrite::Delete {
                            target: ForgeVariableTarget {
                                scope: if github {
                                    ForgeVariableScope::GitlabProject
                                } else {
                                    ForgeVariableScope::GithubRepository
                                },
                                ..target
                            },
                            flags,
                        },
                    };
                }
                wrong_provider.payload_digest = payload_digest(&wrong_provider.payload)?;
                assert!(validate(&client, &wrong_provider).is_err());
            }
        }
        Ok(())
    }
    #[tokio::test]
    async fn variable_dispatch_never_exposes_provider_echoes() -> Result<()> {
        let (client, _) = fixture(true, "create")?;
        let prepared = PreparedMutation {
            request: ApiRequest::mutation(
                MutationMethod::Put,
                "repos/group/repo/actions/secrets/DEPLOY_TOKEN",
                Some(PRIVATE_VALUE.as_bytes().to_vec()),
            ),
            sensitive: true,
        };
        match dispatch(&client, prepared, &CancellationToken::new()).await {
            Ok(()) => panic!("Provider rejection must remain a failure"),
            Err(error) => {
                assert!(!error.to_string().contains(PRIVATE_VALUE));
                assert!(!format!("{error:?}").contains(PRIVATE_VALUE));
            }
        }
        assert_eq!(client.calls.load(Ordering::Relaxed), 1);
        Ok(())
    }
}
