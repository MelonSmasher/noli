//! The documented Gemini Developer API, including keys created in AI Studio.
use super::{errors, generate, transport};
use crate::provider::{DiscoveredModel, ProviderError};
use http::HeaderMap;
use serde_json::Value;
use std::collections::BTreeSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

pub(super) fn endpoint(base: &Url, model: &str, stream: bool) -> Result<Url, ProviderError> {
    if !super::vertex::valid_model(model) {
        return Err(errors::unavailable());
    }
    let mut url = base.clone();
    url.set_path(&format!(
        "{}/v1beta/models/{model}:{}",
        base.path().trim_end_matches('/'),
        if stream {
            "streamGenerateContent"
        } else {
            "generateContent"
        }
    ));
    if stream {
        url.set_query(Some("alt=sse"));
    }
    Ok(url)
}
pub(super) async fn discover(
    client: &reqwest::Client,
    mut url: Url,
    headers: HeaderMap,
    cancel: &CancellationToken,
    deadline: Instant,
    vertex: bool,
) -> Result<Vec<DiscoveredModel>, ProviderError> {
    let mut models = Vec::new();
    let mut pages = BTreeSet::new();
    loop {
        let response = transport::json(
            client.get(url.clone()).headers(headers.clone()),
            cancel,
            deadline,
        )
        .await?;
        let rows = response[if vertex { "publisherModels" } else { "models" }]
            .as_array()
            .ok_or_else(errors::decode)?;
        for row in rows {
            let name = row["name"].as_str().ok_or_else(errors::decode)?;
            let id = name.rsplit('/').next().ok_or_else(errors::decode)?;
            if !id.starts_with("gemini-")
                || (!vertex
                    && !row["supportedGenerationMethods"]
                        .as_array()
                        .is_some_and(|methods| methods.iter().any(|v| v == "generateContent")))
            {
                continue;
            }
            let mut capabilities = generate::capabilities(id);
            if let Some(caps) = &mut capabilities {
                caps.context_window = row["inputTokenLimit"].as_u64().or(caps.context_window);
                caps.max_output_tokens = row["outputTokenLimit"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .or(caps.max_output_tokens);
            }
            models.push(DiscoveredModel {
                id: id.into(),
                display_name: row["displayName"].as_str().map(str::to_owned),
                capabilities,
            });
        }
        match response.get("nextPageToken") {
            None | Some(Value::Null) => break,
            Some(Value::String(token)) if token.is_empty() => break,
            Some(Value::String(token)) if pages.len() < 100 && pages.insert(token.clone()) => {
                url.query_pairs_mut()
                    .clear()
                    .append_pair("pageToken", token);
            }
            _ => return Err(errors::decode()),
        }
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}
