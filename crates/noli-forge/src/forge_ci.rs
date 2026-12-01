//! Bounded native CI reads. Provider links are display data, never request targets.
use noli_ui_api::*;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, resources, transport::{ApiRequest, ForgeRequester, request_rest_page}};

fn invalid(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, ForgeError> {
    v.get(key).and_then(Value::as_str).ok_or_else(|| ForgeError::Failed(format!("Native CI response has no {key}.")))
}
fn optional(v: &Value, key: &str) -> Option<String> { v.get(key).and_then(Value::as_str).map(str::to_owned) }
fn id(v: &Value, key: &str) -> Result<String, ForgeError> {
    v.get(key).and_then(Value::as_u64).filter(|n| *n > 0).map(|n| n.to_string())
        .ok_or_else(|| ForgeError::Failed(format!("Native CI response has invalid {key}.")))
}
fn time(v: &Value, key: &str) -> Result<i64, ForgeError> {
    crate::parse_time_ms(text(v, key)?).ok_or_else(|| invalid("Invalid CI timestamp."))
}
fn encoded(v: &str) -> String { percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string() }
fn numeric(v: &str) -> bool { !v.is_empty() && v.len() <= 40 && !v.starts_with('0') && v.bytes().all(|b| b.is_ascii_digit()) }
fn native_id(h: &ForgeResourceHandle) -> Result<&str, ForgeError> {
    match &h.resource { ForgeResourceId::Github { id, .. } | ForgeResourceId::Gitlab { id, .. } if numeric(id) => Ok(id), _ => Err(invalid("CI needs a native numeric identity.")) }
}
fn handle(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, kind: ForgeResourceKind, v: &Value, url_key: &str) -> Result<ForgeResourceHandle, ForgeError> {
    let native = match client.origin().provider {
        ForgeKind::Github => ForgeResourceId::Github { id: id(v, "id")?, node_id: optional(v, "node_id"), number: None },
        ForgeKind::Gitlab => ForgeResourceId::Gitlab { id: id(v, "id")?, number: None },
    };
    resources::resource_handle(client.origin(), &ctx.account, &ctx.repository.id, kind, native, text(v, url_key)?.into())
}
fn request(path: String, query: Vec<(String, String)>) -> ApiRequest {
    let mut r = ApiRequest::get(path); r.query = query; r.max_bytes = 1024 * 1024; r
}
async fn object(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value, ForgeError> {
    let response = client.request(request(path, vec![]), cancel).await?;
    if response.status != 200 || response.truncation.is_some() { return Err(ForgeError::Failed("CI detail requires a complete native response.".into())); }
    response.json()
}
async fn page(client: &(impl ForgeRequester + ?Sized), path: String, pointer: &str, query: Vec<(String,String)>, out: &mut ForgeCiObservation, cancel: &CancellationToken) -> Result<Vec<Value>, ForgeError> {
    let request = request(path,query);
    let mut items = Vec::new();
    for number in 1..=4 {
        let result = request_rest_page(client,request.clone(),pointer,number,50,cancel).await?;
        items.extend(result.items);
        if result.truncated || (number == 4 && result.next_page.is_some()) {
            out.complete = false;
            out.limitations.push("The provider collection is incomplete or exceeded the 200-item read limit.".into());
        }
        if result.next_page.is_none() { break; }
    }
    Ok(items)
}
fn limit_error(error: ForgeError, out: &mut ForgeCiObservation, name: &str) -> Result<(), ForgeError> {
    match error {
        ForgeError::NotFound(_) | ForgeError::PermissionDenied(_) | ForgeError::Unsupported(_) => {
            out.complete = false; out.limitations.push(format!("{name} is unavailable for this account or deployment.")); Ok(())
        },
        other => Err(other),
    }
}

pub fn validate_selection(ctx: &ForgeCacheContext, selection: &ForgeCiSelection) -> Result<(), ForgeError> {
    if let Some(sha) = &selection.sha {
        if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(invalid("Select an exact 40- or 64-digit commit SHA.")); }
    }
    if selection.git_ref.as_ref().is_some_and(|r| r.is_empty() || r.len() > 1024 || r.chars().any(char::is_control)) { return Err(invalid("Invalid CI ref.")); }
    for (h, kind) in [(&selection.review, ForgeResourceKind::Review), (&selection.run, ForgeResourceKind::Pipeline)] {
        if let Some(h) = h { h.validate_for(ctx).map_err(invalid)?; if h.kind != kind { return Err(invalid("CI selection has the wrong resource kind.")); } }
    }
    if selection.attempt == Some(0) || (selection.attempt.is_some() && (selection.run.is_none() || ctx.repository.id.provider() != ForgeKind::Github)) { return Err(invalid("Attempts require a selected GitHub run and a positive attempt number.")); }
    Ok(())
}

async fn root(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, cancel: &CancellationToken) -> Result<String, ForgeError> {
    crate::origins::validate_origin(client.origin())?;
    if ctx.repository.origin != client.origin().id || ctx.origin_revision != client.origin().revision || ctx.ca_policy != client.origin().ca_policy || ctx.repository.id.provider() != client.origin().provider { return Err(invalid("CI deployment context changed.")); }
    match &ctx.repository.id {
        StableRepositoryId::Gitlab { project_id } if numeric(project_id) => Ok(format!("projects/{project_id}")),
        StableRepositoryId::Github { .. } => {
            let resolved = crate::origins::resolve_repository(client, crate::origins::RepositorySelector::Stable(ctx.repository.id.clone()), cancel).await?;
            if resolved.repository.repository != ctx.repository { return Err(invalid("CI repository identity changed.")); }
            let (owner, repo) = resolved.repository.path.split_once('/').filter(|(_, repo)| !repo.contains('/')).ok_or_else(|| invalid("Invalid GitHub repository path."))?;
            Ok(format!("repos/{}/{}", encoded(owner), encoded(repo)))
        },
        _ => Err(invalid("Invalid CI project identity.")),
    }
}

fn github_run(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, v: &Value, latest: Option<u32>) -> Result<ForgeCiRun, ForgeError> {
    if id(&v["repository"], "id")? != ctx.repository.id.provider_id() { return Err(invalid("Workflow run belongs to another repository.")); }
    let attempt = v["run_attempt"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0).ok_or_else(|| invalid("Workflow attempt identity is missing."))?;
    let referenced_workflows = v.get("referenced_workflows").filter(|v| !v.is_null()).map(|value| {
        value.as_array().ok_or_else(|| invalid("Invalid reusable workflow references."))?.iter().map(|workflow| Ok(ForgeCiWorkflowReference {
            path:text(workflow,"path")?.into(),sha:text(workflow,"sha")?.into(),git_ref:optional(workflow,"ref"),
        })).collect::<Result<Vec<_>,ForgeError>>()
    }).transpose()?.unwrap_or_default();
    Ok(ForgeCiRun { handle: handle(client, ctx, ForgeResourceKind::Pipeline, v, "html_url")?, name: optional(v,"name").unwrap_or_else(|| "Workflow run".into()), sha: text(v,"head_sha")?.into(), git_ref: optional(v,"head_branch").unwrap_or_default(), event: text(v,"event")?.into(), status: text(v,"status")?.into(), conclusion: optional(v,"conclusion"), attempt: Some(attempt), latest_attempt: latest.or(Some(attempt)), suite_id: v["check_suite_id"].as_u64().map(|n| n.to_string()), created_ms: Some(time(v,"created_at")?), updated_ms: Some(time(v,"updated_at")?), referenced_workflows })
}
fn gitlab_run(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, v: &Value) -> Result<ForgeCiRun, ForgeError> {
    if id(v,"project_id")? != ctx.repository.id.provider_id() { return Err(invalid("Pipeline belongs to another project.")); }
    Ok(ForgeCiRun { handle: handle(client,ctx,ForgeResourceKind::Pipeline,v,"web_url")?, name: optional(v,"name").unwrap_or_else(|| format!("Pipeline #{}", v["id"])), sha: text(v,"sha")?.into(), git_ref: text(v,"ref")?.into(), event: text(v,"source")?.into(), status: text(v,"status")?.into(), conclusion: None, attempt: None, latest_attempt: None, suite_id: None, created_ms: Some(time(v,"created_at")?), updated_ms: Some(time(v,"updated_at")?), referenced_workflows:vec![] })
}
fn github_job(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, v: &Value, run: &ForgeCiRun) -> Result<ForgeCiJob, ForgeError> {
    if id(v,"run_id")? != native_id(&run.handle)? || v["run_attempt"].as_u64() != run.attempt.map(u64::from) || text(v,"head_sha")? != run.sha { return Err(invalid("Job does not belong to the selected commit and attempt.")); }
    let steps = v["steps"].as_array().ok_or_else(|| invalid("Workflow job steps are missing."))?.iter().map(|s| Ok(ForgeCiStep { number: s["number"].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| invalid("Invalid step number."))?, name:text(s,"name")?.into(), status:text(s,"status")?.into(), conclusion:optional(s,"conclusion") })).collect::<Result<Vec<_>,ForgeError>>()?;
    Ok(ForgeCiJob { handle:handle(client,ctx,ForgeResourceKind::Job,v,"html_url")?, run:run.handle.clone(), name:text(v,"name")?.into(), stage:None, status:text(v,"status")?.into(), conclusion:optional(v,"conclusion"), attempt:run.attempt, allow_failure:false, retried:false, failure_reason:None, steps })
}
fn gitlab_job(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, v: &Value, run: &ForgeCiRun) -> Result<ForgeCiJob, ForgeError> {
    if id(&v["pipeline"],"id")? != native_id(&run.handle)? || text(&v["pipeline"],"sha")? != run.sha { return Err(invalid("Job does not belong to the selected pipeline commit.")); }
    Ok(ForgeCiJob { handle:handle(client,ctx,ForgeResourceKind::Job,v,"web_url")?, run:run.handle.clone(), name:text(v,"name")?.into(), stage:Some(text(v,"stage")?.into()), status:text(v,"status")?.into(), conclusion:None, attempt:None, allow_failure:v["allow_failure"].as_bool().ok_or_else(|| invalid("Job allow_failure is missing."))?, retried:v["retried"].as_bool().unwrap_or(false), failure_reason:optional(v,"failure_reason"), steps:vec![] })
}
/// `refs/merge-requests/N/head` and `refs/pull/N/head` name a review's commits,
/// not a run ref: GitHub records the head branch on runs, and GitLab records the
/// branch or the merge request ref by pipeline source. Such aliases, like a
/// review's own head ref, select by commit alone.
fn review_alias(git_ref: &str) -> bool {
    git_ref.strip_prefix("refs/merge-requests/").or_else(|| git_ref.strip_prefix("refs/pull/")).and_then(|rest| rest.strip_suffix("/head")).is_some_and(numeric)
}
/// A branch or tag as providers record it on runs and pipelines.
fn ref_name(git_ref: &str) -> &str { git_ref.strip_prefix("refs/heads/").or_else(|| git_ref.strip_prefix("refs/tags/")).unwrap_or(git_ref) }

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadScope { All, ExactRun, PipelineWatch }

/// A native observation never publishes directly into the cache.
pub async fn read(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, request: &ForgeCiRequest, cancel: &CancellationToken) -> Result<ForgeCiObservation, ForgeError> {
    read_scoped(client,ctx,request,ReadScope::All,None,cancel).await
}

/// Observes only one pipeline and its jobs, independent of other runs or commit-wide checks.
pub async fn read_exact_run(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, run: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<ForgeCiObservation, ForgeError> {
    let request = ForgeCiRequest {selection:ForgeCiSelection {run:Some(run.clone()),..Default::default()},include_retried:false,offline:false};
    read_scoped(client,ctx,&request,ReadScope::ExactRun,None,cancel).await
}

/// Pipeline watches need native run evidence, not unrelated branch protection or commit checks.
pub(crate) async fn read_pipeline_watch(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, selection: ForgeCiSelection, cancel: &CancellationToken) -> Result<ForgeCiObservation, ForgeError> {
    let request = ForgeCiRequest { selection, include_retried:false, offline:false };
    read_scoped(client,ctx,&request,ReadScope::PipelineWatch,None,cancel).await
}

/// Borrowed only by merge inspection, which rechecks project protection, the
/// exact MR head/target and current pipeline after CI. Never retain this evidence.
pub(crate) struct MergeSource<'a> {
    pub base: &'a str,
    pub review: &'a Value,
    pub project: &'a Value,
    pub community: bool,
}
pub(crate) async fn read_for_merge(client:&(impl ForgeRequester+?Sized),ctx:&ForgeCacheContext,request:&ForgeCiRequest,source:MergeSource<'_>,cancel:&CancellationToken)->Result<ForgeCiObservation,ForgeError> {
    if client.origin().provider!=ForgeKind::Gitlab {return Err(invalid("Fenced merge CI requires GitLab evidence."));}
    read_scoped(client,ctx,request,ReadScope::All,Some(source),cancel).await
}

async fn read_scoped(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, request: &ForgeCiRequest, scope: ReadScope, merge_source:Option<MergeSource<'_>>, cancel: &CancellationToken) -> Result<ForgeCiObservation, ForgeError> {
    validate_selection(ctx,&request.selection)?;
    let base = match &merge_source {Some(source)=>source.base.to_owned(),None=>root(client,ctx,cancel).await?};
    let mut selection = request.selection.clone();
    if let Some(sha) = &mut selection.sha { sha.make_ascii_lowercase(); }
    let mut target_ref = selection.git_ref.clone();
    let mut review_head_sha = None;
    if let Some(review) = &selection.review {
        if let Some(source)=&merge_source {
            let number=match &review.resource {ForgeResourceId::Gitlab{number:Some(number),..}=>number,_=>return Err(invalid("Merge request number is missing."))};
            if id(source.review,"id")?!=native_id(review)? || id(source.review,"iid")?!=*number || id(source.review,"target_project_id")?!=ctx.repository.id.provider_id() {return Err(invalid("Merge request CI identity changed."));}
            review_head_sha=Some(text(source.review,"sha")?.into());
            if selection.run.is_none() && selection.sha.as_ref().is_some_and(|sha|Some(sha)!=review_head_sha.as_ref()) {return Err(invalid("Selected commit is no longer the review head."));}
            if selection.sha.is_none() {selection.sha=review_head_sha.clone();}
            if selection.git_ref.is_none() {selection.git_ref=Some(text(source.review,"source_branch")?.into());}
            target_ref=Some(text(source.review,"target_branch")?.into());
        }else{
            let resource = match resources::read_review(client,ctx,review,&ForgeValidators::default(),cancel).await? { resources::ResourceFetch::Modified{resource,..} => resource, _ => return Err(invalid("CI review requires a native body.")) };
            let ForgeResourceData::Review(review) = resource.data else { return Err(invalid("CI review changed kind.")); };
            if selection.run.is_none() && selection.sha.as_ref().is_some_and(|sha| Some(sha) != review.head_sha.as_ref()) { return Err(invalid("Selected commit is no longer the review head.")); }
            review_head_sha = review.head_sha.clone();
            if selection.sha.is_none() { selection.sha = review.head_sha; }
            if selection.git_ref.is_none() { selection.git_ref = Some(review.head_ref); }
            target_ref = Some(review.target_ref);
        }
    }
    // A caller's branch or tag stays strict: a tag pipeline or another branch's
    // run on the same commit is never selected for it.
    let strict_ref = request.selection.git_ref.as_deref().filter(|git_ref| !review_alias(git_ref)).map(|git_ref| ref_name(git_ref).to_owned());
    if selection.sha.is_none() && selection.git_ref.is_some() {
        let git_ref = selection.git_ref.as_deref().unwrap_or_default();
        let path = match client.origin().provider { ForgeKind::Github => format!("{base}/commits/{}",encoded(git_ref)), ForgeKind::Gitlab => format!("{base}/repository/commits/{}",encoded(git_ref)) };
        let value = object(client,path,cancel).await?;
        selection.sha = Some(text(&value,if client.origin().provider == ForgeKind::Github {"sha"} else {"id"})?.into());
    }
    validate_selection(ctx,&selection)?;
    let mut out = ForgeCiObservation { selection, review_head_sha, runs:vec![], selected_run:None, current_run:None, jobs:vec![], bridges:vec![], suites:vec![], checks:vec![], requirements:ForgeCiRequirements{complete:false,checks:vec![],pipeline_required:None}, complete:true,limitations:vec![],summary:None };
    let list_runs=scope!=ReadScope::ExactRun && !(scope==ReadScope::PipelineWatch && request.selection.run.is_some());
    match client.origin().provider {
        ForgeKind::Github => github(client,ctx,&base,request,strict_ref.as_deref(),list_runs,&mut out,cancel).await?,
        ForgeKind::Gitlab => gitlab(client,ctx,&base,request,strict_ref.as_deref(),list_runs,merge_source.as_ref(),&mut out,cancel).await?,
    }
    if scope==ReadScope::ExactRun {
        out.requirements.complete = out.complete;
        out.requirements.pipeline_required = Some(true);
        out.current_run = out.selected_run.as_ref().map(|run| run.handle.clone());
    } else if scope!=ReadScope::PipelineWatch && let Some(sha) = out.selection.sha.clone() {
        match client.origin().provider {
            ForgeKind::Github => github_checks(client,&base,&sha,target_ref.as_deref(),&mut out,cancel).await?,
            ForgeKind::Gitlab => gitlab_checks(client,&base,&sha,merge_source.as_ref(),&mut out,cancel).await?,
        }
    }
    revalidate(client,ctx,&base,request,merge_source.is_some(),&mut out,cancel).await?;
    if scope==ReadScope::PipelineWatch { revalidate_pipeline_watch(client,ctx,&base,request,&out,cancel).await?; }
    for check in &mut out.checks {
        let required = out.requirements.checks.iter().any(|r| r.name == check.name && (r.app_id.is_none() || r.app_id == check.app_id) && r.kind.is_none_or(|kind| kind == check.kind));
        check.required = if required { Some(true) } else { out.requirements.complete.then_some(false) };
    }
    out.summary = summary(&out);
    Ok(out)
}

async fn github(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, base: &str, request: &ForgeCiRequest, strict_ref: Option<&str>, list_runs: bool, out: &mut ForgeCiObservation, cancel: &CancellationToken) -> Result<(),ForgeError> {
    if list_runs {
        let mut query = vec![];
        if let Some(sha) = &out.selection.sha { query.push(("head_sha".into(),sha.clone())); }
        if let Some(git_ref) = strict_ref { query.push(("branch".into(),git_ref.into())); }
        for v in page(client,format!("{base}/actions/runs"),"/workflow_runs",query,out,cancel).await? {
            let run = github_run(client,ctx,&v,None)?;
            if strict_ref.is_none_or(|git_ref| run.git_ref == git_ref) { out.runs.push(run); }
        }
    }
    let selected = request.selection.run.as_ref().or_else(|| out.runs.first().map(|r| &r.handle)).cloned();
    if let Some(h) = selected {
        let run_id = native_id(&h)?;
        let current = github_run(client,ctx,&object(client,format!("{base}/actions/runs/{run_id}"),cancel).await?,None)?;
        if !current.handle.same_resource(&h) { return Err(invalid("Selected workflow identity changed.")); }
        let latest = current.attempt.ok_or_else(|| invalid("Missing latest workflow attempt."))?;
        let attempt = request.selection.attempt.unwrap_or(latest);
        if attempt > latest { return Err(invalid("Selected attempt has not been observed.")); }
        let selected = if attempt == latest { current } else { github_run(client,ctx,&object(client,format!("{base}/actions/runs/{run_id}/attempts/{attempt}"),cancel).await?,Some(latest))? };
        if selected.attempt != Some(attempt) || !selected.handle.same_resource(&h) { return Err(invalid("Provider returned a different workflow attempt.")); }
        select_run(out,&selected,strict_ref)?;
        for v in page(client,format!("{base}/actions/runs/{run_id}/attempts/{attempt}/jobs"),"/jobs",vec![],out,cancel).await? { out.jobs.push(github_job(client,ctx,&v,&selected)?); }
        out.selected_run = Some(selected);
    }
    Ok(())
}
fn select_run(out: &mut ForgeCiObservation, run: &ForgeCiRun, strict_ref: Option<&str>) -> Result<(),ForgeError> {
    if out.selection.sha.as_ref().is_some_and(|sha| *sha != run.sha) || strict_ref.is_some_and(|git_ref| ref_name(&run.git_ref) != git_ref) { return Err(invalid("Run does not match the selected exact commit/ref.")); }
    out.selection.sha = Some(run.sha.clone());
    out.selection.git_ref = Some(run.git_ref.clone());
    out.selection.run = Some(run.handle.clone());
    out.selection.attempt = run.attempt;
    Ok(())
}

async fn gitlab(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, base: &str, request: &ForgeCiRequest, strict_ref: Option<&str>, list_runs: bool, merge_source:Option<&MergeSource<'_>>, out: &mut ForgeCiObservation, cancel: &CancellationToken) -> Result<(),ForgeError> {
    if let Some(review) = &out.selection.review {
        let number = match &review.resource { ForgeResourceId::Gitlab { number:Some(n),.. } if numeric(n) => n, _ => return Err(invalid("Merge request number is missing.")) };
        let fetched;
        let value=if let Some(source)=merge_source {source.review}else{fetched=object(client,format!("{base}/merge_requests/{number}"),cancel).await?;&fetched};
        if id(&value,"iid")? != *number || id(&value,"target_project_id")? != ctx.repository.id.provider_id() || optional(&value,"sha") != out.review_head_sha { return Err(invalid("Merge request CI source changed.")); }
        if !value["head_pipeline"].is_null() {
            let pipeline = &value["head_pipeline"];
            if id(pipeline,"project_id")? != ctx.repository.id.provider_id() { return Err(ForgeError::PermissionDenied("The review pipeline needs authorization for its source repository.".into())); }
            out.current_run = Some(handle(client,ctx,ForgeResourceKind::Pipeline,pipeline,"web_url")?);
            if request.selection.sha.is_none() && request.selection.run.is_none() {
                out.selection.sha = Some(text(pipeline,"sha")?.into());
                out.selection.git_ref = Some(text(pipeline,"ref")?.into());
            }
        }
    }
    if list_runs && !(merge_source.is_some() && out.current_run.is_some()) {
        let mut query = vec![("order_by".into(),"id".into()),("sort".into(),"desc".into())];
        if let Some(sha) = &out.selection.sha { query.push(("sha".into(),sha.clone())); }
        if let Some(git_ref) = strict_ref { query.push(("ref".into(),git_ref.into())); }
        let mut rows = page(client,format!("{base}/pipelines"),"",query.clone(),out,cancel).await?;
        query.push(("source".into(),"parent_pipeline".into()));
        match page(client,format!("{base}/pipelines"),"",query,out,cancel).await { Ok(children) => { for child in children { if !rows.iter().any(|v| v["id"] == child["id"]) { rows.push(child); } } }, Err(e) => limit_error(e,out,"Child pipelines")? }
        // List responses lack source/timestamps on some GitLab versions. Only detail is authoritative.
        for v in rows.into_iter().filter(|v| strict_ref.is_none_or(|git_ref| v["ref"].as_str() == Some(git_ref))) {
            let h = handle(client,ctx,ForgeResourceKind::Pipeline,&v,"web_url")?;
            out.runs.push(ForgeCiRun { handle:h, name:optional(&v,"name").unwrap_or_else(|| format!("Pipeline #{}",v["id"])), sha:text(&v,"sha")?.into(), git_ref:text(&v,"ref")?.into(), event:optional(&v,"source").unwrap_or_default(), status:text(&v,"status")?.into(), conclusion:None, attempt:None, latest_attempt:None, suite_id:None, created_ms:optional(&v,"created_at").map(|_| time(&v,"created_at")).transpose()?, updated_ms:optional(&v,"updated_at").map(|_| time(&v,"updated_at")).transpose()?, referenced_workflows:vec![] });
        }
    }
    let selected = request.selection.run.as_ref().or(out.current_run.as_ref()).or_else(|| out.runs.first().map(|r| &r.handle)).cloned();
    if let Some(h) = selected {
        let run_id = native_id(&h)?;
        let selected = gitlab_run(client,ctx,&object(client,format!("{base}/pipelines/{run_id}"),cancel).await?)?;
        if !selected.handle.same_resource(&h) { return Err(invalid("Selected pipeline identity changed.")); }
        select_run(out,&selected,strict_ref)?;
        // Without a merge request, the newest pipeline for the ref's head is its current one.
        if out.selection.review.is_none() && request.selection.run.is_none() { out.current_run = Some(selected.handle.clone()); }
        let current = page(client,format!("{base}/pipelines/{run_id}/jobs"),"",vec![("include_retried".into(),"false".into())],out,cancel).await?;
        if request.include_retried && !out.complete { return Err(ForgeError::Unsupported("Cannot distinguish retried jobs while the current job collection is incomplete. Narrow the selection or inspect without retried jobs.".into())); }
        let current_ids = current.iter().map(|v| id(v,"id")).collect::<Result<std::collections::HashSet<_>,_>>()?;
        let rows = if request.include_retried { page(client,format!("{base}/pipelines/{run_id}/jobs"),"",vec![("include_retried".into(),"true".into())],out,cancel).await? } else { current };
        for v in rows { let mut job = gitlab_job(client,ctx,&v,&selected)?; if request.include_retried { job.retried = !current_ids.contains(native_id(&job.handle)?); } out.jobs.push(job); }
        match page(client,format!("{base}/pipelines/{run_id}/bridges"),"",vec![],out,cancel).await {
            Ok(rows) => for v in rows {
                let job = gitlab_job(client,ctx,&v,&selected)?;
                let downstream = &v["downstream_pipeline"];
                let downstream = if downstream.is_null() { None } else {
                    let repository = downstream["project_id"].as_u64().filter(|id| *id > 0).map(|id| ForgeRepositoryRef { origin:ctx.repository.origin.clone(), id:StableRepositoryId::Gitlab { project_id:id.to_string() } });
                    let child_handle = repository.as_ref().map(|repository| {
                        let child_ctx = ForgeCacheContext { repository:repository.clone(), ..ctx.clone() };
                        handle(client,&child_ctx,ForgeResourceKind::Pipeline,downstream,"web_url")
                    }).transpose()?;
                    Some(ForgeCiDownstream { id:id(downstream,"id")?, repository, handle:child_handle, sha:text(downstream,"sha")?.into(), git_ref:text(downstream,"ref")?.into(), status:text(downstream,"status")?.into(), web_url:text(downstream,"web_url")?.into() })
                };
                out.bridges.push(ForgeCiBridge{job,downstream});
            },
            Err(e) => limit_error(e,out,"Pipeline bridges")?,
        }
        for run in &mut out.runs { if run.handle.same_resource(&h) { *run = selected.clone(); } }
        out.selected_run = Some(selected);
    }
    Ok(())
}

async fn github_checks(client: &(impl ForgeRequester + ?Sized), base: &str, sha: &str, target_ref: Option<&str>, out: &mut ForgeCiObservation, cancel: &CancellationToken) -> Result<(),ForgeError> {
    match page(client,format!("{base}/commits/{}/check-suites",encoded(sha)),"/check_suites",vec![],out,cancel).await {
        Ok(rows) => for v in rows { if text(&v,"head_sha")? != sha { return Err(invalid("Check suite commit mismatch.")); } out.suites.push(ForgeCiSuite{id:id(&v,"id")?,app_id:v["app"]["id"].as_u64().map(|n|n.to_string()),app_name:optional(&v["app"],"name"),sha:sha.into(),status:text(&v,"status")?.into(),conclusion:optional(&v,"conclusion")}); },
        Err(e) => limit_error(e,out,"Check suites")?,
    }
    match page(client,format!("{base}/commits/{}/check-runs",encoded(sha)),"/check_runs",vec![("filter".into(),"latest".into())],out,cancel).await {
        Ok(rows) => for v in rows {
            if text(&v,"head_sha")? != sha { return Err(invalid("Check run commit mismatch.")); }
            let suite_id = v["check_suite"]["id"].as_u64().map(|n|n.to_string());
            let ci_job = if v["app"]["slug"].as_str() == Some("github-actions") {
                out.runs.iter().any(|run| run.sha == sha && run.suite_id.is_some() && run.suite_id == suite_id).then_some(true)
            } else { Some(false) };
            out.checks.push(ForgeCiCheck{id:id(&v,"id")?,name:text(&v,"name")?.into(),kind:ForgeCiCheckKind::CheckRun,app_id:v["app"]["id"].as_u64().map(|n|n.to_string()),suite_id,sha:sha.into(),status:text(&v,"status")?.into(),conclusion:optional(&v,"conclusion"),required:None,ci_job,web_url:optional(&v,"html_url")});
        }, Err(e) => limit_error(e,out,"Check runs")?,
    }
    match page(client,format!("{base}/commits/{}/statuses",encoded(sha)),"",vec![],out,cancel).await {
        Ok(rows) => for v in rows {
            let name = text(&v,"context")?.to_owned();
            // REST returns newest first. Keep one native status per context, not a historical success.
            if out.checks.iter().any(|c| c.kind == ForgeCiCheckKind::CommitStatus && c.name == name) { continue; }
            out.checks.push(ForgeCiCheck{id:id(&v,"id")?,name,kind:ForgeCiCheckKind::CommitStatus,app_id:None,suite_id:None,sha:sha.into(),status:text(&v,"state")?.into(),conclusion:None,required:None,ci_job:Some(false),web_url:optional(&v,"target_url")});
        }, Err(e) => limit_error(e,out,"Commit statuses")?,
    }
    let Some(target_ref) = target_ref else { out.limitations.push("Select a review or target ref to inspect required checks.".into()); return Ok(()); };
    let (mut complete, mut unqualified) = (true, false);
    match object(client,format!("{base}/branches/{}/protection/required_status_checks",encoded(target_ref)),cancel).await {
        Ok(v) => {
            if let Some(checks) = v["checks"].as_array() { for c in checks { out.requirements.checks.push(ForgeCiRequirement{name:text(c,"context")?.into(),app_id:c["app_id"].as_u64().map(|n|n.to_string()),kind:None}); } }
            else { complete = false; }
        }, Err(ForgeError::NotFound(_) | ForgeError::PermissionDenied(_)) if no_classic_checks(client,base,target_ref,cancel).await? => {},
        Err(e) => { complete = false; limit_error(e,out,"Branch protection requirements")?; },
    }
    match page(client,format!("{base}/rules/branches/{}",encoded(target_ref)),"",vec![],out,cancel).await {
        Ok(rows) => for rule in rows {
            // Unknown rules (e.g. required workflows) may gate on CI, so an empty check set no longer proves none.
            if !matches!(rule["type"].as_str(),Some("required_status_checks"|"deletion"|"non_fast_forward"|"pull_request"|"merge_queue")) { unqualified = true; }
            if rule["type"].as_str() == Some("required_status_checks") {
                let checks = rule["parameters"]["required_status_checks"].as_array().ok_or_else(|| invalid("Required rule checks are missing."))?;
                for c in checks { out.requirements.checks.push(ForgeCiRequirement{name:text(c,"context")?.into(),app_id:c["integration_id"].as_u64().map(|n|n.to_string()),kind:None}); }
            }
        }, Err(e) => { complete = false; limit_error(e,out,"Repository rule requirements")?; },
    }
    out.requirements.complete = complete && out.complete;
    // GitHub gates merges through required checks; a complete empty set of known rules requires none.
    if out.requirements.complete && !unqualified { out.requirements.pipeline_required = Some(false); }
    Ok(())
}

/// Ruleset-only branches, or classic protection without required checks, have no classic required checks.
async fn no_classic_checks(client: &(impl ForgeRequester + ?Sized), base: &str, target_ref: &str, cancel: &CancellationToken) -> Result<bool,ForgeError> {
    match object(client,format!("{base}/branches/{}",encoded(target_ref)),cancel).await {
        Ok(v) => Ok(v["protection"]["enabled"].as_bool()==Some(false) || v["protection"]["required_status_checks"]["enforcement_level"].as_str()==Some("off")),
        Err(ForgeError::NotFound(_) | ForgeError::PermissionDenied(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

async fn gitlab_checks(client: &(impl ForgeRequester + ?Sized), base: &str, sha: &str, merge_source:Option<&MergeSource<'_>>, out: &mut ForgeCiObservation, cancel: &CancellationToken) -> Result<(),ForgeError> {
    match page(client,format!("{base}/repository/commits/{}/statuses",encoded(sha)),"",vec![],out,cancel).await {
        Ok(rows) => for v in rows {
            if text(&v,"sha")? != sha { return Err(invalid("Commit status commit mismatch.")); }
            let status_id = id(&v,"id")?;
            let ci_job = out.jobs.iter().any(|job| native_id(&job.handle).ok() == Some(status_id.as_str())).then_some(true);
            out.checks.push(ForgeCiCheck{id:status_id,name:text(&v,"name")?.into(),kind:ForgeCiCheckKind::CommitStatus,app_id:None,suite_id:None,sha:sha.into(),status:text(&v,"status")?.into(),conclusion:None,required:None,ci_job,web_url:optional(&v,"target_url")});
        }, Err(e) => limit_error(e,out,"Commit statuses")?,
    }
    let fetched;
    let project=if let Some(source)=merge_source {source.project}else{fetched=object(client,base.into(),cancel).await?;&fetched};
    out.requirements.pipeline_required = project["only_allow_merge_if_pipeline_succeeds"].as_bool();
    let Some(review) = &out.selection.review else { out.limitations.push("Select a merge request to inspect external required checks.".into()); return Ok(()); };
    let number = match &review.resource { ForgeResourceId::Gitlab{number:Some(n),..} if numeric(n) => n.clone(), _ => return Err(invalid("Merge request number is missing.")) };
    match page(client,format!("{base}/merge_requests/{number}/status_checks"),"",vec![],out,cancel).await {
        Ok(rows) => {
            let source_sha = out.review_head_sha.as_deref().ok_or_else(|| invalid("Merge request source head is unavailable for external status checks."))?;
            for v in rows { let name = text(&v,"name")?.to_owned(); out.requirements.checks.push(ForgeCiRequirement{name:name.clone(),app_id:None,kind:Some(ForgeCiCheckKind::ExternalStatus)}); out.checks.push(ForgeCiCheck{id:id(&v,"id")?,name,kind:ForgeCiCheckKind::ExternalStatus,app_id:None,suite_id:None,sha:source_sha.into(),status:text(&v,"status")?.into(),conclusion:None,required:Some(true),ci_job:Some(false),web_url:optional(&v,"external_url")}); }
            out.requirements.complete = out.complete && out.requirements.pipeline_required.is_some();
        },
        Err(ForgeError::NotFound(_)) if merge_source.is_some_and(|source|source.community) || crate::origins::gitlab_community_edition(client,cancel).await? => {
            out.limitations.push("External required status checks are not configured on GitLab Community Edition.".into());
            out.requirements.complete = out.complete && out.requirements.pipeline_required.is_some();
        },
        Err(e) => limit_error(e,out,"External required status checks")?,
    }
    Ok(())
}

async fn revalidate(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, base: &str, request: &ForgeCiRequest, merge_fenced:bool, out: &mut ForgeCiObservation, cancel: &CancellationToken) -> Result<(),ForgeError> {
    let Some(selected) = out.selected_run.as_ref() else { return Ok(()); };
    let selected_handle = selected.handle.clone();
    let run_id = native_id(&selected_handle)?;
    match client.origin().provider {
        ForgeKind::Github => {
            let latest = github_run(client,ctx,&object(client,format!("{base}/actions/runs/{run_id}"),cancel).await?,None)?;
            if latest.sha != selected.sha || !latest.handle.same_resource(&selected_handle) { return Err(invalid("Workflow source changed during inspection.")); }
            if request.selection.attempt.is_none() && latest.attempt != selected.attempt {
                return Err(ForgeError::Conflict("Workflow was retried during inspection. Refresh to inspect the current attempt.".into()));
            }
            if let Some(selected) = &mut out.selected_run { selected.latest_attempt = latest.attempt; }
            for run in &mut out.runs { if run.handle.same_resource(&selected_handle) { *run = latest.clone(); } }
        },
        ForgeKind::Gitlab => {
            let expected = out.jobs.iter().filter(|j| !j.retried).map(|j| native_id(&j.handle).map(str::to_owned)).collect::<Result<std::collections::HashSet<_>,_>>()?;
            let current = page(client,format!("{base}/pipelines/{run_id}/jobs"),"",vec![("include_retried".into(),"false".into())],out,cancel).await?;
            let observed = current.iter().map(|v| id(v,"id")).collect::<Result<std::collections::HashSet<_>,_>>()?;
            if observed != expected { return Err(ForgeError::Conflict("Pipeline jobs were retried during inspection. Refresh to inspect the current jobs.".into())); }
            if let Some(review) = out.selection.review.as_ref().filter(|_|!merge_fenced) {
                let number = match &review.resource { ForgeResourceId::Gitlab { number:Some(n),.. } => n, _ => return Err(invalid("Merge request number is missing.")) };
                let latest = object(client,format!("{base}/merge_requests/{number}"),cancel).await?;
                let latest_id = latest["head_pipeline"]["id"].as_u64().map(|n|n.to_string());
                if latest_id.as_deref() != out.current_run.as_ref().map(native_id).transpose()? || optional(&latest,"sha") != out.review_head_sha {
                    return Err(ForgeError::Conflict("Merge request pipeline changed during inspection.".into()));
                }
            }
        },
    }
    Ok(())
}

/// Fence terminal evidence to the current native run and target after the bounded job read.
async fn revalidate_pipeline_watch(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, base: &str, request: &ForgeCiRequest, out: &ForgeCiObservation, cancel: &CancellationToken) -> Result<(),ForgeError> {
    if let Some(selected)=&out.selected_run {
        let id=native_id(&selected.handle)?;
        let latest=match client.origin().provider {
            ForgeKind::Github=>github_run(client,ctx,&object(client,format!("{base}/actions/runs/{id}"),cancel).await?,None)?,
            ForgeKind::Gitlab=>gitlab_run(client,ctx,&object(client,format!("{base}/pipelines/{id}"),cancel).await?)?,
        };
        if !latest.handle.same_resource(&selected.handle) || latest.sha!=selected.sha || latest.attempt!=selected.attempt || latest.status!=selected.status || latest.conclusion!=selected.conclusion || latest.updated_ms!=selected.updated_ms {
            return Err(ForgeError::Conflict("Pipeline changed during watch observation.".into()));
        }
        if let Some(head)=out.review_head_sha.as_deref().filter(|head|*head!=selected.sha) {
            let number=out.selection.review.as_ref().and_then(|review|match &review.resource {ForgeResourceId::Gitlab {number,..}=>number.as_deref(),_=>None});
            if client.origin().provider!=ForgeKind::Gitlab || selected.event!="merge_request_event"
                || !out.current_run.as_ref().is_some_and(|current|current.same_resource(&selected.handle))
                || !number.is_some_and(|number|selected.git_ref==format!("refs/merge-requests/{number}/merge") || selected.git_ref==format!("refs/merge-requests/{number}/train")) {
                return Err(ForgeError::Conflict("Pipeline does not cover the current review head.".into()));
            }
            // As with merge inspection, a native merge base proves source ancestry;
            // the MR's current pipeline pointer alone cannot prove a synthetic SHA.
            let query=vec![("refs[]".into(),head.into()),("refs[]".into(),selected.sha.clone())];
            let response=client.request(self::request(format!("{base}/repository/merge_base"),query),cancel).await?;
            if response.status!=200 || response.truncation.is_some() || text(&response.json()?,"id")?!=head {
                return Err(ForgeError::Conflict("Synthetic pipeline does not contain the current review head.".into()));
            }
        }
    }
    // Exact targets stay pinned. Other targets must still select the same run,
    // even when a new run appeared without moving the review/ref's commit.
    if request.selection.run.is_none() && (client.origin().provider==ForgeKind::Github || out.current_run.is_none() || request.selection.review.is_none()) {
        let github=client.origin().provider==ForgeKind::Github;
        let sha=out.selection.sha.as_deref().ok_or_else(||invalid("Pipeline watch head is unavailable."))?;
        let mut query=vec![(if github {"head_sha"}else{"sha"}.into(),sha.into())];
        if !github {query.extend([("order_by".into(),"id".into()),("sort".into(),"desc".into())]);}
        if let Some(git_ref)=request.selection.git_ref.as_deref().filter(|git_ref|!review_alias(git_ref)) {query.push((if github {"branch"}else{"ref"}.into(),ref_name(git_ref).into()));}
        let mut read=self::request(format!("{base}/{}",if github {"actions/runs"}else{"pipelines"}),query);
        let mut page=request_rest_page(client,read.clone(),if github {"/workflow_runs"}else{""},1,50,cancel).await?;
        if !github && page.items.is_empty() && !page.truncated {
            read.query.push(("source".into(),"parent_pipeline".into()));
            page=request_rest_page(client,read,"",1,50,cancel).await?;
        }
        let current=page.items.first().map(|row|id(row,"id")).transpose()?;
        if page.truncated || current.as_deref()!=out.selected_run.as_ref().map(|run|native_id(&run.handle)).transpose()? {
            return Err(ForgeError::Conflict("Selected pipeline changed during watch observation.".into()));
        }
    }
    if let Some(handle)=&request.selection.review {
        let observed=resources::read_review(client,ctx,handle,&ForgeValidators::default(),cancel).await?;
        let resources::ResourceFetch::Modified {resource:ForgeResource {data:ForgeResourceData::Review(review),..},..}=observed else {return Err(invalid("Pipeline watch review is unavailable."));};
        if review.head_sha!=out.review_head_sha {return Err(ForgeError::Conflict("Review head changed during pipeline observation.".into()));}
    } else if let Some(git_ref)=&request.selection.git_ref {
        let (path,key)=match client.origin().provider {
            ForgeKind::Github=>(format!("{base}/commits/{}",encoded(git_ref)),"sha"),
            ForgeKind::Gitlab=>(format!("{base}/repository/commits/{}",encoded(git_ref)),"id"),
        };
        let latest=object(client,path,cancel).await?;
        if Some(text(&latest,key)?)!=out.selection.sha.as_deref() {return Err(ForgeError::Conflict("Git ref changed during pipeline observation.".into()));}
    }
    Ok(())
}

fn state(status: &str, conclusion: Option<&str>) -> ChecksState {
    match conclusion.unwrap_or(status) {
        "success" | "passed" | "neutral" | "skipped" => ChecksState::Passing,
        "failure" | "failed" | "error" | "cancelled" | "canceled" | "timed_out" | "startup_failure" => ChecksState::Failing,
        _ => ChecksState::Pending,
    }
}
/// Unknown, incomplete, historical and missing required observations cannot pass.
pub fn summary(out: &ForgeCiObservation) -> Option<ChecksState> {
    if out.selection.sha.is_none() { return None; }
    if !out.complete || !out.requirements.complete { return Some(ChecksState::Pending); }
    if out.selected_run.as_ref().is_some_and(|r| r.attempt != r.latest_attempt) { return Some(ChecksState::Pending); }
    let (mut observed, mut pending, mut failing) = (false,false,false);
    let mut include = |state| {
        observed = true;
        match state { ChecksState::Pending => pending = true, ChecksState::Failing => failing = true, ChecksState::Passing => {} }
    };
    for required in &out.requirements.checks {
        let mut found = false;
        for check in out.checks.iter().filter(|c| c.name == required.name && (required.app_id.is_none() || c.app_id == required.app_id) && required.kind.is_none_or(|kind| kind == c.kind)) {
            found = true;
            include(state(&check.status,check.conclusion.as_deref()));
        }
        if !found { include(ChecksState::Pending); }
    }
    if out.requirements.pipeline_required == Some(true) {
        include(out.selected_run.as_ref().filter(|r| out.current_run.as_ref().is_some_and(|current| current.same_resource(&r.handle))).map(|r| if r.status == "skipped" { ChecksState::Pending } else { state(&r.status,r.conclusion.as_deref()) }).unwrap_or(ChecksState::Pending));
        for job in out.jobs.iter().filter(|j| !j.retried && !j.allow_failure) { include(state(&job.status,job.conclusion.as_deref())); }
    }
    // A complete native requirement set can explicitly require no pipeline or checks.
    if !observed && out.requirements.pipeline_required == Some(false) { return Some(ChecksState::Passing); }
    if !observed { None } else if failing { Some(ChecksState::Failing) } else if pending { Some(ChecksState::Pending) } else { Some(ChecksState::Passing) }
}
