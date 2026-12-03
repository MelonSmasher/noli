//! Authenticated OMP producer namespace. Private bridge events own session,
//! branch and compaction identity; prompt text and provider headers never do.
//! Admission retains one logical request reference without rewriting history.
use super::tokens::AdmissionError;
use base64::Engine;
use bytes::{Bytes, BytesMut};
use hmac::{Hmac, Mac};
use noli_gateway::provider::native_cli::{RequestContext, RequestPurpose};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const MAX_REFERENCES: usize = 128;
const MAX_PRODUCERS: usize = 256;
/// Bounded presentations of one admitted logical request.
const MAX_PRESENTATIONS: u8 = 16;
/// How long a terminal native-budget failure is replayed locally.
const EXHAUSTED_TTL: Duration = Duration::from_secs(600);
const REFERENCE_TTL: Duration = Duration::from_secs(600);
/// `producer.compaction` end is also implied after this long. It matches omp-noli's raised
/// handler budget for one native compaction (`COMPACTION_HANDLER_BUDGET_MS`), and every fork
/// attempt re-opens the bracket.
const BRACKET_TTL: Duration = Duration::from_secs(1200);
const SAFE_INTEGER: u64 = 9_007_199_254_740_991;
/// Private top-level member omp-noli adds in `before_provider_request`.
pub(super) const TAG: &str = "noli_request";

type Result<T, E = AdmissionError> = std::result::Result<T, E>;
fn invalid<T>() -> Result<T> { Err(AdmissionError::Unauthorized) }
fn shape(value: &Value, required: &[&str], optional: &[&str]) -> Result<()> {
    let Some(object) = value.as_object() else { return invalid(); };
    if required.iter().any(|key| !object.contains_key(*key))
        || object.keys().any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    { return invalid(); }
    Ok(())
}

/// Obtain entropy before taking registry or bridge state locks.
pub(super) fn fresh_reference() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| AdmissionError::Unauthorized)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}
/// Obtain producer entropy before any registry lock.
pub(super) fn fresh_agent_entropy() -> Result<[u8; 8]> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|_| AdmissionError::Unauthorized)?;
    Ok(bytes)
}
fn text(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}
fn optional_text(value: &Option<String>) -> bool { value.as_deref().is_none_or(|v| text(v, 512)) }
fn v4(value: &str) -> bool {
    let mut canonical = [0u8; 36];
    value.len() == 36 && uuid::Uuid::parse_str(value).is_ok_and(|id|
        id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122
            && id.hyphenated().encode_lower(&mut canonical) == value)
}
fn native_id(id: &str, prefix: &str, max: usize) -> bool {
    id.strip_prefix(prefix).is_some_and(|id| !id.is_empty() && id.len() <= max && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
}
/// Stable private conversation namespace for an OMP session/reset epoch.
fn conversation(omp_session: &str, reset: Option<&str>) -> String {
    let mut hash = Sha256::new();
    hash.update(b"noli/native-client-conversation/v1\0");
    hash.update(omp_session.as_bytes());
    hash.update([0]);
    hash.update(reset.unwrap_or_default().as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid().hyphenated().to_string()
}

/// `ClaudeCodeRequestFacts` as reported out of band (no ownership, sampled T0).
/// Version 2 adds the native compaction kinds.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Facts {
    version: u8,
    producer_session_id: String,
    branch_anchor: Option<String>,
    history_revision: u64,
    producer_agent_id: String,
    parent_producer_session_id: Option<String>,
    request_class: String,
    query_source: String,
    previous_request_id: Option<String>,
    previous_message_id: Option<String>,
    first_eligible: Option<FirstEligible>,
    prompt: Prompt,
    /// CC `prevToolDurations`: the batch this request directly follows, in
    /// observed completion order (main/subagent only; absent when none).
    prev_tool_durations: Option<Vec<ToolDuration>>,
    /// CC `compactionRequestKind` of a native compaction fork (compaction only, required).
    compaction_kind: Option<String>,
    /// The kind the main thread compacted with since its previous main request
    /// (CC `NEn`/`T7o`, consumed once by the producer). Main only.
    context_compacted: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ToolDuration { tool_name: String, duration_ms: u64 }
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FirstEligible { message_id: Option<String>, text_block_index: Option<u64>, sample: String }
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Prompt { id: Option<String>, origin: Option<String>, position: Option<Position> }
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Position { prompt_index: u64, turn_index: u64 }
impl Facts {
    fn parse(value: &Value, classes: &[&str]) -> Result<Self> {
        const OPTIONAL: [&str; 5] = ["previousRequestId", "previousMessageId", "prevToolDurations", "compactionKind", "contextCompacted"];
        shape(value, &["version", "producerSessionId", "branchAnchor", "historyRevision", "producerAgentId", "parentProducerSessionId", "requestClass", "querySource", "firstEligible", "prompt"], &OPTIONAL)?;
        shape(&value["prompt"], &["id", "origin", "position"], &[])?;
        if !value["firstEligible"].is_null() { shape(&value["firstEligible"], &["messageId", "textBlockIndex", "sample"], &[])?; }
        if !value["prompt"]["position"].is_null() { shape(&value["prompt"]["position"], &["promptIndex", "turnIndex"], &[])?; }
        // Optional properties may be absent, but explicit null is not a supplied predecessor ID.
        for key in OPTIONAL {
            if value.get(key).is_some_and(Value::is_null) { return invalid(); }
        }
        let facts = Self::deserialize(value).map_err(|_| AdmissionError::Unauthorized)?;
        let kind = |kind: &Option<String>| {
            kind.as_deref()
                .is_none_or(|kind| matches!(kind, "auto" | "manual" | "reactive"))
        };
        if facts.version != 1 || !text(&facts.producer_session_id, 512) || !text(&facts.producer_agent_id, 512)
            || !optional_text(&facts.branch_anchor) || !optional_text(&facts.parent_producer_session_id)
            || facts.history_revision > SAFE_INTEGER || !text(&facts.query_source, 128)
            || !classes.contains(&facts.request_class.as_str())
            || facts.previous_request_id.as_deref().is_some_and(|id| !native_id(id, "req_", 36))
            || facts.previous_message_id.as_deref().is_some_and(|id| !native_id(id, "msg_", 256))
            || facts.prompt.id.as_deref().is_some_and(|id| !v4(id))
            || facts.prompt.origin.as_deref().is_some_and(|origin| !(1..=32).contains(&origin.len())
                || !origin.as_bytes()[0].is_ascii_lowercase() || !origin.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
            || facts.prompt.position.as_ref().is_some_and(|p| p.prompt_index > p.turn_index || !(1..=10_000_000).contains(&p.turn_index))
            || facts.first_eligible.as_ref().is_some_and(|first| !optional_text(&first.message_id)
                || first.text_block_index.is_some_and(|v| v > SAFE_INTEGER)
                || first.sample.len() > 1024)
            // Present means 1..=32 executed tools of a main/subagent batch.
            || facts.prev_tool_durations.as_ref().is_some_and(|durations| !(1..=32).contains(&durations.len())
                || !matches!(facts.request_class.as_str(), "main" | "subagent")
                || durations.iter().any(|duration| !text(&duration.tool_name, 512) || duration.duration_ms > SAFE_INTEGER))
            // Every compaction is a native fork with its kind; the one-shot marker is main-only.
            || (facts.request_class == "compaction") != facts.compaction_kind.is_some() || !kind(&facts.compaction_kind)
            || (facts.context_compacted.is_some() && facts.request_class != "main") || !kind(&facts.context_compacted)
        { return invalid(); }
        Ok(facts)
    }
}

/// `producer.session` parameters.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SessionEvent {
    omp_session_id: String,
    parent_omp_session_id: Option<String>,
    agent_kind: String,
    agent_id: String,
    epoch_entry_id: Option<String>,
    omp_version: String,
    system_prefix: Option<SystemPrefix>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct SystemPrefix { sha256: String, len: u64 }
impl SystemPrefix {
    fn valid(&self) -> bool {
        self.sha256.len() == 64 && self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) && self.len <= SAFE_INTEGER
    }
}
/// `producer.branch` parameters.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BranchEvent { omp_session_id: String, leaf_id: Option<String>, reset_entry_ids: Vec<String> }
/// `producer.compaction` parameters.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompactionEvent { omp_session_id: String, phase: String, facts: Option<Value>, dispatch_session_id: Option<String> }

/// One authenticated OMP session, root or child, with its current branch.
#[derive(Debug)]
struct Producer {
    parent: Option<String>,
    sub: bool,
    agent: String,
    reset: Option<String>,
    conversation: String,
    compaction: Option<(Facts, String, Instant)>,
}
impl Producer {
    fn open_bracket(&self, now: Instant, dispatch: &str) -> Option<&Facts> {
        self.compaction.as_ref().filter(|(_, session, opened)| session == dispatch && now.duration_since(*opened) < BRACKET_TTL).map(|(facts, _, _)| facts)
    }
}

#[derive(Debug)]
struct Reference {
    producer: String,
    expires: Instant,
    presentations: u8,
    active: u8,
    settled: bool,
    context: RequestContext,
}

/// The private body tag: `{"session","ref","warm"}`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Tag {
    pub session: String,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub warm: bool,
}

/// An admitted managed request and the reference to settle on success.
#[derive(Debug)]
pub(super) struct Admission {
    pub context: RequestContext,
    pub reference: Option<String>,
    /// An untagged helper whose session header names a producer registered
    /// by this launch (OMP's judgment and other side requests).
    pub registered_helper: bool,
}

#[derive(Default)]
pub(super) struct RequestRegistry {
    producers: HashMap<String, Producer>,
    references: HashMap<String, Reference>,
    /// Session-lifetime authentication key; no per-reference ownership history.
    proof_key: Option<zeroize::Zeroizing<[u8; 32]>>,
    /// Per producer: the stripped body whose native retry budget ended, and
    /// its terminal error, replayed locally to the producer's own re-sends.
    exhausted: HashMap<String, Exhausted>,
}
struct Exhausted {
    digest: [u8; 32],
    error: noli_gateway::canonical::GatewayError,
    expires: Instant,
}
impl std::fmt::Debug for RequestRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestRegistry").field("producers", &self.producers.len())
            .field("references", &self.references.len()).finish_non_exhaustive()
    }
}

/// Remove only the private tag by raw span and inspect the original metadata on
/// the same blocking parse. The shape result is not authentication: admission
/// must still validate the tag's registered ownership, or for an untagged
/// helper its registered session header, before using it.
pub(super) fn strip_tag(body: Bytes, metadata_session: Option<&str>) -> Result<(Bytes, Option<Tag>, bool)> {
    struct Top<'a> { tag: Option<&'a RawValue>, metadata: Option<&'a RawValue>, duplicate_metadata: bool }
    impl<'de> Deserialize<'de> for Top<'de> {
        fn deserialize<D: serde::Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
            #[derive(Deserialize)]
            #[serde(field_identifier)]
            enum Field { #[serde(rename = "noli_request")] Tag, #[serde(rename = "metadata")] Metadata, #[serde(other)] Other }
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Top<'de>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("a request object") }
                fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> std::result::Result<Self::Value, M::Error> {
                    let mut top = Top { tag: None, metadata: None, duplicate_metadata: false };
                    while let Some(field) = map.next_key::<Field>()? {
                        match field {
                            Field::Tag => {
                                if top.tag.is_some() { return Err(serde::de::Error::duplicate_field("noli_request")); }
                                top.tag = Some(map.next_value()?);
                            }
                            Field::Metadata => {
                                top.duplicate_metadata |= top.metadata.is_some();
                                top.metadata = Some(map.next_value()?);
                            }
                            Field::Other => { map.next_value::<serde::de::IgnoredAny>()?; }
                        }
                    }
                    Ok(top)
                }
            }
            de.deserialize_map(Visitor)
        }
    }
    fn session_metadata(raw: &RawValue, expected: &str, tag: Option<&Tag>) -> bool {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Metadata<'a> { #[serde(borrow)] user_id: &'a RawValue }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Hint<'a> { #[serde(borrow)] session_id: std::borrow::Cow<'a, str> }
        // Derived structs also accept arrays. Require objects at both levels;
        // duplicate fields (including escaped spellings) fail deserialization.
        if expected.is_empty() || !raw.get().starts_with('{') { return false; }
        let Ok(metadata) = serde_json::from_str::<Metadata<'_>>(raw.get()) else { return false; };
        // Producer sessions are at most 512 characters; never decode a
        // body-sized hint into a new allocation before rejecting it.
        if metadata.user_id.get().len() > 8 * 1024 { return false; }
        let Ok(user_id) = serde_json::from_str::<String>(metadata.user_id.get()) else { return false; };
        if !user_id.trim_start().starts_with('{') { return false; }
        serde_json::from_str::<Hint<'_>>(&user_id).is_ok_and(|hint| hint.session_id == expected
            || tag.is_some_and(|tag| tag.reference.is_some() && hint.session_id == tag.session && expected.strip_prefix(tag.session.as_str())
                .and_then(|suffix| suffix.strip_prefix(":side:")).is_some_and(|side|
                    side.strip_prefix("conversation:").is_some_and(|topic| !topic.is_empty())
                        || side.len() == 16 && side.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')))))
    }
    // Malformed or non-object JSON carries no tag: protocol parsing rejects
    // it with its native 400, never an authentication error. A well-formed
    // object with a duplicate tag member is a data error and is rejected.
    // Checked before deserializing: derived structs also accept JSON arrays.
    if body.iter().find(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r')) != Some(&b'{') { return Ok((body, None, false)); }
    let top: Top<'_> = match serde_json::from_slice(&body) {
        Ok(top) => top,
        Err(error) if !matches!(error.classify(), serde_json::error::Category::Data) => return Ok((body, None, false)),
        Err(_) => return invalid(),
    };
    // An escaped key spelling decodes to the same name here and then fails
    // the exact raw key check below: rejected, never left in the body.
    let inspect = |tag: Option<&Tag>| !top.duplicate_metadata && top.metadata.zip(metadata_session)
        .is_some_and(|(raw, session)| session_metadata(raw, session, tag));
    // An untagged helper may carry only its own exact session hint.
    let Some(raw) = top.tag else {
        let matched = inspect(None);
        return Ok((body, None, matched));
    };
    let tag: Tag = serde_json::from_str(raw.get()).map_err(|_| AdmissionError::Unauthorized)?;
    // Owned helpers use named conversation or Snowflake side dispatches.
    // Compaction has no main reference and must name its exact dispatch.
    let session_metadata = inspect(Some(&tag));
    let start = raw.get().as_ptr() as usize - body.as_ptr() as usize;
    let end = start + raw.get().len();
    let whitespace = |byte: u8| matches!(byte, b' ' | b'\t' | b'\n' | b'\r');
    let mut at = start;
    while at > 0 && whitespace(body[at - 1]) { at -= 1; }
    if at == 0 || body[at - 1] != b':' { return invalid(); }
    at -= 1;
    while at > 0 && whitespace(body[at - 1]) { at -= 1; }
    let key = format!("\"{TAG}\"");
    let Some(key_start) = at.checked_sub(key.len()).filter(|key_start| body[*key_start..at] == *key.as_bytes()) else { return invalid(); };
    let mut before = key_start;
    while before > 0 && whitespace(body[before - 1]) { before -= 1; }
    let range = if before > 0 && body[before - 1] == b',' { (before - 1)..end } else {
        let mut after = end;
        while after < body.len() && whitespace(body[after]) { after += 1; }
        if body.get(after) == Some(&b',') { key_start..(after + 1) } else { key_start..end }
    };
    let mut out = BytesMut::with_capacity(body.len() - range.len());
    out.extend_from_slice(&body[..range.start]);
    out.extend_from_slice(&body[range.end..]);
    Ok((out.freeze(), Some(tag), session_metadata))
}

impl RequestRegistry {
    fn retain(&mut self, now: Instant) {
        // Active responses may outlive the idle retry window. Completion/drop
        // starts that window; auxiliary ownership itself is stateless.
        self.references.retain(|_, reference| reference.active > 0 || reference.expires > now);
        self.exhausted.retain(|_, exhausted| exhausted.expires > now);
        for producer in self.producers.values_mut() {
            if producer.compaction.as_ref().is_some_and(|(_, _, opened)| now.duration_since(*opened) >= BRACKET_TTL) {
                producer.compaction = None;
            }
        }
    }
    /// Keep the existing 43-character private wire shape: 128-bit nonce plus
    /// 128-bit HMAC. The proof grants auxiliary ownership only, never main admission.
    fn mint_reference(&mut self, producer: &str, entropy: &str) -> Result<String> {
        let mut random = zeroize::Zeroizing::new([0u8; 32]);
        if base64::engine::general_purpose::URL_SAFE_NO_PAD.decode_slice(entropy, random.as_mut()).ok() != Some(32) { return invalid(); }
        let key = self.proof_key.get_or_insert_with(|| {
            let mut hash = Sha256::new();
            hash.update(b"noli/request-reference-key/v1\0");
            hash.update(&random[..]);
            zeroize::Zeroizing::new(hash.finalize().into())
        });
        let mut hash = Sha256::new();
        hash.update(b"noli/request-reference-nonce/v1\0");
        hash.update(&random[..]);
        let nonce = hash.finalize();
        let mut proof = [0u8; 32];
        proof[..16].copy_from_slice(&nonce[..16]);
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_ref()).map_err(|_| AdmissionError::Unauthorized)?;
        mac.update(b"noli/request-reference-owner/v1\0");
        mac.update(producer.as_bytes());
        mac.update(&proof[..16]);
        proof[16..].copy_from_slice(&mac.finalize().into_bytes()[..16]);
        Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(proof))
    }
    fn owns_reference(&self, producer: &str, reference: &str) -> bool {
        if reference.len() != 43 || !reference.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')) { return false; }
        let Some(key) = &self.proof_key else { return false; };
        let mut proof = [0u8; 32];
        if base64::engine::general_purpose::URL_SAFE_NO_PAD.decode_slice(reference, &mut proof).ok() != Some(32) { return false; }
        let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key.as_ref()) else { return false; };
        mac.update(b"noli/request-reference-owner/v1\0");
        mac.update(producer.as_bytes());
        mac.update(&proof[..16]);
        mac.verify_truncated_left(&proof[16..]).is_ok()
    }
    fn root_conversation(&self, root: &str) -> String {
        self.producers.get(root).map_or_else(|| conversation(root, None), |producer| producer.conversation.clone())
    }

    /// `producer.session`: announce or re-announce (idempotently) an OMP
    /// session. Children must name an already announced parent.
    pub(super) fn producer_session(&mut self, root: &str, params: &Value, _agent_entropy: [u8; 8]) -> Result<()> {
        let event = SessionEvent::deserialize(params).map_err(|_| AdmissionError::Unauthorized)?;
        let sub = match event.agent_kind.as_str() { "main" => false, "sub" => true, _ => return invalid() };
        if !text(&event.omp_session_id, 512) || !text(&event.agent_id, 512) || !text(&event.omp_version, 64)
            || !optional_text(&event.epoch_entry_id) || !optional_text(&event.parent_omp_session_id)
            || event.system_prefix.as_ref().is_some_and(|prefix| !prefix.valid())
        { return invalid(); }
        let is_root = event.omp_session_id == root;
        match (&event.parent_omp_session_id, is_root) {
            (None, true) if !sub => {}
            (Some(parent), false) if sub && parent != &event.omp_session_id && self.producers.contains_key(parent) => {}
            _ => return invalid(),
        }
        if let Some(producer) = self.producers.get_mut(&event.omp_session_id) {
            if producer.parent != event.parent_omp_session_id || producer.agent != event.agent_id || producer.sub != sub { return invalid(); }
            return Ok(());
        }
        if self.producers.len() >= MAX_PRODUCERS { return invalid(); }
        self.producers.insert(event.omp_session_id.clone(), Producer {
            parent: event.parent_omp_session_id, sub, agent: event.agent_id,
            reset: None, conversation: conversation(&event.omp_session_id, None), compaction: None,
        });
        Ok(())
    }

    /// `producer.branch`: the newest reset boundary on the current branch path
    /// selects the producer's conversation (a reset/fork mints a new one).
    pub(super) fn producer_branch(&mut self, params: &Value) -> Result<()> {
        let event = BranchEvent::deserialize(params).map_err(|_| AdmissionError::Unauthorized)?;
        if !optional_text(&event.leaf_id) || event.reset_entry_ids.len() > 4096
            || event.reset_entry_ids.iter().any(|id| !text(id, 512)) { return invalid(); }
        let Some(producer) = self.producers.get_mut(&event.omp_session_id) else { return invalid(); };
        let reset = event.reset_entry_ids.last().cloned();
        if producer.reset != reset {
            producer.conversation = conversation(&event.omp_session_id, reset.as_deref());
            producer.reset = reset;
        }
        Ok(())
    }

    /// `producer.compaction`: open (with facts from the compaction
    /// preparation) or close the session's bracket. A stray end is ignored.
    pub(super) fn producer_compaction(&mut self, params: &Value) -> Result<()> {
        let event = CompactionEvent::deserialize(params).map_err(|_| AdmissionError::Unauthorized)?;
        if params.get("dispatchSessionId").is_some_and(Value::is_null) { return invalid(); }
        let now = Instant::now();
        let Some(producer) = self.producers.get_mut(&event.omp_session_id) else { return invalid(); };
        match (event.phase.as_str(), event.facts, event.dispatch_session_id) {
            ("begin", Some(facts), Some(dispatch)) => {
                let facts = Facts::parse(&facts, &["compaction"])?;
                if facts.producer_session_id != event.omp_session_id || facts.parent_producer_session_id != producer.parent
                    || !text(&dispatch, 1024) || dispatch.strip_prefix(&event.omp_session_id)
                        .and_then(|suffix| suffix.strip_prefix(":side:")).is_none_or(str::is_empty)
                { return invalid(); }
                producer.compaction = Some((facts, dispatch, now));
            }
            ("end", None, None) => producer.compaction = None,
            _ => return invalid(),
        }
        Ok(())
    }

    /// `gateway.request.register {ompSessionId, facts}` for one main-loop call.
    pub(super) fn register(&mut self, root: &str, omp_session: &str, facts: &Value, reference: String) -> Result<String> {
        let facts = Facts::parse(facts, &["main", "subagent"])?;
        let now = Instant::now();
        self.retain(now);
        let Some(producer) = self.producers.get(omp_session) else { return invalid(); };
        if facts.producer_session_id != omp_session || facts.parent_producer_session_id != producer.parent
            || producer.agent != facts.producer_agent_id
            || (facts.request_class == "subagent") != producer.sub
        { return invalid(); }
        let context = self.context(root, omp_session, &facts)?;
        let reference = self.mint_reference(omp_session, &reference)?;
        if self.references.contains_key(&reference) { return invalid(); }
        if self.references.len() >= MAX_REFERENCES
            && let Some(expires) = self.references.values().filter(|entry| entry.settled && entry.active == 0).map(|entry| entry.expires).min()
        {
            // Reclaim only the oldest settled ownership record. Pending main
            // requests never lose admission to make room for a newer request.
            self.references.extract_if(|_, entry| entry.settled && entry.active == 0 && entry.expires == expires).next();
        }
        if self.references.len() >= MAX_REFERENCES { return invalid(); }
        // Both total records and active presentations stay strictly bounded.
        self.references.insert(reference.clone(), Reference {
            producer: omp_session.to_owned(), expires: now + REFERENCE_TTL, presentations: 0, active: 0, settled: false,
            context,
        });
        Ok(reference)
    }

    /// Classification comes only from the authenticated bridge registration.
    fn context(&self, _root: &str, omp_session: &str, facts: &Facts) -> Result<RequestContext> {
        let producer = self.producers.get(omp_session).ok_or(AdmissionError::Unauthorized)?;
        let purpose = match facts.request_class.as_str() {
            "main" => RequestPurpose::Main,
            "subagent" => RequestPurpose::Subagent,
            "compaction" => RequestPurpose::Compaction,
            _ => return invalid(),
        };
        Ok(RequestContext { session: producer.conversation.clone(), purpose, omit_omp_cache_key: false, omit_omp_session_metadata: false })
    }

    fn auxiliary(&self, root: &str, owner: Option<&str>, _side_query: bool) -> Result<RequestContext> {
        let session = owner.and_then(|owner| self.producers.get(owner))
            .map_or_else(|| self.root_conversation(root), |producer| producer.conversation.clone());
        Ok(RequestContext { session, purpose: RequestPurpose::Auxiliary, omit_omp_cache_key: false, omit_omp_session_metadata: false })
    }

    /// Design §3.2 admission from the stripped body tag and the inbound
    /// session header `header` (read before the gateway rewrites it).
    /// `thinking` is whether this exact body emits enabled/adaptive thinking.
    pub(super) fn admit(&mut self, root: &str, tag: Option<&Tag>, header: Option<&str>, _thinking: bool) -> Result<Admission> {
        let now = Instant::now();
        self.retain(now);
        // Untagged: a helper. Every compaction is a tagged native fork (below);
        // stock OMP's untagged summarizer never runs for a Gateway Claude model.
        let Some(tag) = tag else {
            let owner = header.filter(|owner| self.producers.contains_key(*owner));
            return Ok(Admission { context: self.auxiliary(root, owner, true)?, reference: None, registered_helper: owner.is_some() });
        };
        if !self.producers.contains_key(&tag.session) { return invalid(); }
        // Expired/reclaimed proofs retain authenticated helper ownership, not
        // main admission. Invented, foreign and previous-registry proofs fail.
        if let Some(reference) = &tag.reference
            && !self.owns_reference(&tag.session, reference)
        { return invalid(); }
        let own_session = header == Some(tag.session.as_str());
        // A sibling producer sharing the runner (side turn, advisor, capture)
        // may carry the main loop's pending ref: only H == tag.session consumes.
        if let (Some(reference), true) = (&tag.reference, own_session) {
            let entry = self.references.get_mut(reference).ok_or(AdmissionError::Unauthorized)?;
            if entry.settled || entry.producer != tag.session || entry.presentations >= MAX_PRESENTATIONS { return invalid(); }
            entry.presentations += 1;
            entry.active += 1;
            let context = entry.context.clone();
            return Ok(Admission { context, reference: Some(reference.clone()), registered_helper: false });
        }
        if own_session {
            if tag.warm { return Ok(Admission { context: self.auxiliary(root, Some(&tag.session), false)?, reference: None, registered_helper: false }); }
            // A main loop whose registration failed: fail closed.
            return invalid();
        }
        // The native compaction fork: omp-noli's side turn inside the session's open bracket.
        if let Some(rest) = header.and_then(|header| header.strip_prefix(tag.session.as_str()))
            && rest.starts_with(":side:")
        {
            if let Some(facts) = self.producers.get(&tag.session).and_then(|producer| producer.open_bracket(now, header.unwrap_or_default())).cloned() {
                return self.compaction(root, &tag.session, &facts);
            }
            return Ok(Admission { context: self.auxiliary(root, Some(&tag.session), true)?, reference: None, registered_helper: false });
        }
        // Advisors and capture agents: detached helpers owned by the tag session.
        Ok(Admission { context: self.auxiliary(root, Some(&tag.session), true)?, reference: None, registered_helper: false })
    }

    fn compaction(&mut self, root: &str, owner: &str, facts: &Facts) -> Result<Admission> {
        Ok(Admission { context: self.context(root, owner, facts)?, reference: None, registered_helper: false })
    }

    /// Release one admitted presentation on every completion, failure or drop.
    /// Only accepted output spends main ownership; idle retry TTL starts here.
    pub(super) fn finish(&mut self, reference: Option<&str>, accepted: bool) {
        if let Some(entry) = reference.and_then(|reference| self.references.get_mut(reference)) {
            entry.active = entry.active.saturating_sub(1);
            entry.settled |= accepted;
            entry.expires = Instant::now() + REFERENCE_TTL;
        }
    }
    /// Authenticate replay before reserving a presentation, including at the
    /// presentation limit. Only a live, unsettled main reference may consult
    /// its producer's terminal marker; helper requests never touch that marker.
    pub(super) fn replay(&mut self, tag: Option<&Tag>, header: Option<&str>, digest: &[u8; 32]) -> Result<Option<noli_gateway::canonical::GatewayError>> {
        self.retain(Instant::now());
        let Some(tag) = tag else { return Ok(None); };
        if header != Some(tag.session.as_str()) || !self.exhausted.contains_key(&tag.session) { return Ok(None); }
        if !self.producers.contains_key(&tag.session) { return invalid(); }
        if let Some(reference) = &tag.reference
            && !self.owns_reference(&tag.session, reference)
        { return invalid(); }
        let Some(reference) = &tag.reference else { return Ok(None); };
        let entry = self.references.get(reference).ok_or(AdmissionError::Unauthorized)?;
        if entry.settled || entry.producer != tag.session { return invalid(); }
        let Some(marker) = self.exhausted.get(&tag.session) else { return Ok(None); };
        if marker.digest == *digest { return Ok(Some(marker.error.clone())); }
        self.exhausted.remove(&tag.session);
        Ok(None)
    }
    pub(super) fn record_exhausted(&mut self, producer: &str, digest: [u8; 32], error: noli_gateway::canonical::GatewayError) {
        if !self.exhausted.contains_key(producer) && self.exhausted.len() >= MAX_PRODUCERS { return; }
        self.exhausted.insert(producer.to_owned(), Exhausted { digest, error, expires: Instant::now() + EXHAUSTED_TTL });
    }

}

#[cfg(test)]
#[path = "request_registry_tests.rs"]
pub(super) mod tests;
