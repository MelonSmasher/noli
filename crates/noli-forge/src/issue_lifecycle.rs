//! Native lifecycle requests use the existing immutable approval and final-send boundary.
//! A missing issue is never deletion evidence. Only its successful dispatch receipt is.
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, issue_writes, mutations::Reconciliation, origins::{resolve_repository, RepositorySelector}, resources::{resource_handle, validate_handle}, transport::{ApiRequest, ApiResponse, ForgeRequester, MutationMethod, PageLimits, paginate_rest}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn conflict(message: &str) -> ForgeError { ForgeError::Conflict(message.into()) }
fn unknown(message: &str) -> Reconciliation { Reconciliation::Unknown(message.into()) }
fn enc(value: &str) -> String { percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string() }
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> { value[key].as_str().ok_or_else(|| input("Native lifecycle observation is missing a required field.")) }
fn id(value: &Value) -> Result<String> { value.as_u64().filter(|id| *id > 0).map(|id| id.to_string()).ok_or_else(|| input("Native lifecycle observation has no positive numeric identity.")) }
fn number(handle: &ForgeResourceHandle) -> Result<&str> { match &handle.resource { ForgeResourceId::Github { number: Some(number), .. } | ForgeResourceId::Gitlab { number: Some(number), .. } => Ok(number), _ => Err(input("A numbered issue is required.")) } }
fn node(handle: &ForgeResourceHandle) -> Result<&str> { match &handle.resource { ForgeResourceId::Github { node_id: Some(node), .. } if !node.is_empty() => Ok(node), _ => Err(input("An exact GitHub issue node identity is required.")) } }
fn native(handle: &ForgeResourceHandle) -> Result<&str> { match &handle.resource { ForgeResourceId::Github { id, .. } | ForgeResourceId::Gitlab { id, .. } => Ok(id), _ => Err(input("A numeric issue identity is required.")) } }
fn ack(evidence: ForgeIssueLifecycleEvidence) -> Reconciliation { Reconciliation::Acknowledged(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::Lifecycle { evidence } }) }
fn gql_data(mut value: Value) -> Result<Value> {
    if value.get("errors").is_some_and(|errors| !errors.is_null() && errors.as_array().is_none_or(|errors| !errors.is_empty())) || !value["data"].is_object() { return Err(ForgeError::UnknownOutcome("Native lifecycle GraphQL result is incomplete or contains errors.".into())); }
    Ok(value["data"].take())
}
async fn query(client: &(impl ForgeRequester + ?Sized), document: &str, variables: Value, cancel: &CancellationToken) -> Result<Value> {
    gql_data(client.request(ApiRequest::graphql_query(document,variables,1)?,cancel).await?.json()?)
}
fn mutation(document: &str, mut fields: Value, op: &ForgeMutationIdentity) -> Result<ApiRequest> {
    fields["clientMutationId"] = json!(op.operation_id);
    ApiRequest::graphql_mutation(document,json!({"input":fields}),1)
}
fn rest(method: MutationMethod, path: String, body: Option<Value>) -> Result<ApiRequest> {
    Ok(ApiRequest::mutation(method,path,body.map(|body| serde_json::to_vec(&body).map_err(|_| input("Cannot encode native lifecycle change."))).transpose()?))
}
fn destination_context(op: &ForgeMutationIdentity, repository: &StableRepositoryId) -> Result<ForgeCacheContext> {
    if repository.provider() != op.target.repository.provider() || repository == &op.target.repository { return Err(input("Transfer requires another repository on the same forge origin.")); }
    Ok(ForgeCacheContext { repository: ForgeRepositoryRef { origin: op.target.origin.clone(), id: repository.clone() }, ..op.context.clone() })
}
async fn github_issue(client: &(impl ForgeRequester + ?Sized), target: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<Value> {
    let mut data = query(client,"query NoliIssueLifecycle($id:ID!) { node(id:$id) { ... on Issue { id databaseId number url updatedAt isPinned viewerCanDelete viewerCanUpdate repository { id databaseId } } } }",json!({"id":node(target)?}),cancel).await?;
    let issue = data["node"].take();
    if issue["id"].as_str() != Some(node(target)?) || id(&issue["databaseId"])? != native(target)? || id(&issue["number"])? != number(target)? || id(&issue["repository"]["databaseId"])? != target.repository.provider_id() { return Err(conflict("GitHub issue identity or location changed.")); }
    Ok(issue)
}
async fn canonical_issue(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, canonical: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<()> {
    let context = ForgeCacheContext { repository: canonical.repository_ref(), ..op.context.clone() };
    validate_handle(client.origin(),&context,canonical)?;
    if canonical.kind != ForgeResourceKind::Issue || canonical.same_resource(&op.target) || canonical.origin != op.target.origin || canonical.account != op.target.account { return Err(input("A duplicate must reference another issue on the same origin and acting account.")); }
    let base = issue_writes::base(client,&context,cancel).await?;
    let observed = issue_writes::current(client,&context,&base,canonical,cancel).await?;
    if observed["node_id"].as_str() != Some(node(canonical)?) { return Err(conflict("Canonical issue node identity changed.")); }
    Ok(())
}

/// Called only after the common issue dispatcher has checked its exact updated-at precondition.
pub async fn prepare(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, operation: &ForgeIssueLifecycleMutation, base: &str, observed: &Value, cancel: &CancellationToken) -> Result<ApiRequest> {
    use ForgeIssueLifecycleMutation as M;
    operation.validate().map_err(input)?;
    let gh = client.origin().provider == ForgeKind::Github;
    if !gh && matches!(operation,M::Pin { .. } | M::Duplicate { .. }) { return Err(ForgeError::Unsupported("GitLab has no equivalent native pin or GitHub duplicate-link mutation.".into())); }
    if gh {
        if observed["node_id"].as_str() != Some(node(&op.target)?) { return Err(conflict("Issue node identity changed.")); }
        let issue = github_issue(client,&op.target,cancel).await?;
        if issue["updatedAt"] != observed["updated_at"] { return Err(conflict("Issue changed between native lifecycle observations.")); }
        let permission = if matches!(operation,M::Delete { .. }) {"viewerCanDelete"} else {"viewerCanUpdate"};
        if issue[permission].as_bool() != Some(true) { return Err(ForgeError::PermissionDenied("The native issue does not confirm this account's lifecycle permission.".into())); }
    }
    let path = format!("{base}/issues/{}",number(&op.target)?);
    match operation {
        M::Delete { confirmed: true } if gh => mutation("mutation NoliDeleteIssue($input:DeleteIssueInput!) { deleteIssue(input:$input) { clientMutationId repository { id databaseId } } }",json!({"issueId":node(&op.target)?}),op),
        M::Delete { confirmed: true } => rest(MutationMethod::Delete,path,None),
        M::Pin { pinned } => mutation(if *pinned {"mutation NoliPinIssue($input:PinIssueInput!) { pinIssue(input:$input) { clientMutationId issue { id isPinned } } }"} else {"mutation NoliUnpinIssue($input:UnpinIssueInput!) { unpinIssue(input:$input) { clientMutationId issue { id isPinned } } }"},json!({"issueId":node(&op.target)?}),op),
        M::Transfer { repository, confirmed: true } => {
            let context = destination_context(op,repository)?;
            // Native stable resolution proves the destination exists under the same account/origin.
            let _ = issue_writes::base(client,&context,cancel).await?;
            match repository {
                StableRepositoryId::Github { node_id, .. } => mutation("mutation NoliTransferIssue($input:TransferIssueInput!) { transferIssue(input:$input) { clientMutationId issue { id databaseId number url repository { id databaseId } } } }",json!({"issueId":node(&op.target)?,"repositoryId":node_id}),op),
                StableRepositoryId::Gitlab { project_id } => rest(MutationMethod::Post,format!("{path}/move"),Some(json!({"to_project_id":project_id.parse::<u64>().map_err(|_| input("Invalid destination project ID."))?}))),
            }
        },
        M::CreateDevelopmentBranch { name, oid } => {
            if !gh && !name.starts_with(&format!("{}-",number(&op.target)?)) { return Err(input("GitLab development branches must start with the issue IID and a hyphen to create the native issue link.")); }
            let branch_path = format!("{base}/{}/{}",if gh {"branches"} else {"repository/branches"},enc(name));
            match client.request(ApiRequest::get(branch_path),cancel).await {
                Err(ForgeError::NotFound(_)) => {},
                Ok(_) => return Err(conflict("The development branch already exists. It was not adopted or overwritten.")),
                Err(error) => return Err(error),
            }
            // An exact commit, not a mutable ref, is approved and sent.
            let commit: Value = client.request(ApiRequest::get(format!("{base}/{}/{}",if gh {"git/commits"} else {"repository/commits"},enc(oid))),cancel).await?.json()?;
            if commit[if gh {"sha"} else {"id"}].as_str() != Some(oid) { return Err(conflict("Development branch base commit differs from the approved commit.")); }
            if gh { mutation("mutation NoliCreateLinkedBranch($input:CreateLinkedBranchInput!) { createLinkedBranch(input:$input) { clientMutationId issue { id } linkedBranch { ref { name target { oid } } } } }",json!({"issueId":node(&op.target)?,"name":name,"oid":oid}),op) }
            else { rest(MutationMethod::Post,format!("{base}/repository/branches"),Some(json!({"branch":name,"ref":oid}))) }
        },
        M::Duplicate { canonical, marked } => {
            canonical_issue(client,op,canonical,cancel).await?;
            if *marked {
                // GitHub creates its native duplicate event from this documented comment syntax.
                let repository = resolve_repository(client,RepositorySelector::Stable(canonical.repository.clone()),cancel).await?;
                let body = format!("Duplicate of {}#{}\n\n{}",repository.repository.path,number(canonical)?,crate::mutations::marker(op));
                rest(MutationMethod::Post,format!("{path}/comments"),Some(json!({"body":body})))
            } else { mutation("mutation NoliUnmarkDuplicate($input:UnmarkIssueAsDuplicateInput!) { unmarkIssueAsDuplicate(input:$input) { clientMutationId duplicate { ... on Issue { id } } } }",json!({"canonicalId":node(canonical)?,"duplicateId":node(&op.target)?}),op) }
        },
        _ => Err(input("Explicit destructive confirmation is required.")),
    }
}

fn transferred(origin: &ForgeOrigin, op: &ForgeMutationIdentity, repository: &StableRepositoryId, value: &Value, gh: bool) -> Result<ForgeIssueLifecycleEvidence> {
    let context = destination_context(op,repository)?;
    let identity = id(&value[if gh {"databaseId"} else {"id"}])?;
    if gh && (identity != native(&op.target)? || value["id"].as_str() != Some(node(&op.target)?)) { return Err(conflict("Transferred issue identity differs.")); }
    let destination = if gh {id(&value["repository"]["databaseId"])?} else {id(&value["project_id"])?};
    if destination != repository.provider_id() { return Err(conflict("Transferred issue is in another repository.")); }
    if let StableRepositoryId::Github { node_id, .. } = repository {
        if value["repository"]["id"].as_str() != Some(node_id) { return Err(conflict("Destination repository node identity differs.")); }
    }
    let resource = if gh { ForgeResourceId::Github { id:identity, node_id:Some(text(value,"id")?.into()), number:Some(id(&value["number"])?) } } else { ForgeResourceId::Gitlab { id:identity, number:Some(id(&value["iid"])?) } };
    let result = resource_handle(origin,&context.account,repository,ForgeResourceKind::Issue,resource,text(value,if gh {"url"} else {"web_url"})?.into())?;
    Ok(ForgeIssueLifecycleEvidence::Transferred { result })
}

/// Decodes only the response of the already-claimed exact operation. Never accepts a 404.
pub fn acknowledge(origin: &ForgeOrigin, op: &ForgeMutationIdentity, operation: &ForgeIssueLifecycleMutation, response: &ApiResponse) -> Result<Option<ForgeMutationEvidence>> {
    use ForgeIssueLifecycleMutation as M;
    if response.truncation.is_some() { return Err(ForgeError::UnknownOutcome("Lifecycle receipt was truncated.".into())); }
    let gh = origin.provider == ForgeKind::Github;
    let evidence = match operation {
        M::Delete { confirmed: true } if !gh && response.status == 204 => ForgeIssueLifecycleEvidence::Deleted { target:op.target.clone() },
        M::Delete { confirmed: true } if gh && response.status == 200 => {
            let data = gql_data(response.json()?)?;
            let receipt = &data["deleteIssue"];
            let StableRepositoryId::Github { repository_id, node_id } = &op.target.repository else { return Err(input("GitHub repository required.")); };
            if receipt["clientMutationId"].as_str() != Some(&op.operation_id) || receipt["repository"]["id"].as_str() != Some(node_id) || id(&receipt["repository"]["databaseId"])? != *repository_id { return Err(ForgeError::UnknownOutcome("Delete receipt does not identify the approved operation and repository.".into())); }
            ForgeIssueLifecycleEvidence::Deleted { target:op.target.clone() }
        },
        M::Delete { .. } => return Err(ForgeError::UnknownOutcome("No successful native deletion receipt was retained. Absence does not prove deletion.".into())),
        M::Transfer { repository, confirmed: true } if (200..300).contains(&response.status) => {
            let value: Value = response.json()?;
            if gh {
                let data = gql_data(value)?;
                if data["transferIssue"]["clientMutationId"].as_str() != Some(&op.operation_id) { return Err(ForgeError::UnknownOutcome("Transfer receipt operation differs.".into())); }
                transferred(origin,op,repository,&data["transferIssue"]["issue"],true)?
            } else { transferred(origin,op,repository,&value,false)? }
        },
        _ => return Ok(None),
    };
    if !evidence.matches(operation,op) { return Err(ForgeError::UnknownOutcome("Lifecycle receipt differs from its approved operation.".into())); }
    Ok(Some(ForgeMutationEvidence::Issue { evidence:ForgeIssueWriteEvidence::Lifecycle { evidence } }))
}

async fn duplicate_state(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, canonical: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<Option<bool>> {
    let mut after: Option<String> = None;
    let mut state = None;
    for _ in 0..100 {
        let data = query(client,"query NoliDuplicateEvents($id:ID!,$after:String) { node(id:$id) { ... on Issue { id timelineItems(first:100,after:$after,itemTypes:[MARKED_AS_DUPLICATE_EVENT,UNMARKED_AS_DUPLICATE_EVENT]) { nodes { __typename ... on MarkedAsDuplicateEvent { canonical { ... on Issue { id } } duplicate { ... on Issue { id } } } ... on UnmarkedAsDuplicateEvent { canonical { ... on Issue { id } } duplicate { ... on Issue { id } } } } pageInfo { hasNextPage endCursor } } } } }",json!({"id":node(&op.target)?,"after":after}),cancel).await?;
        if data["node"]["id"].as_str() != Some(node(&op.target)?) { return Err(conflict("Duplicate timeline issue identity differs.")); }
        let connection = &data["node"]["timelineItems"];
        for event in connection["nodes"].as_array().ok_or_else(|| input("Missing complete duplicate timeline."))? {
            if event["canonical"]["id"].as_str() == Some(node(canonical)?) && event["duplicate"]["id"].as_str() == Some(node(&op.target)?) {
                state = match event["__typename"].as_str() { Some("MarkedAsDuplicateEvent") => Some(true), Some("UnmarkedAsDuplicateEvent") => Some(false), _ => return Err(input("Unknown duplicate event.")) };
            }
        }
        match connection["pageInfo"]["hasNextPage"].as_bool() {
            Some(false) => return Ok(state),
            Some(true) => {
                let next = text(&connection["pageInfo"],"endCursor")?;
                if after.as_deref() == Some(next) { return Err(conflict("Duplicate timeline cursor did not advance.")); }
                after = Some(next.into());
            },
            None => return Err(input("Duplicate timeline pagination is incomplete.")),
        }
    }
    Err(conflict("Duplicate timeline exceeded its complete-observation bound."))
}

pub async fn reconcile(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, operation: &ForgeIssueLifecycleMutation, cancel: &CancellationToken) -> Result<Reconciliation> {
    use ForgeIssueLifecycleMutation as M;
    use ForgeIssueLifecycleEvidence as E;
    let gh = client.origin().provider == ForgeKind::Github;
    let evidence = match operation {
        M::Delete { .. } => return Ok(unknown("No successful deletion receipt is available. A 404 may mean revoked visibility; deletion was not acknowledged or replayed.")),
        M::Pin { pinned } if gh => {
            let issue = github_issue(client,&op.target,cancel).await?;
            if issue["isPinned"].as_bool() != Some(*pinned) { return Ok(unknown("Approved pin state is not visible.")); }
            E::Pinned { pinned:*pinned }
        },
        M::Transfer { repository, .. } => {
            let context = destination_context(op,repository)?;
            let base = issue_writes::base(client,&context,cancel).await?;
            if gh {
                let data = query(client,"query NoliTransferredIssue($id:ID!) { node(id:$id) { ... on Issue { id databaseId number url repository { id databaseId } } } }",json!({"id":node(&op.target)?}),cancel).await?;
                if id(&data["node"]["repository"]["databaseId"]).ok().as_deref() != Some(repository.provider_id()) { return Ok(unknown("Issue is not visible in the approved destination.")); }
                transferred(client.origin(),op,repository,&data["node"],true)?
            } else {
                let source = issue_writes::base(client,&op.context,cancel).await?;
                let old = issue_writes::current(client,&op.context,&source,&op.target,cancel).await?;
                let Some(moved) = old["moved_to_id"].as_u64().filter(|id| *id > 0) else { return Ok(unknown("No native issue move relationship is visible.")); };
                let mut request = ApiRequest::get(format!("{base}/issues"));
                request.query = vec![("state".into(),"all".into()),("scope".into(),"all".into()),("per_page".into(),"100".into())];
                let page = paginate_rest::<Value>(client,request,"",PageLimits { max_items:10000,max_pages:100 },cancel).await?;
                if page.truncation.is_some() { return Ok(unknown("Destination issue collection is incomplete.")); }
                let mut found = page.items.iter().filter(|issue| issue["id"].as_u64() == Some(moved));
                let Some(issue) = found.next() else { return Ok(unknown("Moved issue is not visible in the approved destination.")); };
                if found.next().is_some() { return Ok(unknown("Destination issue identity is ambiguous.")); }
                transferred(client.origin(),op,repository,issue,false)?
            }
        },
        M::CreateDevelopmentBranch { name, oid } => {
            let base = issue_writes::base(client,&op.context,cancel).await?;
            if gh {
                let mut after: Option<String> = None;
                let mut found = false;
                let mut complete = false;
                for _ in 0..100 {
                    let data = query(client,"query NoliLinkedBranches($id:ID!,$after:String) { node(id:$id) { ... on Issue { id linkedBranches(first:100,after:$after) { nodes { ref { name target { oid } repository { id databaseId } } } pageInfo { hasNextPage endCursor } } } } }",json!({"id":node(&op.target)?,"after":after}),cancel).await?;
                    if data["node"]["id"].as_str() != Some(node(&op.target)?) { return Err(conflict("Linked branch issue identity differs.")); }
                    let connection = &data["node"]["linkedBranches"];
                    for branch in connection["nodes"].as_array().ok_or_else(|| input("Missing native linked branch collection."))? {
                        found |= branch["ref"]["name"].as_str() == Some(name) && branch["ref"]["target"]["oid"].as_str() == Some(oid)
                            && id(&branch["ref"]["repository"]["databaseId"]).ok().as_deref() == Some(op.target.repository.provider_id());
                    }
                    match connection["pageInfo"]["hasNextPage"].as_bool() {
                        Some(false) => { complete = true; break; },
                        Some(true) => { let next = text(&connection["pageInfo"],"endCursor")?; if after.as_deref() == Some(next) { return Err(conflict("Linked branch cursor did not advance.")); } after = Some(next.into()); },
                        None => return Err(input("Linked branch pagination is incomplete.")),
                    }
                }
                if !complete || !found { return Ok(unknown("An exact linked development branch is not visible in a complete collection.")); }
            } else {
                if !name.starts_with(&format!("{}-",number(&op.target)?)) { return Err(input("GitLab branch name does not link this issue.")); }
                issue_writes::current(client,&op.context,&base,&op.target,cancel).await?;
                let branch: Value = match client.request(ApiRequest::get(format!("{base}/repository/branches/{}",enc(name))),cancel).await { Ok(response) => response.json()?, Err(ForgeError::NotFound(_)) => return Ok(unknown("The issue-prefixed development branch is not visible.")), Err(error) => return Err(error) };
                if branch["name"].as_str() != Some(name) || branch["commit"]["id"].as_str() != Some(oid) { return Ok(unknown("Development branch name or exact commit differs.")); }
            }
            E::DevelopmentBranch { name:name.clone(),oid:oid.clone() }
        },
        M::Duplicate { canonical, marked } if gh => {
            canonical_issue(client,op,canonical,cancel).await?;
            if duplicate_state(client,op,canonical,cancel).await? != Some(*marked) { return Ok(unknown("No exact native duplicate relationship event proves the requested state.")); }
            if *marked {
                let comments = issue_writes::comments(client,&op.context,&op.target,cancel).await?;
                let marker = crate::mutations::marker(op);
                if issue_writes::find_comment_marker(&comments,&marker,&op.actor.user_id)?.is_none() { return Ok(unknown("Native duplicate event lacks this operation's own comment marker.")); }
            }
            E::Duplicate { canonical:canonical.clone(),marked:*marked }
        },
        _ => return Err(ForgeError::Unsupported("This lifecycle operation is not supported by the selected provider.".into())),
    };
    Ok(ack(evidence))
}
