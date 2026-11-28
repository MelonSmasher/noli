use super::*;
use crate::{mutations::{marker, Reconciliation}, transport::{MutationMethod, PageLimits, paginate_rest}};

fn denied() -> ForgeError { ForgeError::PermissionDenied("The acting account has no confirmed permission for this review action.".into()) }
fn unsupported(message: &str) -> ForgeError { ForgeError::Unsupported(message.into()) }
fn numeric(value: &str) -> Result<u64> {
    value.parse::<u64>().ok().filter(|id| *id > 0 && id.to_string() == value)
        .ok_or_else(|| input("Choose a native positive numeric identity."))
}
fn names(values: &[String], limit: usize) -> Result<()> {
    if values.len() > limit || values.iter().any(|v| v.trim().is_empty() || v.len() > 255 || v.chars().any(char::is_control))
        || values.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(input("Native identities must be bounded, sorted and unique."));
    }
    Ok(())
}
pub(super) fn validate_action(action: &ForgeReviewLifecycleAction) -> Result<()> {
    match action {
        ForgeReviewLifecycleAction::SetLabels { labels } => names(labels, 100)?,
        ForgeReviewLifecycleAction::SetAssignees { users } => names(users, 10)?,
        ForgeReviewLifecycleAction::SetMilestone { milestone: Some(id) } => { numeric(id)?; },
        ForgeReviewLifecycleAction::SetLocked { locked: false, reason: Some(_) } => return Err(input("An unlock action cannot specify a lock reason.")),
        ForgeReviewLifecycleAction::SetTodo { pending, todo_id } => {
            if *pending != todo_id.is_none() { return Err(input("Create a todo without an ID or complete the selected todo ID.")); }
            if let Some(id) = todo_id { numeric(id)?; }
        },
        ForgeReviewLifecycleAction::GitlabRevert { branch, expected_target_sha } => {
            if branch.is_empty() || branch.len() > 1024 || branch.starts_with('-') || branch.chars().any(char::is_control) || !valid_sha(expected_target_sha) {
                return Err(input("Choose an existing revert branch and its full displayed SHA."));
            }
        },
        ForgeReviewLifecycleAction::GithubRevert { title, body, .. } => {
            if title.trim().is_empty() || title.len() > 1024 || title.chars().any(char::is_control) || body.len() > 128 * 1024 || body.contains('\0') || body.contains("noli-op:") {
                return Err(input("Enter a revert title and bounded body without reserved operation markers."));
            }
        },
        ForgeReviewLifecycleAction::SetMergeOptions { options: ForgeReviewMergeOptions::Gitlab { squash, remove_source_branch, allow_collaboration, merge_after } } => {
            if squash.is_none() && remove_source_branch.is_none() && allow_collaboration.is_none() && merge_after.is_none() {
                return Err(input("Choose a merge option to change."));
            }
            if let Some(ForgeReviewMergeAfter::At { timestamp }) = merge_after {
                if crate::parse_time_ms(timestamp).is_none() { return Err(input("Merge-after requires an RFC 3339 timestamp.")); }
            }
        },
        _ => {},
    }
    Ok(())
}
fn expected(op: &ForgeMutationIdentity) -> Result<(&str, &str, &str)> {
    match &op.precondition {
        ForgeMutationPrecondition::Review { head_sha, base_sha, updated_at }
            if valid_sha(head_sha) && valid_sha(base_sha) && crate::parse_time_ms(updated_at).is_some() => Ok((head_sha, base_sha, updated_at)),
        _ => Err(input("Lifecycle changes require the displayed review revision.")),
    }
}
fn mutation(method: MutationMethod, path: String, body: Value) -> Result<ApiRequest> {
    Ok(ApiRequest::mutation(method, path, Some(serde_json::to_vec(&body).map_err(|_| input("Cannot encode the lifecycle change."))?)))
}
fn issue_api(t: &Target) -> Result<String> {
    let (repository, _) = t.api.split_once("/pulls/").ok_or_else(|| bad("Invalid pull request path."))?;
    Ok(format!("{repository}/issues/{}", t.number))
}
fn project_api(t: &Target) -> Result<&str> {
    t.api.split_once("/merge_requests/").map(|(project, _)| project).ok_or_else(|| bad("Invalid merge request path."))
}
async fn github_capability(client: &(impl ForgeRequester + ?Sized), t: &Target, field: &str, cancel: &CancellationToken) -> Result<Value> {
    // Field names are selected by the typed match below, never supplied by callers.
    let node = text(&t.value, "node_id")?;
    let query = format!("query($id:ID!){{node(id:$id){{... on PullRequest{{id {field}}}}}}}");
    let value = graphql(client, &query, json!({"id": node}), cancel).await?;
    if text(&value["data"]["node"], "id")? != node { return Err(conflict()); }
    Ok(value["data"]["node"].clone())
}
async fn require_github_capability(client: &(impl ForgeRequester + ?Sized), t: &Target, field: &str, cancel: &CancellationToken) -> Result<()> {
    let value = github_capability(client, t, field, cancel).await?;
    if value[field].as_bool() != Some(true) { return Err(denied()); }
    Ok(())
}
async fn github_repository_permission(client: &(impl ForgeRequester + ?Sized), t: &Target, triage: bool, cancel: &CancellationToken) -> Result<()> {
    let (repository, _) = t.api.split_once("/pulls/").ok_or_else(|| bad("Invalid pull request path."))?;
    let value = get(client, repository.into(), cancel).await?;
    if id(&value, "id")? != id(&t.value["base"]["repo"], "id")? { return Err(conflict()); }
    let permissions = &value["permissions"];
    if permissions["push"].as_bool() != Some(true) && permissions["admin"].as_bool() != Some(true) && !(triage && permissions["triage"].as_bool() == Some(true)) {
        return Err(denied());
    }
    Ok(())
}
async fn require_gitlab_owner(client: &(impl ForgeRequester + ?Sized), t: &Target, op: &ForgeMutationIdentity, cancel: &CancellationToken) -> Result<()> {
    let actor = get(client, "user".into(), cancel).await?;
    if id(&actor, "id")? != op.actor.user_id { return Err(denied()); }
    if actor["is_admin"].as_bool() == Some(true) { return Ok(()); }
    let project = get(client, project_api(t)?.into(), cancel).await?;
    if id(&project, "id")? != op.context.repository.id.provider_id() { return Err(conflict()); }
    if !["project_access", "group_access"].iter().any(|key| project["permissions"][key]["access_level"].as_u64().is_some_and(|level| level >= 50)) {
        return Err(denied());
    }
    Ok(())
}
async fn gitlab_branch(client: &(impl ForgeRequester + ?Sized), project: &str, branch: &str, cancel: &CancellationToken) -> Result<Value> {
    let value = get(client, format!("{project}/repository/branches/{}", enc(branch)), cancel).await?;
    if text(&value, "name")? != branch || !valid_sha(text(&value["commit"], "id")?) { return Err(conflict()); }
    if value["can_push"].as_bool() != Some(true) { return Err(denied()); }
    Ok(value)
}
async fn todo_pages(client: &(impl ForgeRequester + ?Sized), request: ApiRequest, cancel: &CancellationToken) -> Result<Vec<Value>> {
    let mut values=Vec::new();
    for number in 1..=20 {
        let page=request_rest_page::<Value>(client,request.clone(),"",number,50,cancel).await?;
        if page.truncated{return Err(bad("Todo lookup is incomplete; no action was admitted."));}
        values.extend(page.items);
        if page.next_page.is_none(){return Ok(values);}
    }
    Err(bad("Todo lookup exceeded its page bound."))
}
async fn pending_todos(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, cancel: &CancellationToken) -> Result<Vec<Value>> {
    pending_todos_for(client,&op.context,&op.target,cancel).await
}
async fn pending_todos_for(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, handle: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<Vec<Value>> {
    let mut request = ApiRequest::get("todos");
    request.query = vec![("project_id".into(), context.repository.id.provider_id().into()), ("type".into(), "MergeRequest".into()), ("state".into(), "pending".into())];
    let page=todo_pages(client,request,cancel).await?;
    let target_id = match &handle.resource { ForgeResourceId::Gitlab { id, .. } => id, _ => return Err(input("GitLab todos require a GitLab merge request.")) };
    let mut result = Vec::new();
    for todo in page {
        if todo["target_type"].as_str() == Some("MergeRequest") && id(&todo["project"], "id")? == context.repository.id.provider_id() && id(&todo["target"], "id")? == *target_id {
            if todo["state"].as_str() != Some("pending") { return Err(bad("The todo endpoint did not honor its state filter.")); }
            id(&todo, "id")?;
            result.push(todo);
        }
    }
    Ok(result)
}
pub(super) async fn read(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, handle: &ForgeResourceHandle, t: &Target, cancel: &CancellationToken) -> Result<ForgeReviewLifecycleState> {
    if t.github {
        let value=github_capability(client,t,"viewerSubscription",cancel).await?;
        let subscribed=match text(&value,"viewerSubscription")? {
            "SUBSCRIBED"=>true,"UNSUBSCRIBED"|"IGNORED"=>false,
            _=>return Err(bad("Subscription state is unavailable.")),
        };
        Ok(ForgeReviewLifecycleState{subscribed,pending_todo_ids:Vec::new()})
    }else{
        let pending_todo_ids=pending_todos_for(client,context,handle,cancel).await?.iter().map(|todo|id(todo,"id")).collect::<Result<Vec<_>>>()?;
        Ok(ForgeReviewLifecycleState{subscribed:boolean(&t.value,"subscribed")?,pending_todo_ids})
    }
}
fn require_update(current: &ForgeReviewDetail) -> Result<()> {
    if !current.permissions.update { return Err(denied()); }
    Ok(())
}
fn merged(t: &Target) -> bool {
    if t.github { t.value["merged"].as_bool() == Some(true) } else { t.value["state"].as_str() == Some("merged") }
}
fn merge_options_body(options: &ForgeReviewMergeOptions, github: bool) -> Result<Value> {
    match (options, github) {
        (ForgeReviewMergeOptions::Github { maintainer_can_modify }, true) => Ok(json!({"maintainer_can_modify": maintainer_can_modify})),
        (ForgeReviewMergeOptions::Gitlab { squash, remove_source_branch, allow_collaboration, merge_after }, false) => {
            let mut fields = serde_json::Map::new();
            if let Some(value) = squash { fields.insert("squash".into(), json!(value)); }
            if let Some(value) = remove_source_branch { fields.insert("remove_source_branch".into(), json!(value)); }
            if let Some(value) = allow_collaboration { fields.insert("allow_collaboration".into(), json!(value)); }
            if let Some(value) = merge_after {
                fields.insert("merge_after".into(), match value { ForgeReviewMergeAfter::Clear => Value::Null, ForgeReviewMergeAfter::At { timestamp } => json!(timestamp) });
            }
            Ok(Value::Object(fields))
        },
        _ => Err(unsupported("Merge options belong to the other provider.")),
    }
}
fn validate_provider(action: &ForgeReviewLifecycleAction, github: bool) -> Result<()> {
    match action {
        ForgeReviewLifecycleAction::Delete | ForgeReviewLifecycleAction::SetTodo { .. } | ForgeReviewLifecycleAction::GitlabRevert { .. } if github => Err(unsupported("This lifecycle operation is supported only by GitLab.")),
        ForgeReviewLifecycleAction::GithubRevert { .. } if !github => Err(unsupported("This lifecycle operation is supported only by GitHub.")),
        ForgeReviewLifecycleAction::SetLocked { reason: Some(_), .. } if !github => Err(unsupported("GitLab discussion locks do not accept GitHub lock reasons.")),
        ForgeReviewLifecycleAction::SetMergeOptions { options } => { merge_options_body(options, github)?; Ok(()) },
        _ => Ok(()),
    }
}

pub(super) async fn prepare(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, t: &Target, current: &ForgeReviewDetail, action: &ForgeReviewLifecycleAction, cancel: &CancellationToken) -> Result<ApiRequest> {
    validate_action(action)?;
    validate_provider(action, t.github)?;
    let (head, base, updated) = expected(op)?;
    if current.actor.id != op.actor.user_id { return Err(denied()); }
    if current.revision.head_sha != head || current.revision.base_sha != base || !crate::changes::same_timestamp(&current.revision.updated_at,updated) { return Err(conflict()); }
    match action {
        ForgeReviewLifecycleAction::SetState { closed } => {
            if merged(t) || current.open == !*closed { return Err(conflict()); }
            if t.github { require_github_capability(client, t, if *closed { "viewerCanClose" } else { "viewerCanReopen" }, cancel).await?; }
            else { require_update(current)?; }
            mutation(if t.github { MutationMethod::Patch } else { MutationMethod::Put }, t.api.clone(), if t.github { json!({"state": if *closed { "closed" } else { "open" }}) } else { json!({"state_event": if *closed { "close" } else { "reopen" }}) })
        },
        ForgeReviewLifecycleAction::Delete => {
            if t.github { return Err(unsupported("GitHub does not support deleting pull requests.")); }
            require_gitlab_owner(client, t, op, cancel).await?;
            Ok(ApiRequest::mutation(MutationMethod::Delete, t.api.clone(), None))
        },
        ForgeReviewLifecycleAction::SetLocked { locked, reason } => {
            if t.github {
                github_repository_permission(client, t, true, cancel).await?;
                if boolean(&t.value, "locked")? == *locked { return Err(conflict()); }
                let body = reason.map(|reason| json!({"lock_reason": match reason { ForgeReviewLockReason::OffTopic => "off-topic", ForgeReviewLockReason::TooHeated => "too heated", ForgeReviewLockReason::Resolved => "resolved", ForgeReviewLockReason::Spam => "spam" }})).unwrap_or_else(|| json!({}));
                mutation(if *locked { MutationMethod::Put } else { MutationMethod::Delete }, format!("{}/lock", issue_api(t)?), body)
            } else {
                if reason.is_some() { return Err(unsupported("GitLab discussion locks do not accept GitHub lock reasons.")); }
                require_update(current)?;
                if boolean(&t.value, "discussion_locked")? == *locked { return Err(conflict()); }
                mutation(MutationMethod::Put, t.api.clone(), json!({"discussion_locked": locked}))
            }
        },
        ForgeReviewLifecycleAction::UpdateBranch => {
            if !current.open { return Err(conflict()); }
            if t.github {
                require_github_capability(client, t, "viewerCanUpdateBranch", cancel).await?;
                mutation(MutationMethod::Put, format!("{}/update-branch", t.api), json!({"expected_head_sha": head}))
            } else {
                let source = id(&t.value, "source_project_id")?;
                let branch = gitlab_branch(client, &format!("projects/{source}"), &current.head_ref, cancel).await?;
                if text(&branch["commit"], "id")? != head { return Err(conflict()); }
                if t.value["rebase_in_progress"].as_bool() == Some(true) { return Err(conflict()); }
                mutation(MutationMethod::Put, format!("{}/rebase", t.api), json!({"skip_ci": false}))
            }
        },
        ForgeReviewLifecycleAction::GithubRevert { title, body, draft } => {
            if !t.github { return Err(unsupported("GitHub revert pull requests are unavailable on GitLab.")); }
            if !merged(t) { return Err(conflict()); }
            github_repository_permission(client, t, false, cancel).await?;
            ApiRequest::graphql_mutation("mutation($input:RevertPullRequestInput!){revertPullRequest(input:$input){clientMutationId pullRequest{id} revertPullRequest{id number}}}", json!({"input":{"pullRequestId":text(&t.value,"node_id")?,"title":title,"body":format!("{body}\n\n{}",marker(op)),"draft":draft,"clientMutationId":op.operation_id}}), 10)
        },
        ForgeReviewLifecycleAction::GitlabRevert { branch, expected_target_sha } => {
            if t.github { return Err(unsupported("GitLab commit reverts are unavailable on GitHub.")); }
            if !merged(t) { return Err(conflict()); }
            let commit = t.value["merge_commit_sha"].as_str().or_else(|| t.value["squash_commit_sha"].as_str()).filter(|sha| valid_sha(sha)).ok_or_else(|| unsupported("The merged request has no revertible merge or squash commit."))?;
            let target = gitlab_branch(client, project_api(t)?, branch, cancel).await?;
            if text(&target["commit"], "id")? != expected_target_sha { return Err(conflict()); }
            mutation(MutationMethod::Post, format!("{}/repository/commits/{commit}/revert", project_api(t)?), json!({"branch":branch,"dry_run":false}))
        },
        ForgeReviewLifecycleAction::SetSubscription { subscribed } => {
            if t.github {
                let value = github_capability(client, t, "viewerCanSubscribe viewerSubscription", cancel).await?;
                if value["viewerCanSubscribe"].as_bool() != Some(true) { return Err(denied()); }
                let wanted = if *subscribed { "SUBSCRIBED" } else { "UNSUBSCRIBED" };
                if text(&value, "viewerSubscription")? == wanted { return Err(conflict()); }
                ApiRequest::graphql_mutation("mutation($id:ID!,$state:SubscriptionState!){updateSubscription(input:{subscribableId:$id,state:$state}){subscribable{id viewerSubscription}}}", json!({"id":text(&t.value,"node_id")?,"state":wanted}), 10)
            } else {
                if boolean(&t.value, "subscribed")? == *subscribed { return Err(conflict()); }
                mutation(MutationMethod::Post, format!("{}/{}", t.api, if *subscribed { "subscribe" } else { "unsubscribe" }), json!({}))
            }
        },
        ForgeReviewLifecycleAction::SetTodo { pending, todo_id } => {
            if t.github { return Err(unsupported("GitHub has no GitLab merge-request todo endpoint.")); }
            let todos = pending_todos(client, op, cancel).await?;
            if *pending {
                if !todos.is_empty() { return Err(conflict()); }
                mutation(MutationMethod::Post, format!("{}/todo", t.api), json!({}))
            } else {
                let selected = todo_id.as_deref().ok_or_else(|| input("Select a pending todo."))?;
                if !todos.iter().any(|todo| id(todo, "id").ok().as_deref() == Some(selected)) { return Err(denied()); }
                mutation(MutationMethod::Post, format!("todos/{selected}/mark_as_done"), json!({}))
            }
        },
        ForgeReviewLifecycleAction::SetLabels { labels } => {
            if equal_names(&t.value["labels"], if t.github { Some("name") } else { None }, labels, false)? { return Err(conflict()); }
            if t.github {
                require_github_capability(client, t, "viewerCanLabel", cancel).await?;
                mutation(MutationMethod::Put, format!("{}/labels", issue_api(t)?), json!({"labels":labels}))
            } else {
                require_update(current)?;
                if labels.iter().any(|label| label.contains(',')) { return Err(input("GitLab's comma-separated labels cannot represent a label containing a comma.")); }
                mutation(MutationMethod::Put, t.api.clone(), json!({"labels":labels.join(",")}))
            }
        },
        ForgeReviewLifecycleAction::SetAssignees { users } => {
            if equal_names(&t.value["assignees"], Some(if t.github { "login" } else { "id" }), users, t.github)? { return Err(conflict()); }
            if t.github {
                require_github_capability(client, t, "viewerCanAssign", cancel).await?;
                mutation(MutationMethod::Patch, issue_api(t)?, json!({"assignees":users}))
            } else {
                require_update(current)?;
                let ids = users.iter().map(|user| numeric(user)).collect::<Result<Vec<_>>>()?;
                mutation(MutationMethod::Put, t.api.clone(), json!({"assignee_ids":if ids.is_empty() { vec![0] } else { ids }}))
            }
        },
        ForgeReviewLifecycleAction::SetMilestone { milestone } => {
            if milestone_matches(&t.value, milestone.as_deref(), t.github) { return Err(conflict()); }
            if t.github {
                github_repository_permission(client, t, true, cancel).await?;
                mutation(MutationMethod::Patch, issue_api(t)?, json!({"milestone":milestone.as_deref().map(numeric).transpose()?}))
            } else {
                require_update(current)?;
                mutation(MutationMethod::Put, t.api.clone(), json!({"milestone_id":milestone.as_deref().map(numeric).transpose()?.unwrap_or(0)}))
            }
        },
        ForgeReviewLifecycleAction::SetMergeOptions { options } => {
            require_update(current)?;
            if !current.open { return Err(conflict()); }
            if merge_options_match(&t.value, options, t.github)? { return Err(conflict()); }
            mutation(if t.github { MutationMethod::Patch } else { MutationMethod::Put }, t.api.clone(), merge_options_body(options, t.github)?)
        },
    }
}

fn unknown() -> Reconciliation { Reconciliation::Unknown("No exact lifecycle outcome was found. The operation was not replayed.".into()) }
fn receipt(op: &ForgeMutationIdentity, head: &str, native_id: Option<String>) -> Reconciliation {
    Reconciliation::Acknowledged(ForgeMutationEvidence::Review { receipt: ForgeReviewReceipt { head_sha: head.into(), native_id, actor_id: op.actor.user_id.clone() } })
}
fn equal_names(value: &Value, key: Option<&str>, wanted: &[String], github_users: bool) -> Result<bool> {
    let values = value.as_array().ok_or_else(|| bad("Metadata observation is incomplete."))?;
    let mut actual = values.iter().map(|v| match key { Some("id") => id(v, "id"), Some(field) => text(v, field).map(str::to_owned), None => v.as_str().map(str::to_owned).ok_or_else(|| bad("Label name is missing.")) }).collect::<Result<Vec<_>>>()?;
    // GitHub logins are case-insensitive. Labels and GitLab numeric IDs are not.
    if github_users {
        return Ok(actual.len() == wanted.len() && wanted.iter().all(|wanted| actual.iter().filter(|actual| actual.eq_ignore_ascii_case(wanted)).count() == 1) && actual.iter().all(|actual| wanted.iter().filter(|wanted| actual.eq_ignore_ascii_case(wanted)).count() == 1));
    }
    actual.sort_unstable();
    Ok(actual == wanted)
}
fn merge_options_match(value: &Value, options: &ForgeReviewMergeOptions, github: bool) -> Result<bool> {
    let body = merge_options_body(options, github)?;
    let fields = body.as_object().ok_or_else(|| bad("Merge option payload is missing."))?;
    Ok(fields.iter().all(|(key, wanted)| {
        let actual = &value[if key == "remove_source_branch" { "should_remove_source_branch" } else { key.as_str() }];
        if key == "merge_after" { if wanted.is_null() { actual.is_null() } else { actual.as_str().and_then(crate::parse_time_ms) == wanted.as_str().and_then(crate::parse_time_ms) } }
        else { !actual.is_null() && actual == wanted }
    }))
}

fn milestone_matches(value: &Value, milestone: Option<&str>, github: bool) -> bool {
    if value.get("milestone").is_none() { false }
    else if value["milestone"].is_null() { milestone.is_none() }
    else { id(&value["milestone"], if github { "number" } else { "id" }).ok().as_deref() == milestone }
}

/// Recovery only observes state. Ambiguous branch changes and deletions never authorize a replay.
pub(super) async fn reconcile(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, action: &ForgeReviewLifecycleAction, cancel: &CancellationToken) -> Result<Reconciliation> {
    validate_action(action)?;
    validate_provider(action, client.origin().provider == ForgeKind::Github)?;
    let (head, base, _) = expected(op)?;
    validate_handle(client.origin(), &op.context, &op.target)?;
    let actor = get(client, "user".into(), cancel).await?;
    if id(&actor, "id")? != op.actor.user_id { return Err(denied()); }
    let t = match target(client, &op.context, &op.target, cancel).await {
        Ok(t) => t,
        Err(ForgeError::NotFound(_)) if matches!(action, ForgeReviewLifecycleAction::Delete) => return Ok(unknown()),
        Err(error) => return Err(error),
    };
    let current = revision(&t)?;
    if matches!(action, ForgeReviewLifecycleAction::UpdateBranch | ForgeReviewLifecycleAction::GitlabRevert { .. }) { return Ok(unknown()); }
    if current.head_sha != head || current.base_sha != base { return Ok(Reconciliation::Conflict("The review diff changed before its lifecycle outcome could be established.".into())); }
    let ack = match action {
        ForgeReviewLifecycleAction::SetState { closed } => !merged(&t) && t.value["state"].as_str() == Some(if *closed { "closed" } else if t.github { "open" } else { "opened" }),
        ForgeReviewLifecycleAction::Delete => false,
        ForgeReviewLifecycleAction::SetLocked { locked, reason } => {
            let actual = &t.value[if t.github { "locked" } else { "discussion_locked" }];
            actual.as_bool() == Some(*locked) && reason.is_none_or(|reason| t.value["active_lock_reason"].as_str() == Some(match reason { ForgeReviewLockReason::OffTopic => "off-topic", ForgeReviewLockReason::TooHeated => "too heated", ForgeReviewLockReason::Resolved => "resolved", ForgeReviewLockReason::Spam => "spam" }))
        },
        ForgeReviewLifecycleAction::GithubRevert { title, body, draft } => {
            if !t.github { return Err(unsupported("GitHub revert recovery requires GitHub.")); }
            let (repository, _) = t.api.split_once("/pulls/").ok_or_else(|| bad("Invalid pull request path."))?;
            let mut request = ApiRequest::get(format!("{repository}/pulls"));
            request.query = vec![("state".into(), "all".into()), ("base".into(), text(&t.value["base"], "ref")?.into())];
            let page = paginate_rest::<Value>(client, request, "", PageLimits { max_pages: 20, max_items: 1000 }, cancel).await?;
            let marked = format!("{body}\n\n{}", marker(op));
            let matches = page.items.iter().filter(|v| v["body"].as_str() == Some(&marked) && v["title"].as_str() == Some(title) && v["draft"].as_bool() == Some(*draft) && id(&v["user"], "id").ok().as_deref() == Some(&op.actor.user_id) && id(&v["base"]["repo"], "id").ok().as_deref() == Some(op.context.repository.id.provider_id())).collect::<Vec<_>>();
            if page.truncation.is_some() || matches.len() != 1 || !same_revision(&revision(&target(client, &op.context, &op.target, cancel).await?)?,&current) { return Ok(unknown()); }
            return Ok(receipt(op, head, Some(id(matches[0], "id")?)));
        },
        ForgeReviewLifecycleAction::SetSubscription { subscribed } => {
            if t.github { github_capability(client, &t, "viewerSubscription", cancel).await?["viewerSubscription"].as_str() == Some(if *subscribed { "SUBSCRIBED" } else { "UNSUBSCRIBED" }) }
            else { t.value["subscribed"].as_bool() == Some(*subscribed) }
        },
        ForgeReviewLifecycleAction::SetTodo { pending, todo_id } => {
            if t.github { return Err(unsupported("Todo recovery requires GitLab.")); }
            let todos = pending_todos(client, op, cancel).await?;
            if *pending { todos.len() == 1 } else {
                // Absence from pending items is not evidence that the selected todo was completed.
                let mut request = ApiRequest::get("todos");
                request.query = vec![("project_id".into(), op.context.repository.id.provider_id().into()), ("type".into(), "MergeRequest".into()), ("state".into(), "done".into())];
                let page=todo_pages(client,request,cancel).await?;
                let target_id = id(&t.value, "id")?;
                page.iter().filter(|todo| id(todo,"id").ok().as_deref() == todo_id.as_deref() && todo["state"].as_str() == Some("done") && todo["target_type"].as_str() == Some("MergeRequest") && id(&todo["target"],"id").ok().as_deref() == Some(&target_id) && id(&todo["project"],"id").ok().as_deref() == Some(op.context.repository.id.provider_id())).count() == 1
            }
        },
        ForgeReviewLifecycleAction::SetLabels { labels } => equal_names(&t.value["labels"], if t.github { Some("name") } else { None }, labels, false)?,
        ForgeReviewLifecycleAction::SetAssignees { users } => equal_names(&t.value["assignees"], Some(if t.github { "login" } else { "id" }), users, t.github)?,
        ForgeReviewLifecycleAction::SetMilestone { milestone } => milestone_matches(&t.value, milestone.as_deref(), t.github),
        ForgeReviewLifecycleAction::SetMergeOptions { options } => merge_options_match(&t.value, options, t.github)?,
        ForgeReviewLifecycleAction::UpdateBranch | ForgeReviewLifecycleAction::GitlabRevert { .. } => false,
    };
    if !same_revision(&revision(&target(client, &op.context, &op.target, cancel).await?)?,&current) { return Ok(unknown()); }
    Ok(if ack { receipt(op, head, None) } else { unknown() })
}
