//! Opaque replay is authorized by authenticated upstream observations, not by
//! ingress connection lifetime or client-supplied canonical origin fields.
//! Durable evidence contains only domain-separated fingerprints and the exact
//! caller/provider/account/model binding. Unknown pre-upgrade history cannot be
//! imported from native session files: they contain no authenticated account
//! provenance linking their ciphertext to the Gateway attempt ledger.
use crate::caller::CallerIdentity;
use crate::canonical::{CanonicalRequest, ContentPart, ReasoningOrigin, StreamEvent};
use crate::ledger::store::GatewayStore;
use crate::provider::ProviderError;
use parking_lot::Mutex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

const CAPACITY: usize = 16_384;
const DAY_MS: i64 = 86_400_000;
pub(crate) type Fingerprint = [u8; 32];
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplayBinding {
    pub caller: Option<Fingerprint>,
    pub origin: ReasoningOrigin,
}
/// One stored fingerprint: `binding` is `None` for a collision tombstone.
#[derive(Debug, Clone)]
pub(crate) struct StoredBinding {
    pub binding: Option<ReplayBinding>,
    pub created_ms: i64,
}
#[derive(Default)]
pub struct ReplayGuard {
    bindings: Mutex<Bindings>,
    store: Option<Arc<GatewayStore>>,
}
impl std::fmt::Debug for ReplayGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplayGuard")
            .field("durable", &self.store.is_some())
            .finish_non_exhaustive()
    }
}
#[derive(Default)]
struct Bindings {
    values: HashMap<Fingerprint, StoredBinding>,
    order: VecDeque<Fingerprint>,
    revision: u64,
    refreshed_ms: i64,
}
impl Bindings {
    fn insert(&mut self, key: Fingerprint, value: StoredBinding) {
        if !self.values.contains_key(&key) {
            if self.values.len() >= CAPACITY && let Some(old) = self.order.pop_front() { self.values.remove(&old); }
            self.order.push_back(key);
        }
        self.values.insert(key, value);
    }
    /// Persistent evidence stays cached until an update or delete of stored
    /// evidence (tombstone, renewal, retention), and at most a day.
    fn current(&mut self, revision: u64, now: i64) {
        if self.revision != revision || now.saturating_sub(self.refreshed_ms) > DAY_MS {
            self.values.clear(); self.order.clear();
            self.revision = revision; self.refreshed_ms = now;
        }
    }
}
struct Claim {
    key: Fingerprint,
    supplied: Option<ReasoningOrigin>,
    /// Unrecorded evidence is skipped instead of rejected: old visible message
    /// IDs, and vendor signatures without an origin stamp, which may predate
    /// durable provenance. Skipped signatures are never replayed. Opaque
    /// reasoning items never receive this exemption.
    optional: bool,
    /// Visible item IDs carry no replay authority, so a row bound to another
    /// caller is treated as unrecorded. Every other claim rejects it.
    visible: bool,
}
fn fingerprint(kind: u8, value: &str) -> Fingerprint {
    let mut hash = Sha256::new();
    hash.update([kind]);
    hash.update(value.as_bytes());
    hash.finalize().into()
}
fn pair_fingerprint(id: &str, cipher: &str) -> Fingerprint {
    let mut hash = Sha256::new();
    hash.update([3]);
    hash.update((id.len() as u64).to_be_bytes());
    hash.update(id.as_bytes());
    hash.update(cipher.as_bytes());
    hash.finalize().into()
}
/// Token limits and expiry are renewable authorization, not caller identity.
/// Machine plus the complete authenticated caller kind survive token rotation
/// without allowing another thread/binding/native session to borrow history.
pub(crate) fn caller_fingerprint(caller: &CallerIdentity) -> Fingerprint {
    fn field(hash: &mut Sha256, value: &str) {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    fn identity(hash: &mut Sha256, caller: &CallerIdentity) {
        use crate::caller::{CallerKind, Component};
        field(hash, caller.machine.as_str());
        match &caller.kind {
            CallerKind::ManagedSession { thread_id, binding_id, native_session_id } => {
                hash.update([0]);
                field(hash, thread_id); field(hash, binding_id); field(hash, native_session_id);
            }
            CallerKind::Background { component, task_id } => {
                hash.update([1]);
                match component {
                    Component::ThreadTitle => hash.update([0]),
                    Component::CommitMessage => hash.update([1]),
                    Component::Other(name) => { hash.update([2]); field(hash, name); }
                }
                field(hash, task_id);
            }
            CallerKind::Remote { peer, origin } => {
                hash.update([2]); field(hash, peer.as_str()); identity(hash, origin);
            }
        }
    }
    let mut hash = Sha256::new();
    hash.update(b"noli:reasoning-caller:v1");
    identity(&mut hash, caller);
    hash.finalize().into()
}
fn storage_error() -> ProviderError {
    ProviderError::Transport("reasoning provenance persistence unavailable".into())
}
fn unknown() -> ProviderError {
    ProviderError::Unsupported(
        "opaque reasoning: incompatible or unknown authenticated origin (caller/provider/account/model); pre-upgrade history requires trusted provenance".into(),
    )
}
impl ReplayGuard {
    pub(crate) fn persistent(store: Arc<GatewayStore>) -> Self {
        Self { store: Some(store), ..Self::default() }
    }
    /// Whether an official client composes `account`'s requests, from the
    /// store's in-memory account cache. `None` without a store or once removed.
    pub(crate) fn official_client(&self, account: &crate::ids::AccountId) -> Option<bool> {
        self.store.as_ref()?.account_official_client(account)
    }
    /// Verified positive evidence for every key, without a database read.
    fn cached(&self, store: &GatewayStore, keys: &[Fingerprint]) -> (u64, Option<Vec<Option<StoredBinding>>>) {
        let revision = store.reasoning_revision();
        let mut bindings = self.bindings.lock();
        bindings.current(revision, crate::pricing::feed::now_ms());
        let rows = keys.iter().map(|key| bindings.values.get(key).filter(|row| row.binding.is_some()).cloned().map(Some)).collect();
        (revision, rows)
    }
    /// Caches positive rows read against an unchanged evidence revision.
    fn remember_rows(&self, store: &GatewayStore, revision: u64, keys: &[Fingerprint], rows: &[Option<StoredBinding>]) {
        let mut bindings = self.bindings.lock();
        if bindings.revision != revision || store.reasoning_revision() != revision { return; }
        for (key, row) in keys.iter().zip(rows) {
            if let Some(row) = row.as_ref().filter(|row| row.binding.is_some()) {
                bindings.insert(*key, row.clone());
            }
        }
    }
    /// Lookup for in-memory guards. Persistent guards never read SQLite on
    /// the calling thread: they are verified through [`Self::load_async`].
    fn load(&self, keys: &[Fingerprint]) -> Result<Vec<Option<StoredBinding>>, ProviderError> {
        if self.store.is_some() { return Err(storage_error()); }
        let bindings = self.bindings.lock();
        Ok(keys.iter().map(|key| bindings.values.get(key).cloned()).collect())
    }
    /// Cached positive evidence, else one read on the blocking pool.
    async fn load_async(&self, keys: &[Fingerprint]) -> Result<Vec<Option<StoredBinding>>, ProviderError> {
        let Some(store) = &self.store else { return self.load(keys) };
        let (revision, cached) = self.cached(store, keys);
        if let Some(rows) = cached { return Ok(rows); }
        let rows = store.reasoning_bindings(keys.to_vec()).await.map_err(|_| storage_error())?;
        self.remember_rows(store, revision, keys, &rows);
        Ok(rows)
    }
    fn claims(request: &CanonicalRequest, check_reference: bool) -> Result<Vec<Claim>, ProviderError> {
        let mut claims = Vec::new();
        for part in request.system.iter().chain(request.messages.iter().flat_map(|message| &message.content)) {
            Self::part_claims(part, &mut claims)?;
        }
        if check_reference {
            for protocol in request.extensions.protocols() {
                if let Some(raw) = request.extensions.get(protocol).and_then(|extension| extension.get("previous_response_id")) {
                    let id: Option<String> = raw.parse().map_err(|_| ProviderError::Decode("previous response id".into()))?;
                    if let Some(id) = id { Self::claim(2, &id, None, &mut claims)?; }
                }
            }
        }
        Ok(claims)
    }
    fn claim(kind: u8, value: &str, supplied: Option<&ReasoningOrigin>, claims: &mut Vec<Claim>) -> Result<(), ProviderError> {
        if value.is_empty() { return Err(unknown()); }
        claims.push(Claim { key: fingerprint(kind, value), supplied: supplied.cloned(), optional: false, visible: false });
        Ok(())
    }
    fn part_claims(part: &ContentPart, claims: &mut Vec<Claim>) -> Result<(), ProviderError> {
        match part {
            ContentPart::Reasoning { encrypted, signature, .. } => {
                if let Some(encrypted) = encrypted {
                    Self::claim(0, &encrypted.data, encrypted.origin.as_ref(), claims)?;
                    if let Some(id) = &encrypted.item_id {
                        Self::claim(1, id, encrypted.origin.as_ref(), claims)?;
                        claims.push(Claim { key: pair_fingerprint(id, &encrypted.data), supplied: encrypted.origin.clone(), optional: false, visible: false });
                    }
                }
                if let Some(signature) = signature {
                    Self::claim(0, &signature.value, signature.origin.as_ref(), claims)?;
                }
            }
            ContentPart::ProviderNative { raw, .. } => {
                let value: Value = raw.parse().map_err(|_| ProviderError::Decode("opaque item".into()))?;
                let opaque = matches!(value["type"].as_str(), Some("reasoning" | "compaction" | "item_reference"));
                let cipher = value.get("encrypted_content").and_then(Value::as_str);
                let id = value.get("id").and_then(Value::as_str);
                if let Some(cipher) = cipher { Self::claim(0, cipher, None, claims)?; }
                if opaque {
                    if let Some(id) = id { Self::claim(1, id, None, claims)?; }
                    else if cipher.is_none() { return Err(unknown()); }
                    if let (Some(id), Some(cipher)) = (id, cipher) {
                        claims.push(Claim { key: pair_fingerprint(id, cipher), supplied: None, optional: false, visible: false });
                    }
                }
                if !opaque && cipher.is_none()
                    && matches!(value["type"].as_str(), Some("message" | "function_call" | "function_call_output"))
                    && let Some(id) = id.filter(|id| !id.is_empty()) {
                    claims.push(Claim { key: fingerprint(1, id), supplied: None, optional: true, visible: true });
                }
            }
            ContentPart::ToolResult { content, .. } => {
                for part in content { Self::part_claims(part, claims)?; }
            }
            _ => {}
        }
        Ok(())
    }
    /// Checks every claim against stored evidence. Returns the resolved
    /// origin and whether persistent evidence is due for its daily renewal.
    fn verify(&self, claims: &[Claim], caller: Option<Fingerprint>, allow_absent: bool, rows: Vec<Option<StoredBinding>>) -> Result<(Option<ReasoningOrigin>, bool), ProviderError> {
        // Independent OpenAI-compatible providers share the Responses wire
        // protocol but not this authenticated upstream evidence. Let routing
        // choose them when nothing belongs to OpenAI; actual OpenAI dispatch
        // never enables this exemption. Poisoned/partial evidence still rejects.
        if allow_absent && rows.iter().all(Option::is_none) && claims.iter().all(|claim| claim.supplied.is_none()) { return Ok((None, false)); }
        let renew_before = crate::pricing::feed::now_ms().saturating_sub(DAY_MS);
        let mut resolved = None;
        let mut due = false;
        for (claim, row) in claims.iter().zip(rows) {
            let Some(row) = row else { if claim.optional { continue } return Err(unknown()) };
            due |= row.created_ms < renew_before;
            // A collision tombstone always rejects.
            let binding = row.binding.ok_or_else(unknown)?;
            if binding.caller != caller { if claim.visible { continue } return Err(unknown()); }
            if claim.supplied.as_ref().is_some_and(|supplied| supplied != &binding.origin)
                || resolved.as_ref().is_some_and(|origin| origin != &binding.origin)
            { return Err(unknown()); }
            resolved = Some(binding.origin);
        }
        Ok((resolved, due && self.store.is_some()))
    }
    /// Verifies claims entirely off the async worker: misses read on the
    /// blocking pool. With `wait_renewal`, a due daily renewal is awaited
    /// there too; otherwise it is ordered on the writer and commits anyway.
    async fn resolve_async(&self, claims: Vec<Claim>, caller: Option<Fingerprint>, allow_absent: bool, wait_renewal: bool) -> Result<Option<ReasoningOrigin>, ProviderError> {
        if claims.is_empty() { return Ok(None); }
        if self.store.is_some() && caller.is_none() { return Err(unknown()); }
        let keys: Vec<_> = claims.iter().map(|claim| claim.key).collect();
        let rows = self.load_async(&keys).await?;
        let (resolved, due) = self.verify(&claims, caller, allow_absent, rows)?;
        if due && let (Some(store), Some(origin)) = (&self.store, &resolved) {
            let renewal = store.renew_reasoning(keys, &ReplayBinding { caller, origin: origin.clone() }).map_err(|_| storage_error())?;
            if wait_renewal {
                tokio::task::spawn_blocking(move || renewal.wait()).await
                    .map_err(|_| storage_error())?
                    .map_err(|_| storage_error())?;
            }
        }
        Ok(resolved)
    }
    /// Resolves history before routing; renewal is awaited off the worker.
    pub(crate) async fn origin(&self, request: &CanonicalRequest, caller: &CallerIdentity) -> Result<Option<ReasoningOrigin>, ProviderError> {
        self.resolve_async(Self::claims(request, false)?, Some(caller_fingerprint(caller)), true, true).await
    }
    /// Shared vendor-signature evidence uses the existing authenticated store,
    /// including collision tombstones, caller isolation and retention renewal.
    /// `None` marks an unstamped signature this store never recorded (for
    /// example from before durable provenance); each family's projector
    /// decides where it may go. A stamp without matching evidence still rejects.
    pub(crate) async fn authenticate_signatures(
        &self,
        signatures: &[(String, Option<ReasoningOrigin>)],
        caller: &CallerIdentity,
    ) -> Result<Vec<Option<ReasoningOrigin>>, ProviderError> {
        let mut claims = Vec::with_capacity(signatures.len());
        for (value, origin) in signatures {
            if value.is_empty() { return Err(unknown()); }
            claims.push(Claim { key: fingerprint(0, value), supplied: origin.clone(), optional: origin.is_none(), visible: false });
        }
        let origins = self.authenticate_claims(&claims, Some(caller_fingerprint(caller))).await?;
        Ok(claims.iter().map(|claim| origins.get(&claim.key).cloned()).collect())
    }

    /// Every claim must match caller-bound evidence; optional claims (visible
    /// item IDs, unstamped signatures) may be unrecorded and are skipped.
    async fn authenticate_claims(
        &self,
        claims: &[Claim],
        caller: Option<Fingerprint>,
    ) -> Result<HashMap<Fingerprint, ReasoningOrigin>, ProviderError> {
        if claims.is_empty() { return Ok(HashMap::new()); }
        let keys: Vec<_> = claims.iter().map(|claim| claim.key).collect();
        let rows = self.load_async(&keys).await?;
        let mut origins = HashMap::new();
        let mut renewals: Vec<(ReasoningOrigin, Vec<Fingerprint>)> = Vec::new();
        let renew_before = crate::pricing::feed::now_ms().saturating_sub(DAY_MS);
        for (claim, row) in claims.iter().zip(rows) {
            let Some(row) = row else { if claim.optional { continue } return Err(unknown()) };
            let due = self.store.is_some() && row.created_ms < renew_before;
            // A collision tombstone always rejects.
            let binding = row.binding.ok_or_else(unknown)?;
            if binding.caller != caller { if claim.visible { continue } return Err(unknown()); }
            if claim.supplied.as_ref().is_some_and(|supplied| supplied != &binding.origin) { return Err(unknown()); }
            let origin = binding.origin;
            origins.insert(claim.key, origin.clone());
            if due {
                if let Some((_, keys)) = renewals.iter_mut().find(|(old, _)| old == &origin) {
                    keys.push(claim.key);
                } else { renewals.push((origin, vec![claim.key])); }
            }
        }
        if let Some(store) = &self.store {
            for (origin, keys) in renewals {
                let renewal = store.renew_reasoning(keys, &ReplayBinding { caller, origin }).map_err(|_| storage_error())?;
                tokio::task::spawn_blocking(move || renewal.wait()).await
                    .map_err(|_| storage_error())?.map_err(|_| storage_error())?;
            }
        }
        Ok(origins)
    }

    /// Validate every item independently: a conversation may legitimately
    /// contain observations from several policy-selected accounts.
    pub(crate) async fn project(
        &self,
        request: &CanonicalRequest,
        caller: &CallerIdentity,
        target: Option<&ReasoningOrigin>,
        bytes: bytes::Bytes,
    ) -> Result<bytes::Bytes, ProviderError> {
        let claims = Self::claims(request, false)?;
        if claims.is_empty() { return Ok(bytes); }
        let origins = self.authenticate_claims(&claims, Some(caller_fingerprint(caller))).await?;
        if target.is_none() || origins.values().all(|origin| target == Some(origin)) { return Ok(bytes); }
        let target = target.cloned();
        tokio::task::spawn_blocking(move || {
        let incompatible = |kind, value: &str| origins.get(&fingerprint(kind, value))
            .is_some_and(|origin| target.as_ref() != Some(origin));
        let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| unknown())?;
        let Some(input) = value.get_mut("input").and_then(Value::as_array_mut) else { return Ok(bytes); };
        let mut changed = false;
        let mut transitioned = false;
        for item in input.iter_mut() {
            let foreign = item.get("encrypted_content").and_then(Value::as_str).is_some_and(|cipher| incompatible(0, cipher))
                || item.get("id").and_then(Value::as_str).is_some_and(|id| incompatible(1, id));
            if !foreign { continue; }
            // References and compaction can stand for hidden conversation.
            // Only the native client's full-input recovery can replace them.
            if matches!(item["type"].as_str(), Some("item_reference" | "compaction")) {
                return Err(ProviderError::StaleChain { reason: "full input required to project opaque continuation history".into(), diagnostic: None });
            }
            if item["type"] == "reasoning" {
                // Another account's or model's reasoning, summary included,
                // is never replayed, not even rewritten as assistant text.
                *item = Value::Null;
            } else if let Some(fields) = item.as_object_mut() {
                fields.remove("encrypted_content");
                fields.remove("id");
            }
            transitioned = true;
            changed = true;
        }
        if changed { input.retain(|item| !item.is_null()); }
        if transitioned {
            // Native response item IDs are upstream-local. Keep call_id (tool
            // pairing), tool arguments/results, message text and ordering.
            for item in input.iter_mut() {
                if matches!(item["type"].as_str(), Some("message" | "function_call" | "function_call_output"))
                    && let Some(fields) = item.as_object_mut() {
                    if fields.get("status").is_some_and(|status| status != "completed") {
                        return Err(ProviderError::Unsupported("incomplete response item in projected history".into()));
                    }
                    fields.remove("status");
                    fields.remove("id");
                }
            }
        }
        if !changed { return Ok(bytes); }
        let input = serde_json::to_string(input).map_err(|_| unknown())?;
        crate::translate::patch_field(bytes, "input", Some(&input))
            .map_err(|_| unknown())
        }).await.map_err(|_| storage_error())?
    }
    /// Request-preparation check for any guard. Unknown, partial, poisoned or
    /// foreign evidence still rejects; only the lookup moved off the worker.
    pub(crate) async fn check_request_async(&self, request: &CanonicalRequest, binding: &ReplayBinding, live_socket: bool) -> Result<(), ProviderError> {
        if self.store.is_some() && binding.caller.is_none() { return Err(unknown()); }
        let observed = self.resolve_async(Self::claims(request, !live_socket)?, binding.caller, false, false).await?;
        if observed.as_ref().is_some_and(|origin| origin != &binding.origin) { return Err(unknown()); }
        Ok(())
    }
    fn native_keys(value: &Value, keys: &mut Vec<Fingerprint>) {
        if value.get("encrypted_content").is_none() && !matches!(value["type"].as_str(), Some("reasoning" | "compaction" | "item_reference" | "message" | "function_call" | "function_call_output")) { return; }
        let cipher = value["encrypted_content"].as_str().filter(|value| !value.is_empty());
        let id = value["id"].as_str().filter(|value| !value.is_empty());
        if let Some(cipher) = cipher { keys.push(fingerprint(0, cipher)); }
        if let Some(id) = id { keys.push(fingerprint(1, id)); }
        if let (Some(id), Some(cipher)) = (id, cipher) { keys.push(pair_fingerprint(id, cipher)); }
    }
    fn part_keys(part: &ContentPart, keys: &mut Vec<Fingerprint>) -> Result<(), ProviderError> {
        match part {
            ContentPart::Reasoning { encrypted, signature, .. } => {
                if let Some(encrypted) = encrypted {
                    if !encrypted.data.is_empty() { keys.push(fingerprint(0, &encrypted.data)); }
                    if let Some(id) = &encrypted.item_id {
                        keys.push(fingerprint(1, id));
                        keys.push(pair_fingerprint(id, &encrypted.data));
                    }
                }
                if let Some(signature) = signature { keys.push(fingerprint(0, &signature.value)); }
            }
            ContentPart::ProviderNative { raw, .. } => {
                Self::native_keys(&raw.parse::<Value>().map_err(|_| ProviderError::Decode("opaque item".into()))?, keys);
            }
            ContentPart::ToolResult { content, .. } => {
                for part in content { Self::part_keys(part, keys)?; }
            }
            _ => {}
        }
        Ok(())
    }
    /// Persistence is acknowledged before returning the corresponding raw frame
    /// or canonical event. Store failures and conflicting observations fail closed.
    pub(crate) async fn observe(&self, events: &mut [StreamEvent], raw: Option<&Value>, binding: &ReplayBinding) -> Result<(), ProviderError> {
        self.observe_events(events, raw, binding, true).await
    }
    /// Families without response chaining (Anthropic) record only reasoning
    /// evidence; their message IDs are not `previous_response_id` claims.
    pub(crate) async fn observe_reasoning(&self, events: &mut [StreamEvent], binding: &ReplayBinding) -> Result<(), ProviderError> {
        self.observe_events(events, None, binding, false).await
    }
    async fn observe_events(&self, events: &mut [StreamEvent], raw: Option<&Value>, binding: &ReplayBinding, response_ids: bool) -> Result<(), ProviderError> {
        let mut keys = Vec::new();
        for event in events.iter() {
            match event {
                StreamEvent::ContentBlock { content, .. } => Self::part_keys(content, &mut keys)?,
                StreamEvent::ReasoningSignature { sig, .. } => keys.push(fingerprint(0, &sig.value)),
                // Response references stay live-socket scoped for WS. Keeping
                // HTTP references hashed preserves its existing stateful API.
                StreamEvent::Start { response_id: Some(id), .. } if response_ids && self.store.is_none() && binding.caller.is_none() => keys.push(fingerprint(2, id)),
                _ => {}
            }
        }
        // Native output can first appear on item.added, or only in the terminal
        // output array, without a second canonical ContentBlock event.
        if let Some(raw) = raw {
            if let Some(item) = raw.get("item") { Self::native_keys(item, &mut keys); }
            if let Some(items) = raw.pointer("/response/output").or_else(|| raw.get("output")).and_then(Value::as_array) {
                for item in items { Self::native_keys(item, &mut keys); }
            }
        }
        self.remember_keys(keys, binding).await?;
        for event in events {
            match event {
                StreamEvent::ContentBlock { content: ContentPart::Reasoning { encrypted, signature, .. }, .. } => {
                    if let Some(encrypted) = encrypted { encrypted.origin = Some(binding.origin.clone()); }
                    if let Some(signature) = signature { signature.origin = Some(binding.origin.clone()); }
                }
                StreamEvent::ReasoningSignature { sig, .. } => sig.origin = Some(binding.origin.clone()),
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) async fn observe_signatures(&self, values: &[&str], binding: &ReplayBinding) -> Result<(), ProviderError> {
        self.remember_keys(values.iter().map(|value| fingerprint(0, value)).collect(), binding).await
    }

    async fn remember_keys(&self, mut keys: Vec<Fingerprint>, binding: &ReplayBinding) -> Result<(), ProviderError> {
        keys.sort_unstable(); keys.dedup();
        if !keys.is_empty() {
            if let Some(store) = &self.store {
                if binding.caller.is_none() { return Err(unknown()); }
                // Frames and terminal output frequently repeat the same item.
                // Coalesce already acknowledged fingerprints in memory. Any
                // update or delete of stored evidence (a collision observed by
                // another adapter, renewal, retention) invalidates this cache;
                // inserts of other evidence do not. New bytes still commit
                // before their first publication, not at a later terminal frame.
                let revision = store.reasoning_revision();
                let now = crate::pricing::feed::now_ms();
                let pending = {
                    let mut cached = self.bindings.lock();
                    cached.current(revision, now);
                    keys.iter().filter(|key| cached.values.get(*key).and_then(|row| row.binding.as_ref()) != Some(binding)).copied().collect::<Vec<_>>()
                };
                if !pending.is_empty() {
                    if !store.remember_reasoning(pending.clone(), binding.clone()).await.map_err(|_| storage_error())? { return Err(unknown()); }
                    // Cache only evidence acknowledged against an unchanged
                    // revision. After a renewal, the next repeated frame
                    // verifies once.
                    let mut cached = self.bindings.lock();
                    if cached.revision == revision && store.reasoning_revision() == revision {
                        for key in pending {
                            cached.insert(key, StoredBinding { binding: Some(binding.clone()), created_ms: now });
                        }
                    }
                }
            } else {
                let mut bindings = self.bindings.lock();
                let mut valid = true;
                for key in keys {
                    if let Some(old) = bindings.values.get_mut(&key) {
                        if old.binding.as_ref() != Some(binding) { old.binding = None; valid = false; }
                    } else {
                        bindings.insert(key, StoredBinding { binding: Some(binding.clone()), created_ms: 0 });
                    }
                }
                if !valid { return Err(unknown()); }
            }
        }
        Ok(())
    }
}
