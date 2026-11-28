//! Opt-in authored content has its own signed document and causal namespace. Receiving a
//! snapshot never writes native files; each target must explicitly accept every revision.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use base64::Engine;
use ed25519_dalek::{Signature, Signer, VerifyingKey};
use noli_ui_api::NativeResourceKind;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use crate::native_resources::{MAX_RESOURCE_BYTES, NativeResourceStore};
use crate::native_settings::NativeSettingsStore;
use crate::native_sync::{NativeSyncIdentity, NativeSyncState, OperationId};

pub type Result<T, E = String> = std::result::Result<T, E>;
pub const MAX_CONTENT_OPERATIONS: usize = 1024;
pub const MAX_CONTENT_ENVELOPE_BYTES: usize = 16 * 1024 * 1024;
const DOMAIN: &str = "noli.portable-authored-content.v1";
const ELIGIBLE: &[&str] = &["agents", "skills", "rules", "commands", "prompts", "context", "watchdog", "themes", "keybindings"];
const EXCLUDED: &[&str] = &["models", "hooks", "tools", "extensions", "plugins", "marketplaces", "mcp", "lsp", "dap", "environment"];

struct BoundedEncoding { bytes: usize, limit: usize }
impl std::io::Write for BoundedEncoding {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes = self.bytes.checked_add(bytes.len()).ok_or_else(|| std::io::Error::other("Content encoding limit"))?;
        if self.bytes > self.limit { return Err(std::io::Error::other("Content encoding limit")); } Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn encoded_within<T: Serialize>(value: &T, limit: usize) -> bool {
    serde_json::to_writer(BoundedEncoding { bytes: 0, limit }, value).is_ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ContentValue { File { content: String, digest: String }, Tombstone }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeContentOperation {
    pub id: OperationId,
    pub group_id: String,
    pub profile_id: String,
    // Strings deliberately preserve future/unsupported kinds without materializing them.
    pub kind: String,
    pub path: String,
    pub value: ContentValue,
    pub context: BTreeSet<OperationId>,
    pub signature: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeContentEnvelope {
    pub protocol: u32,
    pub group_id: String,
    pub sender: NativeSyncIdentity,
    pub operations: Vec<NativeContentOperation>,
}
#[derive(Clone, Serialize, Deserialize)]
struct AcceptedContent { id: OperationId, revision: Option<String> }
#[derive(Clone, Serialize, Deserialize)]
pub struct NativeContentState {
    format: u32,
    instance_id: String,
    sequence: u64,
    revision: String,
    operations: BTreeMap<String, NativeContentOperation>,
    // Local acceptance never enters a transport envelope.
    accepted: BTreeMap<String, AcceptedContent>,
    errors: BTreeMap<String, String>,
}
impl std::fmt::Debug for NativeContentState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeContentState").field("format", &self.format).field("instance_id", &self.instance_id)
            .field("sequence", &self.sequence).field("revision", &self.revision).field("operation_count", &self.operations.len())
            .field("accepted_count", &self.accepted.len()).field("error_count", &self.errors.len()).finish()
    }
}

fn revision() -> String { uuid::Uuid::now_v7().to_string() }
fn op_key(id: &OperationId) -> String { format!("{}:{}", id.author, id.sequence) }
fn key(profile: &str, kind: &str, path: &str) -> String {
    // Length-prefixed identities avoid ambiguous profile/path concatenation.
    format!("{}:{profile}{}:{kind}{path}", profile.len(), kind.len())
}
fn identifier(s: &str) -> bool { !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) }
fn kind_name(kind: &NativeResourceKind) -> Result<String> { serde_json::to_value(kind).ok().and_then(|v| v.as_str().map(str::to_owned)).ok_or_else(|| "Unsupported native content kind.".into()) }
fn decode_kind(kind: &str) -> Result<NativeResourceKind> { serde_json::from_value(json!(kind)).map_err(|_| "This content kind is unsupported on this machine; it remains pending.".into()) }
fn digest(content: &str) -> String { format!("{:x}", Sha256::digest(content.as_bytes())) }
fn b64(bytes: &[u8]) -> String { base64::engine::general_purpose::STANDARD.encode(bytes) }
fn unb64(text: &str) -> Result<Vec<u8>> { base64::engine::general_purpose::STANDARD.decode(text).map_err(|_| "Invalid content signature or identity.".into()) }
fn signable(op: &NativeContentOperation) -> Result<Vec<u8>> {
    serde_json::to_vec(&(DOMAIN, &op.id, &op.group_id, &op.profile_id, &op.kind, &op.path, &op.value, &op.context)).map_err(|_| "Cannot encode authored content operation.".into())
}
fn safe_path(path: &str) -> bool {
    path.len() <= 1024 && matches!(path.split('/').next(), Some("agent" | "config" | "data"))
        && path.split('/').count() >= 2 && path.split('/').all(|p| !p.is_empty() && p != "." && p != ".." && !p.starts_with('.') && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
}
fn forbidden_key(key: &str) -> bool {
    let normalized: String = key.chars().filter(|c| c.is_ascii_alphanumeric()).flat_map(char::to_lowercase).collect();
    crate::native_schema::sensitive_key(key) || crate::native_schema::sensitive_key(&normalized) || ["command", "args", "cwd", "url", "endpoint", "host", "port", "path", "paths", "directory", "directories", "import", "imports", "include", "includes", "source", "sources", "scripts", "bin", "main", "exports", "executable", "shell", "interpreter", "requires", "env", "environment"].contains(&normalized.as_str())
}
fn safe_structured(value: &Value) -> bool {
    match value {
        Value::Object(values) => values.iter().all(|(key, value)| !forbidden_key(key) && safe_structured(value)),
        Value::Array(values) => values.iter().all(safe_structured),
        Value::String(text) => safe_text(text),
        _ => true,
    }
}
fn safe_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if text.contains('\0') || text.contains('\\') || text.contains("${") || text.contains("$(") || text.split("```").any(|part| part.contains('`'))
        || lower.contains("://") || lower.contains("localhost") || lower.contains("127.0.0.1") || lower.contains("::1")
        || lower.contains("-----begin ") || lower.contains("bearer ")
        || lower.contains("github_pat_") || lower.contains("xoxb-") || lower.contains("akia") || lower.contains("eyj")
        || lower.contains("!include") || lower.contains("!import") || lower.contains("{% include") || lower.contains("{% import")
        || lower.contains("{{") || lower.contains("<script") || lower.contains("javascript:") || lower.contains("data:")
        || lower.contains("](") || lower.contains("![") || lower.contains("@import") { return false; }
    for token in text.split_whitespace() {
        let token = token.trim_matches(|c: char| matches!(c, '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '`'));
        if token.starts_with('/') || token.starts_with('~') || token.starts_with("./") || token.starts_with("../")
            || token.len() > 2 && token.as_bytes()[1] == b':' && token.as_bytes()[0].is_ascii_alphabetic()
            || token.starts_with("--") && token != "---" || token.contains('@') || token.contains('/')
            || token.to_ascii_lowercase().starts_with("sk-") || token.to_ascii_lowercase().starts_with("ghp_") { return false; }
        // Refuse unstructured credential-like high-entropy literals before computing any digest.
        if token.len() >= 32 && token.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'/' | b'='))
            && token.bytes().any(|b| b.is_ascii_uppercase()) && token.bytes().any(|b| b.is_ascii_lowercase()) && token.bytes().any(|b| b.is_ascii_digit()) { return false; }
    }
    // Inspect lexical mapping keys, including JSON-style flow YAML/frontmatter, before hashing.
    let bytes = text.as_bytes();
    for index in 0..bytes.len() {
        if !matches!(bytes[index], b':' | b'=') { continue; }
        let mut end = index;
        while end > 0 && matches!(bytes[end - 1], b' ' | b'\t' | b'\'' | b'"') { end -= 1; }
        let mut start = end;
        while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || matches!(bytes[start - 1], b'_' | b'-' | b'.')) { start -= 1; }
        if start < end && forbidden_key(&text[start..end]) { return false; }
    }
    for line in text.lines() {
        let line = line.trim();
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("#!") || lower.starts_with("import ") || lower.starts_with("export ") || lower.starts_with("require(")
            || lower.starts_with("$ ") || ["curl ", "wget ", "ssh ", "bash ", "sh ", "python ", "python3 ", "node ", "bun ", "npm ", "npx ", "sudo ", "rm ", "exec ", "eval "].iter().any(|prefix| lower.starts_with(prefix)) { return false; }
        if let Some(language) = lower.strip_prefix("```")
            && !["", "text", "markdown", "md", "json", "yaml", "yml"].contains(&language.trim()) { return false; }
        if let Some((key, _)) = line.split_once(':').or_else(|| line.split_once('=')) {
            let key = key.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '"' | '\''));
            if forbidden_key(key) { return false; }
        }
    }
    true
}
/// Narrow inert authored registry. This is separate from ordinary setting-key portability.
/// Native target parsing must additionally succeed before publishing or accepting.
pub fn validate_portable_content(kind: &str, path: &str, content: &str) -> Result<()> {
    if content.len() > MAX_RESOURCE_BYTES { return Err("Authored content exceeds the 1 MiB file limit.".into()); }
    if !safe_path(path) { return Err("Authored content requires a portable private native file identity.".into()); }
    let package_spec = kind == "skills" && path.ends_with("/package.json");
    if !ELIGIBLE.contains(&kind) { return Err("This native content requires machine-local trust and cannot synchronize.".into()); }
    let supported = match kind {
        "agents" | "commands" | "prompts" | "context" => path.ends_with(".md"),
        "skills" => path.ends_with(".md") || path.ends_with(".txt") || package_spec,
        "rules" => path.ends_with(".md") || path.ends_with(".mdc"),
        "watchdog" => path.ends_with(".md") || path.ends_with(".yaml") || path.ends_with(".yml"),
        "themes" => path.ends_with(".json"),
        "keybindings" => path.ends_with(".json") || path.ends_with(".yaml") || path.ends_with(".yml"),
        _ => false,
    };
    if !supported || !safe_text(content) { return Err("Content contains executable assets, secret literals or machine-local references; it stays local.".into()); }
    if path.ends_with(".json") {
        let value: Value = serde_json::from_str(content).map_err(|_| "Portable declarative content must be valid JSON.".to_string())?;
        if !safe_structured(&value) { return Err("Declarative content contains nonportable fields.".into()); }
        if package_spec {
            let fields = value.as_object().ok_or("Package specification must be a declarative object.")?;
            if !fields.keys().all(|key| ["name", "version", "description", "license", "dependencies", "peerDependencies", "optionalDependencies"].contains(&key.as_str())) { return Err("Only inert declarative package specifications can synchronize.".into()); }
            for field in ["dependencies", "peerDependencies", "optionalDependencies"] {
                if let Some(deps) = fields.get(field) {
                    let deps = deps.as_object().ok_or("Package dependencies must be declarative registry versions.")?;
                    if !deps.iter().all(|(name, version)| name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) && version.as_str().is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'^' | b'~' | b'*' | b'>' | b'<' | b'=' | b' ' | b'|' | b'-')))) { return Err("Package references must be inert registry version declarations, not files or executable endpoints.".into()); }
                }
            }
        }
    }
    // YAML/frontmatter aliases, tagged values and templates cannot smuggle expanded references.
    if content.lines().any(|line| { let line = line.trim(); line.starts_with('!') || line.starts_with('&') || line.starts_with('*') && !line.starts_with("* ") || line.contains(": &") || line.contains(": *") || line.contains(": !") }) { return Err("Portable authored content cannot use reference expansion or tagged values.".into()); }
    Ok(())
}

impl NativeContentState {
    pub fn new(instance_id: String) -> Self { Self { format: 1, instance_id, sequence: 0, revision: revision(), operations: BTreeMap::new(), accepted: BTreeMap::new(), errors: BTreeMap::new() } }
    pub fn candidates(&self, profile: &str, kind: &str, path: &str) -> Vec<&NativeContentOperation> {
        let values: Vec<_> = self.operations.values().filter(|op| op.profile_id == profile && op.kind == kind && op.path == path).collect();
        let mut active: Vec<_> = values.iter().copied().filter(|op| !values.iter().any(|other| other.context.contains(&op.id))).collect();
        active.sort_by(|a, b| a.id.cmp(&b.id)); active
    }
    fn check_bounds(&self) -> Result<()> {
        if self.operations.len() > MAX_CONTENT_OPERATIONS || !encoded_within(&self.operations, MAX_CONTENT_ENVELOPE_BYTES - 4096) { return Err("Authored content history exceeds the bounded document limit.".into()); } Ok(())
    }
    pub fn append(&mut self, sync: &NativeSyncState, profile: &str, kind: &str, path: &str, value: ContentValue) -> Result<OperationId> {
        if self.instance_id != sync.instance_id || !identifier(profile) || !identifier(kind) || !safe_path(path) { return Err("Invalid portable content identity.".into()); }
        if !ELIGIBLE.contains(&kind) { return Err("This native domain requires machine-local trust.".into()); }
        if let ContentValue::File { content, digest: hash } = &value { validate_portable_content(kind, path, content)?; if digest(content) != *hash { return Err("Authored content digest mismatch.".into()); } }
        let sequence = self.sequence.checked_add(1).ok_or("Content sequence exhausted.")?;
        let id = OperationId { author: self.instance_id.clone(), sequence };
        let mut op = NativeContentOperation { id: id.clone(), group_id: sync.group_id.clone().ok_or("Authorize a synchronization group before publishing authored content.")?, profile_id: profile.into(), kind: kind.into(), path: path.into(), value, context: self.operations.values().map(|op| op.id.clone()).collect(), signature: String::new() };
        op.signature = b64(&sync.signer()?.sign(&signable(&op)?).to_bytes());
        let mut next = self.clone(); next.sequence = sequence; next.operations.insert(op_key(&id), op); next.revision = revision(); next.errors.remove(&key(profile, kind, path)); next.check_bounds()?; *self = next; Ok(id)
    }
    pub fn publish(&mut self, sync: &NativeSyncState, profile: &str, kind: &str, path: &str, content: String) -> Result<OperationId> {
        validate_portable_content(kind, path, &content)?;
        let hash = digest(&content); self.append(sync, profile, kind, path, ContentValue::File { content, digest: hash })
    }
    pub fn encode_for(&self, sync: &NativeSyncState, peer: &str) -> Result<NativeContentEnvelope> {
        sync.check_peer(peer)?; self.check_bounds()?;
        let envelope = NativeContentEnvelope { protocol: 1, group_id: sync.group_id.clone().ok_or("No synchronization group.")?, sender: sync.identity()?, operations: self.operations.values().cloned().collect() };
        if !encoded_within(&envelope, MAX_CONTENT_ENVELOPE_BYTES) { return Err("Authored content envelope exceeds the transport limit.".into()); } Ok(envelope)
    }
    pub fn merge_from(&mut self, sync: &NativeSyncState, peer: &str, envelope: NativeContentEnvelope) -> Result<BTreeSet<String>> {
        let transport = sync.check_peer(peer)?;
        if envelope.protocol != 1 || envelope.sender != transport.identity || envelope.group_id != transport.group_id { return Err("Content synchronization identity/group mismatch.".into()); }
        if envelope.operations.len() > MAX_CONTENT_OPERATIONS || !encoded_within(&envelope, MAX_CONTENT_ENVELOPE_BYTES) { return Err("Content synchronization envelope exceeds the bounded limit.".into()); }
        // Known operations are compared first and skip payload scanning, digests
        // and signature checks; their content and ancestry were proven on admission.
        let mut added: BTreeMap<String, NativeContentOperation> = BTreeMap::new(); let local = sync.identity()?;
        for op in envelope.operations {
            if op.group_id != transport.group_id || op.id.sequence == 0 || !identifier(&op.id.author) || !identifier(&op.profile_id) || !identifier(&op.kind) || !safe_path(&op.path) || op.context.contains(&op.id) || op.context.len() > MAX_CONTENT_OPERATIONS || op.signature.len() > 128 { return Err("Invalid causal content operation.".into()); }
            let id = op_key(&op.id);
            if let Some(old) = self.operations.get(&id).or_else(|| added.get(&id)) { if signable(old)? != signable(&op)? || old.signature != op.signature { return Err("Content author reused a causal operation identity.".into()); } continue; }
            if let ContentValue::File { content, digest: hash } = &op.value {
                // Unsupported *inert text* remains visible, but unsafe text is never stored/hashed.
                if !safe_text(content) || content.len() > MAX_RESOURCE_BYTES { return Err("Unsafe authored content payload rejected.".into()); }
                if op.path.ends_with(".json") && !serde_json::from_str::<Value>(content).is_ok_and(|value| safe_structured(&value)) { return Err("Unsafe or invalid declarative authored content rejected.".into()); }
                if ELIGIBLE.contains(&op.kind.as_str()) { validate_portable_content(&op.kind, &op.path, content)?; }
                if digest(content) != *hash { return Err("Content digest mismatch.".into()); }
            }
            // An original author needs a direct local grant; forwarding grants are not delegation.
            let author = if op.id.author == sync.instance_id { if op.id.sequence > self.sequence { return Err("Unknown operation claims the local content identity.".into()); } &local } else { &sync.grants.values().find(|g| !g.revoked && g.group_id == transport.group_id && g.identity.instance_id == op.id.author).ok_or("Forwarded content author is not an authorized member.")?.identity };
            let bytes: [u8; 32] = unb64(&author.public_key)?.try_into().map_err(|_| "Invalid content author key.".to_string())?;
            let verifier = VerifyingKey::from_bytes(&bytes).map_err(|_| "Invalid content author key.".to_string())?;
            let signature = Signature::from_slice(&unb64(&op.signature)?).map_err(|_| "Invalid content operation signature.".to_string())?;
            verifier.verify_strict(&signable(&op)?, &signature).map_err(|_| "Content signature rejected.".to_string())?;
            added.insert(id, op);
        }
        for op in added.values() {
            for id in &op.context {
                let key = op_key(id);
                let ancestor = self.operations.get(&key).or_else(|| added.get(&key)).ok_or("Incomplete causal content snapshot.")?;
                if ancestor.context.contains(&op.id) || !ancestor.context.is_subset(&op.context) { return Err("Invalid causal content ancestry.".into()); }
            }
            if op.id.sequence > 1 && !op.context.contains(&OperationId { author: op.id.author.clone(), sequence: op.id.sequence - 1 }) { return Err("Missing content author causal predecessor.".into()); }
        }
        if added.is_empty() { return Ok(BTreeSet::new()); }
        let profiles = added.values().map(|op| op.profile_id.clone()).collect();
        let mut next = self.clone(); next.operations.extend(added);
        next.check_bounds()?; next.revision = revision(); *self = next; Ok(profiles)
    }
    pub fn status(&self, profile: &str) -> Value {
        let identities: BTreeSet<_> = self.operations.values().filter(|op| op.profile_id == profile).map(|op| (op.kind.clone(), op.path.clone())).collect();
        let items: Vec<_> = identities.into_iter().map(|(kind, path)| {
            let id = key(profile, &kind, &path); let candidates = self.candidates(profile, &kind, &path); let accepted = self.accepted.get(&id);
            let supported = ELIGIBLE.contains(&kind.as_str()) && decode_kind(&kind).is_ok();
            let error = self.errors.get(&id).cloned().or_else(|| (!supported).then(|| "Unsupported content requires explicit machine-local trust and remains pending.".into()));
            let status = if !supported { "unsupported" } else if candidates.len() > 1 { "conflict" } else if error.is_none() && candidates.first().is_some_and(|op| accepted.is_some_and(|a| a.id == op.id)) { "accepted" } else { "pending" };
            json!({"kind":kind,"path":path,"status":status,"accepted_revision":accepted.and_then(|a| a.revision.clone()),"accepted":accepted.map(|a| &a.id),"error":error,"local_revision":null,"local_error":"Native target status unavailable; inspect the target before accepting.","candidates":candidates.iter().map(|op| match &op.value { ContentValue::File { content, digest } => json!({"author":op.id.author,"sequence":op.id.sequence,"digest":digest,"tombstone":false,"content":content}), ContentValue::Tombstone => json!({"author":op.id.author,"sequence":op.id.sequence,"digest":null,"tombstone":true,"content":null}) }).collect::<Vec<_>>()})
        }).collect();
        json!({"profile":profile,"revision":self.revision,"opt_in":true,"eligible_kinds":ELIGIBLE,"excluded":EXCLUDED.iter().map(|kind| json!({"kind":kind,"reason":"Requires explicit machine-local trust; not portable content synchronization."})).collect::<Vec<_>>(),"items":items})
    }
}

pub(crate) struct NativeContentStore {
    path: PathBuf,
    pub(crate) state: std::sync::Arc<tokio::sync::Mutex<NativeContentState>>,
    #[cfg(any(test, feature = "snapshot-profile"))]
    pub(crate) persist_fault: std::sync::atomic::AtomicU8,
}
impl NativeContentStore {
    pub(crate) fn open(dir: &Path, instance: &str) -> Result<Self> {
        let path = dir.join("content.json");
        let state = match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.is_file() || !noli_platform::fs::is_private_with_metadata(&path, &meta).unwrap_or(false) || meta.len() > (MAX_CONTENT_ENVELOPE_BYTES + 1024 * 1024) as u64 { return Err("Content state must be a bounded private regular file.".into()); }
                let bytes = noli_platform::fs::read(&path).map_err(|_| "Cannot read private content state.")?;
                let state: NativeContentState = serde_json::from_slice(&bytes).map_err(|_| "Private content state is corrupt; it was not replaced.")?;
                if state.format != 1 || state.instance_id != instance { return Err("Content state identity or format mismatch.".into()); } state.check_bounds()?; state
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => { let state = NativeContentState::new(instance.into()); persist(&path, &state)?; state }
            Err(_) => return Err("Cannot inspect private content state.".into()),
        };
        Ok(Self {
            path,
            state: std::sync::Arc::new(tokio::sync::Mutex::new(state)),
            #[cfg(any(test, feature = "snapshot-profile"))]
            persist_fault: std::sync::atomic::AtomicU8::new(0),
        })
    }
    fn take_persist_fault(&self) -> u8 {
        #[cfg(any(test, feature = "snapshot-profile"))]
        { self.persist_fault.swap(0, std::sync::atomic::Ordering::SeqCst) }
        #[cfg(not(any(test, feature = "snapshot-profile")))]
        { 0 }
    }
    #[cfg(test)]
    fn commit(&self, guard: &mut NativeContentState, next: NativeContentState) -> Result<()> {
        Self::commit_to(&self.path, guard, next, self.take_persist_fault())
    }
    fn commit_to(path: &Path, guard: &mut NativeContentState, next: NativeContentState, fault: u8) -> Result<()> {
        if fault == 1 { return Err("Cannot persist private content state.".into()); }
        let result = persist(path, &next);
        let result = if result.is_ok() && fault == 2 {
            Err("Content state replaced but directory durability could not be confirmed.".into())
        } else { result };
        if result.is_ok() { *guard = next; } else if let Ok(bytes) = noli_platform::fs::read(path) && let Ok(committed) = serde_json::from_slice(&bytes) { *guard = committed; } result
    }
}
fn persist(path: &Path, state: &NativeContentState) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path) && (!meta.is_file() || !noli_platform::fs::is_private_with_metadata(path, &meta).unwrap_or(false)) { return Err("Private content state was replaced by an unsafe file.".into()); }
    let bytes = serde_json::to_vec(state).map_err(|_| "Cannot encode private content state.")?;
    crate::paths::write_atomic(path, &bytes, 0o600).map_err(|_| "Cannot persist private content state.")?;
    noli_platform::fs::sync_dir(path.parent().ok_or("Missing content directory.")?).map_err(|_| "Content state replaced but directory durability could not be confirmed.".into())
}

impl NativeSettingsStore {
    /// Membership remains pinned only through the short durable commit, never SDK I/O.
    async fn commit_content_async(&self, settings: tokio::sync::OwnedMutexGuard<crate::native_settings::State>, mut guard: tokio::sync::OwnedMutexGuard<NativeContentState>, next: NativeContentState) -> Result<()> {
        let path = self.content.path.clone();
        let fault = self.content.take_persist_fault();
        let updates = self.replication_sender();
        tokio::task::spawn_blocking(move || {
            let _settings = settings;
            let before = guard.operations.len();
            let result = NativeContentStore::commit_to(&path, &mut guard, next, fault);
            if guard.operations.len() != before { updates.send_modify(|revision| *revision = revision.wrapping_add(1)); }
            result
        }).await.map_err(|_| "Native content persistence worker stopped.".to_string())?
    }
    #[cfg(test)]
    fn commit_content(&self, guard: &mut NativeContentState, next: NativeContentState) -> Result<()> {
        // Operations are immutable and append-only. Their count is an O(1)
        // operation revision; the UI revision also includes local receipts/errors.
        let before = guard.operations.len();
        let result = self.content.commit(guard, next);
        // A replacement can be visible despite a directory-fsync error. Wake
        // consumers of the adopted operations without hiding that error.
        if guard.operations.len() != before { self.notify_replication_changed(); }
        result
    }
    pub async fn content_status(&self, profile: &str) -> Result<Value> {
        let settings = self.state.clone().lock_owned().await;
        let scope = crate::native_settings::sync_scope(&settings, profile).to_owned();drop(settings);
        let state = self.content.state.clone().lock_owned().await;
        let mut result = state.status(&scope); result["profile"] = profile.into();
        if scope != profile {
            let legacy = state.status(profile);
            if let (Some(items), Some(old)) = (result["items"].as_array_mut(), legacy["items"].as_array()) {
                for item in old { if !items.iter().any(|new| new["kind"] == item["kind"] && new["path"] == item["path"]) { items.push(item.clone()); } }
            }
        }
        Ok(result)
    }
    pub async fn content_status_with_resources(&self, profile: &str, resources: &NativeResourceStore) -> Result<Value> {
        let mut result = self.content_status(profile).await?;
        if let Some(items) = result.get_mut("items").and_then(Value::as_array_mut) {
            for item in items {
                let kind = item["kind"].as_str().unwrap_or_default().to_owned(); let path = item["path"].as_str().unwrap_or_default().to_owned();
                let observed = match decode_kind(&kind) { Ok(kind) => resources.revision_optional(&kind, &path).await, Err(error) => Err(error) };
                match observed {
                    Ok(observed) => {
                        item["local_revision"] = json!(observed); item["local_error"] = Value::Null;
                        if item["status"] == "accepted" && item["local_revision"] != item["accepted_revision"] { item["status"] = json!("pending"); item["error"] = json!("Native content changed outside synchronization; inspect the local revision before accepting again."); }
                    }
                    Err(_) => { item["local_error"] = json!("Target content is unsupported, protected or unavailable; acceptance is disabled."); }
                }
                if let Ok(native_kind) = decode_kind(&kind) {
                    let previews: Vec<String> = item["candidates"].as_array().into_iter().flatten().filter_map(|v| v["content"].as_str().map(str::to_owned)).collect();
                    for content in previews {
                        if validate_portable_content(&kind, &path, &content).is_err() || resources.validate_portable(&native_kind, &path, &content).await.is_err() {
                            item["status"] = json!("unsupported"); item["error"] = json!("This revision is unsupported by the installed native target; it remains pending."); break;
                        }
                    }
                }
            }
        } Ok(result)
    }
    pub async fn encode_content_for(&self, peer: &str) -> Result<NativeContentEnvelope> {
        let settings = self.state.clone().lock_owned().await; self.content.state.clone().lock_owned().await.encode_for(&settings.sync, peer)
    }
    pub async fn merge_content_from(&self, peer: &str, envelope: NativeContentEnvelope) -> Result<BTreeSet<String>> {
        let settings = self.state.clone().lock_owned().await; let guard = self.content.state.clone().lock_owned().await; let mut next = guard.clone();
        let profiles = next.merge_from(&settings.sync, peer, envelope)?;
        if !profiles.is_empty() {
            self.commit_content_async(settings, guard, next).await?;
        }
        Ok(profiles)
    }
    /// Caller confirms and obtains this exact resource through the pinned native resource store,
    /// including authoritative native validation. A schema/global setting never calls this method.
    pub async fn content_publish(&self, profile: &str, kind: NativeResourceKind, path: impl AsRef<str>, content: String, resource_revision: &str) -> Result<Value> {
        let path=path.as_ref(); let kind = kind_name(&kind)?; validate_portable_content(&kind, path, &content)?;
        if digest(&content) != resource_revision { return Err("Native content revision changed; refresh before publishing.".into()); }
        let settings = self.state.clone().lock_owned().await; let guard = self.content.state.clone().lock_owned().await; let mut next = guard.clone();
        let scope = crate::native_settings::sync_scope(&settings, profile);
        next.publish(&settings.sync, scope, &kind, path, content)?; self.commit_content_async(settings, guard, next).await?; self.content_status(profile).await
    }
    pub async fn content_resolve(&self, profile: &str, kind: NativeResourceKind, path: impl AsRef<str>, author: impl AsRef<str>, sequence: u64, confirmed: bool) -> Result<Value> {
        if !confirmed { return Err("Resolving authored content requires explicit confirmation.".into()); }
        let path=path.as_ref(); let author=author.as_ref(); let kind = kind_name(&kind)?; let settings = self.state.clone().lock_owned().await; let guard = self.content.state.clone().lock_owned().await;
        let shared = crate::native_settings::sync_scope(&settings, profile);
        let candidate_scope = if guard.candidates(shared, &kind, path).iter().any(|op| op.id.author == author && op.id.sequence == sequence) { shared } else { profile };
        let candidate = guard.candidates(candidate_scope, &kind, path).into_iter().find(|op| op.id.author == author && op.id.sequence == sequence).ok_or("This content candidate changed; refresh before resolving.")?;
        if candidate.id.author != settings.sync.instance_id && !settings.sync.grants.values().any(|g| !g.revoked && Some(&g.group_id) == settings.sync.group_id.as_ref() && g.identity.instance_id == candidate.id.author) { return Err("A revoked or unauthorized author's content cannot be republished as a resolution.".into()); }
        let selected = candidate.value.clone();
        let mut next = guard.clone(); next.append(&settings.sync, shared, &kind, path, selected)?; self.commit_content_async(settings, guard, next).await?; self.content_status(profile).await
    }
    pub async fn content_remove(&self, profile: &str, kind: NativeResourceKind, path: impl AsRef<str>, confirmed: bool) -> Result<Value> {
        if !confirmed { return Err("Publishing a content tombstone requires explicit confirmation.".into()); }
        let path=path.as_ref(); let kind = kind_name(&kind)?; let settings = self.state.clone().lock_owned().await; let guard = self.content.state.clone().lock_owned().await;
        let scope = crate::native_settings::sync_scope(&settings, profile);
        if guard.candidates(scope, &kind, path).is_empty() && guard.candidates(profile, &kind, path).is_empty() { return Err("Only explicitly published authored content can receive a tombstone.".into()); }
        let mut next = guard.clone(); next.append(&settings.sync, scope, &kind, path, ContentValue::Tombstone)?; self.commit_content_async(settings, guard, next).await?; self.content_status(profile).await
    }
    #[allow(clippy::too_many_arguments)] // Mirrors the reviewed candidate and native resource write contract.
    pub async fn content_accept(&self, profile: &str, resources: &NativeResourceStore, kind: NativeResourceKind, path: impl AsRef<str>, author: &str, sequence: u64, expected: Option<&str>, confirmed: bool) -> Result<Value> {
        if !confirmed { return Err("Each target content revision requires explicit local confirmation.".into()); }
        // Snapshot membership and the reviewed operation; no state lock spans SDK I/O.
        let path=path.as_ref(); let settings = self.state.clone().lock_owned().await; let guard = self.content.state.clone().lock_owned().await; let name = kind_name(&kind)?;
        let shared = crate::native_settings::sync_scope(&settings, profile);
        let candidate_scope = if guard.candidates(shared, &name, path).iter().any(|op| op.id.author == author && op.id.sequence == sequence) { shared } else { profile };
        let candidates = guard.candidates(candidate_scope, &name, path);
        if candidates.len() != 1 { return Err("Resolve the content conflict before accepting a native revision.".into()); }
        if candidates[0].id.author != author || candidates[0].id.sequence != sequence { return Err("This content candidate changed; refresh before accepting.".into()); }
        let op = (*candidates[0]).clone(); let identity = key(candidate_scope, &name, path);
        if !ELIGIBLE.contains(&name.as_str()) { return Err("This content requires machine-local trust and remains pending.".into()); }
        if op.id.author != settings.sync.instance_id && !settings.sync.grants.values().any(|g| !g.revoked && Some(&g.group_id) == settings.sync.group_id.as_ref() && g.identity.instance_id == op.id.author) { return Err("The content author is revoked or no longer directly authorized; it remains pending.".into()); }
        let settings_epoch=settings.epoch;let content_revision=guard.revision.clone();
        drop(guard);drop(settings);
        let application = async {
            let observed = resources.revision_optional(&kind, path).await?;
            if observed.as_deref() != expected { return Err("Native content changed; refresh before accepting.".to_string()); }
            match &op.value {
                ContentValue::File { content, digest: hash } => {
                    validate_portable_content(&name, path, content)?; resources.validate_portable(&kind, path, content).await?;
                    self.check_content_epoch(settings_epoch,&content_revision).await?;
                    let written = resources.write(kind.clone(), path, content, expected, false).await?;
                    if written.revision != *hash { return Err("Native content materialization returned an unexpected revision.".into()); } Ok(Some(written.revision))
                }
                ContentValue::Tombstone => { self.check_content_epoch(settings_epoch,&content_revision).await?; if let Some(observed) = observed { resources.remove(kind.clone(), path, &observed, confirmed).await?; } Ok(None) }
            }
        }.await;
        let settings=self.state.clone().lock_owned().await;
        let guard=self.content.state.clone().lock_owned().await;
        if settings.epoch!=settings_epoch || guard.revision!=content_revision { return Err("Settings or content changed; refresh before saving.".into()); }
        let mut next = guard.clone(); next.revision = revision();
        match application {
            Ok(revision) => {
                let accepted = AcceptedContent { id: op.id, revision };
                next.accepted.insert(identity.clone(), accepted);
                next.errors.remove(&identity);
                self.commit_content_async(settings, guard, next).await?;
                self.content_status(profile).await
            }
            Err(_) => { next.errors.insert(identity, "Native target validation, revision check or persistence failed; inspect current native state before retrying this pending revision.".into()); self.commit_content_async(settings, guard, next).await?; Err("Native target content could not be accepted; refresh target status and inspect the pending diagnostics.".into()) }
        }
    }
    async fn check_content_epoch(&self,epoch:u64,revision:&str)->Result<()> {
        let settings=self.state.lock().await;
        let content=self.content.state.lock().await;
        if settings.epoch!=epoch || content.revision!=revision { return Err("Settings or content changed; refresh before saving.".into()); }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn signed_unknown_kind_is_retained_pending_without_target_materialization() {
        let mut author = NativeSyncState::new("author-a".into()).expect("identity");
        let mut target = NativeSyncState::new("author-b".into()).expect("identity");
        author.authorize("mesh-b".into(), target.identity().expect("identity"), "group".into(), "B".into(), true).expect("grant");
        target.authorize("mesh-a".into(), author.identity().expect("identity"), "group".into(), "A".into(), true).expect("grant");
        let text = "Inert future authored instructions.";
        let mut op = NativeContentOperation { id: OperationId { author: "author-a".into(), sequence: 1 }, group_id: "group".into(), profile_id: "profile".into(), kind: "future_authored_text".into(), path: "agent/future/example.md".into(), value: ContentValue::File { content: text.into(), digest: digest(text) }, context: BTreeSet::new(), signature: String::new() };
        op.signature = b64(&author.signer().expect("signer").sign(&signable(&op).expect("encode")).to_bytes());
        let envelope = NativeContentEnvelope { protocol: 1, group_id: "group".into(), sender: author.identity().expect("identity"), operations: vec![op] };
        let mut document = NativeContentState::new("author-b".into());
        document.merge_from(&target, "mesh-a", envelope).expect("verified inert future kind retained");
        let recovered: NativeContentState = serde_json::from_slice(&serde_json::to_vec(&document).expect("persist")).expect("restart");
        let status = recovered.status("profile");
        assert_eq!(status["items"][0]["kind"], "future_authored_text");
        assert_eq!(status["items"][0]["status"], "unsupported");
        assert!(status["items"][0]["error"].is_string());
        assert!(status["items"][0]["accepted"].is_null());
        assert_eq!(recovered.encode_for(&target, "mesh-a").expect("forward inert pending").operations.len(), 1);
    }

    #[tokio::test]
    async fn content_commit_faults_notify_adopted_merge_resolve_and_remove() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().expect("scratch stores");
        let a = NativeSettingsStore::open(&dir.path().join("a"), "a".into()).expect("source");
        let b = NativeSettingsStore::open(&dir.path().join("b"), "b".into()).expect("receiver");
        a.authorize("b".into(), b.identity().await.expect("identity"), "fleet".into(), "b".into(), true).await.expect("grant");
        b.authorize("a".into(), a.identity().await.expect("identity"), "fleet".into(), "a".into(), true).await.expect("grant");
        let path = "agent/rules/fault.md";
        let text = "A portable authored rule.\n";
        a.content_publish("profile", NativeResourceKind::Rules, path, text.into(), &digest(text)).await.expect("publication");
        let mut updates = b.replication_revision();
        for fault in [1, 2] {
            b.content.persist_fault.store(fault, Ordering::SeqCst);
            let result = b.merge_content_from("a", a.encode_content_for("b").await.expect("snapshot")).await;
            assert!(result.is_err(), "the original persistence error is preserved");
            assert_eq!(updates.has_changed().expect("watch"), fault == 2);
            assert_eq!(b.content.state.lock().await.operations.len(), usize::from(fault == 2));
            updates.borrow_and_update();
        }
        assert!(b.merge_content_from("a", a.encode_content_for("b").await.expect("snapshot")).await.expect("duplicate").is_empty());
        assert!(!updates.has_changed().expect("duplicate remains quiet"));
        let mut updates = a.replication_revision();
        for fault in [1, 2] {
            a.content.persist_fault.store(fault, Ordering::SeqCst);
            assert!(a.content_resolve("profile", NativeResourceKind::Rules, path, "a", 1, true).await.is_err());
            assert_eq!(updates.has_changed().expect("resolve watch"), fault == 2);
            updates.borrow_and_update();
        }
        for fault in [1, 2] {
            a.content.persist_fault.store(fault, Ordering::SeqCst);
            assert!(a.content_remove("profile", NativeResourceKind::Rules, path, true).await.is_err());
            assert_eq!(updates.has_changed().expect("remove watch"), fault == 2);
            updates.borrow_and_update();
        }
        assert_eq!(a.content.state.lock().await.operations.len(), 3);
    }

    #[tokio::test]
    async fn content_local_receipts_and_errors_never_notify_replication() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().expect("scratch stores");
        for fault in [0, 1, 2] {
            let store = NativeSettingsStore::open(&dir.path().join(format!("node-{fault}")), "local".into()).expect("store");
            let peer = NativeSyncState::new("peer".into()).expect("identity");
            store.authorize("peer".into(), peer.identity().expect("identity"), "fleet".into(), "peer".into(), true).await.expect("grant");
            let path = "agent/rules/local.md";
            let text = "A local acceptance receipt is not envelope data.\n";
            store.content_publish("profile", NativeResourceKind::Rules, path, text.into(), &digest(text)).await.expect("publish");
            let updates = store.replication_revision();
            let mut state = store.content.state.lock().await;
            let identity = key("profile", "rules", path);
            let old_revision = state.revision.clone();
            let mut next = state.clone();
            next.revision = revision();
            next.accepted.insert(identity.clone(), AcceptedContent { id: OperationId { author: "local".into(), sequence: 1 }, revision: Some(digest(text)) });
            store.content.persist_fault.store(fault, Ordering::SeqCst);
            assert_eq!(store.commit_content(&mut state, next).is_err(), fault != 0);
            assert_eq!(state.accepted.contains_key(&identity), fault != 1);
            assert_eq!(state.revision != old_revision, fault != 1);
            assert!(!updates.has_changed().expect("local receipt is not replicated"));
            let mut next = state.clone();
            next.revision = revision();
            next.errors.insert(identity.clone(), "Local validation failed.".into());
            store.content.persist_fault.store(fault, Ordering::SeqCst);
            assert_eq!(store.commit_content(&mut state, next).is_err(), fault != 0);
            assert_eq!(state.errors.contains_key(&identity), fault != 1);
            assert!(!updates.has_changed().expect("local error is not replicated"));
        }
    }
}
