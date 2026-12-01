//! Native merge inspection and single-send intents. Approval and dispatch belong to172.
use noli_ui_api::*;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::{ApiRequest, ApiResponse, ForgeRequester, MutationMethod, PageLimits, paginate_rest}};

/// Provider review states that cannot enter native merge preparation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum MergeState {
    #[error("This review is already merged. Nothing was sent.")]
    Merged,
    #[error("This review is closed. Nothing was sent.")]
    Closed,
    #[error("This review is a draft. Mark it ready before merging. Nothing was sent.")]
    Draft,
    #[error("The provider is still calculating merge protection. Nothing was sent.")]
    Calculating,
    #[error("The provider could not establish the review state. Nothing was sent.")]
    Unknown,
}

type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn invalid(s: &str) -> ForgeError { ForgeError::Input(s.into()) }
fn changed() -> ForgeError { ForgeError::Conflict("The approved head, target, protection, approvals or checks changed. Prepare a new merge approval.".into()) }
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> { v[key].as_str().ok_or_else(|| invalid("Merge observation omitted a required field.")) }
fn id(v: &Value, key: &str) -> Result<String> { v[key].as_u64().filter(|n| *n > 0).map(|n| n.to_string()).ok_or_else(|| invalid("Merge observation has no native identity.")) }
fn sha(s: &str) -> bool { matches!(s.len(),40|64) && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) }
fn enc(s: &str) -> String { percent_encoding::utf8_percent_encode(s,percent_encoding::NON_ALPHANUMERIC).to_string() }
fn resource_id(h: &ForgeResourceHandle) -> Result<&str> {
    match &h.resource { ForgeResourceId::Github{id,..}|ForgeResourceId::Gitlab{id,..} => Ok(id), _ => Err(invalid("Expected a numeric native resource.")) }
}
fn digest(v: &impl Serialize) -> Result<String> {
    let value = serde_json::to_value(v).map_err(|_| invalid("Cannot encode merge evidence."))?;
    // serde_json's default map is ordered; recursively sorting also supports preserve_order builds.
    fn canonical(v: Value) -> Value { match v {
        Value::Object(m) => Value::Object(m.into_iter().filter(|(key,_)| !matches!(key.as_str(),"created_at"|"updated_at"|"submittedAt"|"submitted_at"|"approved_at"|"web_url"|"html_url"|"avatar_url")).map(|(k,v)|(k,canonical(v))).collect::<std::collections::BTreeMap<_,_>>().into_iter().collect()),
        Value::Array(a) => Value::Array(a.into_iter().map(canonical).collect()), other => other,
    } }
    Ok(format!("{:x}",Sha256::digest(serde_json::to_vec(&canonical(value)).map_err(|_| invalid("Cannot encode merge evidence."))?)))
}
async fn get(c: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    let response = c.request(ApiRequest::get(path),cancel).await?;
    if response.status != 200 { return Err(invalid("Merge inspection requires a complete native response.")); }
    response.json()
}
async fn list(c: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Vec<Value>> {
    let mut request = ApiRequest::get(path); request.query.push(("per_page".into(),"100".into()));
    let page = paginate_rest(c,request,"",PageLimits{max_items:1000,max_pages:10},cancel).await?;
    if page.truncation.is_some() { return Err(ForgeError::Unsupported("Merge protection evidence exceeds the bounded read. Nothing was sent.".into())); }
    Ok(page.items)
}
async fn graphql(c: &(impl ForgeRequester + ?Sized), document: &str, variables: Value, cancel: &CancellationToken) -> Result<Value> {
    let response = c.request(ApiRequest::graphql_query(document,variables,100)?,cancel).await?;
    let value: Value = response.json()?;
    if response.status != 200 || value.get("errors").is_some_and(|e| !e.is_null()) { return Err(ForgeError::Unsupported("Native merge protection query is unavailable or incomplete. Nothing was sent.".into())); }
    Ok(value)
}
struct Target { base: String, path: String, number: String, project_path: String, project: Value, value: Value, github: bool }
async fn target(c: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, h: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<Target> {
    crate::resources::validate_handle(c.origin(),ctx,h)?;
    if h.kind != ForgeResourceKind::Review { return Err(invalid("Select a pull or merge request.")); }
    let (native,number) = match &h.resource { ForgeResourceId::Github{id,number:Some(n),..}|ForgeResourceId::Gitlab{id,number:Some(n)} => (id,n), _ => return Err(invalid("Review native identity is missing.")) };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) { return Err(invalid("Invalid review number.")); }
    let project_endpoint=crate::origins::repository_endpoint(c.origin().provider,&crate::origins::RepositorySelector::Stable(ctx.repository.id.clone()))?;
    let project=get(c,project_endpoint,cancel).await?;
    let resolved=crate::origins::parse_repository_response(c.origin(),&crate::origins::RepositorySelector::Stable(ctx.repository.id.clone()),&project,0)?;
    if resolved.repository.repository != ctx.repository { return Err(changed()); }
    let github = c.origin().provider == ForgeKind::Github;
    let base = match &ctx.repository.id {
        StableRepositoryId::Github{..} => { let (owner,name)=resolved.repository.path.split_once('/').filter(|(_,n)|!n.contains('/')).ok_or_else(||invalid("Invalid repository path."))?; format!("repos/{}/{}",enc(owner),enc(name)) },
        StableRepositoryId::Gitlab{project_id} => format!("projects/{project_id}"),
    };
    let path = format!("{base}/{}/{number}",if github {"pulls"} else {"merge_requests"});
    let value=review_value(c,&path,github,cancel).await?;
    if id(&value,"id")? != *native || id(&value,if github {"number"} else {"iid"})? != *number ||
        (if github {id(&value["base"]["repo"],"id")?} else {id(&value,"target_project_id")?}) != ctx.repository.id.provider_id() { return Err(changed()); }
    if let ForgeResourceId::Github{node_id:Some(node),..}= &h.resource { if text(&value,"node_id")? != node { return Err(changed()); } }
    Ok(Target{base,path,number:number.clone(),project_path:resolved.repository.path,project,value,github})
}
async fn review_value(c:&(impl ForgeRequester+?Sized),path:&str,github:bool,cancel:&CancellationToken)->Result<Value> {
    let mut value=get(c,path.into(),cancel).await?;
    // GitLab asynchronously recalculates protection after notes, CI and approvals.
    for attempt in 0..3 {
        if github || !active(&value,github) || !matches!(value["detailed_merge_status"].as_str(),Some("checking"|"unchecked"|"preparing"|"approvals_syncing")) {break;}
        tokio::select! {
            _=cancel.cancelled()=>return Err(ForgeError::Cancelled("Merge inspection cancelled.".into())),
            _=tokio::time::sleep(std::time::Duration::from_millis(100 << attempt))=>{},
        }
        value=get(c,path.into(),cancel).await?;
    }
    if !github && active(&value,github) && matches!(value["detailed_merge_status"].as_str(),Some("checking"|"unchecked"|"preparing"|"approvals_syncing")) {
        return Err(ForgeError::MergeState(MergeState::Calculating));
    }
    Ok(value)
}
fn active(value:&Value,github:bool)->bool {
    value["state"].as_str()==Some(if github {"open"} else {"opened"}) && value["draft"].as_bool()==Some(false) && (!github || value["merged"].as_bool()!=Some(true))
}
fn mergeable_review(t:&Target)->Result<()> {
    let state=t.value["state"].as_str();
    if state==Some("merged") || (t.github && t.value["merged"].as_bool()==Some(true)) {return Err(ForgeError::MergeState(MergeState::Merged));}
    if state==Some("closed") {return Err(ForgeError::MergeState(MergeState::Closed));}
    if state!=Some(if t.github {"open"} else {"opened"}) {return Err(ForgeError::MergeState(MergeState::Unknown));}
    match t.value["draft"].as_bool() {
        Some(false)=>Ok(()),
        Some(true)=>Err(ForgeError::MergeState(MergeState::Draft)),
        None=>Err(ForgeError::MergeState(MergeState::Unknown)),
    }
}
async fn revision(c: &(impl ForgeRequester + ?Sized), t: &Target, cancel: &CancellationToken) -> Result<ForgeMergeRevision> {
    let v=&t.value;
    let (head,target_ref,head_ref,head_repository_id) = if t.github {
        (text(&v["head"],"sha")?,text(&v["base"],"ref")?,text(&v["head"],"ref")?,id(&v["head"]["repo"],"id")?)
    } else { (text(v,"sha")?,text(v,"target_branch")?,text(v,"source_branch")?,id(v,"source_project_id")?) };
    let branch = get(c,if t.github {format!("{}/branches/{}",t.base,enc(target_ref))} else {format!("{}/repository/branches/{}",t.base,enc(target_ref))},cancel).await?;
    if text(&branch,"name")? != target_ref { return Err(changed()); }
    let target_sha = text(&branch["commit"],if t.github {"sha"} else {"id"})?;
    if !sha(head) || !sha(target_sha) { return Err(invalid("Exact merge commits are unavailable.")); }
    Ok(ForgeMergeRevision{head_sha:head.into(),target_ref:target_ref.into(),target_sha:target_sha.into(),head_ref:head_ref.into(),head_repository_id})
}
struct Protection { rules: Value, approvals: Value, approvals_ready: bool, required: u32, queue: Option<Value>, community: bool }
async fn protection(c: &(impl ForgeRequester + ?Sized), t: &Target, r: &ForgeMergeRevision, action: Option<&ForgeMergeAction>, known_community:bool, blockers: &mut Vec<String>, cancel: &CancellationToken) -> Result<Protection> {
    let project=&t.project;
    mergeable_review(t)?;
    if t.github {
        let branch = get(c,format!("{}/branches/{}",t.base,enc(&r.target_ref)),cancel).await?;
        let protected = branch["protected"].as_bool().ok_or_else(|| invalid("Branch protection state is unknown."))?;
        // Ruleset-only branches report `protected` with classic protection disabled;
        // the classic endpoint then 404s, or 403s for accounts without admin access.
        let classic_enabled = branch["protection"]["enabled"].as_bool().unwrap_or(protected);
        let classic = if protected && classic_enabled { get(c,format!("{}/branches/{}/protection",t.base,enc(&r.target_ref)),cancel).await? } else { Value::Null };
        let rules = list(c,format!("{}/rules/branches/{}",t.base,enc(&r.target_ref)),cancel).await?;
        let query = graphql(c,"query($id:ID!){node(id:$id){... on PullRequest{id headRefOid baseRefName mergeable mergeStateStatus reviewDecision viewerCanMergeAsAdmin reviews(last:100){nodes{id state submittedAt commit{oid} author{login}} pageInfo{hasPreviousPage}} mergeQueue{configuration{mergeMethod}} mergeQueueEntry{id state baseCommit{oid} headCommit{oid} pullRequest{id headRefOid baseRefName}}}}}",json!({"id":text(&t.value,"node_id")?}),cancel).await?;
        let pr=&query["data"]["node"];
        if text(pr,"id")? != text(&t.value,"node_id")? || text(pr,"headRefOid")? != r.head_sha || text(pr,"baseRefName")? != r.target_ref { return Err(changed()); }
        if !project["permissions"]["push"].as_bool().ok_or_else(||invalid("Merge permission is unknown."))? { blockers.push("The acting account cannot merge into this repository.".into()); }
        if pr["viewerCanMergeAsAdmin"].as_bool().ok_or_else(||invalid("Protection bypass capability is unknown."))? { blockers.push("This account can bypass merge protection. Use an account subject to the target’s protection rules.".into()); }
        if text(pr,"mergeable")?=="UNKNOWN" || text(pr,"mergeStateStatus")?=="UNKNOWN" {return Err(ForgeError::MergeState(MergeState::Calculating));}
        if text(pr,"mergeable")? != "MERGEABLE" || text(pr,"mergeStateStatus")? != "CLEAN" {
            let reason=if pr["mergeable"].as_str()==Some("CONFLICTING") {"Resolve merge conflicts before merging."}else{match text(pr,"mergeStateStatus")? {
                "BEHIND"=>"The source branch must be updated with the target before merging.",
                "DIRTY"=>"Resolve merge conflicts before merging.",
                "DRAFT"=>"This review is a draft. Mark it ready before merging.",
                "BLOCKED"=>"The provider reports unmet merge protection requirements.",
                "UNSTABLE"=>"The provider reports checks that are failing or pending.",
                "HAS_HOOKS"=>"A required provider hook has not confirmed merge readiness.",
                _=>"The provider has not confirmed that all merge protections pass.",
            }};
            blockers.push(reason.into());
        }
        if pr["reviews"]["pageInfo"]["hasPreviousPage"].as_bool()!=Some(false) { return Err(invalid("Review approval history is incomplete.")); }
        let reviews = pr["reviews"]["nodes"].as_array().ok_or_else(||invalid("Review approval history is incomplete."))?;
        // `reviewDecision` is null without required reviews, so the approval
        // digest also binds each reviewer's latest decisive review that blocks:
        // changes requested after the human approved the merge refuse it.
        let mut latest = std::collections::BTreeMap::new();
        for review in reviews {
            text(review,"id")?;
            let state = text(review,"state")?;
            if !sha(text(&review["commit"],"oid")?) { return Err(invalid("Review approval revision is unknown.")); }
            if matches!(state,"APPROVED"|"CHANGES_REQUESTED"|"DISMISSED") { latest.insert(review["author"]["login"].as_str().unwrap_or("ghost"),state); }
        }
        let changes_requested = latest.into_iter().filter(|(_,state)| *state=="CHANGES_REQUESTED").map(|(login,_)| login).collect::<Vec<_>>();
        if pr.get("mergeQueue").is_none() || pr.get("mergeQueueEntry").is_none() { return Err(invalid("Merge queue observation is incomplete.")); }
        let mut required = if classic["required_pull_request_reviews"].is_null() {0}else{classic["required_pull_request_reviews"]["required_approving_review_count"].as_u64().ok_or_else(||invalid("Required approval count is unknown."))?};
        for rule in &rules {
            match text(rule,"type")? {
                "pull_request" => { required=required.max(rule["parameters"]["required_approving_review_count"].as_u64().ok_or_else(||invalid("Required approval count is unknown."))?); },
                "required_status_checks"|"merge_queue"|"non_fast_forward"|"deletion" => {},
                _ => return Err(ForgeError::Unsupported("A native protection rule needs provider-side qualification before Noli can merge.".into())),
            }
        }
        if required>0 && pr["reviewDecision"].as_str().is_none() {return Err(invalid("Required approval decision is unknown."));}
        if required>0 && pr["reviewDecision"].as_str()!=Some("APPROVED") { blockers.push("Required reviews have not approved this head.".into()); }
        if pr["reviewDecision"].as_str()==Some("CHANGES_REQUESTED") { blockers.push("A review requests changes.".into()); }
        if let Some(action)=action {
            let (method,allowed)=match action.method {ForgeMergeMethod::Merge=>("MERGE","allow_merge_commit"),ForgeMergeMethod::Squash=>("SQUASH","allow_squash_merge"),ForgeMergeMethod::Rebase=>("REBASE","allow_rebase_merge"),ForgeMergeMethod::FastForward=>("FAST_FORWARD","allow_fast_forward_merge")};
            if action.mode==ForgeMergeMode::Merge {
                if !pr["mergeQueue"].is_null() { blockers.push("This target uses a merge queue. Choose enqueue instead.".into()); }
                if project[allowed].as_bool()!=Some(true) { blockers.push("This merge method is not allowed.".into()); }
            }else if pr["mergeQueue"].is_null() || pr["mergeQueue"]["configuration"]["mergeMethod"].as_str()!=Some(method) {
                blockers.push("The queue merge method is unavailable or differs from the selected method.".into());
            }
        }
        if !pr["mergeQueueEntry"].is_null() { blockers.push("This review is already in the merge queue.".into()); }
        Ok(Protection{rules:json!({"classic":classic,"rules":rules,"queue":pr["mergeQueue"],"merge":project["allow_merge_commit"],"squash":project["allow_squash_merge"],"rebase":project["allow_rebase_merge"]}),approvals:json!({"decision":pr["reviewDecision"],"changes_requested":changes_requested}),approvals_ready:(required==0 || pr["reviewDecision"].as_str()==Some("APPROVED")) && pr["reviewDecision"].as_str()!=Some("CHANGES_REQUESTED"),required:u32::try_from(required).map_err(|_|invalid("Invalid approval count."))?,queue:(!pr["mergeQueueEntry"].is_null()).then(||pr["mergeQueueEntry"].clone()),community:false})
    } else {
        let rules = list(c,format!("{}/protected_branches",t.base),cancel).await?;
        let mut community = known_community;
        let approvals = match get(c,format!("{}/approval_state",t.path),cancel).await {
            Ok(value) => value,
            Err(error @ ForgeError::NotFound(_)) => {
                if !community {community=crate::origins::gitlab_community_edition(c,cancel).await?;}
                if !community { return Err(error); }
                json!({"availability":"not_configured","edition":"community","rules":[]})
            },
            Err(error) => return Err(error),
        };
        let approval_rules = approvals["rules"].as_array().ok_or_else(||invalid("Required approval rules are unknown."))?;
        let mut required=0_u64;
        for rule in approval_rules {
            required=required.checked_add(rule["approvals_required"].as_u64().ok_or_else(||invalid("Required approval count is unknown."))?).ok_or_else(||invalid("Invalid approval count."))?;
            if !rule["approved"].as_bool().ok_or_else(||invalid("Required approval decision is unknown."))? { blockers.push("Required approvals have not passed.".into()); }
            if rule["contains_hidden_groups"].as_bool()==Some(true) { return Err(invalid("Required approval groups are not fully visible.")); }
        }
        let permissions=graphql(c,"query($path:ID!,$iid:String!){project(fullPath:$path){mergeRequest(iid:$iid){iid userPermissions{canMerge}}}}",json!({"path":t.project_path,"iid":t.number}),cancel).await?;
        let mr=&permissions["data"]["project"]["mergeRequest"];
        if text(mr,"iid")?!=t.number {return Err(changed());}
        if !mr["userPermissions"]["canMerge"].as_bool().ok_or_else(||invalid("Merge permission is unknown."))? { blockers.push("The acting account cannot merge this request.".into()); }
        let status=text(&t.value,"detailed_merge_status")?;
        if matches!(status,"checking"|"unchecked"|"preparing"|"approvals_syncing") {return Err(ForgeError::MergeState(MergeState::Calculating));}
        if status!="mergeable" {
            let reason=match status {
                "conflict"=>"Resolve merge conflicts before merging.",
                "ci_must_pass"=>"The required pipeline has not passed.",
                "ci_still_running"=>"The required pipeline is still running.",
                "not_approved"=>"Required approvals have not passed.",
                "discussions_not_resolved"=>"Resolve the required discussions before merging.",
                "draft_status"=>"This review is a draft. Mark it ready before merging.",
                "need_rebase"=>"The source branch must be rebased before merging.",
                "requested_changes"=>"A review requests changes.",
                "blocked_status"=>"A merge dependency blocks this request.",
                "security_policy_violations"=>"A required security policy blocks this request.",
                "external_status_checks"=>"Required external status checks have not passed.",
                "merge_time"=>"The configured merge time has not been reached.",
                "status_checks_must_pass"=>"Required status checks have not passed.",
                _=>"The provider returned an unrecognized merge protection status. Nothing was sent.",
            };
            blockers.push(reason.into());
        }
        let discussions_required=project["only_allow_merge_if_all_discussions_are_resolved"].as_bool().ok_or_else(||invalid("Discussion protection is unknown."))?;
        if discussions_required {
            let resolved=t.value["blocking_discussions_resolved"].as_bool().ok_or_else(||invalid("Required discussion resolution is unknown."))?;
            if !resolved { blockers.push("Resolve the required discussions before merging.".into()); }
        }
        let method=text(&project,"merge_method")?;
        let squash=text(&project,"squash_option")?;
        let trains = match project.get("merge_trains_enabled") {
            Some(value) => value.as_bool().ok_or_else(||invalid("Merge train configuration is unknown."))?,
            None => {
                if !community {community=crate::origins::gitlab_community_edition(c,cancel).await?;}
                if !community {return Err(invalid("Merge train configuration is unknown."));}
                false
            },
        };
        if let Some(action)=action {
            let method_ok=match action.method {ForgeMergeMethod::Merge=>method=="merge",ForgeMergeMethod::Squash=>matches!(method,"merge"|"rebase_merge"|"ff"),ForgeMergeMethod::FastForward=>method=="ff",ForgeMergeMethod::Rebase=>false};
            if !method_ok || (action.method==ForgeMergeMethod::Squash && squash=="never") || (action.method!=ForgeMergeMethod::Squash && squash=="always") { blockers.push("This merge method is not allowed by project settings.".into()); }
            if action.mode==ForgeMergeMode::Merge && trains { blockers.push("This target uses merge trains. Choose enqueue instead.".into()); }
            if action.mode==ForgeMergeMode::Enqueue && !trains { blockers.push("Merge trains are not enabled for this project.".into()); }
        }
        let queue=if trains { match get(c,format!("{}/merge_trains/merge_requests/{}",t.base,t.number),cancel).await {Ok(v)=>Some(v),Err(ForgeError::NotFound(_))=>None,Err(e)=>return Err(e)} } else {None};
        if queue.is_some() { blockers.push("This request is already in a merge train.".into()); }
        let approvals_ready=approval_rules.iter().all(|rule|rule["approved"].as_bool()==Some(true));
        // Rule configuration is protection evidence; approval authors and timestamps
        // are not. Bind the satisfied decision separately from its display/history.
        let approval_config=approval_rules.iter().map(|rule| {
            let mut rule=rule.clone();
            if let Some(fields)=rule.as_object_mut() {
                for key in ["approved","approved_by","created_at","updated_at"] {fields.remove(key);}
            }
            rule
        }).collect::<Vec<_>>();
        Ok(Protection{rules:json!({"approval_rules":approval_config,"branches":rules,"merge_method":method,"squash_option":squash,"trains":trains,"pipeline":project["only_allow_merge_if_pipeline_succeeds"],"discussions":project["only_allow_merge_if_all_discussions_are_resolved"]}),approvals:json!({"satisfied":approvals_ready}),approvals_ready,required:u32::try_from(required).map_err(|_|invalid("Invalid approval count."))?,queue,community})
    }
}

fn current_check(check: &ForgeCiCheck, head: &str, ci_sha: &str) -> bool {
    check.required.is_some() && check.sha==if check.kind==ForgeCiCheckKind::ExternalStatus {head}else{ci_sha}
}
/// Unknown and historical observations cannot become a positive merge decision.
pub fn ci_blockers(ci: &ForgeCiObservation, revision: &ForgeMergeRevision, synthetic: Option<&ForgeMergeSyntheticRevision>) -> Vec<String> {
    let mut blockers=Vec::new();
    if !ci.complete || !ci.requirements.complete || ci.review_head_sha.as_deref()!=Some(&revision.head_sha) { blockers.push("Required checks are incomplete or belong to an older head.".into()); }
    let expected=synthetic.map_or(revision.head_sha.as_str(),|s|s.sha.as_str());
    if ci.selection.sha.as_deref()!=Some(expected) { blockers.push("CI does not belong to the current head or verified synthetic revision.".into()); }
    if ci.selected_run.as_ref().is_some_and(|r|r.sha!=expected || r.attempt!=r.latest_attempt) { blockers.push("The selected CI run is superseded or belongs to another commit.".into()); }
    if ci.checks.iter().any(|check|!current_check(check,&revision.head_sha,expected)) { blockers.push("A check has unknown requiredness or belongs to another commit.".into()); }
    if crate::forge_ci::summary(ci)!=Some(ChecksState::Passing) { blockers.push("Required checks have not passed for this exact revision.".into()); }
    blockers
}
async fn synthetic(c: &(impl ForgeRequester + ?Sized), t: &Target, r: &ForgeMergeRevision, ci: &ForgeCiObservation, queue: Option<&Value>, cancel: &CancellationToken) -> Result<Option<ForgeMergeSyntheticRevision>> {
    let Some(commit)=ci.selection.sha.as_deref().filter(|s|*s!=r.head_sha) else {return Ok(None)};
    let run=ci.selected_run.as_ref().ok_or_else(||invalid("Synthetic CI has no current pipeline."))?;
    let queue_id=if t.github {
        let entry=queue.ok_or_else(||invalid("Synthetic queue CI has no native queue membership."))?;
        if text(&entry["headCommit"],"oid")?!=commit || text(&entry["pullRequest"],"headRefOid")?!=r.head_sha || text(&entry["pullRequest"],"baseRefName")?!=r.target_ref || run.event!="merge_group" {return Err(changed());}
        Some(text(entry,"id")?.into())
    }else{
        if !ci.current_run.as_ref().is_some_and(|h|h.same_resource(&run.handle)) || run.event!="merge_request_event" {return Err(changed());}
        if let Some(car)=queue {
            if id(&car["merge_request"],"id")?!=id(&t.value,"id")? || text(car,"target_branch")?!=r.target_ref || text(&car["pipeline"],"sha")?!=commit || id(&car["pipeline"],"id")?!=resource_id(&run.handle)? {return Err(changed());}
            Some(id(car,"id")?)
        }else{if run.git_ref!=format!("refs/merge-requests/{}/merge",t.number){return Err(invalid("Pipeline has no native merged-result relationship."));}None}
    };
    for ancestor in [&r.head_sha,&r.target_sha] {
        let value=if t.github {
            get(c,format!("{}/compare/{ancestor}...{commit}",t.base),cancel).await?
        }else{
            let mut request=ApiRequest::get(format!("{}/repository/merge_base",t.base));
            request.query=vec![("refs[]".into(),ancestor.clone()),("refs[]".into(),commit.into())];
            c.request(request,cancel).await?.json()?
        };
        let observed=if t.github {text(&value["merge_base_commit"],"sha")?}else{text(&value,"id")?};
        if observed!=ancestor {return Err(invalid("Synthetic CI does not prove both approved head and target ancestry."));}
    }
    Ok(Some(ForgeMergeSyntheticRevision{sha:commit.into(),head_sha:r.head_sha.clone(),target_sha:r.target_sha.clone(),queue_entry_id:queue_id,pipeline:Some(run.handle.clone())}))
}

async fn read_ci(c: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, h: &ForgeResourceHandle, t: &Target, protection:&Protection, cancel: &CancellationToken) -> Result<ForgeCiObservation> {
    let mut selection=ForgeCiSelection{review:Some(h.clone()),..Default::default()};
    if let Some(entry)=protection.queue.as_ref().filter(|_|t.github) {
        let commit=text(&entry["headCommit"],"oid")?;
        if text(&entry["pullRequest"],"id")?!=text(&t.value,"node_id")? {return Err(changed());}
        let observed=crate::forge_ci::read(c,ctx,&ForgeCiRequest{selection:ForgeCiSelection{sha:Some(commit.into()),..Default::default()},include_retried:false,offline:false},cancel).await?;
        let run=observed.selected_run.ok_or_else(||invalid("Merge queue has no current native CI run."))?;
        if !observed.complete || run.sha!=commit || run.event!="merge_group" || run.attempt!=run.latest_attempt {return Err(invalid("Merge queue CI is incomplete, superseded or unrelated."));}
        selection.sha=Some(commit.into());selection.git_ref=Some(run.git_ref);selection.run=Some(run.handle);
    }
    let request=ForgeCiRequest{selection,include_retried:false,offline:false};
    if t.github {crate::forge_ci::read(c,ctx,&request,cancel).await}else{
        crate::forge_ci::read_for_merge(c,ctx,&request,crate::forge_ci::MergeSource{base:&t.base,review:&t.value,project:&t.project,community:protection.community},cancel).await
    }
}

struct Observation { target: Target, actor: ForgeUser, revision: ForgeMergeRevision, protection: Protection, ci: ForgeCiObservation, synthetic: Option<ForgeMergeSyntheticRevision>, blockers: Vec<String> }
async fn observe(c: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, h: &ForgeResourceHandle, head: &str, target_ref: &str, action: Option<&ForgeMergeAction>, cancel: &CancellationToken) -> Result<Observation> {
    if !sha(head) || target_ref.is_empty() {return Err(invalid("An exact head and target are required."));}
    let t=target(c,ctx,h,cancel).await?;
    mergeable_review(&t)?;
    let r=revision(c,&t,cancel).await?;
    if r.head_sha!=head || r.target_ref!=target_ref || (!t.github && t.value["diff_refs"]["head_sha"].as_str()!=Some(head)) {return Err(changed());}
    let user=get(c,"user".into(),cancel).await?;
    let actor=ForgeUser{id:id(&user,"id")?,login:text(&user,if t.github {"login"} else {"username"})?.into(),display_name:user["name"].as_str().map(str::to_owned)};
    let mut blockers=Vec::new();
    let p=protection(c,&t,&r,action,false,&mut blockers,cancel).await?;
    let ci=read_ci(c,ctx,h,&t,&p,cancel).await?;
    let synthetic=synthetic(c,&t,&r,&ci,p.queue.as_ref(),cancel).await?;
    blockers.extend(ci_blockers(&ci,&r,synthetic.as_ref()));
    let mut latest_blockers=Vec::new();
    // Refresh protection around CI, then close both with one exact MR/branch
    // fence. The first MR fields are safe to reuse only if that last read agrees.
    let mut last=Target{project:get(c,crate::origins::repository_endpoint(c.origin().provider,&crate::origins::RepositorySelector::Stable(ctx.repository.id.clone()))?,cancel).await?,..t};
    let resolved=crate::origins::parse_repository_response(c.origin(),&crate::origins::RepositorySelector::Stable(ctx.repository.id.clone()),&last.project,0)?;
    if resolved.repository.repository!=ctx.repository || resolved.repository.path!=last.project_path {return Err(changed());}
    let latest=protection(c,&last,&r,action,p.community,&mut latest_blockers,cancel).await?;
    if digest(&latest.rules)?!=digest(&p.rules)? || digest(&latest.approvals)?!=digest(&p.approvals)? || latest.queue!=p.queue {return Err(changed());}
    blockers.extend(latest_blockers);
    blockers.sort(); blockers.dedup();
    let initial=last.value;
    last.value=review_value(c,&last.path,last.github,cancel).await?;
    if id(&last.value,"id")?!=resource_id(h)? || id(&last.value,if last.github {"number"} else {"iid"})?!=last.number || (if last.github {id(&last.value["base"]["repo"],"id")?} else {id(&last.value,"target_project_id")?})!=ctx.repository.id.provider_id() {return Err(changed());}
    if last.github {
        if last.value["node_id"]!=initial["node_id"] {return Err(changed());}
    }else if last.value["diff_refs"]["head_sha"].as_str()!=Some(head) {return Err(changed());}
    mergeable_review(&last)?;
    if revision(c,&last,cancel).await?!=r {return Err(changed());}
    for field in ["state","draft","detailed_merge_status","blocking_discussions_resolved"] {
        if last.value[field]!=initial[field] {return Err(changed());}
    }
    if !last.github {
        for field in ["id","project_id","sha","ref"] {
            if last.value["head_pipeline"][field]!=initial["head_pipeline"][field] {return Err(changed());}
        }
    }
    Ok(Observation{target:last,actor,revision:r,protection:p,ci,synthetic,blockers})
}

fn ci_evidence(ci:&ForgeCiObservation)->Result<String> {
    let mut checks=ci.checks.iter().filter(|check|check.required==Some(true)).map(|check|
        json!({"name":check.name,"kind":check.kind,"app_id":check.app_id,"sha":check.sha,"status":check.status,"conclusion":check.conclusion})
    ).collect::<Vec<_>>();
    fn key(v:&Value)->(Option<&str>,Option<&str>,Option<u64>,Option<&str>,Option<&str>,Option<&str>) {
        (v["name"].as_str(),v["kind"].as_str(),v["app_id"].as_u64(),v["sha"].as_str(),v["status"].as_str(),v["conclusion"].as_str())
    }
    checks.sort_unstable_by(|left,right|key(left).cmp(&key(right)));
    digest(&json!({"head":ci.review_head_sha,"sha":ci.selection.sha,"complete":ci.complete,"requirements":ci.requirements,"checks":checks,"summary":crate::forge_ci::summary(ci)}))
}
fn same_snapshot(left:&ForgeMergeSnapshot,right:&ForgeMergeSnapshot)->bool {
    left.revision==right.revision && left.action==right.action && left.protection_digest==right.protection_digest
        && left.approval_digest==right.approval_digest && left.required_approvals==right.required_approvals
        && left.ci_digest==right.ci_digest && left.synthetic==right.synthetic && left.actor_id==right.actor_id
}

fn preview(h:&ForgeResourceHandle,action:&ForgeMergeAction,observation:Observation)->Result<(ForgeMergePreview,Target)> {
    let Observation{target,actor,revision,protection,ci,synthetic,blockers}=observation;
    let ci_digest=ci_evidence(&ci)?;
    let actor_id=actor.id.clone();
    Ok((ForgeMergePreview{target:h.clone(),actor,snapshot:ForgeMergeSnapshot{revision,action:action.clone(),protection_digest:digest(&protection.rules)?,approval_digest:digest(&protection.approvals)?,required_approvals:protection.required,requirements:ci.requirements,checks:ci.checks,ci_digest,synthetic,actor_id},blockers},target))
}
pub async fn inspect(c: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, h: &ForgeResourceHandle, action: &ForgeMergeAction, cancel: &CancellationToken) -> Result<ForgeMergePreview> {
    Ok(preview(h,action,observe(c,ctx,h,&action.head_sha,&action.target_ref,Some(action),cancel).await?)?.0)
}

/// Exact-head aggregate observation for ready-to-merge attention only.
/// No method is guessed, no approval is minted, and this route cannot send writes.
pub async fn readiness(c: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, h: &ForgeResourceHandle, expected_head: &str, expected_target: &str, cancel: &CancellationToken) -> ForgeMergeReadiness {
    let result:Result<ForgeMergeReadiness>=async {
        let Observation{revision,protection,ci,synthetic,blockers,..}=observe(c,ctx,h,expected_head,expected_target,None,cancel).await?;
        let expected=synthetic.as_ref().map_or(revision.head_sha.as_str(),|s|s.sha.as_str());
        if !ci.complete || !ci.requirements.complete || ci.review_head_sha.as_deref()!=Some(&revision.head_sha)
            || ci.selection.sha.as_deref()!=Some(expected) || ci.checks.iter().any(|check|!current_check(check,&revision.head_sha,expected))
            || ci.selected_run.as_ref().is_some_and(|run|run.sha!=expected || run.attempt!=run.latest_attempt) {
            return Ok(ForgeMergeReadiness::Unknown{reason:"Required CI evidence is incomplete, superseded or belongs to another revision.".into()});
        }
        if !blockers.is_empty() {
            let checks_ready=ci_blockers(&ci,&revision,synthetic.as_ref()).is_empty();
            return Ok(ForgeMergeReadiness::Blocked{revision,checks_ready,approvals_ready:protection.approvals_ready,reasons:blockers});
        }
        Ok(ForgeMergeReadiness::Ready{revision,protection_digest:digest(&protection.rules)?,approval_digest:digest(&protection.approvals)?,ci_digest:ci_evidence(&ci)?,required_approvals:protection.required,synthetic})
    }.await;
    match result {Ok(state)=>state,Err(error)=>ForgeMergeReadiness::Unknown{reason:error.to_string()}}
}

/// Call after mutation admission. The caller must then atomically claim the exact
/// approval at the transport's final-send boundary. No generic request may send it.
pub async fn prepare(c: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, h: &ForgeResourceHandle, action: &ForgeMergeAction, expected: &ForgeMergeSnapshot, cancel: &CancellationToken) -> Result<ApiRequest> {
    let (observed,t)=preview(h,action,observe(c,ctx,h,&action.head_sha,&action.target_ref,Some(action),cancel).await?)?;
    if !same_snapshot(&observed.snapshot,expected) {return Err(changed());}
    if !observed.blockers.is_empty() {return Err(ForgeError::Conflict(observed.blockers.join("\n")));}
    request(&t,action)
}
/// Build an intent for transport admission only. The owner must call `prepare` in
/// the final-send hook before atomically consuming the approval. This avoids doing
/// the entire protection/CI observation twice during the same dispatch.
pub async fn admission_intent(c:&(impl ForgeRequester+?Sized),ctx:&ForgeCacheContext,h:&ForgeResourceHandle,action:&ForgeMergeAction,expected:&ForgeMergeSnapshot,cancel:&CancellationToken)->Result<ApiRequest> {
    if expected.action!=*action || expected.revision.head_sha!=action.head_sha || expected.revision.target_ref!=action.target_ref {return Err(changed());}
    if c.origin().provider==ForgeKind::Gitlab {
        crate::resources::validate_handle(c.origin(),ctx,h)?;
        let ForgeResourceId::Gitlab{number:Some(number),..}=&h.resource else {return Err(invalid("Review native identity is missing."));};
        if h.kind!=ForgeResourceKind::Review || number.is_empty() || !number.bytes().all(|b|b.is_ascii_digit()) {return Err(invalid("Invalid review number."));}
        return gitlab_request(&format!("projects/{}",ctx.repository.id.provider_id()),number,action);
    }
    let t=target(c,ctx,h,cancel).await?;
    mergeable_review(&t)?;
    if revision(c,&t,cancel).await?!=expected.revision {return Err(changed());}
    request(&t,action)
}
fn request(t: &Target, action: &ForgeMergeAction) -> Result<ApiRequest> {
    if !t.github {return gitlab_request(&t.base,&t.number,action);}
    if action.mode==ForgeMergeMode::Enqueue {
        return ApiRequest::graphql_mutation("mutation($input:EnqueuePullRequestInput!){enqueuePullRequest(input:$input){mergeQueueEntry{id pullRequest{id headRefOid baseRefName}}}}",json!({"input":{"pullRequestId":text(&t.value,"node_id")?,"expectedHeadOid":action.head_sha,"jump":false}}),10);
    }
    let method=match action.method {ForgeMergeMethod::Merge=>"merge",ForgeMergeMethod::Squash=>"squash",ForgeMergeMethod::Rebase=>"rebase",ForgeMergeMethod::FastForward=>return Err(invalid("GitHub does not expose fast-forward merging."))};
    let body=json!({"sha":action.head_sha,"merge_method":method});
    Ok(ApiRequest::mutation(MutationMethod::Put,format!("{}/merge",t.path),Some(serde_json::to_vec(&body).map_err(|_|invalid("Cannot encode merge intent."))?)).require_github_merge_receipt())
}
fn gitlab_request(base:&str,number:&str,action:&ForgeMergeAction)->Result<ApiRequest> {
    let (method,path,body)=if action.mode==ForgeMergeMode::Enqueue {
        (MutationMethod::Post,format!("{base}/merge_trains/merge_requests/{number}"),json!({"sha":action.head_sha,"auto_merge":false,"squash":action.method==ForgeMergeMethod::Squash}))
    }else{
        (MutationMethod::Put,format!("{base}/merge_requests/{number}/merge"),json!({"sha":action.head_sha,"auto_merge":false,"should_remove_source_branch":false,"squash":action.method==ForgeMergeMethod::Squash}))
    };
    Ok(ApiRequest::mutation(method,path,Some(serde_json::to_vec(&body).map_err(|_|invalid("Cannot encode merge intent."))?)))
}

pub enum MergeReconciliation { Acknowledged(ForgeMergeReceipt), Conflict(String), Unknown(String) }
/// Read-only evidence. Absence or ambiguity never permits replay.
pub async fn reconcile(c: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, h: &ForgeResourceHandle, expected: &ForgeMergeSnapshot, cancel: &CancellationToken) -> Result<MergeReconciliation> {
    let t=target(c,ctx,h,cancel).await?;
    let head=if t.github {text(&t.value["head"],"sha")?}else{text(&t.value,"sha")?};
    let target_ref=if t.github {text(&t.value["base"],"ref")?}else{text(&t.value,"target_branch")?};
    if head!=expected.revision.head_sha || target_ref!=expected.revision.target_ref {return Ok(MergeReconciliation::Unknown("The review head or target changed; the original outcome remains unproven. Do not replay.".into()));}
    if expected.action.mode==ForgeMergeMode::Enqueue {
        let entry=if t.github {
            let v=graphql(c,"query($id:ID!){node(id:$id){... on PullRequest{id mergeQueueEntry{id enqueuer{... on User{databaseId} ... on Bot{databaseId}} pullRequest{id headRefOid baseRefName}}}}}",json!({"id":text(&t.value,"node_id")?}),cancel).await?;
            if v["data"]["node"]["id"].as_str()!=Some(text(&t.value,"node_id")?) {return Err(changed());}
            v["data"]["node"]["mergeQueueEntry"].clone()
        }else{match get(c,format!("{}/merge_trains/merge_requests/{}",t.base,t.number),cancel).await{Ok(v)=>v,Err(ForgeError::NotFound(_))=>Value::Null,Err(e)=>return Err(e)}};
        if !entry.is_null() {
            let related=if t.github {entry["pullRequest"]["id"].as_str()==Some(text(&t.value,"node_id")?) && entry["pullRequest"]["headRefOid"].as_str()==Some(head) && entry["pullRequest"]["baseRefName"].as_str()==Some(target_ref)}
                else {id(&entry["merge_request"],"id").ok().as_deref()==Some(resource_id(h)?) && entry["target_branch"].as_str()==Some(target_ref)};
            if !related {return Ok(MergeReconciliation::Unknown("The queue entry does not identify the approved review and target. Do not replay.".into()));}
            let actor=if t.github {id(&entry["enqueuer"],"databaseId")?}else{id(&entry["user"],"id")?};
            let entry_id=if t.github {text(&entry,"id")?.into()}else{id(&entry,"id")?};
            if actor==expected.actor_id {return Ok(MergeReconciliation::Acknowledged(ForgeMergeReceipt{mode:ForgeMergeMode::Enqueue,head_sha:head.into(),target_ref:target_ref.into(),merge_sha:None,queue_entry_id:Some(entry_id)}));}
        }
    }else{
        let merged=if t.github {t.value["merged"].as_bool()==Some(true)}else{t.value["state"].as_str()==Some("merged")};
        let actor=if t.github {&t.value["merged_by"]}else{&t.value["merge_user"]};
        let merge_sha=t.value["merge_commit_sha"].as_str().or_else(||t.value["squash_commit_sha"].as_str());
        if merged && id(actor,"id").ok().as_deref()==Some(&expected.actor_id) {
            if let Some(commit)=merge_sha.filter(|s|sha(s)) {return Ok(MergeReconciliation::Acknowledged(ForgeMergeReceipt{mode:ForgeMergeMode::Merge,head_sha:head.into(),target_ref:target_ref.into(),merge_sha:Some(commit.into()),queue_entry_id:None}));}
        }
    }
    Ok(MergeReconciliation::Unknown("No exact native merge outcome was established. Do not retry this write.".into()))
}

/// A complete response to this single expected-SHA send establishes its receipt.
/// Lost or malformed receipts remain Unknown and use read-only reconciliation.
pub fn acknowledge(response: &ApiResponse, target: &ForgeResourceHandle, action: &ForgeMergeAction) -> Result<ForgeMergeReceipt> {
    let uncertain=||ForgeError::UnknownOutcome("The provider did not return an exact merge receipt. Reconcile without replay.".into());
    let value:Value=response.json().map_err(|_|uncertain())?;
    let github=target.repository.provider()==ForgeKind::Github;
    let mut receipt=ForgeMergeReceipt{mode:action.mode,head_sha:action.head_sha.clone(),target_ref:action.target_ref.clone(),merge_sha:None,queue_entry_id:None};
    if github && action.mode==ForgeMergeMode::Merge {
        if response.status!=200 || value["merged"].as_bool()!=Some(true) {return Err(uncertain());}
        receipt.merge_sha=Some(value["sha"].as_str().filter(|s|sha(s)).ok_or_else(uncertain)?.into());
    }else if github{
        let entry=&value["data"]["enqueuePullRequest"]["mergeQueueEntry"];
        let node=match &target.resource{ForgeResourceId::Github{node_id:Some(node),..}=>node,_=>return Err(uncertain())};
        if response.status!=200 || value.get("errors").is_some_and(|v|!v.is_null()) || entry["pullRequest"]["id"].as_str()!=Some(node)
            || entry["pullRequest"]["headRefOid"].as_str()!=Some(&action.head_sha) || entry["pullRequest"]["baseRefName"].as_str()!=Some(&action.target_ref) {return Err(uncertain());}
        receipt.queue_entry_id=Some(text(entry,"id").map_err(|_|uncertain())?.into());
    }else if action.mode==ForgeMergeMode::Merge {
        if response.status!=200 || value["state"].as_str()!=Some("merged") || id(&value,"id").ok().as_deref()!=Some(resource_id(target)?)
            || value["sha"].as_str()!=Some(&action.head_sha) || value["target_branch"].as_str()!=Some(&action.target_ref) {return Err(uncertain());}
        receipt.merge_sha=Some(value["merge_commit_sha"].as_str().or_else(||value["squash_commit_sha"].as_str()).filter(|s|sha(s)).ok_or_else(uncertain)?.into());
    }else{
        let value=match &value {Value::Array(entries) if entries.len()==1=>&entries[0],Value::Object(_)=>&value,_=>return Err(uncertain())};
        if response.status!=201 || id(&value["merge_request"],"id").ok().as_deref()!=Some(resource_id(target)?) || value["target_branch"].as_str()!=Some(&action.target_ref) {return Err(uncertain());}
        receipt.queue_entry_id=Some(id(&value,"id").map_err(|_|uncertain())?);
    }
    Ok(receipt)
}
