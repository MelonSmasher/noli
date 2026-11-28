use super::errors;
use crate::auth::AccessGrant;
use crate::provider::{ProviderError, ProxySpec};
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use http::{HeaderMap, HeaderValue};
use std::future::Future;
use tokio::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

pub(super) fn validate_url(url: &Url) -> Result<(), ProviderError> {
    let loopback = url
        .host_str()
        .is_some_and(|h| matches!(h, "127.0.0.1" | "[::1]" | "localhost"));
    if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ProviderError::Unsupported("Gemini endpoint URL".into()));
    }
    Ok(())
}
pub(super) fn client(proxy: Option<&ProxySpec>) -> Result<reqwest::Client, ProviderError> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(2);
    if let Some(ProxySpec::Url(url)) = proxy {
        builder = builder.proxy(reqwest::Proxy::all(url.as_str()).map_err(errors::transport)?);
    }
    builder.build().map_err(errors::transport)
}
pub(super) fn headers(
    account: &HeaderMap,
    request: &HeaderMap,
    access: &AccessGrant,
) -> Result<HeaderMap, ProviderError> {
    let mut headers = HeaderMap::new();
    for source in [account, request] {
        for (name, value) in source {
            if !matches!(
                name.as_str(),
                "authorization"
                    | "x-api-key"
                    | "x-goog-api-key"
                    | "proxy-authorization"
                    | "cookie"
                    | "host"
                    | "connection"
                    | "content-length"
                    | "transfer-encoding"
                    | "content-type"
                    | "accept"
                    | "user-agent"
                    | "x-goog-api-client"
                    | "x-goog-user-project"
            ) {
                headers.insert(name.clone(), value.clone());
            }
        }
    }
    let (name, value) = access
        .header
        .to_header()
        .map_err(|_| ProviderError::Unsupported("Gemini credential header".into()))?
        .ok_or_else(|| ProviderError::Unsupported("Gemini credential required".into()))?;
    headers.insert(name, value);
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert(
        "accept",
        HeaderValue::from_static("application/json, text/event-stream"),
    );
    Ok(headers)
}
pub(super) async fn guarded<F: Future>(
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline>,
    future: F,
) -> Result<F::Output, ProviderError> {
    let deadline = deadline.into();
    tokio::select! { biased; _ = cancel.cancelled() => Err(ProviderError::Cancelled), _ = deadline.wait() => Err(deadline.error()), value = future => Ok(value) }
}
pub(super) async fn collect(
    response: reqwest::Response,
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline> + Copy,
    limit: usize,
) -> Result<Bytes, ProviderError> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(errors::decode());
    }
    let mut stream = response.bytes_stream();
    let mut bytes = BytesMut::new();
    while let Some(chunk) = guarded(cancel, deadline, stream.next()).await? {
        let chunk = chunk.map_err(errors::transport)?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(errors::decode());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes.freeze())
}
pub(super) async fn json(
    request: reqwest::RequestBuilder,
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline> + Copy,
) -> Result<serde_json::Value, ProviderError> {
    let response = guarded(cancel, deadline, request.send())
        .await?
        .map_err(errors::transport)?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = collect(response, cancel, deadline, 4 * 1024 * 1024).await?;
    if !(200..300).contains(&status) {
        return Err(errors::upstream(status, &headers, &bytes));
    }
    serde_json::from_slice(&bytes).map_err(|_| errors::decode())
}
