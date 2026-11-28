//! Exact-target CI writes. Preparing performs reads only; the common approval owner sends.
use std::collections::BTreeMap;
use base64::Engine;
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, forge_ci, resources, transport::{ApiRequest, ApiResponse, ForgeRequester, MutationMethod}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn invalid(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn stale(message: &str) -> ForgeError { ForgeError::Conflict(message.into()) }
fn unsupported(message: &str) -> ForgeError { ForgeError::Unsupported(message.into()) }
fn enc(value: &str) -> String { percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string() }
pub(crate) fn native(value: &str) -> Result<u64> {
    if value.is_empty() || value.starts_with('0') || !value.bytes().all(|c| c.is_ascii_digit()) { return Err(invalid("CI target requires a positive native integer ID.")); }
    value.parse().map_err(|_| invalid("CI native ID exceeds its provider range."))
}
fn id(handle: &ForgeResourceHandle) -> Result<&str> {
    let value = match &handle.resource { ForgeResourceId::Github { id, .. } | ForgeResourceId::Gitlab { id, .. } => id, _ => return Err(invalid("CI target has no native ID.")) };
    native(value)?; Ok(value)
}
fn sha(value: &str) -> bool { matches!(value.len(),40|64) && value.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) }
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> { value[key].as_str().ok_or_else(|| invalid("Native CI response is missing a required field.")) }
fn number(value: &Value, key: &str) -> Result<String> { value[key].as_u64().filter(|n| *n > 0).map(|n| n.to_string()).ok_or_else(|| invalid("Native CI response is missing an exact ID.")) }
pub(crate) async fn object(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    let mut request = ApiRequest::get(path); request.max_bytes = 1024 * 1024;
    let response = client.request(request,cancel).await?;
    if response.status != 200 { return Err(invalid("CI preflight needs a complete native response.")); }
    response.json()
}
pub(crate) async fn root(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, cancel: &CancellationToken) -> Result<String> {
    if ctx.repository.origin != client.origin().id || ctx.origin_revision != client.origin().revision || ctx.ca_policy != client.origin().ca_policy || ctx.repository.id.provider() != client.origin().provider { return Err(stale("CI origin or trust context changed.")); }
    let resolved = crate::origins::resolve_repository(client,crate::origins::RepositorySelector::Stable(ctx.repository.id.clone()),cancel).await?;
    if resolved.repository.repository != ctx.repository { return Err(stale("CI repository changed.")); }
    match &ctx.repository.id {
        StableRepositoryId::Gitlab { project_id } => { native(project_id)?; Ok(format!("projects/{project_id}")) },
        StableRepositoryId::Github { .. } => {
            let (owner,repo) = resolved.repository.path.split_once('/').filter(|(_,r)| !r.contains('/')).ok_or_else(|| invalid("Invalid native repository path."))?;
            Ok(format!("repos/{}/{}",enc(owner),enc(repo)))
        },
    }
}
pub(crate) async fn permission(client: &(impl ForgeRequester + ?Sized), base: &str, cancel: &CancellationToken) -> Result<()> {
    let repository = object(client,base.into(),cancel).await?;
    let permitted = match client.origin().provider {
        ForgeKind::Github => repository["permissions"]["push"].as_bool() == Some(true),
        ForgeKind::Gitlab => ["project_access","group_access"].iter().any(|key| repository["permissions"][key]["access_level"].as_u64().is_some_and(|level| level >= 30)),
    };
    if !permitted { return Err(ForgeError::PermissionDenied("The native repository did not confirm CI write access for this account.".into())); }
    Ok(())
}
async fn maintainer(client: &(impl ForgeRequester + ?Sized), base: &str, cancel: &CancellationToken) -> Result<()> {
    let repository = object(client,base.into(),cancel).await?;
    if !["project_access","group_access"].iter().any(|key| repository["permissions"][key]["access_level"].as_u64().is_some_and(|level| level >= 40)) {
        return Err(ForgeError::PermissionDenied("This CI control requires confirmed GitLab Maintainer access.".into()));
    }
    Ok(())
}
fn ref_input(git_ref: &str, commit: &str) -> Result<()> {
    if git_ref.is_empty() || git_ref.len() > 1024 || git_ref.chars().any(char::is_control) || !sha(commit) { return Err(invalid("CI trigger requires an exact commit and valid ref.")); }
    Ok(())
}
async fn current_ref(client: &(impl ForgeRequester + ?Sized), base: &str, git_ref: &str, commit: &str, cancel: &CancellationToken) -> Result<()> {
    ref_input(git_ref,commit)?;
    let github = client.origin().provider == ForgeKind::Github;
    let value = object(client,if github { format!("{base}/commits/{}",enc(git_ref)) } else { format!("{base}/repository/commits/{}",enc(git_ref)) },cancel).await?;
    if text(&value,if github {"sha"} else {"id"})? != commit { return Err(stale("CI ref moved. Refresh before requesting approval.")); }
    Ok(())
}
fn validate_values(values: &BTreeMap<String,String>, allowed: &BTreeMap<String,Vec<String>>) -> Result<()> {
    if values.len() > 100 { return Err(invalid("Too many CI inputs.")); }
    for (key,value) in values { validate_value(key,value,allowed)?; }
    Ok(())
}
fn validate_value(key: &str, value: &str, allowed: &BTreeMap<String,Vec<String>>) -> Result<()> {
    if key.is_empty() || key.len() > 256 || value.len() > 4096 || key.chars().any(char::is_control) || value.chars().any(char::is_control)
        || !allowed.get(key).is_some_and(|choices| choices.iter().any(|choice| choice == value)) {
        return Err(ForgeError::PermissionDenied("CI input is not in the human-configured nonsecret allowlist.".into()));
    }
    Ok(())
}

/// The same human nonsecret allowlist governs variables and typed pipeline inputs.
pub fn validate_pipeline_inputs(values: &BTreeMap<String,ForgeCiInputValue>, policy: &ForgeCiInputPolicy) -> Result<()> {
    if values.len() > 100 { return Err(invalid("Too many CI inputs.")); }
    for (key,value) in values {
        let canonical: std::borrow::Cow<'_,str> = match value {
            ForgeCiInputValue::String(value) => value.as_str().into(),
            ForgeCiInputValue::Boolean(value) => std::borrow::Cow::Borrowed(if *value {"true"} else {"false"}),
            ForgeCiInputValue::Number(value) => value.to_string().into(),
            ForgeCiInputValue::Array(value) => policy.pipeline_variables.get(key).into_iter().flatten()
                .find(|choice| serde_json::from_str::<Vec<Value>>(choice).is_ok_and(|allowed| allowed == *value))
                .ok_or_else(|| ForgeError::PermissionDenied("CI array input is not in the human-configured nonsecret allowlist.".into()))?.as_str().into(),
        };
        validate_value(key,&canonical,&policy.pipeline_variables)?;
    }
    Ok(())
}

async fn typed_pipeline_capability(client: &(impl ForgeRequester + ?Sized), cancel: &CancellationToken) -> Result<()> {
    // Inputs became generally available in 18.1. Earlier feature flags cannot be
    // inferred from a version, and trying a write is not capability discovery.
    let version = object(client,"version".into(),cancel).await?;
    let mut parts = text(&version,"version")?.split('.');
    let major = parts.next().and_then(|value| value.parse::<u32>().ok());
    let minor = parts.next().and_then(|value| value.parse::<u32>().ok());
    if !matches!((major,minor),(Some(18),Some(1..)) | (Some(19..),Some(_))) {
        return Err(unsupported("Typed pipeline inputs require GitLab 18.1 or newer with generally available native input support."));
    }
    Ok(())
}

fn pipeline_input_regex(declaration: &serde_yaml_ng::Value) -> Result<Option<regex::Regex>> {
    if declaration["regex"].is_null() { return Ok(None); }
    let pattern = declaration["regex"].as_str().filter(|pattern| pattern.len() <= 4096)
        .ok_or_else(|| invalid("Pipeline input regex is not bounded text."))?;
    if declaration["type"].as_str().unwrap_or("string") != "string" { return Err(invalid("Only string pipeline inputs can declare a regex.")); }
    regex::RegexBuilder::new(pattern).size_limit(1024 * 1024).dfa_size_limit(1024 * 1024).build()
        .map(Some).map_err(|_| invalid("Pipeline input declares an invalid regex."))
}

pub fn validate_pipeline_declarations(bytes: &[u8], values: &BTreeMap<String,ForgeCiInputValue>) -> Result<()> {
    use serde::Deserialize;
    if bytes.len() > 256 * 1024 { return Err(invalid("CI configuration exceeds 256 KiB.")); }
    let header = serde_yaml_ng::Deserializer::from_slice(bytes).next().ok_or_else(|| invalid("CI configuration is empty."))?;
    let document = serde_yaml_ng::Value::deserialize(header).map_err(|_| invalid("CI configuration header is invalid YAML."))?;
    let declarations = document["spec"]["inputs"].as_mapping().ok_or_else(|| unsupported("This CI configuration has no native pipeline input declarations."))?;
    if declarations.len() > 100 { return Err(invalid("CI configuration declares too many inputs.")); }
    if values.keys().any(|name| !declarations.contains_key(&serde_yaml_ng::Value::String(name.clone()))) { return Err(invalid("Pipeline input was not declared by this configuration.")); }
    for (name,declaration) in declarations {
        let name = name.as_str().ok_or_else(|| invalid("Invalid pipeline input name."))?;
        let regex = pipeline_input_regex(declaration)?;
        let Some(value) = values.get(name) else {
            if !declaration.as_mapping().is_some_and(|fields| fields.contains_key(&serde_yaml_ng::Value::String("default".into()))) { return Err(invalid("A required native pipeline input is missing.")); }
            continue;
        };
        let valid = matches!((declaration["type"].as_str().unwrap_or("string"),value),
            ("string",ForgeCiInputValue::String(_)) | ("boolean",ForgeCiInputValue::Boolean(_)) | ("number",ForgeCiInputValue::Number(_)) | ("array",ForgeCiInputValue::Array(_)));
        if !valid { return Err(invalid("Pipeline input does not match its native declared type.")); }
        if let Some(regex) = regex
            && !matches!(value,ForgeCiInputValue::String(value) if regex.is_match(value)) {
            return Err(invalid("Pipeline input does not match its declared regex."));
        }
        if let Some(options) = declaration["options"].as_sequence() {
            let actual = serde_json::to_value(value).map_err(|_| invalid("Invalid typed pipeline input."))?;
            if !options.iter().any(|option| serde_json::to_value(option).ok().as_ref() == Some(&actual)) { return Err(invalid("Pipeline input is not a native declared option.")); }
        }
    }
    Ok(())
}

pub fn declared_pipeline_inputs(bytes: &[u8], policy: &ForgeCiInputPolicy) -> Result<Vec<ForgeCiDeclaredInput>> {
    use serde::Deserialize;
    if bytes.len() > 256 * 1024 { return Err(invalid("CI configuration exceeds 256 KiB.")); }
    let header = serde_yaml_ng::Deserializer::from_slice(bytes).next().ok_or_else(|| invalid("CI configuration is empty."))?;
    let document = serde_yaml_ng::Value::deserialize(header).map_err(|_| invalid("CI configuration header is invalid YAML."))?;
    if document["spec"]["inputs"].is_null() { return Ok(vec![]); }
    let declarations = document["spec"]["inputs"].as_mapping().filter(|inputs| inputs.len() <= 100).ok_or_else(|| invalid("Pipeline input declarations are invalid or incomplete."))?;
    declarations.iter().map(|(name,declaration)| {
        let name = name.as_str().filter(|name| !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)).ok_or_else(|| invalid("Invalid pipeline input name."))?;
        let input_type = match declaration["type"].as_str().unwrap_or("string") {
            "string" => ForgeCiInputType::String,
            "boolean" => ForgeCiInputType::Boolean,
            "number" => ForgeCiInputType::Number,
            "array" => ForgeCiInputType::Array,
            _ => return Err(unsupported("This native pipeline input type is unsupported.")),
        };
        let required = !declaration.as_mapping().is_some_and(|fields| fields.contains_key(&serde_yaml_ng::Value::String("default".into())));
        let regex = pipeline_input_regex(declaration)?;
        // Provider defaults and descriptions never establish local permissions.
        let permitted_values = policy.pipeline_variables.get(name).into_iter().flatten()
            .filter(|value| valid_input(&input_type,value) && regex.as_ref().is_none_or(|regex| regex.is_match(value))).cloned().collect();
        Ok(ForgeCiDeclaredInput {name:name.into(),input_type,required,permitted_values})
    }).collect()
}

struct ExternalCiConfig { base: String, git_ref: String, sha: String }
struct GitlabCiConfigSource { path: String, content: String, external: Option<ExternalCiConfig> }

async fn ensure_external_ci_config(client: &(impl ForgeRequester + ?Sized), source: Option<&ExternalCiConfig>, cancel: &CancellationToken) -> Result<()> {
    if let Some(source) = source { current_ref(client,&source.base,&source.git_ref,&source.sha,cancel).await?; }
    Ok(())
}

async fn gitlab_config_source(client: &(impl ForgeRequester + ?Sized), base: &str, commit: &str, cancel: &CancellationToken) -> Result<GitlabCiConfigSource> {
    let project = object(client,base.into(),cancel).await?;
    let configured = project["ci_config_path"].as_str().filter(|path| !path.is_empty()).unwrap_or(".gitlab-ci.yml");
    if configured.len() > 1024 || configured.contains("://") || configured.chars().any(char::is_control) { return Err(unsupported("Remote URL CI configuration cannot be read through the selected native account.")); }
    let (path,external) = configured.split_once('@').map_or((configured,None),|(path,project)| (path,Some(project)));
    if path.starts_with('/') || path.contains([':', '@', '\\']) || path.split('/').any(|part| part.is_empty() || matches!(part,"."|"..")) {
        return Err(invalid("CI configuration requires a relative repository file path."));
    }
    let external = if let Some(external) = external {
        let (project_path,git_ref) = external.split_once(':').map_or((external,None),|(project,git_ref)| (project,Some(git_ref)));
        if project_path.contains(['@',':','\\']) || project_path.split('/').any(|part| part.is_empty() || matches!(part,"."|"..")) { return Err(invalid("Invalid external CI configuration project.")); }
        let project = object(client,format!("projects/{}",enc(project_path)),cancel).await?;
        if !text(&project,"path_with_namespace")?.eq_ignore_ascii_case(project_path) { return Err(stale("External CI configuration project changed.")); }
        let base = format!("projects/{}",number(&project,"id")?);
        let git_ref = git_ref.map(Ok).unwrap_or_else(|| text(&project,"default_branch"))?;
        ref_input(git_ref,commit)?;
        let resolved = object(client,format!("{base}/repository/commits/{}",enc(git_ref)),cancel).await?;
        let sha = text(&resolved,"id")?;
        if !self::sha(sha) { return Err(invalid("External CI configuration has no exact commit.")); }
        Some(ExternalCiConfig {base,git_ref:git_ref.into(),sha:sha.into()})
    } else { None };
    let (file_base,file_commit) = external.as_ref().map_or((base,commit),|source| (source.base.as_str(),source.sha.as_str()));
    let mut request = ApiRequest::get(format!("{file_base}/repository/files/{}",enc(path)));
    request.query.push(("ref".into(),file_commit.into())); request.max_bytes = 512 * 1024;
    let response = client.request(request,cancel).await?;
    if response.status != 200 || response.truncation.is_some() { return Err(invalid("CI configuration response is incomplete or unreadable.")); }
    let file: Value = response.json()?;
    if text(&file,"file_path")? != path || text(&file,"commit_id")? != file_commit || text(&file,"encoding")? != "base64" { return Err(stale("CI configuration does not belong to the selected path and exact commit.")); }
    let encoded = text(&file,"content")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded.replace(['\r','\n'],""))
        .map_err(|_| invalid("CI configuration has invalid native content encoding."))?;
    if bytes.len() > 256 * 1024 { return Err(invalid("CI configuration exceeds 256 KiB.")); }
    let content = String::from_utf8(bytes).map_err(|_| invalid("CI configuration is not UTF-8 text."))?;
    ensure_external_ci_config(client,external.as_ref(),cancel).await?;
    Ok(GitlabCiConfigSource {path:configured.into(),content,external})
}

fn config_messages(value: &Value) -> Result<Vec<String>> {
    if value.is_null() { return Ok(vec![]); }
    let items = value.as_array().filter(|items| items.len() <= 100).ok_or_else(|| invalid("CI lint messages exceed their collection bound."))?;
    items.iter().map(|item| item.as_str().filter(|text| text.len() <= 4096).map(str::to_owned).ok_or_else(|| invalid("CI lint message is not bounded text."))).collect()
}

/// Native GET lint validates existing configuration without creating a pipeline.
/// Config content is repository data, never a log/report read or an implicit grant.
pub async fn config(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, git_ref: &str, commit: &str, mode: ForgeCiConfigMode, cancel: &CancellationToken) -> Result<ForgeCiConfig> {
    if client.origin().provider != ForgeKind::Gitlab { return Err(unsupported("CI config, compile and lint are GitLab operations.")); }
    let base = root(client,ctx,cancel).await?;
    permission(client,&base,cancel).await?;
    current_ref(client,&base,git_ref,commit,cancel).await?;
    let source = gitlab_config_source(client,&base,commit,cancel).await?;
    let mut out = ForgeCiConfig {git_ref:git_ref.into(),sha:commit.into(),path:source.path,mode:mode.clone(),valid:None,content:None,errors:vec![],warnings:vec![],jobs:vec![]};
    if matches!(mode,ForgeCiConfigMode::Config) { out.content = Some(source.content); }
    else {
        let compile = matches!(mode,ForgeCiConfigMode::Compile);
        let mut request = ApiRequest::get(format!("{base}/ci/lint")); request.max_bytes = 512 * 1024;
        request.query = vec![("content_ref".into(),commit.into()),("dry_run_ref".into(),git_ref.into()),("dry_run".into(),compile.to_string()),("include_merged_yaml".into(),compile.to_string()),("include_jobs".into(),compile.to_string())];
        let response = client.request(request,cancel).await?;
        if response.status != 200 || response.truncation.is_some() { return Err(unsupported("This GitLab deployment did not return complete native CI lint evidence.")); }
        let lint: Value = response.json()?;
        out.valid = Some(lint["valid"].as_bool().ok_or_else(|| unsupported("Native CI lint returned no validity decision."))?);
        out.errors = config_messages(&lint["errors"])?;
        out.warnings = config_messages(&lint["warnings"])?;
        if compile && out.valid == Some(true) {
            out.content = Some(text(&lint,"merged_yaml")?.to_owned());
            if out.content.as_ref().is_some_and(|content| content.len() > 256 * 1024) { return Err(invalid("Compiled CI configuration exceeds 256 KiB.")); }
            let jobs = lint["jobs"].as_array().filter(|jobs| jobs.len() <= 200).ok_or_else(|| invalid("Compiled CI jobs collection is missing or incomplete."))?;
            out.jobs = jobs.iter().map(|job| text(job,"name").and_then(|name| if name.len() <= 1024 {Ok(name.into())} else {Err(invalid("Compiled CI job name exceeds its bound."))})).collect::<Result<_>>()?;
        }
    }
    // Ref-sensitive includes and dry-run rules must not cross a moving ref.
    current_ref(client,&base,git_ref,commit,cancel).await?;
    ensure_external_ci_config(client,source.external.as_ref(),cancel).await?;
    Ok(out)
}

/// Token bytes are supplied by the human-side owner only, never by ForgeCiAction.
pub async fn prepare_private_trigger(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, target: &ForgeResourceHandle,
    action: &ForgeCiAction, policy: &ForgeCiInputPolicy, trigger_id: &str, actor_id: &str, token: &str, cancel: &CancellationToken) -> Result<ApiRequest> {
    if !matches!(action,ForgeCiAction::TriggerPipeline {trigger:ForgeCiPipelineTrigger::PrivateToken {..},..}) { return Err(invalid("Select a private trigger API action.")); }
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|byte| byte.is_ascii_graphic()) { return Err(invalid("Private trigger selection contains an invalid token.")); }
    prepare_action_inner(client,ctx,target,action,policy,Some((trigger_id,actor_id,token)),cancel).await
}

async fn verify_private_trigger(client: &(impl ForgeRequester + ?Sized), base: &str, trigger_id: &str, actor_id: &str, token: &str, cancel: &CancellationToken) -> Result<()> {
    native(trigger_id)?;
    let value = object(client,format!("{base}/triggers/{trigger_id}"),cancel).await?;
    // GitLab reveals a complete trigger token only to its owner. Other accounts'
    // partial token values are never accepted as a usable private selection.
    if number(&value,"id")? != trigger_id || number(&value["owner"],"id")? != actor_id || value["token"].as_str() != Some(token) {
        return Err(ForgeError::PermissionDenied("The selected account does not own this exact native trigger token.".into()));
    }
    Ok(())
}

/// Parse only workflow_dispatch. Descriptions, defaults, expressions and secret declarations
/// never become prompts or local input permissions. YAML aliases cannot expand the bounded body.
pub fn declared_inputs(bytes: &[u8], allowed: &BTreeMap<String,Vec<String>>) -> Result<Vec<ForgeCiDeclaredInput>> {
    if bytes.len() > 256 * 1024 { return Err(invalid("Workflow declaration exceeds 256 KiB.")); }
    let document: serde_yaml_ng::Value = serde_yaml_ng::from_slice(bytes).map_err(|_| invalid("Workflow declaration is not valid YAML."))?;
    let on = &document["on"];
    let dispatch = match on {
        serde_yaml_ng::Value::String(event) if event == "workflow_dispatch" => return Ok(vec![]),
        serde_yaml_ng::Value::Sequence(events) if events.iter().any(|event| event.as_str() == Some("workflow_dispatch")) => return Ok(vec![]),
        serde_yaml_ng::Value::Mapping(events) => events.get(&serde_yaml_ng::Value::String("workflow_dispatch".into())).ok_or_else(|| unsupported("This workflow does not declare workflow_dispatch."))?,
        _ => return Err(unsupported("This workflow does not declare workflow_dispatch.")),
    };
    if dispatch.is_null() || dispatch["inputs"].is_null() { return Ok(vec![]); }
    let inputs = dispatch["inputs"].as_mapping().ok_or_else(|| invalid("Invalid workflow input declarations."))?;
    if inputs.len() > 25 { return Err(invalid("Workflow declares too many dispatch inputs.")); }
    inputs.iter().map(|(name,definition)| {
        let name = name.as_str().filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)).ok_or_else(|| invalid("Invalid workflow input name."))?;
        let kind = definition["type"].as_str().unwrap_or("string");
        let input_type = match kind {
            "string" => ForgeCiInputType::String,
            "boolean" => ForgeCiInputType::Boolean,
            "number" => ForgeCiInputType::Number,
            "environment" => ForgeCiInputType::Environment,
            "choice" => ForgeCiInputType::Choice { options: definition["options"].as_sequence().ok_or_else(|| invalid("Workflow choice has no options."))?.iter().map(|v| v.as_str().map(str::to_owned).ok_or_else(|| invalid("Invalid workflow choice."))).collect::<Result<_>>()? },
            _ => return Err(unsupported("This workflow input type is not supported.")),
        };
        let required = match &definition["required"] { serde_yaml_ng::Value::Null => false, value => value.as_bool().ok_or_else(|| invalid("Invalid required input declaration."))? };
        let permitted_values = allowed.get(name).into_iter().flatten().filter(|value| valid_input(&input_type,value)).cloned().collect();
        Ok(ForgeCiDeclaredInput { name:name.into(),input_type,required,permitted_values })
    }).collect()
}
fn valid_input(kind: &ForgeCiInputType, value: &str) -> bool {
    if value.len() > 4096 || value.chars().any(char::is_control) { return false; }
    match kind {
        ForgeCiInputType::Boolean => matches!(value,"true"|"false"),
        ForgeCiInputType::Number => value.parse::<f64>().is_ok_and(f64::is_finite),
        ForgeCiInputType::Array => serde_json::from_str::<Vec<Value>>(value).is_ok(),
        ForgeCiInputType::Choice { options } => options.iter().any(|option| option == value),
        ForgeCiInputType::String | ForgeCiInputType::Environment => true,
    }
}
pub fn validate_workflow_inputs(declarations: &[ForgeCiDeclaredInput], values: &BTreeMap<String,String>) -> Result<()> {
    for (name,value) in values {
        let declaration = declarations.iter().find(|input| input.name == *name).ok_or_else(|| invalid("Workflow input was not declared."))?;
        if !valid_input(&declaration.input_type,value) || !declaration.permitted_values.contains(value) { return Err(invalid("Workflow input is not an allowed value of its declared type.")); }
    }
    if declarations.iter().any(|input| input.required && !values.contains_key(&input.name)) { return Err(invalid("A required workflow input is missing.")); }
    Ok(())
}

pub async fn workflow(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, workflow_id: &str, git_ref: &str, commit: &str, policy: &ForgeCiInputPolicy, cancel: &CancellationToken) -> Result<ForgeCiWorkflow> {
    native(workflow_id)?;
    let base = root(client,ctx,cancel).await?;
    if client.origin().provider != ForgeKind::Github { return Err(unsupported("Workflow dispatch is a GitHub action.")); }
    current_ref(client,&base,git_ref,commit,cancel).await?;
    let workflow = object(client,format!("{base}/actions/workflows/{workflow_id}"),cancel).await?;
    if number(&workflow,"id")? != workflow_id { return Err(stale("Workflow is not the selected workflow.")); }
    let state = text(&workflow,"state")?.to_owned();
    let path = text(&workflow,"path")?;
    if !path.starts_with(".github/workflows/") || path.split('/').any(|part| matches!(part,"."|"..") || part.is_empty()) { return Err(invalid("Workflow has an invalid repository path.")); }
    let mut request = ApiRequest::get(format!("{base}/contents/{}",path.split('/').map(enc).collect::<Vec<_>>().join("/")));
    request.query.push(("ref".into(),commit.into())); request.max_bytes = 512 * 1024;
    let content: Value = client.request(request,cancel).await?.json()?;
    if text(&content,"path")? != path || text(&content,"encoding")? != "base64" { return Err(invalid("Workflow declaration response is not exact repository content.")); }
    let declaration_sha = text(&content,"sha")?;
    if !sha(declaration_sha) { return Err(invalid("Workflow declaration has no exact blob SHA.")); }
    let encoded = text(&content,"content")?.replace(['\r','\n'],"");
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|_| invalid("Invalid workflow content encoding."))?;
    let empty = BTreeMap::new();
    let (inputs,dispatchable) = match declared_inputs(&bytes,policy.workflow_inputs.get(workflow_id).unwrap_or(&empty)) {
        Ok(inputs) => (inputs,true),
        Err(ForgeError::Unsupported(_)) => (vec![],false),
        Err(error) => return Err(error),
    };
    Ok(ForgeCiWorkflow { id:workflow_id.into(),path:path.into(),git_ref:git_ref.into(),sha:commit.into(),declaration_sha:declaration_sha.into(),state,dispatchable,inputs })
}

async fn fresh_run(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, expected: &ForgeCiRun, job: Option<&ForgeCiJob>, cancel: &CancellationToken) -> Result<ForgeCiObservation> {
    let request = ForgeCiRequest { selection:ForgeCiSelection { run:Some(expected.handle.clone()),sha:Some(expected.sha.clone()),git_ref:Some(expected.git_ref.clone()),..Default::default() },include_retried:true,offline:false };
    let observed = forge_ci::read(client,ctx,&request,cancel).await?;
    if !observed.complete { return Err(unsupported("CI collection is incomplete. Refresh before mutating a run or job.")); }
    let current = observed.selected_run.as_ref().ok_or_else(|| stale("Selected run is no longer observable."))?;
    if !current.handle.same_resource(&expected.handle) || current.sha != expected.sha || current.git_ref != expected.git_ref || current.attempt != expected.attempt
        || current.latest_attempt != expected.latest_attempt || current.status != expected.status || current.conclusion != expected.conclusion || current.updated_ms != expected.updated_ms {
        return Err(stale("CI run or attempt changed. Refresh before requesting approval."));
    }
    if current.attempt != current.latest_attempt { return Err(stale("Historical attempts cannot be mutated.")); }
    if let Some(expected) = job {
        let current = observed.jobs.iter().find(|current| current.handle.same_resource(&expected.handle)).ok_or_else(|| stale("Selected job is no longer observable in this run."))?;
        if current != expected || expected.retried { return Err(stale("CI job changed or has already been retried.")); }
    }
    Ok(observed)
}

pub async fn pending_environments(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, run: &ForgeCiRun, cancel: &CancellationToken) -> Result<Vec<ForgeCiEnvironmentApproval>> {
    let base = root(client,ctx,cancel).await?;
    let run_id = id(&run.handle)?;
    if client.origin().provider == ForgeKind::Github {
        let pending = object(client,format!("{base}/actions/runs/{run_id}/pending_deployments"),cancel).await?;
        pending.as_array().ok_or_else(|| invalid("Invalid pending environment response."))?.iter().map(|value| Ok(ForgeCiEnvironmentApproval {
            environment_id:number(&value["environment"],"id")?, deployment_id:None,name:text(&value["environment"],"name")?.into(),
            can_approve:Some(value["current_user_can_approve"].as_bool() == Some(true)),
        })).collect()
    } else {
        // GitLab's pending deployments are scoped by environment, not pipeline. Filter exact
        // deployable.pipeline.id; a similarly named environment is not an action target.
        let mut request = ApiRequest::get(format!("{base}/deployments")); request.query = vec![("status".into(),"blocked".into())];
        let page = crate::transport::paginate_rest::<Value>(client,request,"",crate::transport::PageLimits { max_items:200,max_pages:4 },cancel).await?;
        if page.truncation.is_some() { return Err(unsupported("Pending deployment collection is incomplete.")); }
        let run_id = native(run_id)?;
        page.items.iter().filter(|value| value["deployable"]["pipeline"]["id"].as_u64() == Some(run_id) && value["sha"].as_str() == Some(run.sha.as_str()) && value["status"].as_str() == Some("blocked")).map(|value| Ok(ForgeCiEnvironmentApproval {
            environment_id:number(&value["environment"],"id")?,deployment_id:Some(number(value,"id")?),name:text(&value["environment"],"name")?.into(),can_approve:None,
        })).collect()
    }
}

/// This returns a request, not permission to send. The common owner must revalidate the
/// authority and this input policy, consume exact approval and journal dispatch atomically.
pub async fn prepare_action(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, target: &ForgeResourceHandle, action: &ForgeCiAction, policy: &ForgeCiInputPolicy, cancel: &CancellationToken) -> Result<ApiRequest> {
    prepare_action_inner(client,ctx,target,action,policy,None,cancel).await
}

async fn prepare_action_inner(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, target: &ForgeResourceHandle, action: &ForgeCiAction,
    policy: &ForgeCiInputPolicy, private: Option<(&str,&str,&str)>, cancel: &CancellationToken) -> Result<ApiRequest> {
    if let ForgeCiAction::PlaySchedule { schedule } = action {
        return crate::ci_schedules::prepare_play(client, ctx, target, schedule, cancel).await;
    }
    if let ForgeCiAction::DeleteCache { cache } = action {
        return crate::ci_caches::prepare_delete(client, ctx, target, cache, cancel).await;
    }
    resources::validate_handle(client.origin(),ctx,target)?;
    let github = client.origin().provider == ForgeKind::Github;
    let observed = if let Some(run) = action.run() {
        resources::validate_handle(client.origin(),ctx,&run.handle)?;
        let expected_target = action.job().map_or(&run.handle,|job| &job.handle);
        if !target.same_resource(expected_target) || run.handle.kind != ForgeResourceKind::Pipeline || !sha(&run.sha) { return Err(invalid("CI action target does not match its exact run or job.")); }
        if let Some(job) = action.job() {
            resources::validate_handle(client.origin(),ctx,&job.handle)?;
            if job.handle.kind != ForgeResourceKind::Job || !job.run.same_resource(&run.handle) || job.attempt != run.attempt { return Err(invalid("CI job does not belong to the selected run attempt.")); }
        }
        Some(fresh_run(client,ctx,run,action.job(),cancel).await?)
    } else if target.kind != ForgeResourceKind::Repository { return Err(invalid("CI trigger requires the exact repository target.")); } else { None };
    let base = root(client,ctx,cancel).await?;
    permission(client,&base,cancel).await?;
    use ForgeCiAction::*;
    let (path,body) = match action {
        TriggerWorkflow { workflow_id,git_ref,sha,declaration_sha,inputs } => {
            let declaration = workflow(client,ctx,workflow_id,git_ref,sha,policy,cancel).await?;
            if declaration.declaration_sha != *declaration_sha { return Err(stale("Workflow declaration changed.")); }
            if declaration.state != "active" || !declaration.dispatchable { return Err(unsupported("Only an active workflow declaring workflow_dispatch can be started.")); }
            validate_workflow_inputs(&declaration.inputs,inputs)?;
            for input in &declaration.inputs {
                if matches!(input.input_type,ForgeCiInputType::Environment) && let Some(name) = inputs.get(&input.name) {
                    let environment = object(client,format!("{base}/environments/{}",enc(name)),cancel).await?;
                    if text(&environment,"name")? != name { return Err(stale("Selected environment changed.")); }
                }
            }
            (format!("{base}/actions/workflows/{workflow_id}/dispatches"),json!({"ref":git_ref,"inputs":inputs}))
        },
        TriggerPipeline { git_ref,sha,variables,inputs,trigger } => {
            if github { return Err(unsupported("GitHub requires a declared workflow dispatch, not pipeline variables.")); }
            validate_values(variables,&policy.pipeline_variables)?;
            validate_pipeline_inputs(inputs,policy)?;
            current_ref(client,&base,git_ref,sha,cancel).await?;
            if !inputs.is_empty() {
                typed_pipeline_capability(client,cancel).await?;
                let source = gitlab_config_source(client,&base,sha,cancel).await?;
                validate_pipeline_declarations(source.content.as_bytes(),inputs)?;
            }
            if matches!(trigger,ForgeCiPipelineTrigger::PrivateToken {..}) {
                let (trigger_id,actor_id,token) = private.ok_or_else(|| ForgeError::PermissionDenied("Trigger API dispatch requires a live private human token selection.".into()))?;
                verify_private_trigger(client,&base,trigger_id,actor_id,token,cancel).await?;
                #[derive(serde::Serialize)]
                struct Body<'a> {
                    #[serde(rename = "ref")]
                    git_ref: &'a str,
                    token: &'a str,
                    variables: &'a BTreeMap<String,String>,
                    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
                    inputs: &'a BTreeMap<String,ForgeCiInputValue>,
                }
                let body = serde_json::to_vec(&Body {git_ref,token,variables,inputs}).map_err(|_| invalid("Cannot encode private CI trigger."))?;
                return Ok(ApiRequest::mutation(MutationMethod::Post,format!("{base}/trigger/pipeline"),Some(body)).sensitive());
            }
            let variables: Vec<_> = variables.iter().map(|(key,value)| json!({"key":key,"value":value,"variable_type":"env_var"})).collect();
            let mut body = json!({"ref":git_ref,"variables":variables});
            if !inputs.is_empty() { body["inputs"] = serde_json::to_value(inputs).map_err(|_| invalid("Invalid typed pipeline inputs."))?; }
            (format!("{base}/pipeline"),body)
        },
        SetWorkflowEnabled { workflow,enabled } => {
            if !github { return Err(unsupported("GitLab has no workflow enable or disable API.")); }
            native(&workflow.id)?;
            let current = object(client,format!("{base}/actions/workflows/{}",workflow.id),cancel).await?;
            if workflow_choice(&current)? != *workflow { return Err(stale("Workflow identity or state changed. Refresh before approval.")); }
            if if *enabled { !matches!(workflow.state.as_str(),"disabled_manually"|"disabled_inactivity") } else { workflow.state != "active" } {
                return Err(stale("Workflow is not in a state that permits this transition."));
            }
            (format!("{base}/actions/workflows/{}/{}",workflow.id,if *enabled {"enable"} else {"disable"}),json!({}))
        },
        DeleteRun { run } => {
            if !github { maintainer(client,&base,cancel).await?; }
            (if github {format!("{base}/actions/runs/{}",id(&run.handle)?)} else {format!("{base}/pipelines/{}",id(&run.handle)?)},json!({}))
        },
        ForceCancelRun { run } => {
            if !github { return Err(unsupported("GitLab has no force-cancel pipeline API. Force-cancel a canceling job instead.")); }
            if !matches!(run.status.as_str(),"queued"|"in_progress"|"waiting"|"pending"|"requested") { return Err(stale("Only an active run can be force-cancelled.")); }
            (format!("{base}/actions/runs/{}/force-cancel",id(&run.handle)?),json!({}))
        },
        ForceCancelJob { job,.. } => {
            if github { return Err(unsupported("GitHub has no force-cancel job API. Select its run instead.")); }
            if job.status != "canceling" { return Err(stale("GitLab force cancellation requires a canceling job.")); }
            maintainer(client,&base,cancel).await?;
            // Older GitLab versions can ignore unknown parameters. Require the release
            // where force_cancel_build became generally available, not a flag guess.
            let version = object(client,"version".into(),cancel).await?;
            let mut parts = text(&version,"version")?.split('.');
            let major = parts.next().and_then(|value|value.parse::<u64>().ok());
            let minor = parts.next().and_then(|value|value.parse::<u64>().ok());
            if !matches!((major,minor),(Some(major),Some(minor)) if major > 17 || major == 17 && minor >= 11) { return Err(unsupported("Force job cancellation requires confirmed GitLab 17.11 or later.")); }
            (format!("{base}/jobs/{}/cancel",id(&job.handle)?),json!({"force":true}))
        },
        CancelRun { run } => {
            if !matches!(run.status.as_str(),"queued"|"in_progress"|"waiting"|"pending"|"running"|"created"|"preparing"|"scheduled"|"manual"|"waiting_for_resource") { return Err(stale("Only an active run can be cancelled.")); }
            (if github {format!("{base}/actions/runs/{}/cancel",id(&run.handle)?)} else {format!("{base}/pipelines/{}/cancel",id(&run.handle)?)},json!({}))
        },
        CancelJob { job,.. } => {
            if github { return Err(unsupported("GitHub cannot cancel one workflow job through this API. Cancel its run instead.")); }
            if !matches!(job.status.as_str(),"created"|"pending"|"running"|"preparing"|"waiting_for_resource"|"scheduled") { return Err(stale("Only an active job can be cancelled.")); }
            (format!("{base}/jobs/{}/cancel",id(&job.handle)?),json!({}))
        },
        RetryRun { run,failed_only } | RetryRunDebug { run,failed_only } if github => {
            if run.status != "completed" || (*failed_only && !matches!(run.conclusion.as_deref(),Some("failure"|"cancelled"|"timed_out"))) { return Err(stale("This run does not have the requested completed retry target.")); }
            (format!("{base}/actions/runs/{}/{}",id(&run.handle)?,if *failed_only {"rerun-failed-jobs"} else {"rerun"}),json!({"enable_debug_logging":matches!(action,RetryRunDebug {..})}))
        },
        RetryRunDebug { .. } => return Err(unsupported("GitLab has no debug pipeline retry API.")),
        RetryRun { run,failed_only } => {
            // GitLab's pipeline retry reruns only the latest failed or canceled jobs.
            // It has no rerun-all equivalent, so failed_only=false is not translated.
            if !*failed_only { return Err(unsupported("GitLab pipeline retry reruns only failed or canceled jobs; it cannot rerun all jobs.")); }
            if !observed.as_ref().is_some_and(|observed| observed.jobs.iter().any(|job| !job.retried && matches!(job.status.as_str(),"failed"|"canceled"))) {
                return Err(stale("This pipeline has no failed or canceled job to retry."));
            }
            (format!("{base}/pipelines/{}/retry",id(&run.handle)?),json!({}))
        },
        RetryJob { job,.. } | RetryJobDebug { job,.. } => {
            if !github && matches!(action,RetryJobDebug {..}) { return Err(unsupported("GitLab has no debug job retry API.")); }
            if if github {job.status != "completed"} else {!matches!(job.status.as_str(),"failed"|"canceled"|"success")} { return Err(stale("Only a completed job can be retried.")); }
            (if github {format!("{base}/actions/jobs/{}/rerun",id(&job.handle)?)} else {format!("{base}/jobs/{}/retry",id(&job.handle)?)},if github {json!({"enable_debug_logging":matches!(action,RetryJobDebug {..})})} else {json!({})})
        },
        PlayJob { job,.. } => {
            if github { return Err(unsupported("GitHub has no manual job play API. Workflow dispatch and environment approval are different actions.")); }
            if job.status != "manual" { return Err(stale("Selected job is no longer manual.")); }
            (format!("{base}/jobs/{}/play",id(&job.handle)?),json!({}))
        },
        ApproveEnvironment { run,environment_id,deployment_id } => {
            native(environment_id)?;
            if github && deployment_id.is_some() || !github && deployment_id.is_none() { return Err(invalid("Environment approval needs the provider's exact deployment identity.")); }
            if let Some(deployment) = deployment_id { native(deployment)?; }
            let pending = pending_environments(client,ctx,run,cancel).await?;
            if !pending.iter().any(|p| p.environment_id == *environment_id && p.deployment_id == *deployment_id && p.can_approve != Some(false)) { return Err(ForgeError::PermissionDenied("The selected environment is not pending or the account cannot approve it.".into())); }
            if github { (format!("{base}/actions/runs/{}/pending_deployments",id(&run.handle)?),json!({"environment_ids":[native(environment_id)?],"state":"approved","comment":"Approved in Noli"})) }
            else { (format!("{base}/deployments/{}/approval",deployment_id.as_deref().unwrap_or_default()),json!({"status":"approved","comment":"Approved in Noli"})) }
        },
        DeleteCache { .. } => return Err(invalid("Cache deletion uses its exact-ID native dispatcher.")),
        PlaySchedule { .. } => return Err(invalid("Schedule play uses its native dispatcher.")),
    };
    let method = match action { DeleteRun {..} => MutationMethod::Delete, SetWorkflowEnabled {..} => MutationMethod::Put, _ => MutationMethod::Post };
    let body = if matches!(action,DeleteRun {..}|SetWorkflowEnabled {..}) { None } else { Some(serde_json::to_vec(&body).map_err(|_| invalid("Cannot encode CI action."))?) };
    Ok(ApiRequest::mutation(method,path,body))
}

fn receipt_handle(origin: &ForgeOrigin, ctx: &ForgeCacheContext, kind: ForgeResourceKind, value: &Value) -> Result<ForgeResourceHandle> {
    let github = origin.provider == ForgeKind::Github;
    let native_id = number(value,"id")?;
    let resource = if github { ForgeResourceId::Github { id:native_id,node_id:value["node_id"].as_str().map(str::to_owned),number:None } }
        else { ForgeResourceId::Gitlab { id:native_id,number:None } };
    resources::resource_handle(origin,&ctx.account,&ctx.repository.id,kind,resource,text(value,if github {"html_url"} else {"web_url"})?.into())
}

/// Only a native receipt can identify the new GitLab job. A lost response is not
/// repaired by guessing from a job name, timestamp or a changed collection count.
pub fn decode_action_receipt(origin: &ForgeOrigin, ctx: &ForgeCacheContext, action: &ForgeCiAction, response: &ApiResponse) -> Result<Option<ForgeCiActionEvidence>> {
    if response.truncation.is_some() || !(200..300).contains(&response.status) { return Err(ForgeError::UnknownOutcome("CI send has no complete native receipt. Reconcile without replaying.".into())); }
    if origin.id != ctx.repository.origin || origin.provider != ctx.repository.id.provider() { return Err(stale("CI receipt origin changed.")); }
    if let ForgeCiAction::PlaySchedule { schedule } = action {
        return crate::ci_schedules::receipt(ctx, schedule, response).map(Some);
    }
    if let ForgeCiAction::DeleteCache { cache } = action {
        return crate::ci_caches::receipt(origin, ctx, cache, response).map(Some);
    }
    match action {
        ForgeCiAction::DeleteRun { run } if response.status == 204 => return Ok(Some(ForgeCiActionEvidence::Deleted { run:run.handle.clone(),attempt:run.attempt })),
        ForgeCiAction::SetWorkflowEnabled { workflow,enabled } if origin.provider == ForgeKind::Github && response.status == 204 => return Ok(Some(ForgeCiActionEvidence::WorkflowEnabled { workflow:workflow.clone(),enabled:*enabled })),
        _ => {},
    }
    if origin.provider == ForgeKind::Github { return Ok(None); }
    use ForgeCiAction::*;
    match action {
        TriggerPipeline { sha,git_ref,.. } => {
            let value: Value = response.json()?;
            let source = match action { TriggerPipeline { trigger:ForgeCiPipelineTrigger::PrivateToken {..},.. } => "trigger", _ => "api" };
            if number(&value,"project_id")? != ctx.repository.id.provider_id() || text(&value,"sha")? != sha || text(&value,"ref")? != git_ref || text(&value,"source")? != source { return Err(stale("Pipeline receipt does not match the approved ref, commit and native trigger source.")); }
            Ok(Some(ForgeCiActionEvidence::Triggered { run:receipt_handle(origin,ctx,ForgeResourceKind::Pipeline,&value)?,sha:sha.clone() }))
        },
        RetryRun { run,failed_only:true } => {
            // The pipeline keeps its ID; the receipt cannot name the new jobs, and
            // matching them by name or count would guess. CI reads show them as retried history.
            let value: Value = response.json()?;
            if number(&value,"id")? != id(&run.handle)? || number(&value,"project_id")? != ctx.repository.id.provider_id() || text(&value,"sha")? != run.sha || text(&value,"ref")? != run.git_ref {
                return Err(stale("Pipeline retry receipt does not match the selected pipeline, commit and ref."));
            }
            Ok(Some(ForgeCiActionEvidence::Retried { run:run.handle.clone(),original_attempt:None,new_attempt:None,original_job:None,new_job:None }))
        },
        RetryJob { run,job } | PlayJob { run,job } => {
            let value: Value = response.json()?;
            if number(&value["pipeline"],"id")? != id(&run.handle)? || text(&value["pipeline"],"sha")? != run.sha || text(&value,"name")? != job.name || value["stage"].as_str() != job.stage.as_deref() { return Err(stale("CI job receipt belongs to another pipeline, commit or job.")); }
            let returned = receipt_handle(origin,ctx,ForgeResourceKind::Job,&value)?;
            if matches!(action,RetryJob {..}) {
                if returned.same_resource(&job.handle) { return Err(stale("Retry did not return a new native job identity.")); }
                Ok(Some(ForgeCiActionEvidence::Retried { run:run.handle.clone(),original_attempt:None,new_attempt:None,original_job:Some(job.handle.clone()),new_job:Some(returned) }))
            } else {
                if !returned.same_resource(&job.handle) || text(&value,"status")? == "manual" { return Err(stale("Manual play receipt does not identify the selected job leaving manual state.")); }
                Ok(Some(ForgeCiActionEvidence::Played { run:run.handle.clone(),job:returned }))
            }
        },
        _ => Ok(None),
    }
}

/// GET-only reconciliation. Absence and ambiguous history never authorize another send.
pub async fn reconcile_action(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, action: &ForgeCiAction, actor_id: &str, dispatched_ms: i64, cancel: &CancellationToken) -> Result<Option<ForgeCiActionEvidence>> {
    let Some(run) = action.run() else { return Ok(None); };
    let request = ForgeCiRequest { selection:ForgeCiSelection { run:Some(run.handle.clone()),sha:Some(run.sha.clone()),..Default::default() },include_retried:true,offline:false };
    let observed = forge_ci::read(client,ctx,&request,cancel).await?;
    let Some(current) = &observed.selected_run else { return Ok(None); };
    if current.sha != run.sha || !current.handle.same_resource(&run.handle) { return Ok(None); }
    use ForgeCiAction::*;
    match action {
        ForceCancelRun { .. } if current.attempt == run.attempt && current.conclusion.as_deref() == Some("cancelled") =>
            Ok(Some(ForgeCiActionEvidence::ForceCancelled { run:run.handle.clone(),attempt:run.attempt,job:None })),
        ForceCancelJob { job,.. } if current.attempt == run.attempt && observed.jobs.iter().any(|j| j.handle.same_resource(&job.handle) && j.status == "canceled") =>
            Ok(Some(ForgeCiActionEvidence::ForceCancelled { run:run.handle.clone(),attempt:run.attempt,job:Some(job.handle.clone()) })),
        CancelRun { .. } if current.attempt == run.attempt && (current.conclusion.as_deref() == Some("cancelled") || current.status == "canceled") =>
            Ok(Some(ForgeCiActionEvidence::Cancelled { run:run.handle.clone(),attempt:run.attempt,job:None })),
        CancelJob { job,.. } if current.attempt == run.attempt && observed.jobs.iter().any(|j| j.handle.same_resource(&job.handle) && j.status == "canceled") =>
            Ok(Some(ForgeCiActionEvidence::Cancelled { run:run.handle.clone(),attempt:run.attempt,job:Some(job.handle.clone()) })),
        ApproveEnvironment { environment_id,deployment_id:Some(deployment),.. } if client.origin().provider == ForgeKind::Gitlab => {
            native(deployment)?;
            let base = root(client,ctx,cancel).await?;
            let value = object(client,format!("{base}/deployments/{deployment}"),cancel).await?;
            if number(&value,"id")? != *deployment || number(&value["environment"],"id")? != *environment_id || number(&value["deployable"]["pipeline"],"id")? != id(&run.handle)? || text(&value,"sha")? != run.sha { return Ok(None); }
            let approved = value["approvals"].as_array().is_some_and(|approvals| approvals.iter().any(|approval| {
                approval["status"].as_str() == Some("approved") && approval["user"]["id"].as_u64().map(|id| id.to_string()).as_deref() == Some(actor_id)
                    && approval["created_at"].as_str().and_then(crate::parse_time_ms).is_some_and(|at| at >= dispatched_ms)
            }));
            Ok(approved.then(|| ForgeCiActionEvidence::EnvironmentApproved { run:run.handle.clone(),attempt:run.attempt,environment_id:environment_id.clone(),deployment_id:Some(deployment.clone()) }))
        },
        // GitHub reruns have no operation correlation. A newer attempt alone cannot prove
        // which request caused it, even if another request used the same account.
        _ => Ok(None),
    }
}

pub fn validate_policy(policy: &ForgeCiInputPolicy) -> Result<()> {
    if policy.workflow_inputs.len() > 100 || policy.pipeline_variables.len() > 100 { return Err(invalid("CI input policy exceeds its repository bound.")); }
    for (workflow,inputs) in &policy.workflow_inputs { native(workflow)?; if inputs.len() > 25 { return Err(invalid("Too many permitted workflow inputs.")); } }
    for inputs in policy.workflow_inputs.values().chain(std::iter::once(&policy.pipeline_variables)) {
        for (key,values) in inputs {
            if key.is_empty() || key.len() > 256 || !key.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c,b'_'|b'-')) || values.is_empty() || values.len() > 100
                || values.iter().any(|v| v.len() > 4096 || v.chars().any(char::is_control)) { return Err(invalid("CI policy accepts named, bounded nonsecret choices only.")); }
        }
    }
    if serde_json::to_vec(policy).map_err(|_| invalid("Cannot encode CI input policy."))?.len() > 64 * 1024 { return Err(invalid("CI input policy exceeds 64 KiB.")); }
    Ok(())
}

fn workflow_choice(value: &Value) -> Result<ForgeCiWorkflowChoice> {
    let path = text(value,"path")?;
    if !path.starts_with(".github/workflows/") || path.split('/').any(|part| matches!(part,"."|"..") || part.is_empty()) { return Err(invalid("Workflow has an invalid repository path.")); }
    let state = text(value,"state")?;
    if !matches!(state,"active"|"disabled_manually"|"disabled_inactivity"|"deleted") { return Err(unsupported("Unknown native workflow state.")); }
    Ok(ForgeCiWorkflowChoice { id:number(value,"id")?,name:text(value,"name")?.into(),path:path.into(),state:state.into() })
}

pub async fn action_options(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, selection: &ForgeCiSelection, workflow_id: Option<&str>, policy: ForgeCiInputPolicy, cancel: &CancellationToken) -> Result<ForgeCiActionsResponse> {
    forge_ci::validate_selection(ctx,selection)?;
    let resolved = crate::origins::resolve_repository(client,crate::origins::RepositorySelector::Stable(ctx.repository.id.clone()),cancel).await?;
    if resolved.repository.repository != ctx.repository { return Err(stale("CI repository changed.")); }
    let resource = match &ctx.repository.id {
        StableRepositoryId::Github { repository_id,node_id } => ForgeResourceId::Github { id:repository_id.clone(),node_id:Some(node_id.clone()),number:None },
        StableRepositoryId::Gitlab { project_id } => ForgeResourceId::Gitlab { id:project_id.clone(),number:None },
    };
    let target = resources::resource_handle(client.origin(),&ctx.account,&ctx.repository.id,ForgeResourceKind::Repository,resource,resolved.repository.web_url)?;
    let base = root(client,ctx,cancel).await?;
    let mut out = ForgeCiActionsResponse { target,policy,workflows:vec![],workflow:None,environments:vec![],limitations:vec![],config:None,pipeline_inputs:vec![],schedules:vec![],schedule:None,schedule_pipelines:vec![],next_page:None };
    if client.origin().provider == ForgeKind::Github {
        let request = ApiRequest::get(format!("{base}/actions/workflows"));
        let page = crate::transport::paginate_rest::<Value>(client,request,"/workflows",crate::transport::PageLimits { max_items:200,max_pages:4 },cancel).await?;
        if page.truncation.is_some() { return Err(unsupported("Workflow list is incomplete. Refresh before selecting a workflow.")); }
        for value in page.items {
            out.workflows.push(workflow_choice(&value)?);
        }
        if let Some(workflow_id) = workflow_id {
            let git_ref = selection.git_ref.as_deref().ok_or_else(|| invalid("Select a ref before loading dispatch inputs."))?;
            let commit = selection.sha.as_deref().ok_or_else(|| invalid("Inspect the ref to capture its commit before dispatch."))?;
            out.workflow = Some(workflow(client,ctx,workflow_id,git_ref,commit,&out.policy,cancel).await?);
        }
    } else if let (Some(git_ref),Some(commit)) = (selection.git_ref.as_deref(),selection.sha.as_deref()) {
        current_ref(client,&base,git_ref,commit,cancel).await?;
        match gitlab_config_source(client,&base,commit,cancel).await {
            Ok(source) => match declared_pipeline_inputs(source.content.as_bytes(),&out.policy) {
                Ok(inputs) => out.pipeline_inputs = inputs,
                Err(ForgeError::Unsupported(_)) => out.limitations.push("This CI configuration declares pipeline input capabilities Noli cannot safely dispatch.".into()),
                Err(error) => return Err(error),
            },
            Err(ForgeError::NotFound(_) | ForgeError::Unsupported(_)) => out.limitations.push("Native pipeline input declarations are unavailable.".into()),
            Err(error) => return Err(error),
        }
    }
    if selection.run.is_some() {
        let observed = forge_ci::read(client,ctx,&ForgeCiRequest { selection:selection.clone(),include_retried:true,offline:false },cancel).await?;
        if let Some(run) = observed.selected_run && run.attempt == run.latest_attempt {
            match pending_environments(client,ctx,&run,cancel).await {
                Ok(environments) => out.environments = environments,
                Err(ForgeError::Unsupported(_) | ForgeError::PermissionDenied(_) | ForgeError::NotFound(_)) => out.limitations.push("Environment approvals are unavailable for this account or provider deployment.".into()),
                Err(error) => return Err(error),
            }
        }
    }
    Ok(out)
}
