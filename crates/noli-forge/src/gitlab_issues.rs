//! GitLab issue fields and incidents use native issue endpoints with explicit type checks.
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, issue_writes, mutations::{self, Reconciliation}, transport::{ApiRequest, ApiResponse, ForgeRequester, MutationMethod, PageLimits, paginate_rest}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(s: &str) -> ForgeError { ForgeError::Input(s.into()) }
fn conflict(s: &str) -> ForgeError { ForgeError::Conflict(s.into()) }
fn unknown(s: &str) -> Reconciliation { Reconciliation::Unknown(s.into()) }
fn kind(t: ForgeGitlabIssueType) -> &'static str { match t { ForgeGitlabIssueType::Issue => "issue", ForgeGitlabIssueType::Incident => "incident" } }
fn id(v: &Value) -> Result<String> { v.as_u64().filter(|n| *n > 0).map(|n| n.to_string()).ok_or_else(|| input("Missing native numeric identity.")) }
fn number(h: &ForgeResourceHandle) -> Result<&str> { match &h.resource { ForgeResourceId::Gitlab {number:Some(n),..} if n.parse::<u64>().is_ok_and(|v| v > 0 && v.to_string() == *n) => Ok(n), _ => Err(input("Select an exact GitLab issue IID.")) } }
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> { v[key].as_str().ok_or_else(|| input("Missing native GitLab issue field.")) }
fn assert_type(v: &Value, t: ForgeGitlabIssueType) -> Result<()> { if v["issue_type"].as_str() != Some(kind(t)) { return Err(conflict("Native resource has a different issue type. No generic issue fallback is allowed.")); } Ok(()) }
fn encode(fields: &ForgeGitlabIssueFields) -> Result<serde_json::Map<String,Value>> {
    let mut result = serde_json::Map::new();
    if let Some(v) = fields.confidential { result.insert("confidential".into(),json!(v)); }
    if let Some(v) = &fields.due_date { result.insert("due_date".into(),json!(v)); }
    if let Some(v) = fields.weight { result.insert("weight".into(),json!(v)); }
    if let Some(v) = &fields.labels { result.insert("labels".into(),json!(v.join(","))); }
    if let Some(v) = &fields.assignee_ids { result.insert("assignee_ids".into(),json!(v.iter().map(|n| n.parse::<u64>().map_err(|_|input("Invalid assignee ID."))).collect::<Result<Vec<_>>>()?)); }
    for (key,value) in [("milestone_id",&fields.milestone_id),("epic_id",&fields.epic_id),("merge_request_to_resolve_discussions_of",&fields.merge_request_to_resolve_discussions_of)] {
        if let Some(value) = value { result.insert(key.into(),json!(value.parse::<u64>().map_err(|_|input("Invalid native field ID."))?)); }
    }
    Ok(result)
}
fn fields_match(v: &Value, f: &ForgeGitlabIssueFields) -> bool {
    f.confidential.is_none_or(|x| v["confidential"].as_bool() == Some(x))
        && f.due_date.as_deref().is_none_or(|x| if x.is_empty() { v["due_date"].is_null() } else { v["due_date"].as_str() == Some(x) })
        && f.weight.is_none_or(|x| v["weight"].as_u64() == Some(x as u64))
        && f.labels.as_ref().is_none_or(|wanted| v["labels"].as_array().is_some_and(|actual| actual.len() == wanted.len() && wanted.iter().all(|name| actual.iter().any(|v| v.as_str() == Some(name)))))
        && f.assignee_ids.as_ref().is_none_or(|wanted| v["assignees"].as_array().is_some_and(|actual| actual.len() == wanted.len() && wanted.iter().all(|id| id.parse::<u64>().ok().is_some_and(|id| actual.iter().any(|v| v["id"].as_u64() == Some(id))))))
        && [("milestone",&f.milestone_id),("epic",&f.epic_id)].into_iter().all(|(key,wanted)| wanted.as_ref().is_none_or(|x| if x == "0" { v[key].is_null() } else { x.parse::<u64>().ok() == v[key]["id"].as_u64() }))
}
async fn get(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value> { client.request(ApiRequest::get(path),cancel).await?.json() }
async fn scan(client: &(impl ForgeRequester + ?Sized), request: ApiRequest, cancel: &CancellationToken) -> Result<Vec<Value>> {
    let page = paginate_rest(client,request,"",PageLimits {max_pages:20,max_items:1000},cancel).await?;
    if page.truncation.is_some() { return Err(conflict("Native collection exceeds its reconciliation bound. Nothing was retried.")); }
    Ok(page.items)
}
fn stats(v: &Value) -> Result<(u64,i64)> {
    Ok((v["time_stats"]["time_estimate"].as_u64().ok_or_else(||input("Missing time estimate."))?,v["time_stats"]["total_time_spent"].as_i64().ok_or_else(||input("Missing spent time."))?))
}
fn validate(op: &ForgeMutationIdentity, mutation: &ForgeGitlabIssueMutation) -> Result<()> {
    if op.context.repository.id.provider() != ForgeKind::Gitlab { return Err(ForgeError::Unsupported("GitHub does not expose GitLab incidents, confidentiality, weights or time tracking.".into())); }
    if !mutation.validate() || !matches!(&op.payload,ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Gitlab {mutation:approved}} if approved == mutation)
        || mutations::payload_digest(&op.payload)? != op.payload_digest || op.actor.account != op.context.account || op.actor.origin != op.context.repository.origin || op.actor.authorization_generation != op.context.authorization_generation || op.actor.binding_generation != op.context.binding_generation || op.actor.user_id.is_empty() { return Err(input("GitLab issue intent or authority differs from its approval.")); }
    if mutation.creates() != (op.target.kind == ForgeResourceKind::Repository) || (!mutation.creates() && op.target.kind != ForgeResourceKind::Issue) { return Err(input("Issue creation requires a repository; other operations require an issue.")); }
    Ok(())
}
pub async fn prepare(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeGitlabIssueMutation, cancel: &CancellationToken) -> Result<ApiRequest> {
    validate(op,mutation)?;
    crate::resources::validate_handle(client.origin(),&op.context,&op.target)?;
    let base = issue_writes::base(client,&op.context,cancel).await?;
    let current = if mutation.creates() { None } else { Some(issue_writes::current(client,&op.context,&base,&op.target,cancel).await?) };
    match (&op.precondition,&current) {
        (ForgeMutationPrecondition::Create,None) => {},
        (ForgeMutationPrecondition::UpdatedAt {value},Some(v)) if v["updated_at"].as_str() == Some(value) => {},
        _ => return Err(conflict("Upstream issue changed. Read it and approve again.")),
    }
    use ForgeGitlabIssueMutation::*;
    use MutationMethod::{Post,Put,Delete};
    let path = if mutation.creates() { format!("{base}/issues") } else { format!("{base}/issues/{}",number(&op.target)?) };
    let (method,path,body) = match mutation {
        Create {issue_type,title,body,fields} => {
            if let Some(iid) = &fields.merge_request_to_resolve_discussions_of {
                let mr = get(client,format!("{base}/merge_requests/{iid}"),cancel).await?;
                if id(&mr["iid"])? != *iid || id(&mr["project_id"])? != op.context.repository.id.provider_id() { return Err(conflict("Merge request identity changed.")); }
            }
            let mut value = encode(fields)?; value.insert("title".into(),json!(title)); value.insert("description".into(),json!(format!("{body}\n\n{}",mutations::marker(op)))); value.insert("issue_type".into(),json!(kind(*issue_type)));
            (Post,path,Value::Object(value))
        },
        Update {issue_type,title,body,fields} => {
            assert_type(current.as_ref().ok_or_else(||input("Missing issue."))?,*issue_type)?;
            let mut value = encode(fields)?; if let Some(title) = title {value.insert("title".into(),json!(title));} if let Some(body) = body {value.insert("description".into(),json!(body));}
            (Put,path,Value::Object(value))
        },
        DeleteIncident {confirmed:true} => {assert_type(current.as_ref().ok_or_else(||input("Missing incident."))?,ForgeGitlabIssueType::Incident)?; (Delete,path,Value::Null)},
        DeleteIncident {..} => return Err(input("Confirm deletion of this exact incident.")),
        TimeTracking {issue_type,change,expected_estimate,expected_spent} => {
            let value = current.as_ref().ok_or_else(||input("Missing issue."))?; assert_type(value,*issue_type)?;
            if stats(value)? != (*expected_estimate,*expected_spent) {return Err(conflict("Time tracking changed since approval."));}
            let (endpoint,body) = match change {
                ForgeIssueTimeChange::Estimate {seconds} => ("time_estimate",json!({"duration":format!("{seconds}s")})),
                ForgeIssueTimeChange::Spend {seconds,summary} => ("add_spent_time",json!({"duration":format!("{seconds}s"),"summary":format!("{}\n{}",summary.as_deref().unwrap_or(""),mutations::marker(op))})),
                ForgeIssueTimeChange::ResetEstimate {confirmed:true} => ("reset_time_estimate",json!({})),
                ForgeIssueTimeChange::ResetSpent {confirmed:true} => ("reset_spent_time",json!({})),
                _ => return Err(input("Confirm resetting time tracking.")),
            }; (Post,format!("{path}/{endpoint}"),body)
        },
        Link {target,link_type} => {
            crate::resources::validate_handle(client.origin(),&op.context,target)?;
            if target.same_resource(&op.target) {return Err(input("An issue cannot link to itself."));}
            issue_writes::current(client,&op.context,&base,target,cancel).await?;
            if scan(client,ApiRequest::get(format!("{path}/links")),cancel).await?.iter().any(|v| v["iid"].as_u64().map(|n|n.to_string()).as_deref() == number(target).ok()) {return Err(conflict("This issue link already exists. Do not create a duplicate."));}
            (Post,format!("{path}/links"),json!({"target_project_id":op.context.repository.id.provider_id().parse::<u64>().map_err(|_|input("Invalid project ID."))?,"target_issue_iid":number(target)?.parse::<u64>().map_err(|_|input("Invalid issue IID."))?,"link_type":link_type.as_str()}))
        },
    };
    Ok(ApiRequest::mutation(method,path,if body.is_null() {None} else {Some(serde_json::to_vec(&body).map_err(|_|input("Cannot encode GitLab issue mutation."))?)}))
}
pub async fn reconcile(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeGitlabIssueMutation, cancel: &CancellationToken) -> Result<Reconciliation> {
    validate(op,mutation)?;
    let base = issue_writes::base(client,&op.context,cancel).await?;
    use ForgeGitlabIssueMutation::*;
    use ForgeGitlabIssueEvidence as E;
    let evidence = match mutation {
        Create {issue_type,title,body,fields} => {
            let mut request = ApiRequest::get(format!("{base}/issues")); request.query = vec![("state".into(),"all".into()),("scope".into(),"all".into()),("issue_type".into(),kind(*issue_type).into())];
            let values = scan(client,request,cancel).await?; let marker = mutations::marker(op);
            let mut found = values.iter().filter(|v| v["description"].as_str().is_some_and(|s| s.contains(&marker)));
            let Some(value) = found.next() else {return Ok(unknown("No created issue marker is visible. Creation was not retried."));};
            if found.next().is_some() || value["description"].as_str() != Some(format!("{body}\n\n{marker}").as_str()) || !issue_writes::stored_title(false,text(value,"title")?,title) || id(&value["author"]["id"])? != op.actor.user_id || id(&value["project_id"])? != op.context.repository.id.provider_id() || !fields_match(value,fields) {return Ok(unknown("Created issue marker, actor or fields differ."));}
            assert_type(value,*issue_type)?;
            let result = crate::resources::resource_handle(client.origin(),&op.context.account,&op.context.repository.id,ForgeResourceKind::Issue,ForgeResourceId::Gitlab {id:id(&value["id"])?,number:Some(id(&value["iid"])?)},text(value,"web_url")?.into())?;
            E::Created {result,marker,author_id:op.actor.user_id.clone()}
        },
        DeleteIncident {..} => return Ok(unknown("Incident deletion has no retained successful native receipt. Absence cannot distinguish deletion from lost visibility; nothing was replayed.")),
        Update {issue_type,title,body,fields} => {
            let value = issue_writes::current(client,&op.context,&base,&op.target,cancel).await?; assert_type(&value,*issue_type)?;
            if !title.as_ref().is_none_or(|s| value["title"].as_str().is_some_and(|actual|issue_writes::stored_title(false,actual,s))) || !body.as_ref().is_none_or(|s| issue_writes::stored_description(false,value["description"].as_str().unwrap_or(""),s)) || !fields_match(&value,fields) {return Ok(unknown("Exact updated fields are not visible. No operation was replayed."));}
            E::Updated {mutation:Box::new(mutation.clone())}
        },
        TimeTracking {issue_type,change,..} => {
            let value = issue_writes::current(client,&op.context,&base,&op.target,cancel).await?; assert_type(&value,*issue_type)?;
            if matches!(change,ForgeIssueTimeChange::Spend {..}) {return Ok(unknown("Spent-time receipt is unavailable. Aggregate totals cannot attribute a time log to this operation, so spending is never replayed."));}
            let (time_estimate,total_time_spent) = stats(&value)?; let evidence = E::TimeTracking {time_estimate,total_time_spent};
            if !evidence.matches(mutation,op) {return Ok(unknown("Exact approved time totals are not visible."));} evidence
        },
        Link {target,link_type} => {
            let values = scan(client,ApiRequest::get(format!("{base}/issues/{}/links",number(&op.target)?)),cancel).await?;
            if !values.iter().any(|v| id(&v["id"]).is_ok_and(|id| matches!(&target.resource,ForgeResourceId::Gitlab {id:expected,..} if expected == &id)) && v["link_type"].as_str() == Some(link_type.as_str()) && id(&v["project_id"]).is_ok_and(|id| id == op.context.repository.id.provider_id())) {return Ok(unknown("Exact issue link is not visible."));}
            E::Linked {target:target.clone(),link_type:*link_type}
        },
    };
    Ok(Reconciliation::Acknowledged(ForgeMutationEvidence::Issue {evidence:ForgeIssueWriteEvidence::Gitlab {evidence}}))
}
/// Native time responses report the post-write totals. A lost spend receipt remains unknown.
pub fn time_receipt(op: &ForgeMutationIdentity, response: &ApiResponse) -> Result<Option<ForgeMutationEvidence>> {
    let ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Gitlab {mutation:mutation @ ForgeGitlabIssueMutation::TimeTracking {..}}} = &op.payload else {return Ok(None);};
    if response.status != 201 {return Err(input("Time tracking requires a complete native write receipt."));}
    let value:Value = response.json()?;
    let time_estimate = value["time_estimate"].as_u64().ok_or_else(||input("Missing time estimate receipt."))?;
    let total_time_spent = value["total_time_spent"].as_i64().ok_or_else(||input("Missing spent-time receipt."))?;
    let evidence = ForgeGitlabIssueEvidence::TimeTracking {time_estimate,total_time_spent};
    if !evidence.matches(mutation,op) {return Err(conflict("Native time totals differ from the approved change."));}
    Ok(Some(ForgeMutationEvidence::Issue {evidence:ForgeIssueWriteEvidence::Gitlab {evidence}}))
}

/// Only the successful claimed write proves deletion; a later 404 does not.
pub fn incident_delete_receipt(op: &ForgeMutationIdentity, response: &ApiResponse) -> Result<Option<ForgeMutationEvidence>> {
    let ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Gitlab {mutation:mutation @ ForgeGitlabIssueMutation::DeleteIncident {..}}} = &op.payload else {return Ok(None);};
    validate(op,mutation)?;
    if response.status != 204 {return Err(ForgeError::UnknownOutcome("Incident deletion did not return its successful native 204 receipt.".into()));}
    Ok(Some(ForgeMutationEvidence::Issue {evidence:ForgeIssueWriteEvidence::Gitlab {evidence:ForgeGitlabIssueEvidence::DeletedIncident}}))
}
