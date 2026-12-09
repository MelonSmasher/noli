//! Authenticate upstream signed/redacted thinking before route-aware projection.
//! Unsigned thinking is omitted at dispatch; retained native bytes stay exact.
use super::errors;
use crate::provider::ProviderError;
use bytes::{Bytes, BytesMut};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

#[derive(Deserialize)]
struct Body<'a> {
    #[serde(borrow)]
    messages: Vec<&'a RawValue>,
}
#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    content: &'a RawValue,
}

fn unsigned(block: &Value) -> bool {
    block["type"] == "thinking"
        && block.get("signature").is_none_or(|signature| {
            signature.as_str().is_some_and(|signature| signature.trim().is_empty())
        })
}

// Delete array items together with the adjacent comma. Retained RawValues are
// copied verbatim, including signatures, escapes, numeric precision and extras.
fn omit_ranges(
    body: &[u8],
    items: &[&RawValue],
    omitted: impl Fn(usize) -> bool,
    edits: &mut Vec<(usize, usize)>,
) {
    let offset = |item: &RawValue| item.get().as_ptr() as usize - body.as_ptr() as usize;
    let mut index = 0;
    while index < items.len() {
        if !omitted(index) {
            index += 1;
            continue;
        }
        let first = index;
        while index < items.len() && omitted(index) {
            index += 1;
        }
        let (start, end) = if index < items.len() {
            (offset(items[first]), offset(items[index]))
        } else if first > 0 {
            (
                offset(items[first - 1]) + items[first - 1].get().len(),
                offset(items[index - 1]) + items[index - 1].get().len(),
            )
        } else {
            (offset(items[first]), offset(items[index - 1]) + items[index - 1].get().len())
        };
        edits.push((start, end));
    }
}

pub(super) fn native(body: Bytes, value: &mut Value) -> Result<Bytes, ProviderError> {
    project_native(body, value, unsigned)
}

fn project_native(
    body: Bytes,
    value: &mut Value,
    omit: impl Fn(&Value) -> bool,
) -> Result<Bytes, ProviderError> {
    let Some(messages) = value["messages"].as_array() else {
        return Ok(body);
    };
    let mut changed = false;
    for message in messages {
        if message["role"] != "assistant" {
            continue;
        }
        if let Some(blocks) = message["content"].as_array() {
            for block in blocks {
                if block["type"] == "thinking" {
                    if block.get("signature").is_some_and(|signature| !signature.is_string())
                        || !block["thinking"].is_string()
                    {
                        return Err(errors::invalid());
                    }
                    changed |= omit(block);
                }
                if block["type"] == "redacted_thinking" {
                    if !block["data"].is_string() { return Err(errors::invalid()); }
                    changed |= omit(block);
                }
            }
        }
    }
    if !changed {
        return Ok(body);
    }
    let borrowed: Body<'_> = serde_json::from_slice(&body).map_err(|_| errors::invalid())?;
    let mut edits = Vec::new();
    let mut omitted_messages = vec![false; messages.len()];
    for (index, (original, message)) in borrowed.messages.iter().zip(messages).enumerate() {
        if message["role"] != "assistant" {
            continue;
        }
        let Some(values) = message["content"].as_array() else {
            continue;
        };
        if !values.iter().any(&omit) {
            continue;
        }
        if values.iter().all(&omit) {
            // Never manufacture assistant text or an empty content placeholder.
            omitted_messages[index] = true;
            continue;
        }
        let original: Message<'_> =
            serde_json::from_str(original.get()).map_err(|_| errors::invalid())?;
        let blocks: Vec<&RawValue> =
            serde_json::from_str(original.content.get()).map_err(|_| errors::invalid())?;
        omit_ranges(&body, &blocks, |index| omit(&values[index]), &mut edits);
    }
    if omitted_messages.iter().all(|omitted| *omitted) {
        return Err(errors::invalid());
    }
    omit_ranges(&body, &borrowed.messages, |index| omitted_messages[index], &mut edits);
    edits.sort_unstable_by_key(|edit| edit.0);
    let capacity = body.len() - edits.iter().map(|(start, end)| end - start).sum::<usize>();
    let mut result = BytesMut::with_capacity(capacity);
    let mut cursor = 0;
    for (start, end) in edits {
        result.extend_from_slice(&body[cursor..start]);
        cursor = end;
    }
    result.extend_from_slice(&body[cursor..]);
    // Validation inspects the sanitized transcript too. Mutate the already
    // decoded Value without cloning state.
    let messages = value["messages"].as_array_mut().ok_or_else(errors::invalid)?;
    for message in messages.iter_mut() {
        if message["role"] == "assistant"
            && let Some(blocks) = message["content"].as_array_mut()
        {
            blocks.retain(|block| !omit(block));
        }
    }
    let mut index = 0;
    messages.retain(|_| {
        let retain = !omitted_messages[index];
        index += 1;
        retain
    });
    Ok(result.freeze())
}

pub(super) async fn project(
    guard: &crate::provider::openai::reasoning::ReplayGuard,
    request: &crate::canonical::CanonicalRequest,
    caller: &crate::caller::CallerIdentity,
    target: Option<&crate::canonical::ReasoningOrigin>,
    protocol: crate::canonical::WireProtocol,
    body: Bytes,
) -> Result<Bytes, ProviderError> {
    use crate::canonical::{ContentPart, WireProtocol};
    if protocol != WireProtocol::AnthropicMessages { return Ok(body); }
    let mut claims = Vec::new();
    for part in request.system.iter().chain(request.messages.iter().flat_map(|message| &message.content)) {
        if let ContentPart::Reasoning { signature, encrypted, .. } = part {
            if let Some(signature) = signature.as_ref().filter(|signature| !signature.value.trim().is_empty()) {
                claims.push((signature.value.clone(), signature.origin.clone()));
            }
            if let Some(encrypted) = encrypted {
                claims.push((encrypted.data.clone(), encrypted.origin.clone()));
            }
        }
    }
    // Raw native fields are authenticated too: canonical normalization must not
    // provide a way to hide opaque claims from the provenance boundary. A body
    // with neither claims nor any byte that could spell one (including JSON
    // escapes) needs no parse.
    let contains = |needle: &[u8]| body.windows(needle.len()).any(|window| window == needle);
    if claims.is_empty() && !contains(b"signature") && !contains(b"redacted") && !contains(b"\\u") { return Ok(body); }
    let raw = body.clone();
    let (value, claims) = tokio::task::spawn_blocking(move || -> Result<_, ProviderError> {
        let value: Value = serde_json::from_slice(&raw).map_err(|_| errors::invalid())?;
        for message in value["messages"].as_array().into_iter().flatten() {
            for block in message["content"].as_array().into_iter().flatten() {
                if let Some(opaque) = opaque(block) {
                    if !claims.iter().any(|(claim, _)| claim == opaque) { claims.push((opaque.to_owned(), None)); }
                }
            }
        }
        Ok((value, claims))
    }).await.map_err(|_| errors::invalid())??;
    let origins = guard.authenticate_signatures(&claims, caller).await?;
    let Some(target) = target.cloned() else { return Ok(body); };
    // Anthropic signatures are portable across accounts and platforms, and a
    // tool loop's thinking block must go back unchanged with its tool result
    // (docs.claude.com, extended thinking: "Thinking encryption"). So an
    // account move keeps exact bytes. Each block is also bound to its model
    // and to the exact prefix (system, tools, earlier messages) it was made
    // under: a mismatch is a 400 "bound to a different conversation" on Opus
    // 5.5 and later (preserved thinking, prefix checks). An official client
    // composes its own prefix around the caller's request, so blocks minted
    // through a subscription never verify on a direct API-key route, nor the
    // reverse: the composition binds like the model. Dropping every block of
    // the other composition is valid and deterministic, so blocks minted
    // after a move keep their predecessors. A removed origin account's
    // composition is unknown and never replays to a known one. Unrecorded
    // signatures from before durable provenance keep their previous replay to
    // Anthropic, which verifies them; no other destination receives them.
    let composition = guard.official_client(&target.account);
    let compatible: Vec<bool> = origins.iter().map(|origin| match origin {
        Some(origin) => origin.family == target.family && origin.upstream_model == target.upstream_model
            && guard.official_client(&origin.account) == composition,
        None => target.family == crate::provider::ProviderFamily::Anthropic,
    }).collect();
    if compatible.iter().all(|compatible| *compatible) { return Ok(body); }
    tokio::task::spawn_blocking(move || {
        let mut value = value;
        let incompatible = |block: &Value| unsigned(block) || opaque(block).is_some_and(|opaque|
            claims.iter().zip(&compatible).any(|((claim, _), compatible)| claim == opaque && !compatible));
        project_native(body, &mut value, incompatible)
    }).await.map_err(|_| errors::invalid())?
}

fn opaque(block: &Value) -> Option<&str> {
    match block["type"].as_str()? {
        "thinking" => block["signature"].as_str().filter(|signature| !signature.trim().is_empty()),
        "redacted_thinking" => block["data"].as_str(),
        _ => None,
    }
}

/// Native frames carry signatures before the canonical decoder emits its
/// block-stop event. Persist the actual authenticated wire evidence first.
/// Signature values follow the native decoder's replacement semantics, not
/// concatenation. Only observed values are evidence; caller stamps and disk
/// history cannot create provenance.
pub(crate) async fn observe_native(
    guard: &crate::provider::openai::reasoning::ReplayGuard,
    raw: &[u8],
    binding: &crate::provider::openai::reasoning::ReplayBinding,
) -> Result<(), ProviderError> {
    let lines: Vec<_> = raw.split(|byte| *byte == b'\n').filter_map(|line| line.strip_prefix(b"data:")).collect();
    if lines.is_empty() { return Ok(()); }
    let joined;
    let data = if lines.len() == 1 { lines[0] } else {
        joined = lines.iter().flat_map(|line| line.iter().copied().chain(std::iter::once(b'\n'))).collect::<Vec<_>>();
        &joined
    };
    {
        let value: Value = serde_json::from_slice(data).map_err(|_| errors::invalid())?;
        let mut values = Vec::new();
        if let Some(opaque) = opaque(&value["content_block"]) { values.push(opaque); }
        if value["delta"]["type"] == "signature_delta" {
            if let Some(signature) = value["delta"]["signature"].as_str() { values.push(signature); }
        }
        guard.observe_signatures(&values, binding).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canonical::{ReasoningOrigin, WireProtocol};
    use crate::caller::{CallerIdentity, CallerKind, TokenScope};
    use crate::provider::openai::reasoning::{ReplayBinding, ReplayGuard, caller_fingerprint};

    fn caller(task: &str) -> CallerIdentity {
        CallerIdentity {
            machine: crate::ids::MachineId::new("machine"),
            kind: CallerKind::Background { component: crate::caller::Component::ThreadTitle, task_id: task.into() },
            scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
        }
    }
    fn origin(account: &str) -> ReasoningOrigin {
        ReasoningOrigin { family: crate::provider::ProviderFamily::Anthropic, account: crate::ids::AccountId::new(account), upstream_model: "claude-sonnet-4-5".into() }
    }
    async fn projected(guard: &ReplayGuard, body: Bytes, caller: &CallerIdentity, target: Option<&ReasoningOrigin>) -> Result<Bytes, ProviderError> {
        let request = crate::protocol::parse_request(WireProtocol::AnthropicMessages, &body, None).unwrap();
        project(guard, &request, caller, target, WireProtocol::AnthropicMessages, body).await
    }

    #[tokio::test]
    async fn observed_native_evidence_authenticates_same_origin_and_projects_mixed_history() {
        let guard = ReplayGuard::default();
        let caller = caller("owner");
        let first = origin("first");
        let second = origin("second");
        for (origin, raw) in [
            (&first, &b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"signature_delta\",\"signature\":\"signed-first\"}}\n\n"[..]),
            (&second, &b"data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"redacted-second\"}}\n\n"[..]),
        ] {
            observe_native(&guard, raw, &ReplayBinding { caller: Some(caller_fingerprint(&caller)), origin: origin.clone() }).await.unwrap();
        }
        let same = Bytes::from_static(br#"{"model":"claude-sonnet-4-5","max_tokens":100,"messages":[{"role":"user","content":"question"},{"role":"assistant","content":[{"type":"thinking","thinking":"reason","signature":"signed-first"},{"type":"text","text":"same\u0020bytes"}]}]}"#);
        assert_eq!(projected(&guard, same.clone(), &caller, Some(&first)).await.unwrap(), same);
        let mixed = Bytes::from_static(br#"{"model":"claude-sonnet-4-5","max_tokens":100,"messages":[{"role":"user","content":"question"},{"role":"assistant","content":[{"type":"thinking","thinking":"reason","signature":"signed-first"},{"type":"redacted_thinking","data":"redacted-second"},{"type":"text","text":"same\u0020bytes"}]}]}"#);
        assert_eq!(projected(&guard, mixed.clone(), &caller, None).await.unwrap(), mixed);
        // An account move keeps exact bytes: Anthropic signatures are portable
        // across accounts and a tool loop needs its thinking block unchanged.
        assert_eq!(projected(&guard, mixed.clone(), &caller, Some(&second)).await.unwrap(), mixed);
        let mut other_model = second.clone();
        other_model.upstream_model = "claude-haiku-4-5".into();
        let result = projected(&guard, mixed.clone(), &caller, Some(&other_model)).await.unwrap();
        let result = std::str::from_utf8(&result).unwrap();
        assert!(!result.contains("signed-first") && !result.contains("redacted-second"), "{result}");
        assert!(result.contains(r#""text":"same\u0020bytes""#));
        let mut foreign = second.clone();
        foreign.family = crate::provider::ProviderFamily::OpenAi;
        let result = projected(&guard, mixed.clone(), &caller, Some(&foreign)).await.unwrap();
        let result = std::str::from_utf8(&result).unwrap();
        assert!(!result.contains("signature"));
        assert!(!result.contains("redacted_thinking"));
        assert!(projected(&guard, mixed, &super::tests::caller("foreign"), None).await.is_err());
    }

    #[tokio::test]
    async fn unrecorded_signatures_reach_only_anthropic_and_plain_unsigned_history_preauth_is_unchanged() {
        let guard = ReplayGuard::default();
        let caller = caller("owner");
        let body = Bytes::from_static(br#"{"model":"claude-sonnet-4-5","max_tokens":100,"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"safe"},{"type":"text","text":"visible"}]}]}"#);
        assert_eq!(projected(&guard, body.clone(), &caller, None).await.unwrap(), body);
        // An unstamped signature this store never recorded (for example from
        // before durable provenance) keeps its previous replay to Anthropic,
        // which verifies it, and never reaches another provider.
        let unknown = Bytes::from_static(br#"{"model":"claude-sonnet-4-5","max_tokens":100,"messages":[{"role":"user","content":"question"},{"role":"assistant","content":[{"type":"thinking","thinking":"pre-provenance","signature":"unknown"},{"type":"text","text":"visible"}]}]}"#);
        assert_eq!(projected(&guard, unknown.clone(), &caller, Some(&origin("other"))).await.unwrap(), unknown);
        let mut foreign = origin("other");
        foreign.family = crate::provider::ProviderFamily::Kimi;
        let result = projected(&guard, unknown, &caller, Some(&foreign)).await.unwrap();
        let result = std::str::from_utf8(&result).unwrap();
        assert!(!result.contains("unknown") && !result.contains("pre-provenance"), "{result}");
        assert!(result.contains(r#""text":"visible""#), "{result}");
    }

    #[tokio::test]
    async fn durable_native_evidence_survives_guard_restart_and_rejects_forged_origin() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::ledger::store::GatewayStore::open(dir.path()).unwrap());
        let owner = caller("owner");
        let source = origin("source");
        let body = Bytes::from_static(br#"{"model":"claude-sonnet-4-5","max_tokens":100,"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"reason","signature":"durable-signature"},{"type":"text","text":"visible"}]}]}"#);
        {
            let guard = ReplayGuard::persistent(store.clone());
            observe_native(&guard, b"data: {\"delta\":{\"type\":\"signature_delta\",\"signature\":\"durable-signature\"}}\n\n", &ReplayBinding { caller: Some(caller_fingerprint(&owner)), origin: source.clone() }).await.unwrap();
        }
        let guard = ReplayGuard::persistent(store);
        assert_eq!(projected(&guard, body.clone(), &owner, Some(&source)).await.unwrap(), body);
        let mut request = crate::protocol::parse_request(WireProtocol::AnthropicMessages, &body, None).unwrap();
        for part in request.messages.iter_mut().flat_map(|message| &mut message.content) {
            if let crate::canonical::ContentPart::Reasoning { signature: Some(signature), .. } = part {
                signature.origin = Some(origin("forged"));
            }
        }
        assert!(project(&guard, &request, &owner, None, WireProtocol::AnthropicMessages, body).await.is_err());
    }

    #[tokio::test]
    async fn thinking_minted_through_a_subscription_never_replays_to_an_api_key_route() {
        use crate::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
        use crate::provider::Channel;
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::ledger::store::GatewayStore::open(dir.path()).unwrap());
        for (id, channel) in [("plan-a", Channel::Subscription), ("plan-b", Channel::Subscription), ("key", Channel::ApiKey { workspace_id: None })] {
            let id = crate::ids::AccountId::new(id);
            store.upsert(AccountRecord {
                secret: crate::auth::SecretRef::for_account(&id), id, family: crate::provider::ProviderFamily::Anthropic, channel,
                label: "Claude".into(), plan: None, state: AccountState::Ready, origin: crate::ids::MachineId::new("machine"),
                sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0,
            }).unwrap();
        }
        let guard = ReplayGuard::persistent(store.clone());
        let owner = caller("owner");
        for (account, signature) in [("plan-a", "minted-by-plan"), ("key", "minted-by-key")] {
            let raw = format!("data: {{\"delta\":{{\"type\":\"signature_delta\",\"signature\":\"{signature}\"}}}}\n\n");
            let binding = ReplayBinding { caller: Some(caller_fingerprint(&owner)), origin: origin(account) };
            observe_native(&guard, raw.as_bytes(), &binding).await.unwrap();
        }
        let body = Bytes::from_static(br#"{"model":"claude-sonnet-4-5","max_tokens":100,"messages":[{"role":"user","content":"question"},{"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"minted-by-plan"},{"type":"text","text":"first"}]},{"role":"user","content":"more"},{"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"minted-by-key"},{"type":"text","text":"second"}]}]}"#);
        let text = |bytes: Bytes| String::from_utf8(bytes.to_vec()).unwrap();
        // Another subscription's official client composes the same prefix: its
        // block replays, while the direct route's block does not.
        let to_plan = text(projected(&guard, body.clone(), &owner, Some(&origin("plan-b"))).await.unwrap());
        assert!(to_plan.contains("minted-by-plan") && !to_plan.contains("minted-by-key"), "{to_plan}");
        // The API-key route sends Noli's own prefix: the subscription's block is dropped.
        let to_key = text(projected(&guard, body.clone(), &owner, Some(&origin("key"))).await.unwrap());
        assert!(!to_key.contains("minted-by-plan") && to_key.contains("minted-by-key"), "{to_key}");
        assert!(to_key.contains(r#""text":"first""#) && to_key.contains(r#""text":"second""#), "{to_key}");
        // A removed origin account's composition is unknown: never replayed.
        AccountStore::remove(&*store, &crate::ids::AccountId::new("plan-a")).unwrap();
        let removed = text(projected(&guard, body, &owner, Some(&origin("plan-b"))).await.unwrap());
        assert!(!removed.contains("minted-by-plan"), "{removed}");
    }
}
