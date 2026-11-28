//! Live metadata and authoritative validation come from the installed official OMP registry.
//! This driver is host integration, not a copy of the upstream settings implementation.
use std::collections::BTreeMap;
use std::path::PathBuf;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct NativeSettingsTarget {
    pub profile_id: String,
    pub runtime_version: Option<String>,
    pub agent_dir: PathBuf,
    pub cwd: PathBuf,
    pub sdk_root: PathBuf,
    pub launcher: std::sync::Arc<dyn noli_adapter_omp::Launcher>,
    /// Non-editable host safety constraints; every ancestor/descendant is protected.
    pub locks: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeDefinition {
    pub key: String,
    pub label: String,
    pub description: String,
    pub value_type: String,
    #[serde(default)] pub choices: Vec<Value>,
    pub default: Option<Value>,
    pub effective: Option<Value>,
    pub saved: Option<Value>,
    pub provenance: String,
    #[serde(default)] pub credential: bool,
    #[serde(default)] pub protocol_default: Vec<String>,
}

/// Keys are dynamic; this is classification, never a writable-key allowlist.
pub fn category(key: &str) -> &'static str {
    if matches!(key, "providers.fetch" | "modelRoles.web") { return "tools"; }
    let root = key.split('.').next().unwrap_or(key).to_ascii_lowercase();
    if root.contains("model") || root.contains("provider") || matches!(root.as_str(), "temperature"|"topp"|"topk"|"minp"|"defaultthinkinglevel"|"thinking"|"thinkingbudgets"|"servicetier") { "models" }
    else if matches!(root.as_str(), "memory"|"memories"|"hindsight"|"mnemopi"|"autolearn"|"sharpshooter"|"skills"|"rules"|"ttsr"|"context") { "knowledge" }
    else if matches!(root.as_str(), "tools"|"bash"|"bashinterceptor"|"shell"|"shellpath"|"shellminimizer"|"exec"|"eval"|"python"|"browser"|"web"|"web_search"|"searxng"|"firecrawl"|"exa"|"github"|"mcp"|"lsp"|"dap"|"extensions"|"plugins"|"secrets"|"ida"|"computer"|"read"|"edit"|"grep"|"ast"|"images") { "tools" }
    else if matches!(root.as_str(), "theme"|"terminal"|"tui"|"keybindings"|"statusline"|"stream"|"collab"|"telemetry"|"gc"|"auth"|"session"|"environment"|"startup"|"update"|"setupversion"|"stt"|"tts") { "runtime" }
    else { "behavior" }
}

pub fn common(key: &str) -> bool {
    matches!(key, "defaultThinkingLevel"|"modelRoles"|"enabledModels"|"enabledProviders"|"personality"|"tools.approvalMode"|"retry.enabled"|"retry.maxRetries"|"compaction.enabled"|"memory.backend"|"skills.enabled"|"browser.enabled"|"plan.enabled"|"goal.enabled")
}
pub fn applicability(key:&str)->String {
    if matches!(key, "cycleOrder" | "modelTags" | "modelPresets" | "modelRoleStorage") {
        return "Native OMP model menus and commands only; Noli model selection and routing are managed in Models & accounts.".into();
    }
    if matches!(key.split('.').next().unwrap_or(key), "stt" | "tts") {
        return "Native OMP speech tools only; Noli's dictation is configured separately.".into();
    }
    if matches!(key.split('.').next().unwrap_or(key),"theme"|"tui"|"statusLine"|"terminal"|"keybindings"|"colorBlindMode"|"hideThinkingBlock"|"treeFilterMode") {
        "Native terminal presentation only; this does not change Noli's interface.".into()
    } else {
        "Applies to new native sessions; project, environment and session choices can override it.".into()
    }
}

fn tokens(key: &str) -> Vec<String> {
    key.split(|c: char| !c.is_ascii_alphanumeric()).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase).collect()
}

pub fn sensitive_key(key: &str) -> bool {
    let normalized: String = key.chars().filter(char::is_ascii_alphanumeric).flat_map(char::to_lowercase).collect();
    key.split('.').map(|segment| segment.chars().filter(char::is_ascii_alphanumeric).flat_map(char::to_lowercase).collect::<String>()).any(|t| matches!(t.as_str(),"authorization"|"headers"|"environment"|"env") || t.contains("password") || t.contains("credential") || t.contains("apikey") || t.contains("privatekey") || t.contains("secret") && t != "secrets" || t.contains("token") && !t.contains("budget") && !t.contains("limit") && !t.contains("count") && !t.contains("reserve") && !t.contains("max"))
        || normalized.contains("apikey") || normalized.contains("privatekey") || normalized.contains("password") || normalized.contains("credential")
}

fn local_key(key: &str) -> bool {
    tokens(key).iter().any(|t| matches!(t.as_str(), "env"|"environment"|"headers"|"authorization"|"command"|"args"|"cwd"|"socket"|"url"|"endpoint"|"host"|"port"|"path"|"paths"|"directory"|"directories"|"dir"|"executable"|"binary"|"code") || t.ends_with("path") || t.ends_with("paths") || t.ends_with("dir") || t.ends_with("directories") || t.ends_with("url") || t.ends_with("endpoint"))
        || matches!(key.split('.').next().unwrap_or(key), "extensions"|"hooks"|"plugins"|"mcp"|"auth"|"authBroker"|"authGateway") || key.to_ascii_lowercase().contains("username")
}

/// Native references can load unsandboxed code even when they contain no secrets.
pub fn executable_setting(key: &str, value: &Value) -> bool {
    matches!(key.split('.').next().unwrap_or(key), "extensions" | "hooks" | "plugins" | "mcp")
        || tokens(key).iter().any(|token| matches!(token.as_str(), "command" | "args" | "executable" | "binary" | "code") || token.ends_with("command") || token.ends_with("executable"))
        || match value {
            Value::Object(values) => values.iter().any(|(key, value)| executable_setting(key, value)),
            Value::Array(values) => values.iter().any(|value| executable_setting("item", value)),
            Value::String(value) => value.starts_with('!'),
            _ => false,
        }
}

pub fn contains_sensitive(value: &Value) -> bool {
    match value {
        Value::Object(values) => values.iter().any(|(k,v)| sensitive_key(k) || contains_sensitive(v)),
        Value::Array(values) => values.iter().any(contains_sensitive),
        Value::String(s) => s.starts_with("sk-") || s.starts_with("Bearer ") || s.contains("-----BEGIN ") || s.split('.').count() == 3 && s.starts_with("eyJ"),
        _ => false,
    }
}

/// Fail closed on executable references, secrets, machine endpoints and nested host paths.
/// Model identifiers like `provider/model` are not filesystem paths.
pub fn portable_value(key: &str, value: &Value) -> bool {
    if sensitive_key(key) || local_key(key) || contains_sensitive(value) { return false; }
    match value {
        Value::Object(values) => values.iter().all(|(k,v)| portable_value(k,v)),
        Value::Array(values) => values.iter().all(|v| portable_value("item",v)),
        Value::String(s) => !s.starts_with('/') && !s.starts_with('~') && !s.starts_with("./") && !s.starts_with("../") && !s.starts_with('!') && !s.contains("${") && !s.contains("://") && !s.contains("\\") && !(s.len()>2 && s.as_bytes()[1]==b':') && !s.contains("localhost") && !s.contains("127.0.0.1") && !s.contains("::1") && !s.contains("@") && !s.contains('\n'),
        _ => true,
    }
}

// Evidence: upstream config/registry.ts Setting.definition/default/assertWritable/parse;
// config/settings.ts loadReadOnly/loadIsolated, global layer, generation-aware flush and native
// withFileLock; package.json exports config/* as the official TypeScript SDK.
// Errors are deliberately generic: native validators can include the submitted credential value.
pub const NATIVE_SETTINGS_DRIVER: &str = r#"
import { pathToFileURL } from 'node:url';
const input = JSON.parse(await new Response(Bun.stdin.stream()).text());
const load = p => import(pathToFileURL(input.sdkRoot + '/src/' + p + '.ts').href);
try {
 const {setTransports}=await import(Bun.resolveSync('@oh-my-pi/pi-utils/logger',input.sdkRoot));
 setTransports({file:false,console:false});
 for(const method of ['log','info','warn','error','debug']) console[method]=()=>{};
 const {Settings} = await load('config/settings');
 const {orderedSettings} = await load('config/all-settings');
 const defs = [...orderedSettings()];
 // Search engines are service-backed entries, not Gateway chat routes. Keep
 // the native record locked while exposing only its validated web entry.
 const roles=defs.find(s=>s.id==='modelRoles');
 if(roles) {
   const {getBundledModels}=await import(Bun.resolveSync('@oh-my-pi/pi-catalog/models',input.sdkRoot));
   const choices=getBundledModels('web').map(model=>'web/'+model.id);
   const accepts=value=>typeof value==='string' && choices.includes(value) && roles.accepts({web:value});
   defs.push({id:'modelRoles.web',segments:['modelRoles','web'],type:'enum',enumValues:choices,
     default:roles.default?.web,definition:{description:'Selects the native web-search service independently of Gateway chat routing.'},ui:{label:'Web search provider'},isCredential:false,
     accepts,parse:text=>{const value=JSON.parse(text);if(!accepts(value))throw Error('search-provider');return roles.parse(JSON.stringify({web:value})).web;},
     assertWritable:value=>{if(!accepts(value))throw Error('search-provider');roles.assertWritable({web:value});},
     get:settings=>roles.get(settings)?.web,provenance:settings=>settings.getModelRoleProvenance('web'),
     set:(settings,value)=>roles.setEntry(settings,'web',value),unset:settings=>roles.setEntry(settings,'web',undefined)});
 }
 const byKey = new Map(defs.map(s=>[s.id,s]));
 const options = {agentDir:input.agentDir,cwd:input.cwd,configFiles:input.configFiles??[]};
 const getSaved = (settings,s) => s.segments.reduce((v,k)=>v?.[k],settings.getGlobalSettings());
 const normalize = change => {
   const s=byKey.get(change.key); if(!s) throw Error('unknown');
   if(change.mode==='inherit') return {...change,value:undefined};
   if(change.mode!=='default' && !s.accepts(change.value)) throw Error('type');
   const value=change.mode==='default'?s.default:s.parse(JSON.stringify(change.value));
   if(value!==undefined) s.assertWritable(value);
   return {...change,value};
 };
 // Per-change verdicts: a value the installed validator rejects is reported, not
 // thrown, so callers can tell rejection from a failure to run the validator.
 if(input.action==='validate' && input.verdicts) {
   process.stdout.write(JSON.stringify((input.changes??[]).map(c=>{try{const n=normalize(c);return {key:n.key,mode:n.mode,value:n.value};}catch{return {key:c.key,rejected:true};}})));
   process.exit(0);
 }
 const changes=(input.changes??[]).map(normalize);
 if(input.action==='routing_keys') {
   const settings=await Settings.loadReadOnly(options);
   const record=v=>v&&typeof v==='object'&&!Array.isArray(v)?Object.keys(v):[];
   // Enumerate metadata only: constructing a ModelRegistry can start discovery.
   const {providerEntries}=await import(Bun.resolveSync('@oh-my-pi/pi-catalog/compat/providers',input.sdkRoot));
   const {getBundledProviders}=await import(Bun.resolveSync('@oh-my-pi/pi-catalog/models',input.sdkRoot));
   const {PROVIDER_REGISTRY}=await import(Bun.resolveSync('@oh-my-pi/pi-ai/registry',input.sdkRoot));
   const {ModelsConfigFile}=await load('config/models-config');
   const configured=ModelsConfigFile.relocate(input.agentDir+'/models.yml').tryLoad();
   if(configured.status==='error') throw Error('models');
   const providers=[...new Set([...Object.keys(providerEntries()),...getBundledProviders(),...PROVIDER_REGISTRY.map(p=>p.id),...record(configured.value?.providers),...(byKey.get('disabledProviders')?.get(settings)||[])])].sort();
   const result={roles:record(settings.getModelRoles()),chains:record(byKey.get('retry.fallbackChains')?.get(settings)),providers};
   settings.cancelPendingSaves();
   process.stdout.write(JSON.stringify(result));
   process.exit(0);
 }
 if(input.action==='validate') {
   process.stdout.write(JSON.stringify(changes.map(c=>({key:c.key,mode:c.mode,value:c.value}))));
 } else {
   let settings=await Settings.loadReadOnly(options);
   if(input.action==='write') {
     for(const c of changes) {
       const s=byKey.get(c.key);
       if(c.check && !Bun.deepEquals(getSaved(settings,s),c.previous)) throw Error('drift');
     }
     settings.cancelPendingSaves();
     settings=await Settings.loadIsolated(options);
     for(const c of changes) {
       const s=byKey.get(c.key);
       if(c.check && !Bun.deepEquals(getSaved(settings,s),c.previous)) throw Error('drift');
       if(c.mode==='inherit'||c.value===undefined) s.unset(settings); else s.set(settings,c.value);
     }
     await settings.flush();
     settings.cancelPendingSaves();
     settings=await Settings.loadReadOnly(options);
     for(const c of changes) {
       const s=byKey.get(c.key),actual=getSaved(settings,s);
       if(!Bun.deepEquals(actual,c.value) && !(actual===undefined && Bun.deepEquals(c.value,s.default))) throw Error('write-not-applied');
     }
   }
   const result=defs.map(s=>({key:s.id,label:s.ui?.label??'',description:s.ui?.description??s.definition.description??'',value_type:s.type,choices:s.enumValues??s.definition.items?.values??(Array.isArray(s.ui?.options)?s.ui.options.filter(o=>o.value!==undefined).map(o=>s.type==='number'?Number(o.value):o.value):[]),default:s.default,effective:s.get(settings),saved:getSaved(settings,s),provenance:s.provenance(settings),credential:s.isCredential,protocol_default:s.definition.protocolDefault??[]}));
   settings.cancelPendingSaves();
   process.stdout.write(JSON.stringify(result));
 }
} catch { process.stderr.write('Native settings validation or persistence failed.'); process.exitCode=1; }
"#;

#[cfg(test)]
mod secret_classification_tests {
    use super::*;
    #[test]
    fn credential_separators_do_not_allow_opaque_values_to_replicate() {
        for key in ["api_key", "api-key", "private_key", "private-key", "api.key", "provider.Api_Key"] {
            assert!(sensitive_key(key));
            let value = serde_json::json!({key: "opaque-test-value"});
            assert!(contains_sensitive(&value));
            assert!(!portable_value("future-setting", &value));
        }
        assert!(!sensitive_key("goal.token_budget"));
        assert!(portable_value("goal.token_budget", &serde_json::json!(1000)));
    }
}
