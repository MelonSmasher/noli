//! Explicit, bounded GitLab schedule reads and native asynchronous play.
//! Provider values are used only for a process-keyed configuration fence, never output.
use noli_ui_api::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, ci_actions, resources, transport::{ApiRequest, ApiResponse, ForgeRequester, MutationMethod, request_rest_page}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn malformed() -> ForgeError { ForgeError::Input("Schedule metadata is incomplete or invalid; refresh with an authorized account.".into()) }
fn stale() -> ForgeError { ForgeError::Conflict("Schedule identity, configuration, owner or ref changed; refresh before approval.".into()) }
fn sanitize(error: ForgeError) -> ForgeError { crate::variables::sanitize_error(error) }
fn text(value: &Value, key: &str) -> Result<String> { value[key].as_str().filter(|v| v.len() <= 4096 && !v.chars().any(char::is_control)).map(str::to_owned).ok_or_else(malformed) }
fn native_id(value: &Value) -> Result<String> { value.as_u64().filter(|id| *id > 0).map(|id| id.to_string()).ok_or_else(malformed) }
fn enc(value: &str) -> String { percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string() }

// The OS random key is never serialized.
// A restart intentionally makes old revisions unusable, rather than retaining secrets.
fn revision(value: &impl serde::Serialize) -> Result<String> {
    static KEY: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(|| {
        use crypto_box::aead::rand_core::RngCore;
        let mut key = [0;32]; crypto_box::aead::OsRng.fill_bytes(&mut key); key
    });
    let mut inner = Sha256::new(); let mut outer = Sha256::new();
    let mut ipad = [0x36;64]; let mut opad = [0x5c;64];
    for i in 0..32 { ipad[i] ^= KEY[i]; opad[i] ^= KEY[i]; }
    inner.update(ipad); inner.update(b"noli-gitlab-schedule-v1\0");
    struct Writer<'a>(&'a mut Sha256);
    impl std::io::Write for Writer<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> { self.0.update(bytes); Ok(bytes.len()) }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    serde_json::to_writer(Writer(&mut inner), value).map_err(|_| malformed())?;
    outer.update(opad); outer.update(inner.finalize()); Ok(format!("{:x}",outer.finalize()))
}
async fn base(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, repository: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<String> {
    resources::validate_handle(client.origin(),ctx,repository)?;
    let StableRepositoryId::Gitlab {project_id} = &ctx.repository.id else { return Err(ForgeError::Unsupported("Native pipeline schedules require GitLab.".into())); };
    if repository.kind != ForgeResourceKind::Repository || !matches!(&repository.resource,ForgeResourceId::Gitlab {id,number:None} if id == project_id) { return Err(stale()); }
    ci_actions::root(client,ctx,cancel).await.map_err(sanitize)
}
async fn get(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    let mut request = ApiRequest::get(path).sensitive(); request.max_bytes = 1024*1024;
    let response = client.request(request,cancel).await.map_err(sanitize)?;
    if response.status != 200 || response.truncation.is_some() { return Err(match response.status {401 => ForgeError::Auth("Schedule read requires the selected account.".into()),403 => ForgeError::PermissionDenied("Schedule configuration is not readable by the selected account.".into()),404 => ForgeError::NotFound("The exact schedule or ref is unavailable.".into()),_ => malformed()}); }
    response.json().map_err(|_| malformed())
}
fn fields(value: &Value, variables: bool) -> Result<Vec<ForgeCiScheduleField>> {
    let Some(items) = value.as_array() else { return Ok(vec![]); };
    if items.len() > 100 { return Err(malformed()); }
    items.iter().map(|item| {
        let name = text(item,if variables {"key"} else {"name"})?;
        let field_type = if variables { text(item,"variable_type")? } else { match &item["value"] { Value::String(_) => "string",Value::Bool(_) => "boolean",Value::Number(_) => "number",Value::Array(_) => "array",_ => return Err(malformed()) }.into() };
        Ok(ForgeCiScheduleField {name,field_type})
    }).collect()
}
fn pipeline(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, repository: &ForgeResourceHandle, value: &Value) -> Result<ForgeResourceHandle> {
    let id = native_id(&value["id"])?;
    // Schedule detail omits web_url; derive it only from the validated repository URL.
    let url = value["web_url"].as_str().map(str::to_owned).unwrap_or_else(|| format!("{}/-/pipelines/{id}", repository.web_url.trim_end_matches('/')));
    resources::resource_handle(client.origin(),&ctx.account,&ctx.repository.id,ForgeResourceKind::Pipeline,ForgeResourceId::Gitlab {id,number:None},url)
}
async fn decode(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, repository: &ForgeResourceHandle, value: &Value, detail: bool, base: &str, cancel: &CancellationToken) -> Result<ForgeCiSchedule> {
    let id = native_id(&value["id"])?; let git_ref = text(value,"ref")?;
    let sha = if detail { text(&get(client,format!("{base}/repository/commits/{}",enc(&git_ref)),cancel).await?,"id")? } else { String::new() };
    if detail && !(matches!(sha.len(),40|64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())) {return Err(malformed());}
    let owner_id = if value["owner"].is_null() {String::new()} else {native_id(&value["owner"]["id"])?};
    let complete = detail && !owner_id.is_empty() && value["variables"].is_array() && value["inputs"].is_array();
    let complete = complete && value["variables"].as_array().is_some_and(|items| items.iter().all(|item| item["value"].is_string()));
    let fence = (ctx,repository,&value["id"],&value["description"],&value["ref"],&sha,&value["active"],&value["cron"],&value["cron_timezone"],&value["owner"],&value["variables"],&value["inputs"],&value["updated_at"]);
    let configuration_revision = if complete {revision(&fence)?} else {String::new()};
    Ok(ForgeCiSchedule { repository:repository.clone(),id,description:text(value,"description")?,git_ref,sha,active:value["active"].as_bool().ok_or_else(malformed)?,cron:text(value,"cron")?,cron_timezone:text(value,"cron_timezone")?,owner_id,owner_login:value["owner"]["username"].as_str().map(str::to_owned),owner_name:value["owner"]["name"].as_str().map(str::to_owned),variables:fields(&value["variables"],true)?,inputs:fields(&value["inputs"],false)?,last_pipeline:if value["last_pipeline"].is_object() {Some(pipeline(client,ctx,repository,&value["last_pipeline"])?) } else {None},configuration_complete:complete,configuration_revision })
}
pub async fn read(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, request: &ForgeCiActionsRequest, policy: ForgeCiInputPolicy, cancel: &CancellationToken) -> Result<ForgeCiActionsResponse> {
    let (repository,schedule_id,page,pipelines) = match request {
        ForgeCiActionsRequest::Schedules {repository,page} => (repository,None,*page,false),
        ForgeCiActionsRequest::Schedule {repository,schedule_id} => (repository,Some(schedule_id.as_str()),None,false),
        ForgeCiActionsRequest::SchedulePipelines {repository,schedule_id,page} => (repository,Some(schedule_id.as_str()),*page,true),
        _ => return Err(malformed()),
    };
    if let Some(id) = schedule_id { ci_actions::native(id)?; }
    if page.is_some_and(|page| page == 0 || page > 20) { return Err(malformed()); }
    let base = base(client,ctx,repository,cancel).await?;
    let mut out = ForgeCiActionsResponse {target:repository.clone(),policy,workflows:vec![],workflow:None,environments:vec![],limitations:vec!["Schedule-associated pipelines are observations, not causal proof of a play. Empty configuration_revision means configuration is not fully visible; play is unavailable.".into()],config:None,pipeline_inputs:vec![],schedules:vec![],schedule:None,schedule_pipelines:vec![],next_page:None};
    if let Some(id) = schedule_id.filter(|_| !pipelines) {
        let value = get(client,format!("{base}/pipeline_schedules/{id}"),cancel).await?;
        if native_id(&value["id"])? != id {return Err(stale());}
        out.schedule = Some(decode(client,ctx,repository,&value,true,&base,cancel).await?);
    } else {
        let path = if let Some(id) = schedule_id {format!("{base}/pipeline_schedules/{id}/pipelines")} else {format!("{base}/pipeline_schedules")};
        let values = request_rest_page::<Value>(client,ApiRequest::get(path).sensitive(),"",page.unwrap_or(1),20,cancel).await.map_err(sanitize)?;
        out.next_page = values.next_page;
        if values.truncated {out.limitations.push("Schedule result reached its bounded pagination limit.".into());}
        for value in values.items {
            if pipelines { out.schedule_pipelines.push(pipeline(client,ctx,repository,&value)?); }
            else {out.schedules.push(decode(client,ctx,repository,&value,false,&base,cancel).await?);}
        }
    }
    Ok(out)
}
pub async fn prepare_play(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, target: &ForgeResourceHandle, schedule: &ForgeCiSchedule, cancel: &CancellationToken) -> Result<ApiRequest> {
    if !schedule.configuration_complete {return Err(ForgeError::Unsupported("Schedule configuration is not completely visible; native play cannot be safely fenced.".into()));}
    if target != &schedule.repository || schedule.configuration_revision.len() != 64 { return Err(stale()); }
    ci_actions::native(&schedule.id)?;
    let base = base(client,ctx,target,cancel).await?;
    ci_actions::permission(client,&base,cancel).await.map_err(sanitize)?;
    let value = get(client,format!("{base}/pipeline_schedules/{}",schedule.id),cancel).await?;
    let mut current = decode(client,ctx,target,&value,true,&base,cancel).await?;
    // Last pipeline is observational and is deliberately not part of the config fence.
    current.last_pipeline = schedule.last_pipeline.clone();
    if &current != schedule { return Err(stale()); }
    // GitLab permits manual play of inactive schedules. Never activate/edit the schedule.
    Ok(ApiRequest::mutation(MutationMethod::Post,format!("{base}/pipeline_schedules/{}/play",schedule.id),None).sensitive())
}
pub fn receipt(ctx: &ForgeCacheContext, schedule: &ForgeCiSchedule, response: &ApiResponse) -> Result<ForgeCiActionEvidence> {
    let unknown = || ForgeError::UnknownOutcome("Schedule play has no complete accepted receipt. Do not replay; observe associated pipelines without inferring causality.".into());
    schedule.repository.validate_for(ctx).map_err(|_| stale())?;
    if response.status != 201 || response.truncation.is_some() {return Err(unknown());}
    let value: Value = response.json().map_err(|_| unknown())?;
    if value != json!({"message":"201 Created"}) {return Err(unknown());}
    Ok(ForgeCiActionEvidence::SchedulePlayAccepted {repository:schedule.repository.clone(),schedule_id:schedule.id.clone()})
}
