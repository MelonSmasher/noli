//! One native mutation per approved journal operation. Reconciliation never resends.
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, mutations::{self, Reconciliation}, origins::{resolve_repository, RepositorySelector}, resources::{resource_handle, validate_handle}, transport::{ApiRequest, ForgeRequester, MutationMethod, PageLimits, paginate_rest}};

type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn conflict(message: &str) -> ForgeError { ForgeError::Conflict(message.into()) }
fn unknown(message: &str) -> Reconciliation { Reconciliation::Unknown(message.into()) }
fn enc(value: &str) -> String { percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string() }
fn id(value: &Value) -> Result<String> { value.as_u64().filter(|v| *v > 0).map(|v| v.to_string()).ok_or_else(|| input("Missing native numeric identity.")) }
fn integer(value: &str) -> Result<u64> { value.parse::<u64>().ok().filter(|v| *v > 0 && v.to_string() == value).ok_or_else(|| input("Invalid native positive identity.")) }
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> { value[key].as_str().ok_or_else(|| input("Native write observation is missing a required field.")) }
fn native_id(handle: &ForgeResourceHandle) -> Result<&str> { match &handle.resource { ForgeResourceId::Github { id, .. } | ForgeResourceId::Gitlab { id, .. } => Ok(id), _ => Err(input("A numeric native resource is required.")) } }
fn number(handle: &ForgeResourceHandle) -> Result<&str> { match &handle.resource { ForgeResourceId::Github { number:Some(value), .. } | ForgeResourceId::Gitlab { number:Some(value), .. } => { integer(value)?; Ok(value) }, _ => Err(input("A native issue number is required.")) } }
fn github(client: &(impl ForgeRequester + ?Sized)) -> bool { client.origin().provider == ForgeKind::Github }
async fn get(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value> { client.request(ApiRequest::get(path),cancel).await?.json() }
pub(crate) async fn base(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<String> {
    if client.origin().id != context.repository.origin || client.origin().revision != context.origin_revision || client.origin().ca_policy != context.ca_policy { return Err(conflict("Forge origin changed. Review the change again.")); }
    let resolved = resolve_repository(client, RepositorySelector::Stable(context.repository.id.clone()),cancel).await?;
    if resolved.repository.repository != context.repository { return Err(conflict("Resolved repository does not match the selected repository.")); }
    match &context.repository.id {
        StableRepositoryId::Gitlab { project_id } => { integer(project_id)?; Ok(format!("projects/{project_id}")) },
        StableRepositoryId::Github { .. } => {
            let (owner,name) = resolved.repository.path.split_once('/').filter(|(_,name)| !name.contains('/')).ok_or_else(|| input("Invalid repository path."))?;
            Ok(format!("repos/{}/{}",enc(owner),enc(name)))
        },
    }
}
pub(crate) async fn current(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, base: &str, handle: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<Value> {
    validate_handle(client.origin(),context,handle)?;
    if handle.kind != ForgeResourceKind::Issue { return Err(input("Select an issue, not a review or comment.")); }
    let value = get(client,format!("{base}/issues/{}",number(handle)?),cancel).await?;
    if id(&value["id"])? != native_id(handle)? || (github(client) && !value["pull_request"].is_null()) || (!github(client) && id(&value["project_id"])? != context.repository.id.provider_id()) { return Err(conflict("Native issue identity changed.")); }
    Ok(value)
}
fn sorted(mut values: Vec<String>) -> Vec<String> { values.sort(); values.dedup(); values }
fn labels(value: &Value) -> Result<Vec<String>> {
    value["labels"].as_array().ok_or_else(|| input("Missing native labels."))?.iter().map(|v| v.as_str().or_else(|| v["name"].as_str()).map(str::to_owned).ok_or_else(|| input("Invalid native label."))).collect::<Result<Vec<_>>>().map(sorted)
}
fn assignees(value: &Value, gh: bool) -> Result<Vec<String>> {
    value["assignees"].as_array().ok_or_else(|| input("Missing native assignees."))?.iter().map(|v| if gh { text(v,"login").map(str::to_owned) } else { id(&v["id"]) }).collect::<Result<Vec<_>>>().map(sorted)
}
fn milestone(value: &Value) -> Result<Option<String>> { if value["milestone"].is_null() { Ok(None) } else { id(&value["milestone"]["id"]).map(Some) } }
fn snapshot(value: &Value, gh: bool) -> Result<ForgeIssueWriteSnapshot> {
    Ok(ForgeIssueWriteSnapshot { title:text(value,"title")?.into(),body:value[if gh {"body"} else {"description"}].as_str().unwrap_or("").into(),labels:labels(value)?,assignees:assignees(value,gh)?,milestone:milestone(value)?,updated_at:text(value,"updated_at")?.into(),closed:text(value,"state")? == "closed" })
}
pub async fn observe(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, target: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<ForgeIssueWriteSnapshot> {
    let base = base(client,context,cancel).await?;
    snapshot(&current(client,context,&base,target,cancel).await?,github(client))
}
fn comment_path(base: &str, parent: &ForgeResourceHandle, comment: &ForgeResourceHandle, gh: bool) -> Result<String> {
    if comment.kind != ForgeResourceKind::Comment || comment.origin != parent.origin || comment.account != parent.account || comment.repository != parent.repository { return Err(input("Comment belongs to a different account or repository.")); }
    let id = native_id(comment)?; integer(id)?;
    Ok(if gh {format!("{base}/issues/comments/{id}")} else {format!("{base}/issues/{}/notes/{id}",number(parent)?)})
}
async fn scan(client: &(impl ForgeRequester + ?Sized), mut request: ApiRequest, cancel: &CancellationToken) -> Result<Vec<Value>> {
    request.query.push(("per_page".into(),"100".into()));
    let page = paginate_rest(client,request,"",PageLimits {max_items:10000,max_pages:100},cancel).await?;
    if page.truncation.is_some() { return Err(conflict("The native collection is incomplete. No operation was retried.")); }
    Ok(page.items)
}
/// Every milestone an issue here can take. GitLab includes ancestor-group milestones
/// and lists all states by default; GitHub lists only open ones unless asked.
async fn milestones(client: &(impl ForgeRequester + ?Sized), base: &str, gh: bool, cancel: &CancellationToken) -> Result<Vec<Value>> {
    let mut request = ApiRequest::get(format!("{base}/milestones"));
    request.query.push(if gh { ("state".into(),"all".into()) } else { ("include_ancestors".into(),"true".into()) });
    scan(client,request,cancel).await
}
#[derive(Clone, Copy)]
enum MilestoneRef<'a> { Id(&'a str), Number(&'a str), Title(&'a str) }
/// Exactly one listed milestone, else an input error. GitLab numbers project and group
/// milestones independently, so a shared number is ambiguous.
fn select_milestone<'a>(values: &'a [Value], gh: bool, wanted: MilestoneRef<'_>) -> Result<&'a Value> {
    let (field, value, what) = match wanted {
        MilestoneRef::Id(value) => ("id", value, "ID"),
        MilestoneRef::Number(value) => (if gh {"number"} else {"iid"}, value, "number"),
        MilestoneRef::Title(value) => ("title", value, "title"),
    };
    let mut found = values.iter().filter(|milestone| match wanted {
        MilestoneRef::Title(_) => milestone[field].as_str() == Some(value),
        _ => id(&milestone[field]).is_ok_and(|observed| observed == value),
    });
    let Some(selected) = found.next() else { return Err(ForgeError::Input(format!("No milestone with {what} {value:?} exists in this repository."))); };
    if found.next().is_some() { return Err(ForgeError::Input(format!("More than one milestone has {what} {value:?}. Use its native ID."))); }
    Ok(selected)
}
/// Admission resolves a visible milestone number or title to the native ID that is
/// approved, sent and reconciled. Every other mutation is returned unchanged.
pub async fn resolve_milestone(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, mutation: ForgeIssueMutation, cancel: &CancellationToken) -> Result<ForgeIssueMutation> {
    let ForgeIssueMutation::Milestone { milestone: None, number, title } = &mutation else { return Ok(mutation); };
    mutation.validate().map_err(input)?;
    let wanted = match (number, title) {
        (Some(number), None) => MilestoneRef::Number(number),
        (None, Some(title)) => MilestoneRef::Title(title),
        _ => return Ok(mutation),
    };
    let base = base(client,context,cancel).await?;
    let gh = github(client);
    let values = milestones(client,&base,gh,cancel).await?;
    let milestone = Some(id(&select_milestone(&values,gh,wanted)?["id"])?);
    Ok(ForgeIssueMutation::Milestone { milestone, number: None, title: None })
}
/// The issue with this number in the selected repository, never a pull request, with the
/// observation its write precondition is captured from. A missing number is an input error.
pub async fn resolve_issue(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, number: &str, cancel: &CancellationToken) -> Result<(ForgeResourceHandle, ForgeIssueWriteSnapshot)> {
    integer(number).map_err(|_| input("Issue numbers are positive decimal strings."))?;
    let base = base(client,context,cancel).await?;
    let gh = github(client);
    let value = match get(client,format!("{base}/issues/{number}"),cancel).await {
        Err(ForgeError::NotFound(_)) => return Err(ForgeError::Input(format!("No issue #{number} exists in this repository."))),
        value => value?,
    };
    // GitHub's issues endpoint also serves pull requests by number.
    if gh && !value["pull_request"].is_null() { return Err(ForgeError::Input(format!("#{number} is a pull request, not an issue. Use a review or merge write."))); }
    if id(&value[if gh {"number"} else {"iid"}])? != number || (!gh && id(&value["project_id"])? != context.repository.id.provider_id()) { return Err(conflict("Native issue identity changed.")); }
    let native = id(&value["id"])?;
    let resource = if gh { ForgeResourceId::Github {id:native,node_id:Some(text(&value,"node_id")?.into()),number:Some(number.into())} } else { ForgeResourceId::Gitlab {id:native,number:Some(number.into())} };
    let handle = resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::Issue,resource,text(&value,if gh {"html_url"} else {"web_url"})?.into())?;
    Ok((handle,snapshot(&value,gh)?))
}
/// GitLab applies Ruby `strip` to issue titles and `rstrip` to descriptions, so a landed
/// edit ending in a newline reads back without it. Ruby strips only ASCII whitespace and
/// NUL, never Unicode spaces such as NBSP. Leading description whitespace is kept; it can
/// change Markdown meaning.
const RUBY_WHITESPACE: [char; 7] = [' ', '\t', '\n', '\u{0B}', '\u{0C}', '\r', '\0'];
pub(crate) fn stored_title(gh: bool, observed: &str, desired: &str) -> bool { observed == desired || (!gh && observed == desired.trim_matches(RUBY_WHITESPACE)) }
pub(crate) fn stored_description(gh: bool, observed: &str, desired: &str) -> bool {
    if observed == desired { return true; }
    if gh { return false; }
    let desired=desired.trim_end_matches(RUBY_WHITESPACE);
    if observed == desired { return true; }
    // GitLab normalizes CRLF to LF before storing Markdown. Preserve lone CR,
    // leading whitespace and Unicode spaces; they can change the content.
    observed.bytes().eq(desired.as_bytes().iter().enumerate().filter_map(|(i,&byte)|
        (byte!=b'\r'||desired.as_bytes().get(i+1)!=Some(&b'\n')).then_some(byte)))
}
/// Complete bounded observations for progress marker reconciliation. No cached author proof.
pub async fn comments(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, target: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<Vec<ForgeIssueCommentObservation>> {
    let base = base(client,context,cancel).await?;
    current(client,context,&base,target,cancel).await?;
    let gh = github(client);
    let path = format!("{base}/issues/{}/{}",number(target)?,if gh {"comments"} else {"notes"});
    let values = scan(client,ApiRequest::get(path),cancel).await?;
    let mut result = Vec::with_capacity(values.len());
    for value in values {
        if !gh && value["system"].as_bool() != Some(false) { continue; }
        let native = id(&value["id"])?;
        let resource = if gh { ForgeResourceId::Github {id:native.clone(),node_id:Some(text(&value,"node_id")?.into()),number:None} } else { ForgeResourceId::Gitlab {id:native.clone(),number:Some(number(target)?.into())} };
        let web = if gh { text(&value,"html_url")?.to_owned() } else { format!("{}#note_{native}",target.web_url) };
        let handle = resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::Comment,resource,web)?;
        result.push(ForgeIssueCommentObservation {handle,author_id:id(&value[if gh {"user"} else {"author"}]["id"])?,body:text(&value,"body")?.into(),updated_at:text(&value,"updated_at")?.into()});
    }
    Ok(result)
}
fn marked(body: &str, op: &ForgeMutationIdentity) -> String { format!("{body}\n\n{}",mutations::marker(op)) }
fn lock_reason(reason: ForgeIssueLockReason) -> &'static str {
    match reason { ForgeIssueLockReason::OffTopic => "off-topic", ForgeIssueLockReason::TooHeated => "too heated", ForgeIssueLockReason::Resolved => "resolved", ForgeIssueLockReason::Spam => "spam" }
}
fn close_reason(reason: ForgeIssueCloseReason) -> &'static str {
    match reason { ForgeIssueCloseReason::Completed => "completed", ForgeIssueCloseReason::NotPlanned => "not_planned", ForgeIssueCloseReason::Duplicate => "duplicate" }
}
async fn subscribed(client: &(impl ForgeRequester + ?Sized), target: &ForgeResourceHandle, observed: &Value, cancel: &CancellationToken) -> Result<bool> {
    if !github(client) { return observed["subscribed"].as_bool().ok_or_else(|| input("Missing acting-account subscription observation.")); }
    let ForgeResourceId::Github { node_id: Some(node), .. } = &target.resource else { return Err(input("Subscription requires the native issue node identity.")); };
    let value: Value = client.request(ApiRequest::graphql_query("query NoliIssueSubscription($id: ID!) { node(id:$id) { ... on Issue { id viewerSubscription } } }",json!({"id":node}),1)?,cancel).await?.json()?;
    let value = &value["data"]["node"];
    if value["id"].as_str() != Some(node) { return Err(conflict("Subscription target identity changed.")); }
    match value["viewerSubscription"].as_str() { Some("SUBSCRIBED") => Ok(true), Some("UNSUBSCRIBED" | "IGNORED") => Ok(false), _ => Err(input("Missing acting-account subscription observation.")) }
}
pub(crate) async fn lifecycle(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, base: &str, target: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<ForgeIssueLifecycleSnapshot> {
    let value = current(client,context,base,target,cancel).await?;
    let gh = github(client);
    let lock_reason = match value["active_lock_reason"].as_str() {
        None => None, Some("off-topic") => Some(ForgeIssueLockReason::OffTopic), Some("too heated") => Some(ForgeIssueLockReason::TooHeated), Some("resolved") => Some(ForgeIssueLockReason::Resolved), Some("spam") => Some(ForgeIssueLockReason::Spam), _ => return Err(input("Unknown native issue lock reason.")),
    };
    let close_reason = match value["state_reason"].as_str() {
        None | Some("reopened") => None, Some("completed") => Some(ForgeIssueCloseReason::Completed), Some("not_planned") => Some(ForgeIssueCloseReason::NotPlanned), Some("duplicate") => Some(ForgeIssueCloseReason::Duplicate), _ => return Err(input("Unknown native issue close reason.")),
    };
    Ok(ForgeIssueLifecycleSnapshot {handle:target.clone(),updated_at:text(&value,"updated_at")?.into(),locked:value[if gh {"locked"} else {"discussion_locked"}].as_bool().ok_or_else(|| input("Missing discussion lock observation."))?,lock_reason,subscribed:subscribed(client,target,&value,cancel).await?,close_reason})
}
fn validate(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeIssueMutation) -> Result<()> {
    validate_handle(client.origin(),&op.context,&op.target)?;
    mutation.validate().map_err(input)?;
    if !matches!(&op.payload, ForgeMutationPayload::Issue { mutation: approved } if approved == mutation) { return Err(input("Issue change differs from its journaled payload.")); }
    if op.actor.account != op.context.account || op.actor.origin != op.context.repository.origin || op.actor.authorization_generation != op.context.authorization_generation || op.actor.binding_generation != op.context.binding_generation || op.actor.user_id.is_empty() || mutations::payload_digest(&op.payload)? != op.payload_digest { return Err(input("Issue operation authority or exact payload changed.")); }
    if matches!(mutation,ForgeIssueMutation::Create { .. }) != (op.target.kind == ForgeResourceKind::Repository) { return Err(input("Issue creation requires a repository; other writes require an issue.")); }
    Ok(())
}
/// Returns one exact request for172's admitted final-send callback, never dispatches.
pub async fn prepare(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeIssueMutation, cancel: &CancellationToken) -> Result<ApiRequest> {
    if let ForgeIssueMutation::Gitlab { mutation } = mutation { return crate::gitlab_issues::prepare(client,op,mutation,cancel).await; }
    if matches!(mutation,ForgeIssueMutation::UploadAttachment {..}|ForgeIssueMutation::DeleteOwnAttachment {..}) {return crate::issue_attachments::prepare(client,op,None,cancel).await;}
    validate(client,op,mutation)?;
    let base = base(client,&op.context,cancel).await?;
    let gh = github(client);
    let observed = if matches!(mutation,ForgeIssueMutation::Create {..}) { None } else { Some(current(client,&op.context,&base,&op.target,cancel).await?) };
    let precondition = match (mutation,&op.precondition,observed.as_ref()) {
        (ForgeIssueMutation::Create {..},ForgeMutationPrecondition::Create,None) => true,
        // A top-level note does not replace issue fields. Explicit timestamp
        // preconditions remain strict below for callers intentionally pinning an edit.
        (ForgeIssueMutation::Comment {..},ForgeMutationPrecondition::Metadata|ForgeMutationPrecondition::Create,Some(_)) => true,
        // Add/remove are provider-native deltas. Unrelated concurrent labels are preserved.
        (ForgeIssueMutation::AddLabels {..} | ForgeIssueMutation::RemoveLabel {..},ForgeMutationPrecondition::Labels {..},Some(_)) => true,
        (ForgeIssueMutation::Assignees {..},ForgeMutationPrecondition::Assignees {values},Some(value)) => assignees(value,gh)? == *values,
        (_,ForgeMutationPrecondition::UpdatedAt {value:expected},Some(value)) => crate::changes::same_timestamp(text(value,"updated_at")?, expected),
        _ => false,
    };
    if !precondition { return Err(conflict("Upstream changed. Review a fresh diff and approve again.")); }
    use ForgeIssueMutation::*;
    use MutationMethod::{Post,Put,Patch,Delete};
    let issue_path = if observed.is_some() { format!("{base}/issues/{}",number(&op.target)?) } else { format!("{base}/issues") };
    let (method,path,body) = match mutation {
        Github {mutation:change} => return crate::github_issue_fields::prepare(client,op,change,cancel).await,
        Lifecycle { operation } => return crate::issue_lifecycle::prepare(client,op,operation,&base,observed.as_ref().ok_or_else(|| input("Lifecycle requires an observed issue."))?,cancel).await,
        Gitlab { .. } | UploadAttachment {..} | DeleteOwnAttachment {..} => return Err(input("Issue operations require their typed dispatcher.")),
        Create {title,body} => (Post,issue_path,if gh {json!({"title":title,"body":marked(body,op)})} else {json!({"title":title,"description":marked(body,op)})}),
        Edit {title,body} => {
            let mut fields = serde_json::Map::new();
            if let Some(title) = title { fields.insert("title".into(),json!(title)); }
            if let Some(body) = body { fields.insert(if gh {"body"} else {"description"}.into(),json!(body)); }
            (if gh {Patch} else {Put},issue_path,Value::Object(fields))
        },
        Comment {body} => (Post,format!("{issue_path}/{}",if gh {"comments"} else {"notes"}),json!({"body":marked(body,op)})),
        EditOwnComment {comment,expected_body,expected_updated_at,..} | DeleteOwnComment {comment,expected_body,expected_updated_at} => {
            validate_handle(client.origin(),&op.context,comment)?;
            // Membership in the parent's complete discussion proves the GitHub global comment ID belongs here.
            let comments = comments(client,&op.context,&op.target,cancel).await?;
            let observed = comments.iter().find(|value| value.handle.same_resource(comment)).ok_or_else(|| conflict("Comment is not present in this issue's complete discussion."))?;
            if observed.author_id != op.actor.user_id { return Err(ForgeError::PermissionDenied("Only your own comments can be changed.".into())); }
            if observed.body != *expected_body || !crate::changes::same_timestamp(&observed.updated_at, expected_updated_at) { return Err(conflict("Comment changed. Review it before changing it.")); }
            let path = comment_path(&base,&op.target,comment,gh)?;
            if let EditOwnComment {body,..} = mutation { (if gh {Patch} else {Put},path,json!({"body":body})) }
            else { (Delete,path,Value::Null) }
        },
        AddLabels {labels} => (if gh {Post} else {Put},if gh {format!("{issue_path}/labels")} else {issue_path},if gh {json!({"labels":labels})} else {json!({"add_labels":labels.join(",")})}),
        RemoveLabel {label} => (if gh {Delete} else {Put},if gh {format!("{issue_path}/labels/{}",enc(label))} else {issue_path},if gh {Value::Null} else {json!({"remove_labels":label})}),
        Assignees {users} => (if gh {Patch} else {Put},issue_path,if gh {json!({"assignees":users})} else {json!({"assignee_ids":users.iter().map(|v| integer(v)).collect::<Result<Vec<_>>>()?})}),
        Milestone {milestone,number:None,title:None} => {
            let native = if let Some(expected) = milestone {
                let values = milestones(client,&base,gh,cancel).await?;
                let selected = select_milestone(&values,gh,MilestoneRef::Id(expected))?;
                // GitHub assigns by per-repository number; GitLab by global ID.
                Some(integer(&id(&selected[if gh {"number"} else {"id"}])?)?)
            } else { None };
            (if gh {Patch} else {Put},issue_path,if gh {json!({"milestone":native})} else {json!({"milestone_id":native.unwrap_or(0)})})
        },
        Milestone {..} => return Err(input("Resolve the milestone number or title to its native ID before preparing.")),
        State {closed} => (if gh {Patch} else {Put},issue_path,if gh {json!({"state":if *closed {"closed"} else {"open"}})} else {json!({"state_event":if *closed {"close"} else {"reopen"}})}),
        Close {reason} => {
            if !gh { return Err(ForgeError::Unsupported("Close reasons are a GitHub issue capability.".into())); }
            if *reason==ForgeIssueCloseReason::Duplicate {
                let ForgeResourceId::Github {node_id:Some(node),..}=&op.target.resource else {return Err(input("Duplicate closure requires its native issue node identity."));};
                return ApiRequest::graphql_mutation("mutation NoliCloseIssue($input:CloseIssueInput!) { closeIssue(input:$input) { clientMutationId issue { id state stateReason } } }",json!({"input":{"issueId":node,"stateReason":"DUPLICATE","clientMutationId":op.operation_id}}),1);
            }
            (Patch,issue_path,json!({"state":"closed","state_reason":close_reason(*reason)}))
        },
        Lock {locked,reason,expected_locked} => {
            let value = observed.as_ref().ok_or_else(|| input("Missing issue observation."))?;
            if value[if gh {"locked"} else {"discussion_locked"}].as_bool() != Some(*expected_locked) { return Err(conflict("Issue discussion lock changed. Review again.")); }
            if !gh && reason.is_some() { return Err(ForgeError::Unsupported("GitLab discussion locks have no reason field.".into())); }
            if gh { (if *locked {Put} else {Delete},format!("{issue_path}/lock"),reason.map_or(Value::Null,|reason| json!({"lock_reason":lock_reason(reason)}))) }
            else { (Put,issue_path,json!({"discussion_locked":locked})) }
        },
        Subscription {subscribed:desired,expected_subscribed} => {
            if subscribed(client,&op.target,observed.as_ref().ok_or_else(|| input("Missing issue observation."))?,cancel).await? != *expected_subscribed { return Err(conflict("Acting-account subscription changed. Review again.")); }
            if gh {
                let ForgeResourceId::Github {node_id:Some(node),..} = &op.target.resource else { return Err(input("Subscription requires a native issue node.")); };
                return ApiRequest::graphql_mutation("mutation NoliIssueSubscription($input: UpdateSubscriptionInput!) { updateSubscription(input:$input) { subscribable { id } } }",json!({"input":{"subscribableId":node,"state":if *desired {"SUBSCRIBED"} else {"UNSUBSCRIBED"}}}),1);
            }
            (Post,format!("{issue_path}/{}",if *desired {"subscribe"} else {"unsubscribe"}),Value::Null)
        },
        AddSubIssue {child} => {
            if child.same_resource(&op.target) { return Err(input("An issue cannot be its own child.")); }
            let hierarchy = crate::forge_issues::read(client, &op.context, &ForgeIssueRead::Relations {
                handle: op.target.clone(), kind: ForgeIssueRelationKind::Children, page: 1,
            }, cancel).await?;
            if !matches!(hierarchy, ForgeIssueData::Relations(ForgeIssueRelations {
                support: ForgeFeatureSupport::Supported, write_permission: ForgeAccountPermission::Allowed, ..
            })) {
                return Err(ForgeError::PermissionDenied("Hierarchy write permission is not confirmed for this account and parent.".into()));
            }
            current(client,&op.context,&base,child,cancel).await?;
            if gh { (Post,format!("{issue_path}/sub_issues"),json!({"sub_issue_id":integer(native_id(child)?)?})) }
            else {
                return ApiRequest::graphql_mutation("mutation NoliAddChild($input: WorkItemHierarchyAddChildrenItemsInput!) { workItemHierarchyAddChildrenItems(input:$input) { addedChildren { id } errors } }",json!({"input":{"id":format!("gid://gitlab/WorkItem/{}",native_id(&op.target)?),"childrenIds":[format!("gid://gitlab/WorkItem/{}",native_id(child)?)]}}),1);
            }
        },
    };
    Ok(ApiRequest::mutation(method,path,if body.is_null() {None} else {Some(serde_json::to_vec(&body).map_err(|_| input("Cannot encode issue write."))?)}))
}

/// Ambiguous markers and incomplete observations are not evidence of absence.
pub fn find_comment_marker<'a>(comments: &'a [ForgeIssueCommentObservation], marker: &str, author_id: &str) -> Result<Option<&'a ForgeIssueCommentObservation>> {
    if marker.is_empty() { return Err(input("A nonempty correlation marker is required.")); }
    let mut candidates = comments.iter().filter(|comment| comment.body.contains(marker));
    let Some(comment) = candidates.next() else { return Ok(None); };
    if candidates.next().is_some() || comment.body.matches(marker).count() != 1 || comment.author_id != author_id {
        return Err(conflict("The comment marker is ambiguous or belongs to another author. No write was retried."));
    }
    Ok(Some(comment))
}

pub async fn reconcile(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeIssueMutation, cancel: &CancellationToken) -> Result<Reconciliation> {
    if let ForgeIssueMutation::Gitlab { mutation } = mutation { return crate::gitlab_issues::reconcile(client,op,mutation,cancel).await; }
    if matches!(mutation,ForgeIssueMutation::UploadAttachment {..}|ForgeIssueMutation::DeleteOwnAttachment {..}) {return crate::issue_attachments::reconcile(client,op,cancel).await;}
    validate(client,op,mutation)?;
    use ForgeIssueMutation::*;
    use ForgeIssueWriteEvidence as E;
    let gh = github(client);
    let evidence = match mutation {
        Github {mutation:change} => {
            if !crate::github_issue_fields::reconcile(client,op,change,cancel).await? { return Ok(unknown("The exact GitHub issue field change is not visible. Nothing was retried.")); }
            E::Github {mutation:change.clone()}
        },
        Lifecycle { operation } => return crate::issue_lifecycle::reconcile(client,op,operation,cancel).await,
        Create {title,body} => {
            let base = base(client,&op.context,cancel).await?;
            let mut request = ApiRequest::get(format!("{base}/issues"));
            request.query.push(("state".into(),"all".into()));
            if !gh { request.query.push(("scope".into(),"all".into())); }
            let values = scan(client,request,cancel).await?;
            let key = if gh {"body"} else {"description"};
            let marker = mutations::marker(op);
            let mut candidates = values.iter().filter(|value| value[key].as_str().is_some_and(|body| body.contains(&op.operation_id)));
            let Some(value) = candidates.next() else { return Ok(unknown("No exact issue marker was observed. The create operation was not retried.")); };
            if candidates.next().is_some() || value[key].as_str() != Some(marked(body,op).as_str()) || value["title"].as_str() != Some(title) || id(&value[if gh {"user"} else {"author"}]["id"])? != op.actor.user_id || (gh && !value["pull_request"].is_null()) || (!gh && id(&value["project_id"])? != op.context.repository.id.provider_id()) { return Ok(unknown("Created issue marker, author, repository or exact payload differs.")); }
            let native_id = id(&value["id"])?;
            let resource = if gh { ForgeResourceId::Github {id:native_id.clone(),node_id:Some(text(value,"node_id")?.into()),number:Some(id(&value["number"])?) } } else { ForgeResourceId::Gitlab {id:native_id.clone(),number:Some(id(&value["iid"])?) } };
            let result = resource_handle(client.origin(),&op.context.account,&op.context.repository.id,ForgeResourceKind::Issue,resource,text(value,if gh {"html_url"} else {"web_url"})?.into())?;
            E::Text {result,native_id,author_id:op.actor.user_id.clone(),marker}
        },
        Comment {body} => {
            let observations = comments(client,&op.context,&op.target,cancel).await?;
            let marker = mutations::marker(op);
            let comment = match find_comment_marker(&observations,&marker,&op.actor.user_id) { Ok(Some(value)) => value, Ok(None) => return Ok(unknown("No comment marker was observed. No comment was retried.")), Err(_) => return Ok(unknown("The comment marker or author is ambiguous. No comment was retried.")) };
            if comment.body != marked(body,op) { return Ok(unknown("The marked comment body differs from the approved payload.")); }
            E::Text {result:comment.handle.clone(),native_id:native_id(&comment.handle)?.into(),author_id:comment.author_id.clone(),marker}
        },
        EditOwnComment {comment,body,..} => {
            let observations = comments(client,&op.context,&op.target,cancel).await?;
            let Some(value) = observations.iter().find(|value| value.handle.same_resource(comment)) else { return Ok(unknown("The edited comment is absent. It was not recreated.")); };
            if value.author_id != op.actor.user_id || value.body != *body { return Ok(unknown("Edited comment author or body does not match.")); }
            E::CommentEdit {comment:comment.clone(),body:body.clone(),author_id:op.actor.user_id.clone()}
        },
        DeleteOwnComment {comment,..} => {
            validate_handle(client.origin(),&op.context,comment)?;
            comment_path("",&op.target,comment,gh)?;
            // Only a complete, authorized parent discussion proves absence. A missing
            // parent or a denied/truncated collection never turns into a deletion receipt.
            let observations = comments(client,&op.context,&op.target,cancel).await?;
            if observations.iter().any(|value| value.handle.same_resource(comment)) { return Ok(unknown("The deleted comment is still present. Nothing was retried.")); }
            E::CommentDeleted {comment:comment.clone(),author_id:op.actor.user_id.clone()}
        },
        Lock {locked,reason,..} => {
            let base = base(client,&op.context,cancel).await?;
            let value = current(client,&op.context,&base,&op.target,cancel).await?;
            if value[if gh {"locked"} else {"discussion_locked"}].as_bool() != Some(*locked) || (gh && *locked && value["active_lock_reason"].as_str() != reason.map(lock_reason)) { return Ok(unknown("The approved discussion lock is not visible.")); }
            E::Lock {locked:*locked,reason:*reason}
        },
        Subscription {subscribed:desired,..} => {
            let base = base(client,&op.context,cancel).await?;
            let value = current(client,&op.context,&base,&op.target,cancel).await?;
            if subscribed(client,&op.target,&value,cancel).await? != *desired { return Ok(unknown("The acting-account subscription is not visible.")); }
            E::Subscription {subscribed:*desired}
        },
        Close {reason} => {
            let base = base(client,&op.context,cancel).await?;
            let value = current(client,&op.context,&base,&op.target,cancel).await?;
            if !gh || value["state"] != "closed" || value["state_reason"].as_str() != Some(close_reason(*reason)) { return Ok(unknown("The exact approved close reason is not visible.")); }
            E::Close {reason:*reason}
        },
        AddSubIssue {child} => {
            let mut found = false;
            for page in 1..=FORGE_ISSUE_MAX_PAGES {
                let data = crate::forge_issues::read(client,&op.context,&ForgeIssueRead::Relations {handle:op.target.clone(),kind:ForgeIssueRelationKind::Children,page},cancel).await?;
                let ForgeIssueData::Relations(relations) = data else { return Err(input("Invalid native hierarchy observation.")); };
                if !matches!(relations.support,ForgeFeatureSupport::Supported) || !matches!(relations.permission,ForgeAccountPermission::Allowed) { return Ok(unknown("The native hierarchy is not visible to this account.")); }
                found |= relations.page.items.iter().any(|item| item.target.same_resource(child));
                if relations.page.truncated { return Ok(unknown("The native child collection is incomplete.")); }
                if relations.page.next_page.is_none() { break; }
            }
            if !found { return Ok(unknown("The child association is not visible. It was not retried.")); }
            E::SubIssue {child:child.clone()}
        },
        _ => {
            let current = observe(client,&op.context,&op.target,cancel).await?;
            match mutation {
                Edit {title,body} if title.as_ref().is_none_or(|v| stored_title(gh,&current.title,v)) && body.as_ref().is_none_or(|v| stored_description(gh,&current.body,v)) => E::Edit {title:title.clone(),body:body.clone()},
                AddLabels {labels} if labels.iter().all(|label| current.labels.contains(label)) => E::LabelsAdded {labels:labels.clone()},
                RemoveLabel {label} if !current.labels.contains(label) => E::LabelRemoved {label:label.clone()},
                Assignees {users} if *users == current.assignees => E::Assignees {users:users.clone()},
                Milestone {milestone,number:None,title:None} if *milestone == current.milestone => E::Milestone {milestone:milestone.clone()},
                State {closed} if *closed == current.closed => E::State {closed:*closed},
                _ => return Ok(unknown("The exact approved issue change is not visible. Nothing was retried.")),
            }
        },
    };
    Ok(Reconciliation::Acknowledged(ForgeMutationEvidence::Issue {evidence}))
}

/// Rebase is a read-only preview. It never stores a grant or dispatches a request.
pub fn rebase(draft: ForgeIssueDraft, current: Option<ForgeIssueWriteSnapshot>, current_comment: Option<&ForgeIssueCommentObservation>) -> Result<ForgeIssueDraftRebase> {
    let mut changed_upstream = Vec::new();
    let mut conflicting_fields = Vec::new();
    let mut mutation = draft.content.mutation.clone();
    match (&draft.content.base,&current) {
        (Some(base),Some(current)) => {
            let changed = [("title",base.title != current.title),("body",base.body != current.body),("labels",base.labels != current.labels),("assignees",base.assignees != current.assignees),("milestone",base.milestone != current.milestone),("state",base.closed != current.closed)];
            changed_upstream.extend(changed.into_iter().filter(|(_,changed)| *changed).map(|(name,_)| name.to_owned()));
            match &mut mutation {
                ForgeIssueMutation::Edit {title,body} => {
                    if title.is_some() && base.title != current.title { conflicting_fields.push("title".into()); }
                    if body.is_some() && base.body != current.body { conflicting_fields.push("body".into()); }
                },
                ForgeIssueMutation::Assignees {..} if base.assignees != current.assignees => conflicting_fields.push("assignees".into()),
                ForgeIssueMutation::Milestone {..} if base.milestone != current.milestone => conflicting_fields.push("milestone".into()),
                ForgeIssueMutation::EditOwnComment {comment,expected_body,expected_updated_at,..} => {
                    let observed = current_comment.filter(|value| value.handle.same_resource(comment)).ok_or_else(|| conflict("The draft's comment is no longer visible."))?;
                    if *expected_body != observed.body || !crate::changes::same_timestamp(expected_updated_at, &observed.updated_at) { changed_upstream.push("comment".into()); conflicting_fields.push("comment".into()); }
                    expected_body.clone_from(&observed.body);
                    expected_updated_at.clone_from(&observed.updated_at);
                },
                _ => {},
            }
        },
        (None,None) if matches!(mutation,ForgeIssueMutation::Create {..}) => {},
        _ => return Err(conflict("Draft and upstream observation do not name the same kind of resource.")),
    }
    Ok(ForgeIssueDraftRebase {draft,current,mutation,changed_upstream,conflicting_fields})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn milestone_selection_is_exact_and_fails_closed_on_ambiguity() {
        // A GitLab project milestone and an ancestor-group milestone may share a number.
        let gitlab = [json!({"id":75,"iid":11,"title":"Post-build follow-up","project_id":37}),json!({"id":90,"iid":11,"title":"Group plan","group_id":5})];
        assert!(matches!(select_milestone(&gitlab,false,MilestoneRef::Number("11")),Err(ForgeError::Input(_))));
        assert!(select_milestone(&gitlab,false,MilestoneRef::Title("Post-build follow-up")).is_ok_and(|value| value["id"] == 75));
        assert!(select_milestone(&gitlab,false,MilestoneRef::Id("90")).is_ok_and(|value| value["title"] == "Group plan"));
        assert!(matches!(select_milestone(&gitlab,false,MilestoneRef::Title("post-build follow-up")),Err(ForgeError::Input(_))));
        // GitHub numbers are `number`; a GitLab-shaped `iid` is not a GitHub number.
        let github = [json!({"id":7001,"number":3,"title":"Tasks"}),json!({"id":7002,"number":4,"title":"Tasks"})];
        assert!(select_milestone(&github,true,MilestoneRef::Number("3")).is_ok_and(|value| value["id"] == 7001));
        assert!(matches!(select_milestone(&github,true,MilestoneRef::Title("Tasks")),Err(ForgeError::Input(_))));
        assert!(matches!(select_milestone(&gitlab,true,MilestoneRef::Number("11")),Err(ForgeError::Input(_))));
    }
}
