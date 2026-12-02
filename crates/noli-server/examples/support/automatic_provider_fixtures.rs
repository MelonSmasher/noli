use super::*;

/// Gateway account IDs are canonical UUIDs. The readable name is the synthetic
/// credential, so upstream bearer assertions still identify the account.
pub fn account_id(name: &str) -> String {
    let suffix = match name {
        "automatic-source-a" => 'a',
        "automatic-source-b" => 'b',
        "automatic-claude-a" => 'c',
        "automatic-claude-b" => 'd',
        _ => panic!("unknown synthetic account {name}"),
    };
    format!("00000000-0000-4000-8000-00000000000{suffix}")
}

pub async fn actual_providers(engine: &Arc<Runtime>, base: &str, anthropic_base: &str, seed_accounts: bool) -> Result<(String, String)> {
    use noli_gateway::{AccountId, AccountRecord, AccountState, Channel, ProviderFamily, SecretRef, SecretSyncScope};
    use noli_gateway::auth::{CredentialVault, SecretMaterial, OAuthTokenSet, GrantedScopes};
    let owner = engine.clone();
    let base = base.to_owned();
    let anthropic_base = anthropic_base.to_owned();
    let records = tokio::task::spawn_blocking(move || -> Result<Vec<(AccountRecord, &'static str)>> {
        let gateway = owner.profile_gateway();
        let store = gateway.store()?.clone();
        let openai = Arc::new(noli_gateway::provider::openai::OpenAiAdapter::with_endpoints(noli_gateway::provider::openai::OpenAiEndpoints {
            api:format!("{base}/").parse()?,
        })?.with_replay_store(store.clone()));
        let anthropic = Arc::new(noli_gateway::provider::anthropic::AnthropicAdapter::with_base_url(anthropic_base.parse()?)?.with_replay_store(store.clone()));
        for adapter in [openai.clone() as Arc<dyn ProviderAdapter>, anthropic.clone() as Arc<dyn ProviderAdapter>] {
            gateway.catalog()?.replace(adapter.clone());
            gateway.auth()?.register_adapter(adapter);
        }
        let mut records = Vec::new();
        if seed_accounts {
            let now = noli_gateway::auth::lifecycle::now_ms();
            for (name, family, channel, model, adapter) in [
                ("automatic-source-a", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }, SOURCE_MODEL, openai.clone() as Arc<dyn ProviderAdapter>),
                ("automatic-source-b", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }, SOURCE_MODEL, openai as Arc<dyn ProviderAdapter>),
                ("automatic-claude-a", ProviderFamily::Anthropic, Channel::Subscription, CLAUDE_MODEL, anthropic.clone() as Arc<dyn ProviderAdapter>),
                ("automatic-claude-b", ProviderFamily::Anthropic, Channel::Subscription, CLAUDE_MODEL, anthropic as Arc<dyn ProviderAdapter>),
            ] {
                let id = AccountId::new(account_id(name));
                let record = AccountRecord { secret:SecretRef::for_account(&id), id, family, channel, label:"Synthetic native qualification".into(), plan:None,
                    state:AccountState::Ready, origin:gateway.auth()?.accounts.origin.clone(), sync:SecretSyncScope::ThisMachine, created_ms:now, updated_ms:now };
                store.upsert(record.clone())?;
                let mut capabilities = adapter.capabilities(&record, model);
                if family == ProviderFamily::OpenAi && let Some(caps) = capabilities.as_mut() {
                    caps.context_window = Some(SOURCE_CONTEXT);
                    caps.max_output_tokens = Some(SOURCE_OUTPUT);
                }
                store.save_catalog_snapshot(&record.id, now, Some(vec![noli_gateway::provider::DiscoveredModel {
                    id:model.into(), display_name:None, capabilities,
                }]))?;
                records.push((record, name));
            }
        }
        Ok(records)
    }).await??;
    for (record, name) in records {
        let material = if record.channel == Channel::Subscription {
            SecretMaterial::OAuth(OAuthTokenSet { access:name.to_owned().into(), refresh:None,
                expires_ms:noli_gateway::auth::lifecycle::now_ms()+86_400_000, scopes:GrantedScopes::Known(["user:inference".to_owned()].into()), id_token:None,
                extra:std::collections::BTreeMap::from([("subject".into(), "00000000-0000-4000-8000-000000000001".into()),("device_id".into(), "0000000000000000000000000000000000000000000000000000000000000001".into())]) })
        } else { SecretMaterial::ApiKey(name.to_owned().into()) };
        engine.profile_gateway().vault()?.put(&record.secret, &material).await?;
    }
    Ok((account_id("automatic-source-a"), account_id("automatic-source-b")))
}

pub async fn expiration_order(engine: &Arc<Runtime>, b_first: bool) -> Result<()> {
    let store = engine.profile_gateway().store()?.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let now = noli_gateway::auth::lifecycle::now_ms();
        let reader = noli_gateway::quota::QuotaReader::new(store.clone());
        for (id, sooner) in [("automatic-claude-a", !b_first), ("automatic-claude-b", b_first)] {
            let id = noli_gateway::AccountId::new(account_id(id));
            assert_eq!(store.get(&id).ok_or("Synthetic account missing")?.state, noli_gateway::AccountState::Ready);
            assert!(store.policy()?.policy.accounts.get(&id).is_none_or(|rule| rule.enabled), "Both reset-ranked accounts must remain enabled");
            reader.observe(&id, noli_gateway::quota::QuotaObservation {
                windows:vec![noli_gateway::quota::QuotaWindow { window:"5h".into(), used_bp:Some(1000), resets_ms:Some(now+if sooner {3_600_000} else {7_200_000}), limit_window_seconds:Some(18_000) }],
                credits:vec![], retry_after_ms:None, observed_ms:now, source:noli_gateway::quota::QuotaSource::Probe, unified:None,
            })?;
        }
        Ok(())
    }).await??;
    Ok(())
}

pub async fn claude_completion(State(state): State<Provider>, headers: HeaderMap, bytes: axum::body::Bytes) -> axum::response::Response {
    let compressed = headers.get("content-encoding").is_some_and(|encoding| encoding == "gzip");
    let body: Value = tokio::task::spawn_blocking(move || {
        let decoded = if compressed {
            use std::io::Read;
            let mut decoded = Vec::new();
            flate2::read::GzDecoder::new(bytes.as_ref()).read_to_end(&mut decoded).expect("Synthetic gzip body");
            decoded
        } else { bytes.to_vec() };
        serde_json::from_slice(&decoded).expect("Synthetic native Anthropic body")
    }).await.expect("Synthetic request decoder");
    let bearer = headers.get("authorization").and_then(|header| header.to_str().ok()).unwrap_or("").to_owned();
    let index = state.sequence.fetch_add(1, Ordering::SeqCst);
    state.requests.lock().push(json!({"bearer":bearer,"body":body,"family":"anthropic"}));
    assert_eq!(body["model"], CLAUDE_MODEL);
    assert_eq!(bearer, *state.expected_claude.lock(), "ExpiringSoonest must choose earliest reset while both accounts stay eligible");
    assert!(!headers.contains_key("x-noli-model-role"));
    let text = body.to_string();
    assert!(text.contains(RECEIPT), "Actual Anthropic destination lost original completed action");
    for forbidden in [OPAQUE, "encrypted_content", "previous_response_id", "Preserve completed work"] { assert!(!text.contains(forbidden), "Foreign reasoning reached Anthropic: {forbidden}"); }
    let marker = if text.contains("AUTOMATIC_RESTART:") { "RESTART_OK" }
        else if text.contains("AUTOMATIC_RECONNECT:") { "RECONNECT_OK" }
        else if text.contains("AUTOMATIC_ROLE_SECOND:") { "ROLE_SECOND_OK" }
        else if text.contains("AUTOMATIC_ROLE:") { "ROLE_OK" }
        else if text.contains("AUTOMATIC_QUOTA:") { "QUOTA_OK" }
        else { "ANTHROPIC_COMPOSER_OK" };
    // Anthropic signatures are portable across accounts (and a tool loop needs
    // them), so the account move keeps the same-model thinking block intact.
    if marker == "QUOTA_OK" { assert!(text.contains("native-claude-a-"), "Account move dropped same-model Anthropic thinking"); }
    let signature = format!("native-claude-{}-{index}", if bearer.ends_with("automatic-claude-a") {"a"} else {"b"});
    anthropic_sse(vec![
        json!({"type":"message_start","message":{"id":format!("msg-native-{index}"),"type":"message","role":"assistant","model":CLAUDE_MODEL,"content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":64,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Keep completed work"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":signature}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":marker}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":12}}),
        json!({"type":"message_stop"}),
    ])
}

/// Anthropic Messages streams name every event; unnamed frames are not its wire format.
fn anthropic_sse(frames: Vec<Value>) -> axum::response::Response {
    ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], frames.into_iter()
        .map(|frame| format!("event: {}\ndata: {frame}\n\n", frame["type"].as_str().unwrap_or("message"))).collect::<String>()).into_response()
}
