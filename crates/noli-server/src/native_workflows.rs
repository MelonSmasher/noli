//! Supported native management, never unknown slash prompts or model turns.
//! The SDK is the exact active official release, installed separately from the
//! independently released bridge. Input travels on stdin; output is projected.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noli_adapter_omp::{LaunchCommand, Launcher};
use noli_ui_api::NativeResourceKind;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::native_resources::{NativeResourceValidator, NativeValidation};

const MAX_OUTPUT: u64 = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) fn removed_workflow_message(workflow: &str) -> Option<&'static str> {
    match workflow {
        "broker.status" | "gateway.status" | "gateway.check" | "broker.serve" | "gateway.serve" => {
            Some(
                "This native credential workflow has been removed. Manage model accounts and usage in Noli Gateway instead.",
            )
        }
        _ => None,
    }
}

/// Model credentials and endpoints belong to Noli Gateway. Native workflows
/// that would add them to the managed profile are rejected with `gateway.moved`.
pub(crate) const GATEWAY_MOVED: &str = "Model providers are managed in Noli Gateway now. Add an API key or sign in under Models & accounts; keys for other services stay here.";
/// Typed marker the SDK returns when a credential names a model provider.
const MOVED_MARKER: &str = "gateway.moved";

/// Model endpoints are never configured natively; credential entry is decided by
/// the exact SDK model registry, so non-model services (Firecrawl, search) remain.
pub(crate) fn moved_workflow(workflow: &str) -> bool {
    workflow == "providers.configure"
}

const PROVIDER_UNAVAILABLE: &str = "The native model registry could not be read. Repair Models configuration before adding this credential; existing credentials are unchanged.";
const NON_MODEL_SERVICES: &[&str] = &["firecrawl", "hindsight", "brave", "exa", "jina", "kagi", "parallel", "tavily", "tinyfish"];

/// Inspect only provider identities before starting any native process. The SDK
/// repeats classification against its registry immediately before storage.
fn credential_preflight(package: &std::path::Path, cwd: &std::path::Path, provider: &str) -> Result<(), String> {
    let provider = provider.trim().to_ascii_lowercase();
    if matches!(provider.as_str(), "anthropic" | "openai" | "openai-codex" | "google" | "google-vertex" | "google-gemini-cli" | "google-antigravity" | "xai" | "xai-oauth" | "kimi-code" | "moonshot" | "muse-code" | "meta" | "devin") {
        return Err(GATEWAY_MOVED.into());
    }
    let inspect = || -> Result<bool, ()> {
        let read = |path: &std::path::Path| -> Result<Vec<u8>, ()> {
            let meta = std::fs::symlink_metadata(path).map_err(|_| ())?;
            if !meta.is_file() || meta.len() > 16 * 1024 * 1024 { return Err(()); }
            noli_platform::fs::read(path).map_err(|_| ())
        };
        for name in ["models.yml", "models.yaml", "models.json"] {
            let path = cwd.join("agent").join(name);
            match std::fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err(()),
                Ok(_) => {}
            }
            let config: Value = serde_yaml_ng::from_slice(&read(&path)?).map_err(|_| ())?;
            if let Some(providers) = config.get("providers").and_then(Value::as_object)
                && providers.keys().any(|id| id.eq_ignore_ascii_case(&provider)) { return Ok(true); }
        }
        let rules = package.parent().ok_or(())?.join("pi-catalog/src/compat/rules.json");
        let rules: Value = serde_json::from_slice(&read(&rules)?).map_err(|_| ())?;
        Ok(rules.get("providers").and_then(Value::as_object).ok_or(())?.keys().any(|id| id.eq_ignore_ascii_case(&provider)))
    };
    match inspect() {
        Ok(true) => Err(GATEWAY_MOVED.into()),
        Ok(false) => Ok(()),
        Err(()) if NON_MODEL_SERVICES.contains(&provider.as_str()) => Ok(()),
        Err(()) => Err(PROVIDER_UNAVAILABLE.into()),
    }
}

#[derive(Debug)]
pub struct NativeSdk {
    launcher: Arc<dyn Launcher>,
    package: PathBuf,
    cwd: PathBuf,
}
impl NativeSdk {
    pub fn new(launcher: Arc<dyn Launcher>, package: PathBuf, cwd: PathBuf) -> Result<Self, String> {
        if !package.is_absolute() || !cwd.is_absolute() { return Err("Native SDK paths must be private absolute paths".into()); }
        Ok(Self { launcher, package, cwd })
    }
    pub async fn runtime_paths(&self) -> Result<Value, String> {
        self.request(json!({"op":"runtime_paths"})).await
    }
    async fn request(&self, input: Value) -> Result<Value, String> {
        if input["op"] == "credentials.set_key" {
            let provider = input["parameters"]["provider"].as_str().ok_or("A provider is required")?;
            credential_preflight(&self.package, &self.cwd, provider)?;
        }
        let payload = serde_json::to_vec(&json!({ "package": self.package, "input": input }))
            .map_err(|_| "Cannot encode native SDK request")?;
        let result = run(&self.launcher, &self.cwd,
            vec!["--no-env-file".into(), "--eval".into(), SDK_DRIVER.into()], Some(payload), false).await?;
        let result: Value = serde_json::from_slice(&result).map_err(|_| "Native SDK returned an invalid management response")?;
        if result.get("ok").and_then(Value::as_bool) != Some(true) {
            if result.get("error").and_then(Value::as_str) == Some(MOVED_MARKER) {
                return Err(GATEWAY_MOVED.into());
            }
            match result.get("error").and_then(Value::as_str) {
                Some("memory.local_only") => return Err("This profile action requires memory.backend=local; manage other backends through their initialized native session".into()),
                Some("memory.hindsight_only") => return Err("This connectivity check requires memory.backend=hindsight".into()),
                _ => {},
            }
            // Never echo upstream exceptions: agent/schema errors may embed an
            // entire source file, HTTP headers, tokens or provider payloads.
            return Err("Native SDK rejected the request; existing state is preserved where supported".into());
        }
        Ok(result.get("data").cloned().unwrap_or(Value::Null))
    }
}
#[async_trait::async_trait]
impl NativeResourceValidator for NativeSdk {
    async fn validate(&self, kind: &NativeResourceKind, path: &str, content: &str) -> Result<NativeValidation, String> {
        let data = self.request(json!({ "op": "validate", "kind": kind, "path": path, "content": content })).await?;
        Ok(NativeValidation {
            diagnostics: data.get("diagnostics").and_then(Value::as_array).into_iter().flatten()
                .filter_map(Value::as_str).map(str::to_owned).collect(),
            protected: data.get("protected").and_then(Value::as_bool).unwrap_or(true),
            executable: data.get("executable").and_then(Value::as_bool).unwrap_or(false),
            name: data.get("name").and_then(Value::as_str).map(str::to_owned),
        })
    }
}

pub(crate) fn skill_mutation(workflow: &str) -> bool {
    matches!(workflow, "skills.install" | "skills.upload.finish" | "skills.enable" | "skills.disable" | "skills.remove")
}
pub(crate) fn validate_skill_operation(workflow: &str, parameters: &BTreeMap<String, Value>, confirmed: bool) -> Result<(), String> {
    if !confirmed { return Err("This skill operation requires explicit confirmation".into()); }
    match workflow {
        "skills.upload.finish" => {
            only(parameters, &["upload_id", "trust"])?;
            let id = parameters.get("upload_id").and_then(Value::as_str).ok_or("Missing skill upload identity")?;
            uuid::Uuid::parse_str(id).map_err(|_| "Invalid skill upload identity")?;
        },
        "skills.install" => {
            only(parameters, &["url", "folder", "spec", "trust"])?;
            if ["url", "folder", "spec"].iter().filter(|key| parameters.contains_key(**key)).count() != 1 { return Err("Choose one skill installation source".into()); }
            if let Some(url) = parameters.get("url") {
                let url = url.as_str().ok_or("Invalid skill URL")?;
                if url.len() > 4096 { return Err("Skill URL is too long".into()); }
                let url = reqwest::Url::parse(url).map_err(|_| "Invalid skill URL")?;
                if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() { return Err("Use a direct public HTTP(S) skill URL".into()); }
            } else if let Some(folder) = parameters.get("folder") {
                let folder = folder.as_str().ok_or("Enter an absolute target-machine skill folder")?;
                if !std::path::Path::new(folder).is_absolute() || folder.len() > 4096 || folder.chars().any(char::is_control) { return Err("Enter an absolute target-machine skill folder".into()); }
            } else {
                source(parameters, "spec")?;
                if let Some(spec) = parameters.get("spec").and_then(Value::as_str) && let Ok(url) = reqwest::Url::parse(spec) && (!url.username().is_empty() || url.password().is_some()) { return Err("Skill sources must not contain credentials".into()); }
            }
        },
        "skills.enable" | "skills.disable" | "skills.remove" => {
            only(parameters, if workflow == "skills.enable" { &["id", "trust"] } else { &["id"] })?;
            identifier(parameters, "id")?;
        },
        _ => return Err("Unknown skill operation".into()),
    }
    if matches!(workflow, "skills.install" | "skills.upload.finish" | "skills.enable") && parameters.get("trust").and_then(Value::as_bool) != Some(true) { return Err("Explicit skill installation trust is required".into()); }
    Ok(())
}

#[derive(Debug)]
pub struct NativeWorkflows {
    launcher: Arc<dyn Launcher>,
    sdk: Arc<NativeSdk>,
    cwd: PathBuf,
    mutations: tokio::sync::Mutex<()>,
}
impl NativeWorkflows {
    pub fn new(launcher: Arc<dyn Launcher>, sdk: Arc<NativeSdk>, cwd: PathBuf) -> Self {
        Self { launcher, sdk, cwd, mutations: tokio::sync::Mutex::new(()) }
    }
    pub async fn execute(&self, workflow: &str, parameters: &BTreeMap<String, Value>, confirmed: bool) -> Result<Value, String> {
        if let Some(message) = removed_workflow_message(workflow) {
            return Err(message.into());
        }
        if moved_workflow(workflow) {
            return Err(GATEWAY_MOVED.into());
        }
        if skill_mutation(workflow) { validate_skill_operation(workflow, parameters, confirmed)?; }
        if workflow == "inventory" {
            only(parameters, &[])?;
            let memory = self.sdk.request(json!({"op":"memory.status","parameters":{}})).await.ok();
            let backend = memory.as_ref().and_then(|status| status["backend"].as_str());
            let mut result = inventory();
            if let Some(workflows) = result["workflows"].as_array_mut() {
                for descriptor in workflows {
                    let name = descriptor["name"].as_str().unwrap_or_default();
                    let required = match name {
                        "memory.check" => "hindsight",
                        "memory.save" | "memory.clear" | "memory.enqueue" => "local",
                        _ => continue,
                    };
                    if backend != Some(required) || (required == "hindsight" && memory.as_ref().is_none_or(|status| status["configured"] != true)) {
                        descriptor["available"] = json!(false);
                        descriptor["prerequisite"] = json!(if backend.is_none() {
                            "The installed memory backend could not be read. Repair native settings, then refresh actions.".to_owned()
                        } else if backend == Some("hindsight") && required == "hindsight" {
                            "Configure a native Hindsight API URL before running its connectivity check.".to_owned()
                        } else { format!("This profile action requires memory.backend={required}. Other backends are managed through their initialized native session.") });
                    }
                }
            }
            return Ok(result);
        }
        if workflow.starts_with("skills.upload.") || (workflow == "skills.install" && parameters.contains_key("url")) {
            if !confirmed || parameters.get("trust").and_then(Value::as_bool) != Some(true) { return Err("Explicit skill installation trust is required".into()); }
            let root = self.cwd.join("skill-uploads");
            let string = |key: &str| parameters.get(key).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| format!("Missing {key}"));
            let integer = |key: &str| parameters.get(key).and_then(Value::as_u64).ok_or_else(|| format!("Missing {key}"));
            let prepared = match workflow {
                "skills.upload.begin" => { only(parameters, &["filename", "size", "sha256", "trust"])?; return crate::skill_install::begin(&root, string("filename")?, integer("size")?, string("sha256")?).await; },
                "skills.upload.chunk" => { only(parameters, &["upload_id", "offset", "content_base64", "sha256", "trust"])?; return crate::skill_install::chunk(&root, string("upload_id")?, integer("offset")?, string("content_base64")?, string("sha256")?).await; },
                "skills.upload.finish" => { only(parameters, &["upload_id", "trust"])?; crate::skill_install::finish(&root, string("upload_id")?).await? },
                "skills.install" => { only(parameters, &["url", "trust"])?; crate::skill_install::download(string("url")?).await? },
                _ => return Err("Unknown skill upload workflow".into()),
            };
            return self.sdk.request(json!({"op":"skills.install","parameters":{"folder":prepared.path,"trust":true}})).await;
        }
        let descriptor = descriptors().into_iter().find(|value| value["name"] == workflow)
            .ok_or("Unknown native workflow; no command was dispatched")?;
        if descriptor["available"] != true { return Err(descriptor["prerequisite"].as_str().unwrap_or("Native capability unavailable").into()); }
        if descriptor["confirmation"] == true && !confirmed { return Err("This native workflow requires explicit confirmation".into()); }
        // Skill filesystem mutations use the target-side SDK's atomic promotion
        // and per-file revision locks. Do not hold an async workflow gate while
        // the SDK child, extraction or network is running.
        let _serial = if workflow.starts_with("skills.") { None } else { Some(self.mutations.lock().await) };
        if workflow.starts_with("skills.") || matches!(workflow, "plugins.list" | "plugins.install" | "plugins.upgrade" | "plugins.enable" | "plugins.disable" | "plugins.uninstall" | "plugins.features" | "plugins.feature_enable" | "plugins.feature_disable") {
            match workflow {
                "skills.list" | "plugins.list" => only(parameters, &[])?,
                "skills.detail" => { only(parameters, &["id"])?; identifier(parameters, "id")?; },
                "skills.file" => { only(parameters, &["id", "path"])?; identifier(parameters, "id")?; let path = parameters.get("path").and_then(Value::as_str).ok_or("A skill file path is required")?; if path.is_empty() || path.len() > 4096 { return Err("Invalid skill file path".into()); } },
                "skills.install" | "skills.enable" | "skills.disable" | "skills.remove" => {},
                _ => { command(workflow, parameters)?; }
            }
            return self.sdk.request(json!({"op":workflow,"parameters":parameters})).await;
        }
        if workflow.starts_with("providers.") || workflow.starts_with("services.") {
            match workflow {
                "providers.catalog" | "services.status" => only(parameters, &[])?,
                "providers.models" => { only(parameters, &["provider"])?; identifier(parameters, "provider")?; },
                "services.firecrawl_endpoint" => { only(parameters, &["endpoint"])?; endpoint(parameters, "endpoint")?; },
                _ => return Err("Unsupported native provider or service workflow".into()),
            }
            return self.sdk.request(json!({"op":workflow,"parameters":parameters})).await;
        }
        if workflow.starts_with("credentials.") {
            let allowed = match workflow {
                "credentials.list" | "credentials.disabled" => &[][..],
                "credentials.disable" => &["id"][..],
                "credentials.logout" => &["provider"][..],
                "credentials.set_key" => &["provider", "secret"][..],
                _ => return Err("Unsupported credential workflow".into()),
            };
            only(parameters, allowed)?;
            if allowed.contains(&"provider") { identifier(parameters, "provider")?; }
            if allowed.contains(&"id") && parameters.get("id").and_then(Value::as_u64).is_none_or(|id| id == 0) {
                return Err("Credential id must be a positive opaque native row id".into());
            }
            if workflow == "credentials.set_key" {
                let secret = parameters.get("secret").and_then(Value::as_str).ok_or("A local secret entry is required")?;
                if secret.is_empty() || secret.len() > 65536 || secret.contains('\0') { return Err("Invalid local secret entry".into()); }
            }
            return self.sdk.request(json!({"op":workflow,"parameters":parameters})).await;
        }
        if matches!(workflow, "plugins.config" | "plugins.config_set" | "plugins.config_delete" | "marketplaces.list" | "marketplaces.discover") {
            if workflow != "plugins.config" && managed_plugin(parameters.get("name").and_then(Value::as_str).unwrap_or("")) { return Err("Noli manages omp-noli; its code, features and configuration cannot be changed here".into()); }
            match workflow {
                "plugins.config" => { only(parameters, &["name"])?; identifier(parameters, "name")?; },
                "plugins.config_set" => { only(parameters, &["name", "key", "value", "trust"])?; identifier(parameters, "name")?; identifier(parameters, "key")?;
                    if parameters.get("trust").and_then(Value::as_bool) != Some(true) { return Err("Explicit local plugin settings trust is required".into()); }
                    if !parameters.contains_key("value") { return Err("Native plugin value is required".into()); }
                },
                "plugins.config_delete" => { only(parameters, &["name", "key"])?; identifier(parameters, "name")?; identifier(parameters, "key")?; },
                "marketplaces.list" => only(parameters, &[])?,
                "marketplaces.discover" => { only(parameters, &["name"])?; identifier(parameters, "name")?; },
                _ => unreachable!(),
            }
            return self.sdk.request(json!({"op": workflow, "parameters": parameters})).await;
        }
        if workflow.starts_with("memory.") {
            match workflow {
                "memory.status" | "memory.check" | "memory.clear" | "memory.enqueue" => only(parameters, &[])?,
                "memory.save" => {
                    only(parameters, &["content", "context"])?;
                    let content = parameters.get("content").and_then(Value::as_str).ok_or("Memory text is required")?;
                    if content.trim().is_empty() || content.len() > 65536 || content.contains('\0') { return Err("Invalid native memory text".into()); }
                    if parameters.get("context").is_some_and(|value| value.as_str().is_none_or(|text| text.len() > 65536 || text.contains('\0'))) {
                        return Err("Invalid native memory context".into());
                    }
                }
                _ => return Err("Unsupported profile memory workflow".into()),
            }
            return self.sdk.request(json!({"op":workflow,"parameters":parameters})).await;
        }
        let args = command(workflow, parameters)?;
        let output = run(&self.launcher, &self.cwd, args, None, descriptor["readOnly"] == true).await?;
        if descriptor["readOnly"] == true {
            // CLI outputs may include full settings, credentials, diagnostics,
            // source URIs or native exceptions. Only JSON allowlisted metadata
            // crosses the API. Text-only marketplace CLI uses the SDK instead.
            let parsed: Value = serde_json::from_slice(&output).map_err(|_| "Native CLI did not return supported JSON metadata")?;
            Ok(project_metadata(&parsed))
        } else {
            Ok(json!({"applied":true,"lifecycle":"Restart or explicitly reload the active native session to discover changes."}))
        }
    }
}

async fn bounded(reader: impl AsyncRead + Unpin) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader.take(MAX_OUTPUT + 1).read_to_end(&mut bytes).await.map_err(|_| "Cannot read native management response")?;
    if bytes.len() as u64 > MAX_OUTPUT { return Err("Native management response exceeds the limit".into()); }
    Ok(bytes)
}
async fn run(launcher: &Arc<dyn Launcher>, cwd: &std::path::Path, args: Vec<String>, input: Option<Vec<u8>>, diagnostic: bool) -> Result<Vec<u8>, String> {
    let mut child = launcher.launch(LaunchCommand { binary: None, args, working_dir: cwd.into(), env: Vec::new(), env_remove: Vec::new() })
        .await.map_err(|_| "Cannot start the selected private native runtime")?;
    let stdout = child.stdout.take().ok_or("Native management stdout unavailable")?;
    let stderr = child.stderr.take().ok_or("Native management stderr unavailable")?;
    let mut stdin = child.stdin.take().ok_or("Native management stdin unavailable")?;
    let operation = async {
        let send = async {
            if let Some(bytes) = input { stdin.write_all(&bytes).await.map_err(|_| "Cannot send private native management input")?; }
            stdin.shutdown().await.map_err(|_| "Cannot close native management input")?;
            drop(stdin);
            Ok::<(), String>(())
        };
        // Drain both pipes concurrently so a noisy installer cannot deadlock.
        let ((), out, _) = tokio::try_join!(send, bounded(stdout), bounded(stderr))?;
        let status = child.wait().await.map_err(|_| "Native management process did not complete")?;
        if !status.success() && !diagnostic { return Err("Native management failed; raw output is withheld to protect local secrets".into()); }
        Ok(out)
    };
    match tokio::time::timeout(TIMEOUT, operation).await {
        Ok(result) => { if result.is_err() { let _ = child.kill().await; } result },
        Err(_) => { let _ = child.kill().await; Err("Native management timed out; inspect private native state before retrying a mutation".into()) },
    }
}

fn only(parameters: &BTreeMap<String, Value>, keys: &[&str]) -> Result<(), String> {
    if parameters.keys().any(|key| !keys.contains(&key.as_str())) { return Err("Unknown native workflow parameter".into()); }
    Ok(())
}
fn endpoint(parameters: &BTreeMap<String, Value>, key: &str) -> Result<(), String> {
    let value = parameters.get(key).and_then(Value::as_str).ok_or("A service endpoint is required")?;
    if value.len() > 2048 || value.chars().any(char::is_control) { return Err("Invalid service endpoint".into()); }
    let url = reqwest::Url::parse(value).map_err(|_| "Enter an HTTP or HTTPS service URL")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err("Endpoints must use HTTP or HTTPS without embedded credentials, queries or fragments".into());
    }
    Ok(())
}
fn identifier(parameters: &BTreeMap<String, Value>, key: &str) -> Result<String, String> {
    let value = parameters.get(key).and_then(Value::as_str).ok_or("Required native workflow identifier is missing")?;
    if value.is_empty() || value.len() > 256 || value.starts_with('-') || value.starts_with('/') || value.split('/').any(|part| part.is_empty() || part == "." || part == "..") || !value.chars().all(|c| c.is_ascii_alphanumeric() || "@/._:-".contains(c)) {
        return Err("Invalid native workflow identifier".into());
    }
    Ok(value.into())
}
fn source(parameters: &BTreeMap<String, Value>, key: &str) -> Result<String, String> {
    let value = parameters.get(key).and_then(Value::as_str).ok_or("Required native source is missing")?;
    if value.is_empty() || value.len() > 2048 || value.starts_with('-') || value.chars().any(|c| c.is_control() || ";&|`$(){}<>\\".contains(c)) {
        return Err("Invalid native source specification".into());
    }
    // Never allow installer file/link/workspace specs to read source-tree or
    // system packages through this API. Local modules use scope-bound editors.
    if value.starts_with('.') || value.starts_with('/') || value.starts_with('~')
        || ["file:","link:","workspace:","portal:"].iter().any(|p| value.starts_with(p)) {
        return Err("Local external installation paths are not managed resource targets".into());
    }
    if value.split('/').any(|part| part == "..") || value.contains("%2e") || value.contains("%2E") || value.chars().any(char::is_whitespace) {
        return Err("Native source cannot contain path traversal or embedded arguments".into());
    }
    if let Ok(url) = reqwest::Url::parse(value)
        && (!matches!(url.scheme(), "https" | "git+https") || !url.username().is_empty() || url.password().is_some() || url.query().is_some())
    {
        return Err("Native remote sources require HTTPS without embedded credentials or query secrets".into());
    }
    Ok(value.into())
}
fn managed_plugin(name: &str) -> bool {
    name.eq_ignore_ascii_case("omp-noli") || name.eq_ignore_ascii_case("@oh-my-pi/omp-noli")
}
fn command(workflow: &str, p: &BTreeMap<String, Value>) -> Result<Vec<String>, String> {
    if workflow.starts_with("plugins.") {
        if p.get("name").and_then(Value::as_str).is_some_and(managed_plugin) && !matches!(workflow, "plugins.features") { return Err("Noli owns omp-noli updates and activation; this plugin is immutable".into()); }
        if workflow == "plugins.install" {
            let spec = p.get("spec").and_then(Value::as_str).unwrap_or("");
            let package = spec.split('[').next().unwrap_or("").trim_start_matches("npm:");
            if managed_plugin(package.split('@').next().unwrap_or("")) || package.starts_with("@oh-my-pi/omp-noli") { return Err("Noli owns omp-noli installation and updates".into()); }
        }
    }
    let mut args = match workflow {
        "plugins.list" | "plugins.doctor" => { only(p,&[])?; vec!["plugin".into(), workflow.split('.').nth(1).unwrap_or("list").into()] },
        "plugins.install" => { only(p,&["spec","trust"])?; if p.get("trust").and_then(Value::as_bool)!=Some(true) { return Err("Explicit local executable trust is required".into()); }
            vec!["plugin".into(),"install".into(),source(p,"spec")?] },
        "plugins.upgrade" | "plugins.enable" => { only(p,&["name","trust"])?; if p.get("trust").and_then(Value::as_bool)!=Some(true) { return Err("Explicit local executable trust is required".into()); }
            vec!["plugin".into(),workflow.split('.').nth(1).unwrap_or("enable").into(),identifier(p,"name")?] },
        "plugins.disable" | "plugins.uninstall" | "plugins.features" => { only(p,&["name"])?;
            vec!["plugin".into(),workflow.split('.').nth(1).unwrap_or("disable").into(),identifier(p,"name")?] },
        "plugins.feature_enable" | "plugins.feature_disable" => { only(p,&["name","feature","trust"])?;
            if p.get("trust").and_then(Value::as_bool)!=Some(true) { return Err("Explicit local executable trust is required".into()); }
            vec!["plugin".into(),"features".into(),identifier(p,"name")?,if workflow.ends_with("enable") {"--enable"} else {"--disable"}.into(),identifier(p,"feature")?] },
        "plugins.config_validate" => { only(p,&[])?; vec!["plugin".into(),"config".into(),"validate".into()] },
        "marketplaces.add" => { only(p,&["source","trust"])?; if p.get("trust").and_then(Value::as_bool)!=Some(true) { return Err("Explicit local marketplace source trust is required".into()); }
            vec!["plugin".into(),"marketplace".into(),"add".into(),source(p,"source")?] },
        "marketplaces.remove" | "marketplaces.update" => { only(p,if workflow.ends_with("update") { &["name","trust"] } else { &["name"] })?;
            if workflow.ends_with("update") && p.get("trust").and_then(Value::as_bool)!=Some(true) { return Err("Explicit local marketplace source trust is required".into()); }
            vec!["plugin".into(),"marketplace".into(),workflow.split('.').nth(1).unwrap_or("update").into(),identifier(p,"name")?] },
        "dependencies.python_check" => { only(p,&[])?; vec!["setup".into(),"python".into(),"--check".into()] },
        "dependencies.speech_check" => { only(p,&[])?; vec!["setup".into(),"speech".into(),"--check".into()] },
        "dependencies.speech_setup" => { only(p,&["trust"])?;
            if p.get("trust").and_then(Value::as_bool)!=Some(true) { return Err("Explicit local dependency installation trust is required".into()); }
            return Ok(vec!["setup".into(),"speech".into()]); },
        _ => return Err("No supported native CLI implementation for this workflow".into()),
    };
    args.push("--json".into()); Ok(args)
}

fn project_metadata(value: &Value) -> Value {
    // Deliberately omit native settings/config, credential payloads, error text,
    // paths, headers, env and source URLs. Preserve actual health state.
    match value {
        Value::Array(values) => Value::Array(values.iter().map(project_metadata).collect()),
        Value::Object(values) => Value::Object(values.iter().filter(|(key,_)| matches!(key.as_str(),
            "id"|"name"|"provider"|"version"|"enabled"|"disabled"|"available"|"healthy"|"ok"|"valid"|"ready"|"connected"|"authenticated"|"type"|"status"|"tokenPresent"|"usingManagedEnv"|"features"|"availableFeatures"|"enabledFeatures"|"plugin"|"plugins"|"npm"|"marketplace"|"credentials"|"errors"|"checks"|"strict"|"Speech-to-Text model"|"Text-to-Speech model"))
            .map(|(key,value)| (key.clone(), project_metadata(value))).collect()),
        Value::String(text) if text.len() <= 256 && !text.contains("://") && !text.contains('\n') && !["sk-","ghp_","github_pat_","glpat-","Bearer ","-----BEGIN","password=","token=","secret="].iter().any(|marker| text.contains(marker)) => Value::String(text.clone()),
        Value::Bool(_) | Value::Number(_) | Value::Null => value.clone(),
        _ => Value::Null,
    }
}

pub fn inventory() -> Value { json!({"workflows":descriptors(),"secrets":"Local-only opaque native storage; never journaled, exported or mesh-synchronized.",
    "scope":"Selected private profile; project and imported files are not mutation targets."}) }
fn workflow_field(name: &str) -> Value {
    let (value_type, required, secret, description) = match name {
        "trust" => ("boolean", true, false, "Allow this locally trusted code or source."),
        "id" => ("integer", true, false, "Use the opaque identity shown by native credential inventory."),
        "secret" => ("password", true, true, "Enter this service's key only on this device."),
        "value" => ("json", true, true, "Use the value type declared by this native plugin setting."),
        "content" => ("string", true, true, "Write a lesson for this private native memory scope."),
        "context" => ("string", false, true, "Add context for this private memory lesson."),
        "spec" | "source" => ("string", true, false, "Use a remote HTTPS or registry source without credentials."),
        "provider" => ("string", true, false, "Use the native provider identifier."),
        "endpoint" => ("string", true, false, "HTTP(S) service URL without embedded credentials, queries or fragments."),
        "name" => ("string", true, false, "Use the native plugin or catalog identifier."),
        "feature" => ("string", true, false, "Use the feature name shown by native plugin inventory."),
        "key" => ("string", true, false, "Use a setting key declared by the native plugin."),
        _ => ("string", true, false, "Use the native identifier."),
    };
    let mut field = json!({"name":name,"type":value_type,"required":required,"secret":secret,"description":description});
    if name == "id" { field["min"] = json!(1); }
    if matches!(name, "content" | "context") { field["multiline"] = json!(true); field["maxLength"] = json!(65536); }
    field
}
fn descriptors() -> Vec<Value> {
    let definitions = [
        ("providers.catalog",false,true,"Read the exact native provider and model catalog.",vec![]),
        ("providers.models",false,true,"Discover a provider's actual models through the native registry.",vec!["provider"]),
        ("services.status",false,true,"Read native Firecrawl endpoint and credential presence.",vec![]),
        ("services.firecrawl_endpoint",true,false,"Save Firecrawl's native endpoint environment setting privately.",vec!["endpoint"]),
        ("skills.list",false,true,"List private native skills and their activation state.",vec![]),
        ("skills.operations",false,true,"Read bounded pending and failed skill operation state.",vec![]),
        ("skills.detail",false,true,"Read a skill and its bounded file inventory.",vec!["id"]),
        ("skills.file",false,true,"Read a bounded UTF-8 skill file.",vec!["id","path"]),
        ("skills.install",true,false,"Install a target-machine folder, native registry package, or direct HTTP(S) skill URL.",vec!["folder","spec","url","trust"]),
        ("skills.upload.begin",true,false,"Begin a bounded target-machine skill upload.",vec!["filename","size","sha256","trust"]),
        ("skills.upload.chunk",true,false,"Upload a checked skill chunk.",vec!["upload_id","offset","content_base64","sha256","trust"]),
        ("skills.upload.finish",true,false,"Install the completed skill upload.",vec!["upload_id","trust"]),
        ("skills.enable",true,false,"Enable a trusted native skill.",vec!["id","trust"]),
        ("skills.disable",true,false,"Stop loading a native skill without deleting its files.",vec!["id"]),
        ("skills.remove",true,false,"Remove a custom or auto-learn skill directory or a registry package; bundled skills can only be disabled.",vec!["id"]),
        ("plugins.list",false,true,"List installed native plugins.",vec![]),
        ("plugins.doctor",false,true,"Find missing native plugin dependencies.",vec![]),
        ("plugins.install",true,false,"Install trusted native plugin code.",vec!["spec","trust"]),
        ("plugins.upgrade",true,false,"Update a trusted plugin through its native installer.",vec!["name","trust"]),
        ("plugins.enable",true,false,"Allow a trusted plugin to load.",vec!["name","trust"]),
        ("plugins.disable",true,false,"Stop loading a native plugin.",vec!["name"]),
        ("plugins.uninstall",true,false,"Remove a plugin through its native installer.",vec!["name"]),
        ("plugins.features",false,true,"List a plugin's native features.",vec!["name"]),
        ("plugins.feature_enable",true,false,"Enable a trusted native plugin feature.",vec!["name","feature","trust"]),
        ("plugins.feature_disable",true,false,"Disable a native plugin feature.",vec!["name","feature","trust"]),
        ("plugins.config_validate",false,true,"Validate native plugin settings.",vec![]),
        ("plugins.config",false,true,"Show native plugin setting definitions without secrets.",vec!["name"]),
        ("plugins.config_set",true,false,"Save a trusted native plugin setting.",vec!["name","key","value","trust"]),
        ("plugins.config_delete",true,false,"Reset a native plugin setting.",vec!["name","key"]),
        ("marketplaces.list",false,true,"List configured native plugin catalogs.",vec![]),
        ("marketplaces.discover",false,true,"List plugins from a native catalog.",vec!["name"]),
        ("marketplaces.add",true,false,"Add a trusted native plugin catalog.",vec!["source","trust"]),
        ("marketplaces.remove",true,false,"Remove a native plugin catalog.",vec!["name"]),
        ("marketplaces.update",true,false,"Refresh a trusted native plugin catalog.",vec!["name","trust"]),
        ("credentials.list",false,true,"List opaque native credential identities.",vec![]),
        ("credentials.disabled",false,true,"List disabled native credential identities.",vec![]),
        ("credentials.disable",true,false,"Disable one native credential.",vec!["id"]),
        ("credentials.logout",true,false,"Disable a provider's native credentials.",vec!["provider"]),
        ("credentials.set_key",true,false,"Replace a non-model service's locally entered API key, such as Firecrawl.",vec!["provider","secret"]),
        ("dependencies.python_check",false,true,"Check the native Python environment.",vec![]),
        ("dependencies.speech_check",false,true,"Check configured native speech dependencies.",vec![]),
        ("dependencies.speech_setup",true,false,"Install trusted native speech dependencies privately.",vec!["trust"]),
        ("memory.status",false,true,"Inspect the private profile's native memory backend.",vec![]),
        ("memory.check",true,true,"Verify Hindsight bank access through the exact native client without exposing memories.",vec![]),
        ("memory.save",true,false,"Save a secret-redacted lesson in private local memory.",vec!["content","context"]),
        ("memory.clear",true,false,"Clear local memory records and this profile's generated memory artifacts.",vec![]),
        ("memory.enqueue",true,false,"Queue private local memory consolidation.",vec![]),
    ];
    let mut result: Vec<Value> = definitions.into_iter().map(|(name,confirmation,read_only,description,parameters)| {
        let fields: Vec<_> = parameters.iter().map(|parameter| {
            let mut field = workflow_field(parameter);
            if name == "skills.install" && matches!(*parameter, "folder" | "spec" | "url") { field["required"] = json!(false); }
            if name.starts_with("skills.") && *parameter == "id" {
                field["type"] = json!("string");
                field["description"] = json!("Use the opaque skill identity from skills.list.");
                if let Some(object) = field.as_object_mut() { object.remove("min"); }
            }
            if name.starts_with("skills.upload.") && matches!(*parameter, "size" | "offset") { field["type"] = json!("integer"); field["min"] = json!(0);
            }
            field
        }).collect();
        json!({"name":name,"available":true,"confirmation":confirmation,"readOnly":read_only,"description":description,"parameters":parameters,"fields":fields})
    }).collect();
    for (name,description,prerequisite) in [
        ("providers.configure","Configure a model provider endpoint and key.",GATEWAY_MOVED),
        ("dependencies.python_setup","Prepare a native Python environment.","Current upstream removed the Python installer; install a host interpreter deliberately, then use native Python diagnostics."),
        ("mcp.authenticate","Authenticate a native MCP server.","Requires an independently released authenticated host-only bridge MCP OAuth/challenge capability; native RPC modes do not install the MCP auth-challenge handler."),
        ("mcp.reload","Reload native MCP connections.","Requires a released authenticated host-only bridge MCP manager capability bound to the active session."),
        ("lsp.reload","Reload native language servers.","Requires a released authenticated host-only bridge language-server lifecycle capability bound to the active session."),
        ("dap.manage","Manage native debugger sessions.","Requires a released authenticated host-only bridge debugger capability with native approval enforcement."),
        ("plan.review","Review and approve a native plan.","Requires a released authenticated host-only bridge plan write-device proposal/resolve/reject transport preserving native read-only restrictions."),
    ] { result.push(json!({"name":name,"available":false,"description":description,"prerequisite":prerequisite,"parameters":[],"confirmation":true,"readOnly":false})); }
    result
}

// Native parsers are imported from the exact active official SDK. Validation is
// pure: no discovery, config indirection, user module imports or model calls.
const SDK_DRIVER: &str = r###"
import {pathToFileURL} from 'node:url';
import path from 'node:path';
import fs from 'node:fs/promises';
const write = process.stdout.write.bind(process.stdout);
console.log=console.info=console.warn=console.error=console.debug=()=>{};
const envelope=JSON.parse(await Bun.stdin.text());
const root=envelope.package, input=envelope.input;
const load=async(name)=>import(pathToFileURL(path.join(root,'src',name+'.ts')).href);
const dependency=async(name)=>import(pathToFileURL(Bun.resolveSync(name,root)).href);
const {setTransports}=await dependency('@oh-my-pi/pi-utils/logger');
setTransports({file:false,console:false});
const fail=()=>{throw new Error('invalid native management input');};
const record=v=>v!==null&&typeof v==='object'&&!Array.isArray(v);
const strings=v=>Array.isArray(v)&&v.every(x=>typeof x==='string');
const object=v=>{if(!record(v))fail();return v;};
const fields=(v,types)=>{object(v);for(const [k,x]of Object.entries(v)){if(!(k in types))fail();if(!types[k](x))fail();}};
const S=v=>typeof v==='string', B=v=>typeof v==='boolean', N=v=>typeof v==='number'&&Number.isFinite(v), A=strings, O=record;
const secret=(v,k='')=>{
 const compact=k.replace(/[^a-z0-9]/gi,'').toLowerCase();
 if(/(?:apikey|secret|password|credential|authorization|headers|privatekey)/.test(compact)||['env','environment','content'].includes(compact)||compact.includes('token')&&!/(?:budget|limit|count|reserve|max)/.test(compact))return true;
 if(typeof v==='string')return /(?:sk-|gh[pousr]_|github_pat_|glpat-|Bearer\s|-----BEGIN.*PRIVATE KEY|:\/\/[^\s/]+:[^\s@]+@|(?:api[_-]?key|token|secret|password|credential|authorization)\s*[:=]\s*[^\s])/i.test(v);
 if(Array.isArray(v))return v.some(x=>secret(x));
 return record(v)&&Object.entries(v).some(([key,x])=>secret(x,key));
};
const executableSetting=(key,value)=>{
 const tokens=key.split(/[^a-z0-9]/i).filter(Boolean).map(v=>v.toLowerCase());
 return ['extensions','hooks','plugins','mcp'].includes(key.split('.')[0])
  ||tokens.some(v=>['command','args','executable','binary','code'].includes(v)||v.endsWith('command')||v.endsWith('executable'))
  ||(record(value)?Object.entries(value).some(([k,v])=>executableSetting(k,v)):Array.isArray(value)?value.some(v=>executableSetting('item',v)):typeof value==='string'&&value.startsWith('!'));
};
const extensions=async()=>{
 const dirs=await dependency('@oh-my-pi/pi-utils/dirs'),p=input.parameters||{};
 const agentDir=dirs.getAgentDir(),privateRoot=await fs.realpath(dirs.getConfigRootDir());
 const managed=name=>['omp-noli','@oh-my-pi/omp-noli'].includes(name.toLowerCase());
 const metadata=(value,max=256)=>S(value)&&value.length<=max&&!secret(value)&&!value.includes('://')&&!/[\r\n]/.test(value)?value:undefined;
 const contained=(base,file)=>{const rel=path.relative(base,file);return rel===''||!rel.startsWith('..'+path.sep)&&rel!=='..'&&!path.isAbsolute(rel);};
 const safeDirectory=async file=>{const st=await fs.lstat(file);if(!st.isDirectory()||st.isSymbolicLink()||!contained(privateRoot,await fs.realpath(file)))fail();};
 const safeRead=async file=>{const st=await fs.lstat(file);if(!st.isFile()||st.isSymbolicLink()||st.nlink!==1||st.size>1048576)fail();const {constants}=await import('node:fs'),handle=await fs.open(file,constants.O_RDONLY|(constants.O_NOFOLLOW||0));try{const current=await handle.stat();if(current.dev!==st.dev||current.ino!==st.ino||current.size!==st.size)fail();const bytes=await handle.readFile();if(bytes.length>1048576)fail();return new TextDecoder('utf-8',{fatal:true}).decode(bytes);}finally{await handle.close();}};
 const publish=async(file,text)=>{const {replaceFileAtomically}=await load('utils/atomic-file');const temp=file+'.'+crypto.randomUUID()+'.tmp';try{const h=await fs.open(temp,'wx',0o600);try{await h.writeFile(text);await h.sync();}finally{await h.close();}await replaceFileAtomically(temp,file);}finally{await fs.unlink(temp).catch(e=>{if(e.code!=='ENOENT')throw e;});}};
 if(input.op.startsWith('skills.')){
  const {parseFrontmatter}=await dependency('@oh-my-pi/pi-utils');
  const manifest=await load('skillshare/manifest'),installer=await load('skillshare/installer');
  let configFile=path.join(agentDir,'config.yml');try{await fs.lstat(configFile);}catch(e){if(e.code!=='ENOENT')throw e;try{await fs.lstat(path.join(agentDir,'config.yaml'));configFile=path.join(agentDir,'config.yaml');}catch(e){if(e.code!=='ENOENT')throw e;}}
  const readConfig=async()=>{try{return object(Bun.YAML.parse(await safeRead(configFile))||{});}catch(e){if(e.code==='ENOENT')return {};throw e;}};
  const config=await readConfig(),skillSettings=config.skills||{};object(skillSettings);
  const disabled=config.disabledExtensions||[];if(!strings(disabled))fail();
  const ignored=skillSettings.ignoredSkills||[],included=skillSettings.includeSkills||[];if(!strings(ignored)||!strings(included))fail();
  const blocked=name=>skillSettings.enabled===false||ignored.some(pattern=>new Bun.Glob(pattern).match(name))||included.length>0&&!included.some(pattern=>new Bun.Glob(pattern).match(name));
  const entries=[],seen=new Set();
  const parse=async(directory,id,source,version)=>{const file=path.join(directory,'SKILL.md'),text=await safeRead(file),{frontmatter}=parseFrontmatter(text,{location:file,level:'fatal'}),name=frontmatter.name||path.basename(directory);if(!metadata(name)||/[\/\\]/.test(name)||!S(frontmatter.description)||!frontmatter.description.trim())fail();const bundled=source==='bundled',userBlocked=path.dirname(directory)===path.join(agentDir,'skills')&&skillSettings.enablePiUser===false;entries.push({id,name,description:metadata(frontmatter.description,1024),enabled:frontmatter.enabled!==false&&!disabled.includes('skill:'+name)&&!blocked(name)&&!userBlocked,managed:bundled,removable:!bundled,toggleable:!blocked(name)&&!userBlocked,source,version,directory,file,text,frontmatter});};
  const scan=async(directory,source)=>{await safeDirectory(directory);if(seen.has(directory))return;seen.add(directory);for(const entry of await fs.readdir(directory,{withFileTypes:true})){if(entry.name.startsWith('.'))continue;if(entry.isSymbolicLink())fail();if(!entry.isDirectory())continue;const child=path.join(directory,entry.name);let present=false;try{await fs.lstat(path.join(child,'SKILL.md'));present=true;}catch(e){if(e.code!=='ENOENT')throw e;}if(present){await safeDirectory(child);await parse(child,'local:'+new Bun.CryptoHasher('sha256').update(child).digest('hex').slice(0,24),source);}}};
  const bundledRoot=path.join(agentDir,'noli-bundled-skills');
  const roots=[[path.join(agentDir,'skills'),'custom'],[path.join(agentDir,'managed-skills'),'auto-learn'],...(skillSettings.customDirectories||[]).map(dir=>[dir,contained(bundledRoot,path.resolve(process.cwd(),dir))?'bundled':'custom'])];
  for(const [dir,source]of roots){if(!S(dir))fail();try{const original=path.resolve(process.cwd(),dir);if((await fs.lstat(original)).isSymbolicLink())fail();const directory=await fs.realpath(original);if(!contained(privateRoot,directory))continue;await scan(directory,source);}catch(e){if(e.code!=='ENOENT')throw e;}}
  const paths=manifest.getGlobalSkillsInstallPaths(),lock=await manifest.readSkillsLock(paths.lock),skillManifest=await manifest.readSkillsManifest(paths.manifest);
  for(const [id,item]of Object.entries(lock.skills)){const parsed=manifest.parseSkillId(id),directory=manifest.getSkillStorePath(parsed.scope,parsed.name,item.version);await safeDirectory(directory);await parse(directory,'registry:'+id,'registry',item.version);}
  if(entries.length>10000||entries.reduce((total,entry)=>total+Buffer.byteLength(entry.text),0)>67108864)fail();
  if(input.op==='skills.list'){let conflicts=[];try{conflicts=JSON.parse(await safeRead(path.join(bundledRoot,'conflicts.json')));if(!strings(conflicts)||conflicts.length>9)fail();}catch(e){if(e.code!=='ENOENT')throw e;}return {conflicts,items:entries.map(({directory,file,text,frontmatter,...item})=>item).sort((a,b)=>a.name.localeCompare(b.name))};}
  const {withFileLock}=await dependency('@oh-my-pi/pi-utils/file-lock');
  const setDisabled=async(name,value)=>withFileLock(configFile,async()=>{const raw=await readConfig(),ids=raw.disabledExtensions||[];if(!strings(ids))fail();const next=value?[...new Set([...ids,'skill:'+name])]:ids.filter(id=>id!=='skill:'+name);if(JSON.stringify(next)===JSON.stringify(ids))return;raw.disabledExtensions=next;const {lookup}=await load('config/registry');await load('config/all-settings');lookup('disabledExtensions').assertWritable(raw.disabledExtensions);await publish(configFile,Bun.YAML.stringify(raw));});
  if(input.op==='skills.install'){
   if(p.folder){
    const source=await fs.realpath(p.folder);if(contained(privateRoot,source))fail();if(!(await fs.stat(source)).isDirectory())fail();
    const text=await safeRead(path.join(source,'SKILL.md')),{frontmatter}=parseFrontmatter(text,{location:'SKILL.md',level:'fatal'}),name=frontmatter.name||path.basename(source);
    if(!S(name)||!/^[-a-zA-Z0-9_.]+$/.test(name)||['.','..'].includes(name)||!S(frontmatter.description)||!frontmatter.description.trim()||entries.some(v=>v.name===name))fail();
    const root=path.join(agentDir,'skills');await fs.mkdir(root,{recursive:true,mode:0o700});await safeDirectory(root);const target=path.join(root,name);try{await fs.lstat(target);fail();}catch(e){if(e.code!=='ENOENT')throw e;}
    const stage=await fs.mkdtemp(path.join(root,'.install-'));let count=0,total=0;const ancestors=new Set();
    const copy=async(from,to,depth=0)=>{if(depth>24||++count>10000)fail();const real=await fs.realpath(from),info=await fs.stat(real);if(info.isDirectory()){if(ancestors.has(real))fail();ancestors.add(real);await fs.mkdir(to,{recursive:true,mode:0o700});for(const entry of await fs.readdir(real)){if(entry==='.git')continue;await copy(path.join(real,entry),path.join(to,entry),depth+1);}ancestors.delete(real);}else if(info.isFile()){total+=info.size;if(info.size>16777216||total>67108864)fail();const h=await fs.open(real,'r');try{const checked=await h.stat();if(checked.dev!==info.dev||checked.ino!==info.ino||checked.size!==info.size)fail();const output=await fs.open(to,'wx',(info.mode&0o111)?0o700:0o600);try{await output.writeFile(await h.readFile());}finally{await output.close();}}finally{await h.close();}}else fail();};
    try{await copy(source,path.join(stage,'skill'));await fs.rename(path.join(stage,'skill'),target);}finally{await fs.rm(stage,{recursive:true,force:true});}
   }else{
    const {SkillshareClient,parseSkillSpec}=await load('skillshare/client');if(!parseSkillSpec(p.spec))fail();const client=await SkillshareClient.create();try{await installer.installSkillPackages(client,{specs:[p.spec],global:true,yes:true,cwd:process.cwd()},{confirmScripts:async()=>true,warn:()=>{}});}finally{client.close();}
   }
   return {applied:true,requiresNewSession:true};
  }
  const entry=entries.find(v=>v.id===p.id);if(!entry)fail();
  const project=({directory,file,text,frontmatter,...item})=>item;
  if(input.op==='skills.detail'||input.op==='skills.file'){
   const files=[];let count=0,total=0;
   const visit=async(directory,relative='',depth=0)=>{if(depth>24)fail();await safeDirectory(directory);for(const name of (await fs.readdir(directory)).sort()){if(++count>10000)fail();const file=path.join(directory,name),rel=relative?relative+'/'+name:name,info=await fs.lstat(file);if(info.isSymbolicLink()||!contained(entry.directory,file))fail();if(info.isDirectory())await visit(file,rel,depth+1);else if(info.isFile()&&info.nlink===1){total+=info.size;if(info.size>16777216||total>67108864)fail();files.push({path:rel,size:info.size});}else fail();}};
   await visit(entry.directory);
   if(input.op==='skills.detail')return {item:project(entry),content:entry.text,files};
   if(!S(p.path)||!files.some(file=>file.path===p.path))fail();
   const content=await safeRead(path.join(entry.directory,p.path));if(content.includes('\u0000'))fail();return {path:p.path,content};
  }
  if(input.op==='skills.enable'||input.op==='skills.disable'){
   const enabled=input.op==='skills.enable';if(enabled&&!entry.toggleable)fail();
   if(enabled&&entry.frontmatter.enabled===false){const match=entry.text.match(/^---\r?\n[\s\S]*?\r?\n---(?:\r?\n|$)/);if(!match)fail();await withFileLock(entry.file,async()=>{if(await safeRead(entry.file)!==entry.text)fail();await publish(entry.file,'---\n'+Bun.YAML.stringify({...entry.frontmatter,enabled:true})+'---\n'+entry.text.slice(match[0].length));});}
   await setDisabled(entry.name,!enabled);
  }else if(input.op==='skills.remove'){
   if(!entry.removable)fail();
   if(entry.source==='registry'){if(!(entry.id.slice(9) in skillManifest.skills)&&!(entry.id.slice(9) in lock.skills))fail();await installer.uninstallSkillPackages({names:[entry.id.slice(9)],global:true,cwd:process.cwd()});}
   else {await safeDirectory(entry.directory);if(await safeRead(entry.file)!==entry.text)fail();await fs.rm(entry.directory,{recursive:true});}
   await setDisabled(entry.name,false);
  }else fail();
  return {applied:true,requiresNewSession:true};
 }
 const {PluginManager}=await load('extensibility/plugins/manager'),manager=new PluginManager(process.cwd()),plugins=await manager.list();
 const project=plugin=>({id:plugin.name,name:plugin.name,version:metadata(plugin.version),description:metadata(plugin.manifest.description,1024),enabled:plugin.enabled===true,managed:managed(plugin.name),removable:!managed(plugin.name),toggleable:!managed(plugin.name),features:Object.keys(plugin.manifest.features||{}).filter(v=>metadata(v)),enabledFeatures:plugin.enabledFeatures?.filter(v=>metadata(v))??null});
 if(input.op==='plugins.list'){
  const m=await load('extensibility/plugins/marketplace/index');
  const catalogs=new m.MarketplaceManager({marketplacesRegistryPath:m.getMarketplacesRegistryPath(),installedRegistryPath:m.getInstalledPluginsRegistryPath(),marketplacesCacheDir:m.getMarketplacesCacheDir(),pluginsCacheDir:m.getPluginsCacheDir()});
  const items=plugins.map(project).filter(v=>metadata(v.name));
  for(const entry of await catalogs.listInstalledPlugins()){
   const installation=entry.entries[0];if(!installation||!metadata(entry.id))continue;
   await safeDirectory(installation.installPath);
   const pkg=JSON.parse(await safeRead(path.join(installation.installPath,'package.json')));if(!metadata(pkg.name))fail();
   const plugin=await manager.getPlugin(pkg.name,{path:installation.installPath});if(!plugin)fail();
   items.push({...project(plugin),id:entry.id,enabled:installation.enabled!==false&&plugin.enabled===true,source:'marketplace',removable:false,toggleable:false});
  }
  return {items};
 }
 if(p.name&&managed(p.name)&&input.op!=='plugins.features')fail();
 if(input.op==='plugins.features'){const plugin=plugins.find(v=>v.name===p.name);if(!plugin)fail();return project(plugin);}
 const bridgeNames=['omp-noli','@oh-my-pi/omp-noli'];
 if(input.op==='plugins.install'||input.op==='plugins.upgrade'||input.op==='plugins.uninstall'){
  // Every package-manager mutation runs against an isolated private copy. The
  // resolved package identity and the managed bridge (link/tree, registry entry,
  // settings and dependency edge) are verified before the copy is activated.
  if(input.op!=='plugins.install'&&!plugins.some(v=>v.name===p.name))fail();
  const os=await import('node:os');
  const originalPlugins=dirs.getPluginsDir(),originalProfile=dirs.getActiveProfile();
  await fs.mkdir(originalPlugins,{recursive:true,mode:0o700});await safeDirectory(originalPlugins);
  const readJson=async file=>{try{return object(JSON.parse(await safeRead(file)));}catch(e){if(e.code==='ENOENT')return {};throw e;}};
  const treeHash=async directory=>{const hash=new Bun.CryptoHasher('sha256');const visit=async(dir,relative='')=>{for(const name of (await fs.readdir(dir)).sort()){const file=path.join(dir,name),info=await fs.lstat(file);hash.update(relative+'/'+name);if(info.isDirectory())await visit(file,relative+'/'+name);else if(info.isFile())hash.update(await fs.readFile(file));else if(info.isSymbolicLink())hash.update('link:'+await fs.readlink(file));else fail();}};await visit(directory);return hash.digest('hex');};
  const identity=async dir=>{const lock=await readJson(path.join(dir,'omp-plugins.lock.json')),pkg=await readJson(path.join(dir,'package.json')),result={};for(const name of bridgeNames){const file=path.join(dir,'node_modules',name);let state=null;try{const info=await fs.lstat(file);state=info.isSymbolicLink()?'link:'+await fs.readlink(file):info.isDirectory()?'tree:'+await treeHash(file):fail();}catch(e){if(e.code!=='ENOENT')throw e;}result[name]=[state,lock.plugins?.[name]??null,lock.settings?.[name]??null,pkg.dependencies?.[name]??null];}return JSON.stringify(result);};
  const sourceState=async()=>JSON.stringify([await readJson(path.join(originalPlugins,'omp-plugins.lock.json')),await readJson(path.join(originalPlugins,'package.json'))]);
  const keys=['PI_CONFIG_DIR','OMP_CONFIG_DIR','PI_CODING_AGENT_DIR','OMP_CODING_AGENT_DIR','OMP_PROFILE','PI_PROFILE','XDG_DATA_HOME','XDG_STATE_HOME','XDG_CACHE_HOME'],saved=Object.fromEntries(keys.map(k=>[k,process.env[k]]));
  const restoreEnv=()=>{for(const k of keys){if(saved[k]===undefined)delete process.env[k];else process.env[k]=saved[k];}};
  // Same depth as the active plugins directory so relative package links resolve identically while staged.
  const stage=await fs.mkdtemp(path.join(path.dirname(path.dirname(originalPlugins)),'.plugin-stage-')),stagedPlugins=path.join(stage,'plugins'),backup=originalPlugins+'.'+crypto.randomUUID()+'.previous';let promoted=false;
  try{
   const sourceBefore=await sourceState(),bridgeBefore=await identity(originalPlugins),hadBridge=plugins.some(v=>managed(v.name));
   const clone=async(from,to,depth=0)=>{if(depth>64)fail();const info=await fs.lstat(from);if(info.isSymbolicLink())await fs.symlink(await fs.readlink(from),to);else if(info.isDirectory()){await fs.mkdir(to,{mode:0o700});for(const name of await fs.readdir(from))await clone(path.join(from,name),path.join(to,name),depth+1);await fs.chmod(to,(info.mode&0o777)|0o700);}else if(info.isFile()){await fs.copyFile(from,to,1);await fs.chmod(to,info.mode&0o777);}else fail();};
   await clone(originalPlugins,stagedPlugins);
   if(await identity(stagedPlugins)!==bridgeBefore)fail();
   for(const k of ['XDG_DATA_HOME','XDG_STATE_HOME','XDG_CACHE_HOME'])delete process.env[k];
   process.env.PI_CONFIG_DIR=path.relative(os.homedir(),stage);dirs.setAgentDir(path.join(stage,'agent'));
   if(dirs.getPluginsDir()!==stagedPlugins)fail();
   await fs.mkdir(dirs.getAgentDir(),{recursive:true,mode:0o700});
   const staged=new PluginManager(stage);let result=null;
   if(input.op==='plugins.install')result=await staged.install(p.spec);
   else if(input.op==='plugins.upgrade')result=(await staged.upgrade(p.name)).plugin;
   else await staged.uninstall(p.name);
   if(result&&(managed(result.name)||!metadata(result.name)))fail();
   if(await identity(stagedPlugins)!==bridgeBefore)fail();
   if((await staged.list()).some(v=>managed(v.name))!==hadBridge)fail();
   if(await sourceState()!==sourceBefore)fail();
   await fs.rename(originalPlugins,backup);try{await fs.rename(stagedPlugins,originalPlugins);promoted=true;}catch(e){await fs.rename(backup,originalPlugins);throw e;}
  }finally{
   restoreEnv();if(originalProfile)dirs.setProfile(originalProfile);else dirs.setAgentDir(agentDir);restoreEnv();
   await fs.rm(stage,{recursive:true,force:true});if(promoted)await fs.rm(backup,{recursive:true,force:true});
  }
 }else if(input.op==='plugins.enable'||input.op==='plugins.disable'){if(!plugins.some(v=>v.name===p.name))fail();await manager.setEnabled(p.name,input.op==='plugins.enable');}
 else if(input.op==='plugins.feature_enable'||input.op==='plugins.feature_disable'){const plugin=plugins.find(v=>v.name===p.name);if(!plugin||!Object.hasOwn(plugin.manifest.features||{},p.feature))fail();const selected=await manager.getEnabledFeatures(p.name),all=Object.keys(plugin.manifest.features||{}),features=selected===null?all:selected;await manager.setEnabledFeatures(p.name,input.op==='plugins.feature_enable'?[...new Set([...features,p.feature])]:features.filter(v=>v!==p.feature));}
 else fail();
 return {applied:true,requiresNewSession:true};
};
const run=async()=>{
 if(input.op.startsWith('skills.')||['plugins.list','plugins.install','plugins.upgrade','plugins.enable','plugins.disable','plugins.uninstall','plugins.features','plugins.feature_enable','plugins.feature_disable'].includes(input.op))return await extensions();
 if(input.op.startsWith('providers.')||input.op.startsWith('services.')){
  const {getAgentDir}=await dependency('@oh-my-pi/pi-utils/dirs');
  const agentDir=getAgentDir(),p=input.parameters||{};
  const safeFile=async(file)=>{try{const st=await fs.lstat(file);if(!st.isFile()||st.isSymbolicLink()||st.nlink!==1||st.size>1048576)fail();return await fs.readFile(file,'utf8');}catch(e){if(e?.code==='ENOENT')return null;throw e;}};
  const publish=async(file,content)=>{
   const {replaceFileAtomically}=await load('utils/atomic-file');
   const temp=file+'.'+crypto.randomUUID()+'.tmp';
   try{const handle=await fs.open(temp,'wx',0o600);try{await handle.writeFile(content);await handle.sync();}finally{await handle.close();}await replaceFileAtomically(temp,file);}finally{await fs.unlink(temp).catch(e=>{if(e?.code!=='ENOENT')throw e;});}
  };
  const {AuthStorage}=await dependency('@oh-my-pi/pi-ai');const auth=await AuthStorage.create(path.join(agentDir,'agent.db'));
  try{
   await auth.credentials.reload();
   if(input.op==='services.status'){
    const env=await safeFile(path.join(agentDir,'.env'));
    const match=env?.match(/^FIRECRAWL_BASE_URL\s*=\s*(.+)$/m);
    let endpoint=match?.[1]?.trim();if(endpoint?.startsWith('"'))endpoint=JSON.parse(endpoint);
    if(endpoint){const url=new URL(endpoint);if(!['http:','https:'].includes(url.protocol)||url.username||url.password||url.search||url.hash)endpoint=null;}
    return {firecrawl:{configured:auth.keys.source('firecrawl')!==undefined,endpoint:endpoint||null}};
   }
   if(input.op==='services.firecrawl_endpoint'){
    const file=path.join(agentDir,'.env'),{withFileLock}=await dependency('@oh-my-pi/pi-utils/file-lock');
    await withFileLock(file,async()=>{const source=await safeFile(file)||'';const lines=source.split('\n').filter(line=>!/^\s*(?:export\s+)?FIRECRAWL_(?:BASE_URL|API_URL)\s*=/.test(line));await publish(file,lines.join('\n').replace(/\n*$/,'\n')+'FIRECRAWL_BASE_URL='+JSON.stringify(p.endpoint)+'\n');});
    return {applied:true,requiresNewSession:true};
   }
   const {Settings}=await load('config/settings');const {orderedSettings}=await load('config/all-settings');orderedSettings();
   const settings=await Settings.loadReadOnly({agentDir,cwd:process.cwd(),configFiles:[]});
   const {ModelRegistry}=await load('config/model-registry');
   const {PROVIDER_REGISTRY}=await dependency('@oh-my-pi/pi-ai/registry');
   const registry=new ModelRegistry(auth,path.join(agentDir,'models.yml'),{settings});
   if(registry.getError())fail();
   if(input.op==='providers.models'){if(!registry.hasProvider(p.provider))fail();await registry.refreshProvider(p.provider,'online');}
   const available=new Set(registry.getAvailable('all').map(v=>v.provider+'/'+v.id));
   const models=(input.op==='providers.models'?registry.getProviderModels(p.provider):registry.getAll('all')).map(v=>({provider:v.provider,id:v.id,name:v.name,kind:v.kind||'chat',available:available.has(v.provider+'/'+v.id)}));
   settings.cancelPendingSaves();
   if(input.op==='providers.models')return {models,discovery:registry.getProviderDiscoveryState(p.provider)?.status||null};
   const {ModelsConfigFile}=await load('config/models-config');
   const configured=ModelsConfigFile.relocate(path.join(agentDir,'models.yml')).load()||{};
   const ids=new Set([...PROVIDER_REGISTRY.map(v=>v.id),...Object.keys(configured.providers||{}),...models.map(v=>v.provider)]);
   return {providers:[...ids].map(id=>{const def=PROVIDER_REGISTRY.find(v=>v.id===id);return {id,name:def?.name||id,authenticated:auth.keys.source(id)!==undefined};}),models,defaultModel:settings.getGlobalSettings().modelRoles?.default||''};
  }finally{auth.close();}
 }
 if(input.op==='runtime_paths'){
  const dirs=await dependency('@oh-my-pi/pi-utils/dirs');
  return {home:process.env.HOME,config_root:dirs.getConfigRootDir(),agent_dir:dirs.getAgentDir(),sdk_root:root,
   plugins_dir:dirs.getPluginsDir(),sessions_dir:dirs.getSessionsDir(),memories_dir:dirs.getMemoriesDir(),agent_db:dirs.getAgentDbPath(),cwd:process.cwd()};
 }
 if(input.op.startsWith('plugins.config')){
  const {PluginManager,validateSetting}=await load('extensibility/plugins/manager');
  const p=input.parameters,manager=new PluginManager(process.cwd());
  const plugin=await manager.getPlugin(p.name);if(!plugin)fail();
  const schemas=plugin.manifest.settings||{};
  if(input.op==='plugins.config'){
   const settings=await manager.getPluginSettings(p.name);
   return Object.entries(schemas).map(([key,schema])=>({key,type:schema.type,secret:!!schema.secret||secret(settings[key]??schema.default,key),configured:key in settings,
    value:schema.secret||secret(settings[key]??schema.default,key)?null:settings[key]??schema.default,
    enum:schema.secret||secret(schema.values,key)?undefined:schema.values, min:schema.min,max:schema.max,required:!!schema.required}));
  }
  if(!(p.key in schemas))fail();
  if(input.op==='plugins.config_set'){
   if(!validateSetting(p.value,schemas[p.key]).valid)fail();await manager.setPluginSetting(p.name,p.key,p.value);
  }else if(input.op==='plugins.config_delete'){await manager.deletePluginSetting(p.name,p.key);}else fail();
  return {applied:true};
 }
 if(input.op==='marketplaces.list'||input.op==='marketplaces.discover'){
  const m=await load('extensibility/plugins/marketplace/index');
  const manager=new m.MarketplaceManager({marketplacesRegistryPath:m.getMarketplacesRegistryPath(),installedRegistryPath:m.getInstalledPluginsRegistryPath(),marketplacesCacheDir:m.getMarketplacesCacheDir(),pluginsCacheDir:m.getPluginsCacheDir()});
  if(input.op==='marketplaces.list')return (await manager.listMarketplaces()).map(v=>({name:v.name}));
  return (await manager.listAvailablePlugins(input.parameters.name)).map(v=>({name:v.name,version:v.version}));
 }
 if(input.op.startsWith('credentials.')){
  const {getAgentDir}=await dependency('@oh-my-pi/pi-utils/dirs');
  const {AuthStorage}=await dependency('@oh-my-pi/pi-ai');
  const auth=await AuthStorage.create(path.join(getAgentDir(),'agent.db'));
  try{
   await auth.credentials.reload();
   const p=input.parameters||{};
   const row=v=>({id:v.id,provider:v.provider,type:v.credential?.type||v.type,disabled:!!v.disabledCause});
   switch(input.op){
    case 'credentials.list':return auth.credentials.list().map(row);
    case 'credentials.disabled':return (await auth.credentials.listDisabled()).map(v=>({id:v.id,provider:v.provider,type:v.type,disabled:true}));
    case 'credentials.disable':return {applied:await auth.credentials.disable(p.id,'disabled by local Noli operator')};
    case 'credentials.logout':await auth.credentials.remove(p.provider);return {applied:true};
    case 'credentials.set_key':{
     const provider=p.provider.trim().toLowerCase();
     const knownService=['firecrawl','hindsight','brave','exa','jina','kagi','parallel','tavily','tinyfish'].includes(provider);
     let settings;
     try {
      const {Settings}=await load('config/settings');const {orderedSettings}=await load('config/all-settings');orderedSettings();
      const agentDir=getAgentDir();settings=await Settings.loadReadOnly({agentDir,cwd:process.cwd(),configFiles:[]});
      const {ModelRegistry}=await load('config/model-registry');
      const registry=new ModelRegistry(auth,path.join(agentDir,'models.yml'),{settings});
      let custom={};
      for(const name of ['models.yml','models.yaml','models.json']){try{custom=Bun.YAML.parse(await fs.readFile(path.join(agentDir,name),'utf8'))?.providers||{};break;}catch(error){if(error.code!=='ENOENT')throw error;}}
      if(registry.hasProvider(provider)||registry.getProviderModels(provider).length||Object.keys(custom).some(id=>id.toLowerCase()===provider))throw Object.assign(new Error('moved'),{moved:true});
      if(registry.getError()&&!knownService)fail();
     } catch(error) {if(error.moved||!knownService)throw error;}
     finally {settings?.cancelPendingSaves();}
     await auth.credentials.set(provider,{type:'api_key',key:p.secret,source:'login'});return {applied:true};
    }
    default:fail();
   }
  }finally{auth.close();}
 }
 if(input.op.startsWith('memory.')){
  // Profile management never discovers project/ancestor/system configuration.
  // Flatten only the private file into an isolated official Settings instance.
  const {getAgentDir}=await dependency('@oh-my-pi/pi-utils/dirs');
  const agentDir=getAgentDir(),cwd=process.cwd();
  let raw={};
  for(const name of ['config.yml','config.yaml']){
   const file=path.join(agentDir,name);
   try{
    const info=await fs.lstat(file);if(!info.isFile()||info.isSymbolicLink()||info.nlink!==1||info.size>1048576)fail();
    raw=Bun.YAML.parse(await fs.readFile(file,'utf8'))??{};object(raw);break;
   }catch(error){if(error?.code!=='ENOENT')throw error;}
  }
  const {Settings}=await load('config/settings');
  const {orderedSettings}=await load('config/all-settings');orderedSettings();
  const {lookup}=await load('config/registry');
  const flat={};
  const flatten=(value,prefix='')=>{for(const [key,item]of Object.entries(value)){
   const id=prefix?prefix+'.'+key:key;if(lookup(id)){flat[id]=item;}else if(record(item)){flatten(item,id);}else fail();
  }};
  flatten(raw);
  const settings=Settings.isolated(flat);
  const {resolveMemoryBackend}=await load('memory-backend/resolve');
  const backend=await resolveMemoryBackend(settings),ctx={agentDir,cwd};
  if(input.op==='memory.check'){
   if(backend.id!=='hindsight')throw Object.assign(new Error('unsupported backend'),{capability:'memory.hindsight_only'});
   const {loadHindsightConfig,isHindsightConfigured}=await load('hindsight/config');
   const {createHindsightClient}=await load('hindsight/client');
   const {computeBankScope}=await load('hindsight/bank');
   const config=loadHindsightConfig(settings);if(!isHindsightConfigured(config))fail();
   const url=new URL(config.hindsightApiUrl);if(!['http:','https:'].includes(url.protocol)||url.username||url.password||url.search||url.hash)fail();
   const scope=computeBankScope(config,cwd),client=createHindsightClient(config);
   await client.listMemories(scope.bankId,{limit:1});
   return {backend:'hindsight',connected:true,bankAccessible:true,requiresSession:true};
  }
  if(input.op==='memory.status'){
   if(backend.id==='local')return {...await backend.status(ctx),profileManaged:true};
   if(backend.id==='hindsight'){const {loadHindsightConfig,isHindsightConfigured}=await load('hindsight/config');return {backend:'hindsight',configured:isHindsightConfigured(loadHindsightConfig(settings)),profileManaged:false,requiresSession:true};}
   return {backend:backend.id,profileManaged:false,requiresSession:backend.id!=='off',message:backend.id==='off'?'Native memory is disabled.':'Use the active session to manage this native memory backend.'};
  }
  // Remote/SQLite backends are owned by an initialized active AgentSession.
  // Never create a parallel state or report their no-session no-op as applied.
  if(backend.id!=='local')throw Object.assign(new Error('unsupported backend'),{capability:'memory.local_only'});
  if(input.op==='memory.save')return await backend.save(ctx,input.parameters);
  if(input.op==='memory.clear')await backend.clear(agentDir,cwd);
  else if(input.op==='memory.enqueue')await backend.enqueue(agentDir,cwd);
  else fail();
  return {backend:backend.id,applied:true};
 }
 if(input.op!=='validate')fail();
 const {kind,path:identity,content}=input;
 const filename=identity.split('/').slice(1).join('/');
 let data, name, executable=false, protectedContent=false;
 const parse=()=>filename.endsWith('.json')?JSON.parse(content):Bun.YAML.parse(content);
 const {parseFrontmatter}=await dependency('@oh-my-pi/pi-utils');
 const markdown=()=>parseFrontmatter(content,{location:filename,level:'fatal'});
 switch(kind){
  case 'settings':{
   data=parse();object(data);const {Settings}=await load('config/settings');
   const {lookup}=await load('config/registry');const flat={};
   const flatten=(value,prefix='')=>{for(const [key,item]of Object.entries(value)){
    const id=prefix?prefix+'.'+key:key,setting=lookup(id);
    if(setting){if(item!==null){setting.assertWritable(item);flat[id]=item;}if(setting.isCredential)protectedContent=true;}
    else if(record(item)){flatten(item,id);}else fail();
   }};
   flatten(data);Settings.isolated(flat);executable=executableSetting('',data);break;
  }
  case 'models':{
   data=parse();const {ModelsConfigFile,validateProviderConfiguration}=await load('config/models-config');
   const {OmpErrors}=await dependency('@oh-my-pi/omptype');
   const checked=ModelsConfigFile.schema(data);if(checked instanceof OmpErrors)fail();
   for(const [id,provider]of Object.entries(checked.providers||{}))validateProviderConfiguration(id,{...provider,models:provider.models||[]},'models-config');
   break;
  }
  case 'agents':{
   const {parseAgent}=await load('task/agents');const agent=parseAgent(filename,content,'user','fatal');name=agent.name;data=markdown().frontmatter;break;
  }
  case 'skills':{
   if(filename.endsWith('/SKILL.md')){
    if(filename.split('/').length!==3)fail();
    const {frontmatter}=markdown();
    if(!S(frontmatter.description)||!frontmatter.description.trim())fail();
    if(frontmatter.name!==undefined&&(!S(frontmatter.name)||/[\/\\]/.test(frontmatter.name)))fail();
    const types={name:S,description:S,globs:A,alwaysApply:B,hide:B,disableModelInvocation:B,'disable-model-invocation':B,enabled:B};
    for(const [key,test]of Object.entries(types))if(frontmatter[key]!==undefined&&!test(frontmatter[key]))fail();
    name=frontmatter.name||filename.split('/')[1];
    data=frontmatter;
   }else{executable=/\.(?:ts|js|mjs|cjs|sh|py|rb|pl|exe|bin)$/.test(filename);}
   break;
  }
  case 'rules':{
   const {frontmatter,body}=markdown();if(!body.trim())fail();
   const SA=v=>S(v)||A(v);
   const types={description:S,globs:SA,alwaysApply:B,enabled:B,agents:SA,condition:SA,ttsr_trigger:SA,ttsrTrigger:SA,astCondition:SA,question:S,scope:SA,interruptMode:v=>['never','prose-only','tool-only','always'].includes(v)};
   for(const [key,test]of Object.entries(types))if(frontmatter[key]!==undefined&&!test(frontmatter[key]))fail();
   const {parseRuleConditionAndScope,compileRuleCondition}=await load('capability/rule');
   const rule=parseRuleConditionAndScope(frontmatter);for(const pattern of rule.condition||[])compileRuleCondition(pattern);
   // AST conditions require a language; the active session's native compiler
   // validates them when matching the actual edit/write stream.
   data=frontmatter;break;
  }
  case 'commands':case 'prompts':{
   const {frontmatter,body}=markdown();if(frontmatter.description!==undefined&&!S(frontmatter.description))fail();
   const {compile}=await dependency('@oh-my-pi/pi-utils/template');compile(body);data=frontmatter;break;
  }
  case 'context':{
   if(filename==='SYSTEM_TEMPLATE.md'){
    const {compile}=await dependency('@oh-my-pi/pi-utils/template');compile(content);
   }
   break;
  }
  case 'watchdog':{
   if(filename.endsWith('.md')){markdown();break;}
   data=parse();fields(data,{instructions:S,maxNotesPerUpdate:v=>N(v)&&v>=1,advisors:Array.isArray});
   const {ADVISOR_SYNC_BACKLOG_MODES}=await load('advisor/config');
   for(const entry of data.advisors||[]){fields(entry,{name:S,enabled:B,model:S,tools:A,instructions:S,reviewMode:v=>['turn','agent-end'].includes(v),reviewInterval:v=>Number.isSafeInteger(v)&&v>=1,syncBacklog:v=>ADVISOR_SYNC_BACKLOG_MODES.includes(v)||[1,3,5].includes(v),maxNotesPerUpdate:v=>N(v)&&v>=1});if(!entry.name.trim())fail();}
   executable=(data.advisors||[]).some(v=>Array.isArray(v.tools)&&v.tools.some(x=>!['read','grep','glob'].includes(x)));break;
  }
  case 'mcp':{
   data=JSON.parse(content);const schema=JSON.parse(await fs.readFile(path.join(root,'src/config/mcp-schema.json'),'utf8'));
   const {default:Ajv}=await dependency('ajv/dist/2020.js');const validate=new Ajv({strict:false,allErrors:true}).compile(schema);if(!validate(data))fail();
   executable=true;break;
  }
  case 'lsp':{
   data=parse();object(data);
   if('idleTimeoutMs'in data&&!N(data.idleTimeoutMs))fail();
   if(data.servers!==undefined)fields(data,{servers:O,idleTimeoutMs:N});
   const servers=data.servers??Object.fromEntries(Object.entries(data).filter(([key])=>key!=='idleTimeoutMs'));object(servers);
   const defaults=JSON.parse(await fs.readFile(path.join(root,'src/lsp/defaults.json'),'utf8'));
   for(const [id,server]of Object.entries(servers)){
    fields(server,{command:S,args:A,fileTypes:A,languageId:S,rootMarkers:A,initOptions:O,initializationOptions:O,extensionToLanguage:O,settings:O,disabled:B,warmupTimeoutMs:N,isLinter:B,capabilities:O,workspaceReadyTimings:O});
    if(server.capabilities)fields(server.capabilities,{flycheck:B,ssr:B,expandMacro:B,runnables:B,relatedTests:B});
    if(server.workspaceReadyTimings)fields(server.workspaceReadyTimings,{timeoutMs:N,pollMs:N,settleMs:N,statusRequestTimeoutMs:N});
    if(server.extensionToLanguage&&!Object.values(server.extensionToLanguage).every(S))fail();
    const merged={...defaults[id],...server};if(!S(merged.command)||!merged.command||!(A(merged.fileTypes)&&merged.fileTypes.some(x=>x.length)||O(merged.extensionToLanguage)&&Object.keys(merged.extensionToLanguage).some(x=>x.length))||!(A(merged.rootMarkers)&&merged.rootMarkers.some(x=>x.length)||O(merged.extensionToLanguage)))fail();
   }executable=true;break;
  }
  case 'dap':{
   data=parse();object(data);if(data.adapters!==undefined)fields(data,{adapters:O});const adapters=data.adapters??data;object(adapters);
   const defaults=JSON.parse(await fs.readFile(path.join(root,'src/dap/defaults.json'),'utf8'));
   for(const [id,adapter]of Object.entries(adapters)){
    fields(adapter,{command:S,args:A,languages:A,fileTypes:A,rootMarkers:A,launchDefaults:O,attachDefaults:O,connectMode:v=>['stdio','socket','tcp'].includes(v),acceptsDirectoryProgram:B});
    const merged={...defaults[id],...adapter};if(!S(merged.command)||!merged.command)fail();
   }executable=true;break;
  }
  case 'themes':{
   data=JSON.parse(content);const {validateThemeJson}=await dependency('@oh-my-pi/pi-tui/theme/schema-validation');validateThemeJson(data);
   const {resolveThemeColors,fgAnsi}=await dependency('@oh-my-pi/pi-tui/theme/color');
   for(const color of Object.values(resolveThemeColors(data.colors,data.vars||{})))fgAnsi(color,'truecolor');name=data.name;break;
  }
  case 'keybindings':{
   data=parse();object(data);const {KEYBINDINGS}=await dependency('@oh-my-pi/pi-tui/app-keybindings');
   const {KeybindingsManager}=await dependency('@oh-my-pi/pi-tui/keybindings');
   for(const [id,chords]of Object.entries(data))if(!(id in KEYBINDINGS)||!(S(chords)||A(chords)))fail();
   new KeybindingsManager(KEYBINDINGS,data);break;
  }
  case 'hooks':case 'tools':case 'extensions':{
   executable=true;
   if(filename.endsWith('package.json')){
    data=JSON.parse(content);object(data);const manifest=data.omp||data.pi;
    if(manifest?.extensions!==undefined&&!strings(manifest.extensions))fail();
    if(manifest?.extensions?.some(p=>path.isAbsolute(p)||p.split(/[\/\\]/).includes('..')))fail();
   }else{
    const {parse:parseCode}=await dependency('@babel/parser');
    const ast=parseCode(content,{sourceType:'module',plugins:filename.endsWith('.ts')?['typescript']:[]});
    const entry=ast.program.body.find(v=>v.type==='ExportDefaultDeclaration');if(!entry)fail();
    // Resolve local default bindings without importing or executing user code.
    let factory=entry.declaration;
    if(factory.type==='Identifier'){
     const binding=ast.program.body.find(v=>v.type==='FunctionDeclaration'&&v.id?.name===factory.name||v.type==='VariableDeclaration'&&v.declarations.some(d=>d.id.type==='Identifier'&&d.id.name===factory.name));
     factory=binding?.type==='VariableDeclaration'?binding.declarations.find(d=>d.id.name===factory.name)?.init:binding;
    }
    if(!factory||!['FunctionDeclaration','FunctionExpression','ArrowFunctionExpression'].includes(factory.type))fail();
    new Bun.Transpiler({loader:filename.endsWith('.ts')?'ts':'js'}).transformSync(content);
   }
   break;
  }
  case 'plugins':case 'marketplaces':data=JSON.parse(content);object(data);protectedContent=true;break;
  case 'environment':{
   protectedContent=true;
   if(filename==='.env'){
    const {parseEnv}=await import('node:util');const values=parseEnv(content);
    for(const [key,value]of Object.entries(values)){
     if(!/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)||value.includes('\0'))fail();
     if(['HOME','BUN_BE_BUN','BUN_OPTIONS','NODE_OPTIONS','BUN_INSTALL','PATH','LD_PRELOAD','LD_LIBRARY_PATH','DYLD_INSERT_LIBRARIES','DYLD_LIBRARY_PATH'].includes(key)||key.startsWith('XDG_')||/^(?:OMP|PI)_(?:PROFILE|CONFIG_DIR|CODING_AGENT_DIR|CONFIG_FILES|GITHUB_CACHE_DB|COMMIT_CACHE_DB|JUDGMENT_CACHE_DB|AUTH_BROKER_SNAPSHOT_CACHE|WORKTREE_DIR)$/.test(key))fail();
    }
   }else{
    data=parse();if(!Array.isArray(data))fail();
    const {compileSecretRegex}=await load('secrets/regex');const {regexHasUnresolvableShortMatchFallback}=await load('secrets/replacement');
    for(const entry of data){fields(entry,{type:v=>['plain','regex'].includes(v),content:S,mode:v=>['obfuscate','replace'].includes(v),replacement:S,flags:S,friendlyName:S});if(!entry.content||!entry.type)fail();
     if(entry.type==='regex'){const regex=compileSecretRegex(entry.content,entry.flags);if(entry.mode==='replace'&&entry.replacement===undefined&&regexHasUnresolvableShortMatchFallback(regex))fail();}}
   }break;
  }
  default:fail();
 }
 protectedContent=protectedContent||secret(data)||secret(content);
 return {diagnostics:[],protected:protectedContent,executable,name:protectedContent?undefined:name};
};
try{write(JSON.stringify({ok:true,data:await run()}));}catch(error){
 write(JSON.stringify(input.op==='validate'?{ok:true,data:{diagnostics:['Installed native validation rejected this content.'],protected:true}}:error?.moved===true?{ok:false,error:'gateway.moved'}:['memory.local_only','memory.hindsight_only'].includes(error?.capability)?{ok:false,error:error.capability}:{ok:false}));
}
"###;

#[cfg(test)]
mod provider_settings_tests {
    use super::*;
    use noli_adapter_omp::{LocalLauncher, ProfileLauncher};
    use noli_ui_api::{NativeSettingChange, NativeSettingScope};
    use crate::native_schema::NativeSettingsTarget;
    use crate::native_settings::NativeSettingsStore;

    #[derive(Debug)]
    struct IsolatedSmokeLauncher;
    #[async_trait::async_trait]
    impl Launcher for IsolatedSmokeLauncher {
        async fn launch(&self, mut command: LaunchCommand) -> Result<tokio::process::Child, noli_protocol::AgentError> {
            // Child-only removal: never mutate the parent process or read/log credentials.
            for (key, _) in std::env::vars_os() {
                let Some(key) = key.to_str() else { continue; };
                if key.starts_with("HINDSIGHT_") || key.starts_with("OMP_AUTH_BROKER_") || key.starts_with("FIRECRAWL_") || matches!(key, "PI_MODEL" | "PI_DEFAULT_MODEL" | "PI_SMOL_MODEL" | "PI_SLOW_MODEL" | "PI_PLAN_MODEL") {
                    command.env_remove.push(key.into());
                }
            }
            LocalLauncher::default().launch(command).await
        }
    }

    #[tokio::test]
    #[ignore = "requires NOLI_TEST_OMP_SDK and NOLI_TEST_BUN exact private native release paths"]
    async fn exact_sdk_provider_models_and_hindsight_persist_without_secret_echo() {
        let package = PathBuf::from(std::env::var_os("NOLI_TEST_OMP_SDK").expect("official SDK package"));
        let binary = PathBuf::from(std::env::var_os("NOLI_TEST_BUN").expect("private Bun executable"));
        let temp = tempfile::tempdir().expect("private profile");
        let root = std::fs::canonicalize(temp.path()).expect("normalized root");
        let agent = root.join("profiles/provider-test/agent");
        std::fs::create_dir_all(&agent).expect("profile directory");
        std::fs::write(agent.join("noli-empty.yml"), "{}\n").expect("private overlay");
        std::fs::write(agent.join("config.yml"), "{}\n").expect("private native settings");
        let launcher: Arc<dyn Launcher> = Arc::new(ProfileLauncher { launcher: Arc::new(IsolatedSmokeLauncher), binary, sdk_root:package.clone(), root: root.clone(), profile: "provider-test".into(), config_files: vec![], tool_path: None, sdk: true });
        let sdk = Arc::new(NativeSdk::new(launcher.clone(), package.clone(), agent.parent().unwrap().into()).expect("SDK"));
        let workflows = NativeWorkflows::new(launcher.clone(), sdk, root.clone());
        let secret = format!("noli-ephemeral-{}", uuid::Uuid::new_v4());
        let required = format!("Bearer {secret}");
        let hindsight_auth = required.clone();
        let hindsight_requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted_requests = hindsight_requests.clone();
        let app = axum::Router::new().route("/v1/models", axum::routing::get(move |headers: axum::http::HeaderMap| {
            let authorized = headers.get(axum::http::header::AUTHORIZATION).and_then(|v| v.to_str().ok()).is_some_and(|v| v == required);
            async move { if authorized { (axum::http::StatusCode::OK, axum::Json(json!({"object":"list","data":[{"id":"native-smoke-model","object":"model"}]}))) } else { (axum::http::StatusCode::UNAUTHORIZED, axum::Json(json!({"error":"authentication required"}))) } }
        })).route("/v1/v1/default/banks/noli-native-smoke/memories/list", axum::routing::get(move |headers: axum::http::HeaderMap| {
            let authorized = headers.get(axum::http::header::AUTHORIZATION).and_then(|v| v.to_str().ok()).is_some_and(|v| v == hindsight_auth);
            counted_requests.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move { if authorized { (axum::http::StatusCode::OK, axum::Json(json!({"items":[],"total":0}))) } else { (axum::http::StatusCode::UNAUTHORIZED, axum::Json(json!({"error":"authentication required"}))) } }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("private loopback fixture");
        let endpoint = format!("http://{}/v1", listener.local_addr().expect("fixture endpoint"));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("fixture server") });
        let parameters = BTreeMap::from([("provider".into(), json!("noli-smoke")), ("baseUrl".into(), json!(endpoint)), ("auth".into(), json!("apiKey")), ("secret".into(), json!(secret))]);
        assert_eq!(workflows.execute("providers.configure", &parameters, true).await.unwrap_err(), GATEWAY_MOVED);
        assert!(!agent.join("models.yml").exists());
        // Model-provider keys are rejected by the exact SDK registry; nothing is stored.
        assert_eq!(workflows.execute("credentials.set_key", &BTreeMap::from([("provider".into(), json!("openai")), ("secret".into(), json!(secret))]), true).await.unwrap_err(), GATEWAY_MOVED);
        std::fs::write(agent.join("models.yml"), "providers:\n  ReviewCustom:\n    apiKey: REVIEW_CUSTOM_KEY\n    baseUrl: https://models.invalid/v1\n    api: openai-completions\n    models:\n      - id: review-model\n        name: Review model\n").unwrap();
        // Exercise the exact SDK independently of the Rust prelaunch guard.
        for provider in ["OpenAI", "ReviewCustom", "reviewcustom"] {
            let payload = serde_json::to_vec(&json!({"package":package,"input":{"op":"credentials.set_key","parameters":{"provider":provider,"secret":"fixture-review-key"}}})).unwrap();
            let bytes = run(&launcher, &root, vec!["--no-env-file".into(), "--eval".into(), SDK_DRIVER.into()], Some(payload), false).await.unwrap();
            let result: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(result["error"], "gateway.moved");
        }
        std::fs::write(agent.join("models.yml"), "providers: [broken").unwrap();
        let payload = serde_json::to_vec(&json!({"package":package,"input":{"op":"credentials.set_key","parameters":{"provider":"reviewcustom","secret":"fixture-review-key"}}})).unwrap();
        let error = run(&launcher, &root, vec!["--no-env-file".into(), "--eval".into(), SDK_DRIVER.into()], Some(payload), false).await.unwrap_err();
        assert!(!error.contains("fixture-review-key"));
        assert_eq!(std::fs::read_to_string(agent.join("models.yml")).unwrap(), "providers: [broken");
        // Managed launch rejects malformed provider metadata before the SDK runs.
        std::fs::remove_file(agent.join("models.yml")).unwrap();
        let stored = workflows.execute("credentials.list", &BTreeMap::new(), true).await.expect("native credential inventory");
        assert!(stored.as_array().expect("rows").iter().all(|row| !["openai", "reviewcustom"].contains(&row["provider"].as_str().unwrap_or_default().to_ascii_lowercase().as_str())));
        let service_endpoint = BTreeMap::from([("endpoint".into(), json!(endpoint))]);
        assert!(workflows.execute("services.firecrawl_endpoint", &service_endpoint, false).await.is_err());
        assert!(workflows.execute("services.firecrawl_endpoint", &BTreeMap::from([("endpoint".into(), json!("https://user:password@example.invalid/v2"))]), true).await.is_err());
        let service = workflows.execute("services.firecrawl_endpoint", &service_endpoint, true).await.expect("private Firecrawl endpoint");
        assert!(service["applied"] == true && service["requiresNewSession"] == true);
        let key_response = workflows.execute("credentials.set_key", &BTreeMap::from([("provider".into(), json!("firecrawl")), ("secret".into(), json!(secret))]), true).await.expect("native Firecrawl key");
        assert!(!key_response.to_string().contains(&secret));
        let service_status = workflows.execute("services.status", &BTreeMap::new(), true).await.expect("native service state");
        assert!(service_status["firecrawl"]["configured"] == true && service_status["firecrawl"]["endpoint"] == endpoint);
        assert!(!service_status.to_string().contains(&secret));
        assert!(!std::fs::read_to_string(agent.join(".env")).expect("service environment").contains(&secret));
        std::fs::write(agent.join("models.yml"), "{}\n").unwrap();
        let target = NativeSettingsTarget { profile_id: "private-smoke".into(), runtime_version: None, agent_dir: agent.clone(), cwd: root.clone(), sdk_root: package, launcher, locks: BTreeMap::new() };
        let store = NativeSettingsStore::open(&root, "smoke-machine".into()).expect("native state");
        let mut snapshot = store.snapshot(&target).await.expect("native schema");
        for key in ["modelRoles", "retry.fallbackChains", "retry.maxRetries"] {
            let rejected = store
                .apply(
                    &target,
                    NativeSettingScope::Machine,
                    vec![NativeSettingChange::Set {
                        key: key.into(),
                        value: json!({}),
                    }],
                    &snapshot.revision,
                )
                .await
                .unwrap_err();
            assert_eq!(rejected, "Managed by Noli routing");
        }
        for (key, value) in [
            ("memory.backend", json!("hindsight")),
            ("hindsight.apiUrl", json!(endpoint)),
            ("hindsight.bankId", json!("noli-native-smoke")),
            ("hindsight.scoping", json!("per-project-tagged")),
        ] {
            snapshot = store
                .apply(
                    &target,
                    NativeSettingScope::Machine,
                    vec![NativeSettingChange::Set {
                        key: key.into(),
                        value: value.clone(),
                    }],
                    &snapshot.revision,
                )
                .await
                .expect("native setting save");
            let setting = snapshot
                .settings
                .iter()
                .find(|s| s.key == key)
                .expect("supported setting");
            assert!(setting.saved.as_ref() == Some(&value));
            assert!(setting.value.as_ref() == Some(&value));
            assert!(setting.error.is_none());
        }
        // Memory setup reports a missing token from `source`, the only presence signal a redacted setting keeps.
        assert_eq!(snapshot.settings.iter().find(|s| s.key == "hindsight.apiToken").expect("token schema").source, "default");
        snapshot = store.apply(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Set { key: "hindsight.apiToken".into(), value: json!(secret) }], &snapshot.revision).await.expect("native token save");
        assert!(!serde_json::to_string(&snapshot).expect("safe response").contains(&secret));
        drop(store);
        let reopened = NativeSettingsStore::open(&root, "smoke-machine".into()).expect("restart native state");
        let persisted = reopened.snapshot(&target).await.expect("effective persisted settings");
        assert!(persisted.settings.iter().any(|s| s.key == "memory.backend" && s.value == Some(json!("hindsight")) && s.saved == Some(json!("hindsight"))));
        let token_setting = persisted.settings.iter().find(|s| s.key == "hindsight.apiToken").expect("token schema");
        assert!(token_setting.sensitive && token_setting.value.is_none() && token_setting.saved.is_none() && token_setting.source != "default");
        let connection = workflows.execute("memory.check", &BTreeMap::new(), true).await.expect("authenticated native Hindsight client connection");
        assert!(connection["connected"] == true && connection["bankAccessible"] == true);
        assert!(!connection.to_string().contains(&secret));
        assert!(hindsight_requests.load(std::sync::atomic::Ordering::SeqCst) > 0);
        let current = reopened.snapshot(&target).await.expect("current private settings");
        reopened.apply(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Set { key: "hindsight.apiToken".into(), value: json!("invalid-disposable-smoke-token") }], &current.revision).await.expect("invalid token configuration");
        assert!(workflows.execute("memory.check", &BTreeMap::new(), true).await.is_err());
        server.abort();
    }
}


#[cfg(test)]
mod gateway_moved_tests {
    use super::*;
    use noli_adapter_omp::LocalLauncher;

    /// Model endpoints are rejected before any native process launches.
    #[tokio::test]
    async fn model_provider_configuration_returns_gateway_moved_without_launch() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let launcher: Arc<dyn Launcher> = Arc::new(LocalLauncher { binary: Some(root.join("missing-native-runtime")), path: None });
        let sdk = Arc::new(NativeSdk::new(launcher.clone(), root.join("missing-sdk"), root.clone()).unwrap());
        let workflows = NativeWorkflows::new(launcher, sdk, root);
        let parameters = BTreeMap::from([("provider".into(), json!("custom")), ("baseUrl".into(), json!("https://models.invalid/v1")), ("auth".into(), json!("apiKey")), ("secret".into(), json!("fixture-secret-must-not-echo"))]);
        for confirmed in [false, true] {
            let error = workflows.execute("providers.configure", &parameters, confirmed).await.unwrap_err();
            assert_eq!(error, GATEWAY_MOVED);
            assert!(!error.contains("fixture-secret-must-not-echo"));
        }
        let inventory = inventory();
        let configure = inventory["workflows"].as_array().unwrap().iter().find(|w| w["name"] == "providers.configure").unwrap();
        assert_eq!(configure["available"], false);
        assert_eq!(configure["prerequisite"], GATEWAY_MOVED);
        let set_key = inventory["workflows"].as_array().unwrap().iter().find(|w| w["name"] == "credentials.set_key").unwrap();
        assert_eq!(set_key["available"], true, "non-model service keys keep working");
    }

    #[tokio::test]
    async fn case_variant_and_custom_keys_are_rejected_before_launch() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir(root.join("agent")).unwrap();
        std::fs::write(root.join("agent/models.yml"), "providers:\n  ReviewCustom:\n    baseUrl: https://models.invalid/v1\n    api: openai-completions\n    apiKey: REVIEW_CUSTOM_KEY\n").unwrap();
        let launcher: Arc<dyn Launcher> = Arc::new(LocalLauncher { binary: Some(root.join("missing-native-runtime")), path: None });
        let sdk = NativeSdk::new(launcher, root.join("missing-sdk"), root.into()).unwrap();
        for provider in ["OpenAI", "OPENAI", "ReviewCustom", "reviewcustom", "REVIEWCUSTOM"] {
            assert_eq!(sdk.request(json!({"op":"credentials.set_key","parameters":{"provider":provider,"secret":"fixture"}})).await.unwrap_err(), GATEWAY_MOVED);
        }
        assert!(!root.join("agent/agent.db").exists());
    }

    #[test]
    fn malformed_model_registry_refuses_unknown_credentials_but_preserves_services() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("agent")).unwrap();
        std::fs::write(temp.path().join("agent/models.yml"), "providers: [broken").unwrap();
        assert_eq!(credential_preflight(temp.path(), temp.path(), "reviewcustom").unwrap_err(), PROVIDER_UNAVAILABLE);
        for provider in NON_MODEL_SERVICES { assert!(credential_preflight(temp.path(), temp.path(), provider).is_ok()); }
    }
}
#[cfg(test)]
mod extension_management_tests {
    use super::*;
    use noli_adapter_omp::{LocalLauncher, ProfileLauncher};

    const LINK_FIXTURES: &str = r#"
import {pathToFileURL} from 'node:url';
import path from 'node:path';
const input=JSON.parse(await Bun.stdin.text());
const {setTransports}=await import(pathToFileURL(Bun.resolveSync('@oh-my-pi/pi-utils/logger',input.package)).href);
setTransports({file:false,console:false});
const {PluginManager}=await import(pathToFileURL(path.join(input.package,'src/extensibility/plugins/manager.ts')).href);
const manager=new PluginManager(process.cwd());
for(const directory of input.links)await manager.link(directory);
await manager.setPluginSetting('noli-fixture-plugin','token',input.secret);
const registry=await import(pathToFileURL(path.join(input.package,'src/extensibility/plugins/marketplace/registry.ts')).href);
await registry.writeInstalledPluginsRegistry(registry.getInstalledPluginsRegistryPath(),{version:2,plugins:{'noli-fixture-marketplace@fixture':[{scope:'user',installPath:input.marketplace,version:'1.0.0',installedAt:new Date().toISOString(),lastUpdated:new Date().toISOString()}]}});
process.stdout.write(JSON.stringify({ok:true}));
"#;

    fn parameters(values: &[(&str, Value)]) -> BTreeMap<String, Value> {
        values.iter().map(|(key, value)| ((*key).to_owned(), value.clone())).collect()
    }

    // Unix only: scripts by mode and a symbolic link profile alias.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires NOLI_TEST_OMP_SDK and NOLI_TEST_BUN exact private native release paths"]
    async fn exact_sdk_skill_and_plugin_management_guards_managed_bridge() {
        let package = PathBuf::from(std::env::var_os("NOLI_TEST_OMP_SDK").expect("official SDK package"));
        let binary = PathBuf::from(std::env::var_os("NOLI_TEST_BUN").expect("private Bun executable"));
        let temp = tempfile::tempdir().expect("private profile");
        let root = std::fs::canonicalize(temp.path()).expect("normalized root");
        let agent = root.join("profiles/extensions-test/agent");
        std::fs::create_dir_all(&agent).expect("profile directory");
        std::fs::write(agent.join("noli-empty.yml"), "{}\n").expect("private overlay");
        std::fs::write(agent.join("config.yml"), "{}\n").expect("private native settings");
        let launcher: Arc<dyn Launcher> = Arc::new(ProfileLauncher { launcher: Arc::new(LocalLauncher::default()), binary: binary.clone(), sdk_root:package.clone(), root: root.clone(), profile: "extensions-test".into(), config_files: vec![], tool_path: None, sdk: true });
        let sdk = Arc::new(NativeSdk::new(launcher.clone(), package.clone(), root.clone()).expect("SDK"));
        let workflows = NativeWorkflows::new(launcher.clone(), sdk.clone(), root.clone());
        let secret = format!("noli-fixture-secret-{}", uuid::Uuid::new_v4());
        let mut outputs = Vec::new();

        // Availability is resolved without creating an AgentSession or contacting a backend.
        for backend in ["local", "hindsight", "off", "mnemopi", "sharpshooter"] {
            std::fs::write(agent.join("config.yml"), format!("memory:\n  backend: {backend}\nhindsight:\n  apiUrl: http://127.0.0.1:9\n")).expect("memory backend");
            let inventory = workflows.execute("inventory", &BTreeMap::new(), false).await.expect("native capabilities");
            let descriptors = inventory["workflows"].as_array().expect("workflows");
            for name in ["memory.save", "memory.clear", "memory.enqueue", "memory.check"] {
                let descriptor = descriptors.iter().find(|item| item["name"] == name).expect("memory descriptor");
                let available = backend == if name == "memory.check" { "hindsight" } else { "local" };
                assert_eq!(descriptor["available"], available, "{name} for {backend}");
                if !available { assert!(descriptor["prerequisite"].as_str().is_some_and(|message| message.contains("memory.backend="))); }
            }
            if backend != "local" { assert!(workflows.execute("memory.clear", &BTreeMap::new(), true).await.expect_err("session-only backend").contains("memory.backend=local")); }
            outputs.push(inventory);
        }
        std::fs::write(agent.join("config.yml"), "memory:\n  backend: hindsight\nhindsight:\n  apiUrl: ''\n").expect("unconfigured Hindsight");
        let inventory = workflows.execute("inventory", &BTreeMap::new(), false).await.expect("unconfigured capabilities");
        assert!(inventory["workflows"].as_array().expect("workflows").iter().any(|item| item["name"] == "memory.check" && item["available"] == false && item["prerequisite"].as_str().is_some_and(|message| message.contains("API URL"))));
        std::fs::write(agent.join("config.yml"), "memory:\n  backend: unsupported-fixture\n").expect("unsupported memory backend");
        let inventory = workflows.execute("inventory", &BTreeMap::new(), false).await.expect("remaining capabilities survive invalid memory");
        assert!(inventory["workflows"].as_array().expect("workflows").iter().any(|item| item["name"] == "memory.clear" && item["available"] == false));
        std::fs::write(agent.join("config.yml"), "{}\n").expect("reset native settings");

        // Skill: complete external folder with a bundled executable script.
        let external = tempfile::tempdir().expect("external fixtures");
        let skill_source = std::fs::canonicalize(external.path()).expect("fixture root").join("noli-fixture-skill");
        std::fs::create_dir_all(skill_source.join("scripts")).expect("skill fixture");
        std::fs::write(skill_source.join("SKILL.md"), format!("---\nname: noli-fixture-skill\ndescription: Fixture skill for native management smoke.\n---\nRun scripts/run.sh. Internal marker {secret}\n")).expect("skill manifest");
        let script = skill_source.join("scripts/run.sh");
        std::fs::write(&script, format!("#!/bin/sh\necho {secret}\n")).expect("bundled script");
        { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("script mode"); }
        let install = parameters(&[("folder", json!(skill_source.to_str().expect("utf8 path"))), ("trust", json!(true))]);
        assert!(workflows.execute("skills.install", &install, false).await.is_err());
        outputs.push(workflows.execute("skills.install", &install, true).await.expect("install skill folder"));
        let copied = agent.join("skills/noli-fixture-skill");
        { use std::os::unix::fs::PermissionsExt; assert!(std::fs::metadata(copied.join("scripts/run.sh")).expect("bundled script copied").permissions().mode() & 0o100 != 0); }
        let list = workflows.execute("skills.list", &BTreeMap::new(), true).await.expect("skills inventory");
        outputs.push(list.clone());
        let skill = list["items"].as_array().expect("skills").iter().find(|item| item["name"] == "noli-fixture-skill").expect("installed skill").clone();
        assert!(skill["enabled"] == true && skill["managed"] == false && skill["removable"] == true);
        let aliases = tempfile::tempdir().expect("profile alias fixture");
        let alias = aliases.path().join("profile-root");
        std::os::unix::fs::symlink(&root, &alias).expect("profile alias");
        let alias_launcher: Arc<dyn Launcher> = Arc::new(ProfileLauncher { launcher: Arc::new(LocalLauncher::default()), binary, sdk_root:package.clone(), root: alias, profile: "extensions-test".into(), config_files: vec![], tool_path: None, sdk: true });
        let alias_sdk = NativeSdk::new(alias_launcher, package.clone(), root.clone()).expect("alias SDK");
        let alias_list = alias_sdk.request(json!({"op":"skills.list","parameters":{}})).await.expect("canonical skill discovery");
        assert!(alias_list["items"].as_array().expect("alias skills").iter().any(|item| item["id"] == skill["id"] && item["enabled"] == true));
        let id = json!(skill["id"].as_str().expect("skill id"));
        let detail = workflows.execute("skills.detail", &parameters(&[("id", id.clone())]), false).await.expect("skill detail");
        assert!(detail["content"].as_str().unwrap().contains("Run scripts/run.sh"));
        assert!(detail["files"].as_array().unwrap().iter().any(|file| file["path"] == "scripts/run.sh"));
        let file = workflows.execute("skills.file", &parameters(&[("id", id.clone()), ("path", json!("scripts/run.sh"))]), false).await.expect("skill text file");
        assert!(file["content"].as_str().unwrap().contains(&secret));
        assert!(workflows.execute("skills.file", &parameters(&[("id", id.clone()), ("path", json!("../config.yml"))]), false).await.is_err());
        std::os::unix::fs::symlink(&script, copied.join("linked-file")).unwrap();
        assert!(workflows.execute("skills.detail", &parameters(&[("id", id.clone())]), false).await.is_err());
        std::fs::remove_file(copied.join("linked-file")).unwrap();
        outputs.push(workflows.execute("skills.disable", &parameters(&[("id", id.clone())]), true).await.expect("disable skill"));
        assert!(std::fs::read_to_string(agent.join("config.yml")).expect("settings").contains("skill:noli-fixture-skill"));
        let list = workflows.execute("skills.list", &BTreeMap::new(), true).await.expect("skills inventory");
        assert!(list["items"].as_array().expect("skills").iter().any(|item| item["id"] == id && item["enabled"] == false));
        outputs.push(list);
        assert!(workflows.execute("skills.enable", &parameters(&[("id", id.clone())]), true).await.is_err());
        outputs.push(workflows.execute("skills.enable", &parameters(&[("id", id.clone()), ("trust", json!(true))]), true).await.expect("enable skill"));
        let list = workflows.execute("skills.list", &BTreeMap::new(), true).await.expect("skills inventory");
        assert!(list["items"].as_array().expect("skills").iter().any(|item| item["id"] == id && item["enabled"] == true));
        outputs.push(list);
        outputs.push(workflows.execute("skills.remove", &parameters(&[("id", id)]), true).await.expect("remove skill"));
        assert!(!copied.exists());
        assert!(script.exists() && skill_source.join("SKILL.md").exists());
        let list = workflows.execute("skills.list", &BTreeMap::new(), true).await.expect("skills inventory");
        assert!(!list["items"].as_array().expect("skills").iter().any(|item| item["name"] == "noli-fixture-skill"));
        outputs.push(list);

        // Native built-in and custom discovery scans immediate children, never nested containers.
        let custom = agent.join("custom-skills");
        let learned = agent.join("managed-skills/learned-fixture");
        let nested = agent.join("skills/container/nested-fixture");
        for dir in [custom.join("custom-fixture"), learned.clone(), nested] {
            std::fs::create_dir_all(&dir).expect("skill directory");
            std::fs::write(dir.join("SKILL.md"), format!("---\nname: {}\ndescription: Native inventory regression fixture.\n---\nRead carefully.\n", dir.file_name().expect("name").to_string_lossy())).expect("skill manifest");
        }
        std::fs::write(agent.join("config.yml"), format!("skills:\n  enablePiUser: false\n  customDirectories:\n    - {}\n", custom.display())).expect("skill source settings");
        let list = workflows.execute("skills.list", &BTreeMap::new(), false).await.expect("skill sources inventory");
        let items = list["items"].as_array().expect("skills");
        assert!(!items.iter().any(|item| item["name"] == "nested-fixture"));
        assert!(items.iter().any(|item| item["name"] == "custom-fixture" && item["source"] == "custom" && item["enabled"] == true));
        assert!(items.iter().any(|item| item["name"] == "learned-fixture" && item["source"] == "auto-learn" && item["enabled"] == true));
        let learned_id = items.iter().find(|item| item["name"] == "learned-fixture" && item["removable"] == true).expect("auto-learn skills stay deletable")["id"].clone();
        outputs.push(list);
        outputs.push(workflows.execute("skills.remove", &parameters(&[("id", learned_id)]), true).await.expect("remove auto-learn skill"));
        assert!(!learned.exists());
        crate::bundled_skills::ensure_bundled_skills(&agent, None).expect("bundled generation");
        let bundled = workflows.execute("skills.list", &BTreeMap::new(), false).await.expect("bundled inventory");
        let bundled = bundled["items"].as_array().unwrap().iter().find(|item| item["source"] == "bundled").unwrap();
        assert_eq!(bundled["removable"], false);
        let bundled_id = bundled["id"].clone();
        assert!(workflows.execute("skills.remove", &parameters(&[("id", bundled_id.clone())]), true).await.is_err());
        workflows.execute("skills.disable", &parameters(&[("id", bundled_id.clone())]), true).await.unwrap();
        crate::bundled_skills::ensure_bundled_skills(&agent, None).unwrap();
        let updated = workflows.execute("skills.list", &BTreeMap::new(), false).await.unwrap();
        assert!(updated["items"].as_array().unwrap().iter().any(|item| item["id"] == bundled_id && item["enabled"] == false));

        // Plugins: link a fixture plugin and a stand-in managed bridge through the SDK PluginManager.
        let plugin_source = skill_source.parent().expect("fixture root").join("noli-fixture-plugin");
        let bridge_source = skill_source.parent().expect("fixture root").join("omp-noli");
        std::fs::create_dir_all(&plugin_source).expect("plugin fixture");
        std::fs::create_dir_all(&bridge_source).expect("bridge fixture");
        std::fs::write(plugin_source.join("package.json"), r#"{"name":"noli-fixture-plugin","version":"1.0.0","omp":{"description":"Fixture plugin","settings":{"token":{"type":"string","secret":true}}}}"#).expect("plugin manifest");
        std::fs::write(bridge_source.join("package.json"), r#"{"name":"omp-noli","version":"0.4.0","omp":{"features":{"fixture":{"description":"Fixture"}}}}"#).expect("bridge manifest");
        let marketplace_source = root.join("profiles/extensions-test/plugins/cache/marketplace-fixture");
        std::fs::create_dir_all(&marketplace_source).expect("marketplace fixture");
        std::fs::write(marketplace_source.join("package.json"), r#"{"name":"noli-fixture-marketplace","version":"1.0.0","omp":{"description":"Marketplace inventory fixture"}}"#).expect("marketplace manifest");
        let payload = serde_json::to_vec(&json!({"package": package, "links": [bridge_source, plugin_source, marketplace_source.clone()], "marketplace": marketplace_source, "secret": secret})).expect("link request");
        let linked = run(&launcher, &root, vec!["--no-env-file".into(), "--eval".into(), LINK_FIXTURES.into()], Some(payload), false).await.expect("SDK PluginManager link");
        assert!(String::from_utf8_lossy(&linked).contains("\"ok\":true"));
        let plugins_dir = root.join("profiles/extensions-test/plugins");
        let bridge_link = std::fs::read_link(plugins_dir.join("node_modules/omp-noli")).expect("bridge link");
        let list = workflows.execute("plugins.list", &BTreeMap::new(), true).await.expect("plugins inventory");
        let items = list["items"].as_array().expect("plugins").clone();
        outputs.push(list);
        assert!(items.iter().any(|item| item["name"] == "omp-noli" && item["managed"] == true && item["removable"] == false && item["toggleable"] == false && item["enabled"] == true));
        assert!(items.iter().any(|item| item["name"] == "noli-fixture-plugin" && item["managed"] == false && item["enabled"] == true));
        let fixture = json!("noli-fixture-plugin");
        outputs.push(workflows.execute("plugins.disable", &parameters(&[("name", fixture.clone())]), true).await.expect("disable plugin"));
        let list = workflows.execute("plugins.list", &BTreeMap::new(), true).await.expect("plugins inventory");
        assert!(list["items"].as_array().expect("plugins").iter().any(|item| item["name"] == fixture && item["enabled"] == false));
        outputs.push(list);
        outputs.push(workflows.execute("plugins.enable", &parameters(&[("name", fixture.clone()), ("trust", json!(true))]), true).await.expect("enable plugin"));
        let list = workflows.execute("plugins.list", &BTreeMap::new(), true).await.expect("plugins inventory");
        assert!(list["items"].as_array().expect("plugins").iter().any(|item| item["name"] == fixture && item["enabled"] == true));
        outputs.push(list);

        // Managed bridge: every mutation is rejected server-side before dispatch,
        // and the SDK driver independently rejects direct requests.
        let bridge = json!("omp-noli");
        for (workflow, values) in [
            ("plugins.disable", vec![("name", bridge.clone())]),
            ("plugins.enable", vec![("name", bridge.clone()), ("trust", json!(true))]),
            ("plugins.uninstall", vec![("name", bridge.clone())]),
            ("plugins.upgrade", vec![("name", bridge.clone()), ("trust", json!(true))]),
            ("plugins.feature_enable", vec![("name", bridge.clone()), ("feature", json!("fixture")), ("trust", json!(true))]),
            ("plugins.feature_disable", vec![("name", bridge.clone()), ("feature", json!("fixture")), ("trust", json!(true))]),
            ("plugins.config_set", vec![("name", bridge.clone()), ("key", json!("fixture")), ("value", json!(true)), ("trust", json!(true))]),
            ("plugins.config_delete", vec![("name", bridge.clone()), ("key", json!("fixture"))]),
            ("plugins.install", vec![("spec", json!("omp-noli")), ("trust", json!(true))]),
            ("plugins.install", vec![("spec", json!("npm:omp-noli@0.4.0")), ("trust", json!(true))]),
            ("plugins.install", vec![("spec", json!("@oh-my-pi/omp-noli")), ("trust", json!(true))]),
        ] {
            assert!(workflows.execute(workflow, &parameters(&values), true).await.is_err(), "{workflow} must reject the managed bridge");
        }
        for workflow in ["plugins.disable", "plugins.uninstall", "plugins.upgrade", "plugins.feature_disable"] {
            assert!(sdk.request(json!({"op": workflow, "parameters": {"name": "omp-noli", "feature": "fixture", "trust": true}})).await.is_err(), "SDK {workflow} must reject the managed bridge");
        }
        assert_eq!(std::fs::read_link(plugins_dir.join("node_modules/omp-noli")).expect("bridge link kept"), bridge_link);

        // Uninstall runs in isolated staging and must leave the bridge untouched.
        outputs.push(workflows.execute("plugins.uninstall", &parameters(&[("name", fixture.clone())]), true).await.expect("uninstall plugin"));
        let list = workflows.execute("plugins.list", &BTreeMap::new(), true).await.expect("plugins inventory");
        let items = list["items"].as_array().expect("plugins").clone();
        outputs.push(list);
        assert!(!items.iter().any(|item| item["name"] == fixture));
        assert!(items.iter().any(|item| item["name"] == "omp-noli" && item["managed"] == true && item["enabled"] == true));
        assert!(items.iter().any(|item| item["name"] == "noli-fixture-marketplace" && item["id"] == "noli-fixture-marketplace@fixture" && item["source"] == "marketplace" && item["enabled"] == true && item["removable"] == false && item["toggleable"] == false));
        assert_eq!(std::fs::read_link(plugins_dir.join("node_modules/omp-noli")).expect("bridge link kept"), bridge_link);
        assert!(plugin_source.join("package.json").exists());
        assert!(!std::fs::read_dir(root.join("profiles")).expect("profiles").any(|entry| entry.expect("entry").file_name().to_string_lossy().starts_with(".plugin-stage-")));
        let registry = std::fs::read_to_string(plugins_dir.join("omp-plugins.lock.json")).expect("plugin registry");
        assert!(!registry.contains(&secret));

        for output in outputs { assert!(!output.to_string().contains(&secret), "management output leaked a fixture secret"); }
    }
}
