//! Account-scoped metered OpenAI API discovery. Only upstream advertisements become
//! eligibility metadata; model-name aliases, entitlements and prices are not guessed.
use super::*;
use crate::provider::{ModelMetadata, ModelServiceTier};

pub(super) async fn discover(
    adapter: &OpenAiAdapter,
    account: &AccountCtx,
    cancel: &CancellationToken,
) -> Result<Vec<DiscoveredModel>, ProviderError> {
    if account.record.family != ProviderFamily::OpenAi || !matches!(account.record.channel, Channel::ApiKey { .. }) {
        return Err(ProviderError::Unsupported("OpenAI account channel or family".into()));
    }
    let url = adapter.endpoint(&account.record.channel, "models")?;
    let headers = authenticated_headers(&account.headers, &HeaderMap::new(), &account.access)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let response = guarded(cancel, deadline, adapter.client(account.proxy.as_ref())?
        .get(url).headers(headers).send()).await?.map_err(transport_error)?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = collect(response, cancel, deadline, BODY_LIMIT).await?;
    if !(200..300).contains(&status) {
        return Err(errors::upstream(status, &headers, &bytes, crate::auth::lifecycle::now_ms()));
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| wire_error())?;
    let models = value["data"].as_array().ok_or_else(wire_error)?;
    models.iter().map(|model| parse_model(adapter, account, model)).collect()
}

fn parse_model(
    adapter: &OpenAiAdapter,
    account: &AccountCtx,
    model: &Value,
) -> Result<DiscoveredModel, ProviderError> {
    let id = model["id"]
        .as_str().ok_or_else(wire_error)?.to_owned();
    let reported_context = positive_u64(model, "context_window")?;
    let reported_output = positive_u64(model, "max_output_tokens")?
        .map(u32::try_from).transpose().map_err(|_| wire_error())?;
    // Unknown advertised effort levels cannot be requested by the Gateway.
    let default_effort = text(model, "default_reasoning_level")?
        .and_then(|level| level.parse::<Effort>().ok());
    let reported_levels = optional_array(model, "supported_reasoning_levels")?;
    let metadata = ModelMetadata {
        description: text(model, "description")?,
        aliases: string_list(model, "aliases")?,
        variant_of: text(model, "variant_of")?,
        default_effort,
        max_context_window: positive_u64(model, "max_context_window")?,
        service_tiers: service_tiers(model)?,
        prefer_websockets: boolean(model, "prefer_websockets")?,
        ..Default::default()
    };
    let mut capabilities = adapter.capabilities(&account.record, &id).or_else(|| {
        (!image_model(&id) && (reported_context.is_some() || reported_output.is_some()
            || reported_levels.is_some() || metadata != ModelMetadata::default()))
            .then(ModelCapabilities::default)
    });
    let known_reasoning_profile = capabilities.as_ref().is_some_and(|caps| caps.reasoning);
    if let Some(caps) = &mut capabilities {
        caps.context_window = reported_context.or(caps.context_window);
        caps.max_output_tokens = reported_output.or(caps.max_output_tokens);
        if let Some(levels) = reported_levels {
            caps.efforts = levels.iter().map(|value| {
                value.as_str().or_else(|| value["effort"].as_str()).ok_or_else(wire_error)
            }).collect::<Result<Vec<_>, _>>()?
                .into_iter().filter_map(|level| level.parse().ok()).collect();
            caps.efforts.sort_unstable();
            caps.efforts.dedup();
            caps.reasoning = !caps.efforts.is_empty();
        } else if default_effort.is_some_and(|effort| effort != Effort::None) {
            caps.reasoning = true;
        }
        set_catalog_profile(caps, &id, chat::legacy_model(&id));
        if let Some(modalities) = string_list(model, "input_modalities")? {
            caps.image_in = modalities.iter().any(|value| value == "image");
            caps.audio_in = modalities.iter().any(|value| value == "audio");
            caps.file_in = modalities.iter().any(|value| value == "file");
        }
        if let Some(parallel) = boolean(model, "supports_parallel_tool_calls")? {
            caps.parallel_tools = parallel;
        }
        if let Some(strict) = boolean(model, "supports_strict_mode")? {
            caps.strict_tools = Some(strict);
        }
        // First-party API GPT-5+/o-series reject sampling (18.8.7
        // pi-catalog/src/compat/rules/classes/openai.kdl:3-13).
        if known_reasoning_profile && let Some(controls) = &mut caps.controls {
            controls.temperature = false;
            controls.top_p = false;
        }
        if metadata != ModelMetadata::default() {
            caps.metadata = Some(metadata);
        }
    }
    Ok(DiscoveredModel {
        id,
        display_name: text(model, "display_name")?,
        capabilities,
    })
}

fn text(value: &Value, key: &str) -> Result<Option<String>, ProviderError> {
    value.get(key).filter(|value| !value.is_null())
        .map(|value| value.as_str().map(str::to_owned).ok_or_else(wire_error)).transpose()
}
fn boolean(value: &Value, key: &str) -> Result<Option<bool>, ProviderError> {
    value.get(key).filter(|value| !value.is_null())
        .map(|value| value.as_bool().ok_or_else(wire_error)).transpose()
}
fn positive_u64(value: &Value, key: &str) -> Result<Option<u64>, ProviderError> {
    value.get(key).filter(|value| !value.is_null()).map(|value| {
        value.as_u64().filter(|number| *number > 0).ok_or_else(wire_error)
    }).transpose()
}
fn optional_array<'a>(value: &'a Value, key: &str) -> Result<Option<&'a Vec<Value>>, ProviderError> {
    value.get(key).filter(|value| !value.is_null())
        .map(|value| value.as_array().ok_or_else(wire_error)).transpose()
}
fn string_list(value: &Value, key: &str) -> Result<Option<Vec<String>>, ProviderError> {
    optional_array(value, key)?.map(|values| values.iter()
        .map(|value| value.as_str().map(str::to_owned).ok_or_else(wire_error))
        .collect()).transpose()
}
fn service_tiers(model: &Value) -> Result<Option<Vec<ModelServiceTier>>, ProviderError> {
    optional_array(model, "service_tiers")?.map(|values| values.iter().map(|tier| {
        Ok(ModelServiceTier {
            id: tier["id"].as_str().ok_or_else(wire_error)?.to_owned(),
            name: text(tier, "name")?,
            description: text(tier, "description")?,
        })
    }).collect()).transpose()
}
