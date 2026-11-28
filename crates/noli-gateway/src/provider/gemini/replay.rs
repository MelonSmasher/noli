//! Authenticate native thought signatures before destination-specific projection.
use crate::caller::CallerIdentity;
use crate::canonical::{CanonicalRequest, ContentPart, ReasoningOrigin, StreamEvent, WireProtocol};
use crate::provider::ProviderError;
use bytes::Bytes;
use serde_json::Value;
use super::super::openai::reasoning::{ReplayGuard, ReplayBinding, caller_fingerprint};

fn invalid() -> ProviderError {
    ProviderError::Unsupported("Gemini thought signature requires authenticated provenance".into())
}
fn signature(value: &Value) -> Result<Option<&str>, ProviderError> {
    let Some(fields) = value.as_object() else { return Ok(None) };
    if fields.contains_key("thoughtSignature") && fields.contains_key("thought_signature") { return Err(invalid()); }
    let value = fields.get("thoughtSignature").or_else(|| fields.get("thought_signature"));
    value.map(|value| value.as_str().filter(|s| !s.is_empty()).ok_or_else(invalid)).transpose()
}
fn parts(value: &Value) -> Vec<&Value> {
    let mut out = Vec::new();
    if let Some(contents) = value.get("contents").and_then(Value::as_array) {
        for content in contents {
            if let Some(parts) = content.get("parts").and_then(Value::as_array) { out.extend(parts); }
        }
    }
    if let Some(candidates) = value.get("candidates").and_then(Value::as_array) {
        for candidate in candidates {
            if let Some(parts) = candidate.pointer("/content/parts").and_then(Value::as_array) { out.extend(parts); }
        }
    }
    if let Some(parts) = value.get("parts").and_then(Value::as_array) { out.extend(parts); }
    out
}
fn part_claims(part: &ContentPart, out: &mut Vec<(String, Option<ReasoningOrigin>)>) -> Result<(), ProviderError> {
    match part {
        ContentPart::Reasoning { signature: Some(sig), .. } => {
            if sig.value.is_empty() { return Err(invalid()); }
            out.push((sig.value.clone(), sig.origin.clone()));
        }
        ContentPart::ProviderNative { protocol: WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions, raw } => {
            let value: Value = raw.parse().map_err(|_| invalid())?;
            if let Some(sig) = signature(&value)? { out.push((sig.to_owned(), None)); }
        }
        // Tool result payloads are user data, not provider-signed parts.
        _ => {}
    }
    Ok(())
}
pub(super) async fn project(
    guard: &ReplayGuard, request: &CanonicalRequest, caller: &CallerIdentity,
    target: Option<&ReasoningOrigin>, protocol: WireProtocol, bytes: Bytes,
) -> Result<Bytes, ProviderError> {
    if !matches!(protocol, WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions) { return Ok(bytes); }
    let mut claims = Vec::new();
    for part in request.system.iter().chain(request.messages.iter().flat_map(|message| &message.content)) {
        part_claims(part, &mut claims)?;
    }
    let origins = guard.authenticate_signatures(&claims, caller).await?;
    if origins.iter().flatten().any(|origin| origin.family != crate::provider::ProviderFamily::Gemini) { return Err(invalid()); }
    let Some(target) = target.cloned() else { return Ok(bytes) };
    if origins.iter().all(|origin| origin.as_ref() == Some(&target)) { return Ok(bytes); }
    if protocol != WireProtocol::GeminiGenerate { return Err(invalid()); }
    tokio::task::spawn_blocking(move || {
        let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        let mut changed = false;
        let mut project_content = |content: &mut Value| -> Result<(), ProviderError> {
            if let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) {
                let mut keep = Vec::with_capacity(parts.len());
                for part in parts.iter_mut() {
                    let Some(sig) = signature(part)? else { keep.push(true); continue };
                    let Some(index) = claims.iter().position(|claim| claim.0 == sig) else { return Err(invalid()) };
                    // Unrecorded (pre-provenance) signatures are omitted like foreign ones.
                    if origins[index].as_ref() == Some(&target) { keep.push(true); continue; }
                    changed = true;
                    // Another model's thought is never replayed, even as plain
                    // text. Signed tool calls and visible text keep their values.
                    if part.get("thought").and_then(Value::as_bool) == Some(true) { keep.push(false); continue; }
                    let fields = part.as_object_mut().ok_or_else(invalid)?;
                    fields.remove("thoughtSignature"); fields.remove("thought_signature");
                    keep.push(true);
                }
                let mut keep = keep.into_iter();
                parts.retain(|_| keep.next().unwrap_or(true));
            }
            Ok(())
        };
        if let Some(contents) = value.get_mut("contents").and_then(Value::as_array_mut) {
            for content in contents.iter_mut() { project_content(content)?; }
            // A turn that held only foreign thoughts is omitted, not sent empty.
            contents.retain(|content| content.get("parts").and_then(Value::as_array).is_none_or(|parts| !parts.is_empty()));
        }
        if let Some(system) = value.get_mut("systemInstruction") { project_content(system)?; }
        if !changed { return Ok(bytes); }
        serde_json::to_vec(&value).map(Bytes::from).map_err(|_| invalid())
    }).await.map_err(|_| invalid())?
}
pub(super) async fn observe(
    guard: &ReplayGuard, caller: Option<&CallerIdentity>, origin: &ReasoningOrigin,
    raw: &[u8], events: &mut [StreamEvent],
) -> Result<(), ProviderError> {
    let mut values = Vec::new();
    if let Ok(value) = serde_json::from_slice::<Value>(raw) {
        for part in parts(&value) {
            if let Some(sig) = signature(part)? { values.push(sig.to_owned()); }
        }
    }
    for event in events {
        match event {
            StreamEvent::ReasoningSignature { sig, .. } => { values.push(sig.value.clone()); sig.origin = Some(origin.clone()); }
            StreamEvent::ContentBlock { content, .. } => {
                let mut claims = Vec::new(); part_claims(content, &mut claims)?;
                values.extend(claims.into_iter().map(|claim| claim.0));
                if let ContentPart::Reasoning { signature: Some(sig), .. } = content { sig.origin = Some(origin.clone()); }
            }
            _ => {}
        }
    }
    let refs: Vec<&str> = values.iter().map(String::as_str).collect();
    guard.observe_signatures(&refs, &ReplayBinding { caller: caller.map(caller_fingerprint), origin: origin.clone() }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caller::{CallerKind, Component, TokenScope};
    use crate::provider::ProviderFamily;
    use serde_json::json;

    fn caller(task: &str) -> CallerIdentity {
        CallerIdentity {
            machine: crate::ids::MachineId::new("machine"),
            kind: CallerKind::Background { component: Component::ThreadTitle, task_id: task.into() },
            scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
        }
    }
    fn origin(account: &str) -> ReasoningOrigin {
        ReasoningOrigin { family: ProviderFamily::Gemini, account: crate::ids::AccountId::new(account), upstream_model: "gemini-3-pro".into() }
    }
    fn request(bytes: &[u8]) -> CanonicalRequest {
        crate::protocol::gemini::parse_request(bytes, Some("gemini-3-pro")).unwrap()
    }
    async fn bind(guard: &ReplayGuard, caller: &CallerIdentity, origin: &ReasoningOrigin, signature: &str) {
        guard.observe_signatures(&[signature], &ReplayBinding { caller: Some(caller_fingerprint(caller)), origin: origin.clone() }).await.unwrap();
    }
    #[tokio::test]
    async fn authenticates_before_projection_and_preserves_same_origin_bytes() {
        let guard = ReplayGuard::default(); let caller = caller("one"); let source = origin("a");
        let bytes = Bytes::from_static(br#"{ "contents": [{"role":"model","parts":[{"text":"visible","thoughtSignature":"signed"}]}] }"#);
        let req = request(&bytes);
        // Unrecorded (pre-provenance) signatures are omitted, never replayed.
        let projected: Value = serde_json::from_slice(&project(&guard, &req, &caller, Some(&origin("b")), WireProtocol::GeminiGenerate, bytes.clone()).await.unwrap()).unwrap();
        assert!(projected["contents"][0]["parts"][0].get("thoughtSignature").is_none(), "{projected}");
        assert_eq!(projected["contents"][0]["parts"][0]["text"], "visible");
        bind(&guard, &caller, &source, "signed").await;
        assert_eq!(project(&guard, &req, &caller, None, WireProtocol::GeminiGenerate, bytes.clone()).await.unwrap(), bytes);
        assert_eq!(project(&guard, &req, &caller, Some(&source), WireProtocol::GeminiGenerate, bytes.clone()).await.unwrap(), bytes);
        assert!(project(&guard, &req, &super::tests::caller("other"), Some(&origin("b")), WireProtocol::GeminiGenerate, bytes).await.is_err());
    }
    #[tokio::test]
    async fn mixed_origins_project_only_part_signatures_not_tool_payloads() {
        let guard = ReplayGuard::default(); let caller = caller("one"); let a = origin("a"); let b = origin("b");
        bind(&guard, &caller, &a, "old").await; bind(&guard, &caller, &b, "current").await;
        let body = json!({"contents":[{"role":"model","parts":[
            {"functionCall":{"id":"call1","name":"run","args":{"thoughtSignature":"user-data","signature":"keep"}},"thoughtSignature":"old"},
            {"text":"visible","thoughtSignature":"current"}]},
            {"role":"user","parts":[{"functionResponse":{"id":"call1","name":"run","response":{"thoughtSignature":"result-data","text":"done"}}}]}]});
        let bytes = Bytes::from(serde_json::to_vec(&body).unwrap()); let req = request(&bytes);
        let projected = project(&guard, &req, &caller, Some(&b), WireProtocol::GeminiGenerate, bytes).await.unwrap();
        let value: Value = serde_json::from_slice(&projected).unwrap();
        assert!(value["contents"][0]["parts"][0].get("thoughtSignature").is_none());
        assert_eq!(value["contents"][0]["parts"][0]["functionCall"], body["contents"][0]["parts"][0]["functionCall"]);
        assert_eq!(value["contents"][1], body["contents"][1]);
        assert_eq!(value["contents"][0]["parts"][1], body["contents"][0]["parts"][1]);
    }
    #[tokio::test]
    async fn foreign_thoughts_are_omitted_not_replayed_as_text() {
        let guard = ReplayGuard::default(); let caller = caller("one"); let a = origin("a"); let b = origin("b");
        bind(&guard, &caller, &a, "foreign-thought").await; bind(&guard, &caller, &b, "current").await;
        let body = json!({"contents":[
            {"role":"user","parts":[{"text":"question"}]},
            {"role":"model","parts":[{"text":"private reasoning","thought":true,"thoughtSignature":"foreign-thought"}]},
            {"role":"model","parts":[{"text":"own reasoning","thought":true,"thoughtSignature":"current"},{"text":"answer"}]},
            {"role":"user","parts":[{"text":"next"}]}]});
        let bytes = Bytes::from(serde_json::to_vec(&body).unwrap()); let req = request(&bytes);
        let projected = project(&guard, &req, &caller, Some(&b), WireProtocol::GeminiGenerate, bytes).await.unwrap();
        let value: Value = serde_json::from_slice(&projected).unwrap();
        assert!(!value.to_string().contains("private reasoning"), "{value}");
        assert_eq!(value["contents"].as_array().unwrap().len(), 3, "the thought-only turn is omitted, not sent empty");
        assert_eq!(value["contents"][1], body["contents"][2], "the destination's own signed thought stays exact");
    }
    #[test]
    fn signature_discovery_does_not_recurse_into_tool_data() {
        let body = json!({"candidates":[{"content":{"parts":[{"functionCall":{"args":{"thoughtSignature":"untrusted"}},"thoughtSignature":"real"}]}}]});
        let found: Vec<_> = parts(&body).into_iter().map(|part| signature(part).unwrap()).collect();
        assert_eq!(found, vec![Some("real")]);
        assert!(signature(&json!({"thoughtSignature":42})).is_err());
        assert!(signature(&json!({"thoughtSignature":""})).is_err());
    }
    #[tokio::test]
    async fn durable_signatures_survive_restart_and_cache_eviction() {
        let directory = tempfile::tempdir().unwrap();
        let caller = caller("restart"); let origin = origin("a");
        let bytes = Bytes::from_static(br#"{"contents":[{"role":"model","parts":[{"text":"visible","thoughtSignature":"restart-signature"}]}]}"#);
        let req = request(&bytes);
        {
            let store = std::sync::Arc::new(crate::ledger::store::GatewayStore::open(directory.path()).unwrap());
            let guard = ReplayGuard::persistent(store);
            bind(&guard, &caller, &origin, "restart-signature").await;
            let values: Vec<String> = (0..16_385).map(|index| format!("cache-{index}")).collect();
            let refs: Vec<&str> = values.iter().map(String::as_str).collect();
            guard.observe_signatures(&refs, &ReplayBinding { caller: Some(caller_fingerprint(&caller)), origin: origin.clone() }).await.unwrap();
            assert_eq!(project(&guard, &req, &caller, Some(&origin), WireProtocol::GeminiGenerate, bytes.clone()).await.unwrap(), bytes);
        }
        let store = std::sync::Arc::new(crate::ledger::store::GatewayStore::open(directory.path()).unwrap());
        let guard = ReplayGuard::persistent(store);
        assert_eq!(project(&guard, &req, &caller, Some(&origin), WireProtocol::GeminiGenerate, bytes.clone()).await.unwrap(), bytes);
    }
    #[tokio::test]
    async fn conflicting_authenticated_observations_poison_signature() {
        let guard = ReplayGuard::default(); let owner = caller("owner"); let other = caller("other"); let source = origin("a");
        bind(&guard, &owner, &source, "collision").await;
        assert!(guard.observe_signatures(&["collision"], &ReplayBinding { caller: Some(caller_fingerprint(&other)), origin: source.clone() }).await.is_err());
        let bytes = Bytes::from_static(br#"{"contents":[{"role":"model","parts":[{"text":"visible","thoughtSignature":"collision"}]}]}"#);
        let req = request(&bytes);
        for caller in [&owner, &other] {
            assert!(project(&guard, &req, caller, Some(&origin("b")), WireProtocol::GeminiGenerate, bytes.clone()).await.is_err());
        }
    }
}
