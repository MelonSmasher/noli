//! Provider-observed GitHub bundle URLs carry no account credentials, even on the first hop.
use reqwest::header;
use super::{ActorContext, ApiBody, ApiRequest, ApiResponse, ForgeClient, Priority, Validators,
    cancelled, same_origin, scheduler::BudgetKind, trust::parse_url};
use tokio_util::sync::CancellationToken;
use crate::ForgeError;

fn failed(message: &str) -> ForgeError { ForgeError::Failed(message.into()) }
impl ForgeClient {
    pub(super) async fn execute_attestation_bundle(&self, request: ApiRequest, cancel: &CancellationToken) -> Result<ApiResponse, ForgeError> {
        if self.oauth_only || self.origin.origin.provider != noli_ui_api::ForgeKind::Github
            || !matches!(self.actor, ActorContext::Account { .. }) || request.is_mutation() || !request.query.is_empty() {
            return Err(ForgeError::Input("Attestation storage reads require the selected GitHub account.".into()));
        }
        let value = request.attestation_bundle_url.as_ref().ok_or_else(|| failed("Missing attestation storage intent."))?;
        let mut url = parse_url(value, self.config.allow_loopback_http)?;
        if url.fragment().is_some() { return Err(ForgeError::Input("Attestation storage URLs cannot contain fragments.".into())); }
        let operation = async {
            let _permit = self.scheduler.acquire(Priority::Interactive, false, BudgetKind::Rest, 1, cancel).await?;
            for hop in 0..=self.config.max_redirects {
                if cancel.is_cancelled() { return Err(cancelled()); }
                let external;
                let client = if same_origin(&self.origin.rest, &url) { &self.http } else {
                    external = super::download::public_download_client(&url, &self.config).await?;
                    &external
                };
                // No Authorization, cookies, Referer, account CA or provider headers go off-origin.
                let mut response = client.get(url.clone()).header(header::ACCEPT_ENCODING, "identity")
                    .header(header::ACCEPT, "application/octet-stream").send().await
                    .map_err(|_| failed("Attestation storage connection or TLS verification failed."))?;
                let status = response.status().as_u16();
                if matches!(status, 301 | 302 | 303 | 307 | 308) {
                    if hop == self.config.max_redirects { return Err(failed("Attestation storage redirect limit exceeded.")); }
                    let mut locations = response.headers().get_all(header::LOCATION).iter();
                    let location = locations.next().and_then(|value| value.to_str().ok()).filter(|value| value.len() <= 16 * 1024)
                        .ok_or_else(|| failed("Attestation storage redirect has no bounded location."))?;
                    if locations.next().is_some() { return Err(failed("Attestation storage redirect is ambiguous.")); }
                    let next = url.join(location).map_err(|_| failed("Malformed attestation storage redirect."))?;
                    let next = parse_url(next.as_str(), self.config.allow_loopback_http)?;
                    if next.fragment().is_some() || url.scheme() == "https" && next.scheme() != "https" { return Err(failed("Attestation storage redirect cannot downgrade TLS or add a fragment.")); }
                    url = next;
                    continue;
                }
                if matches!(status, 401 | 403 | 404 | 410) { return Err(ForgeError::NotFound("Attestation storage object is missing, expired or inaccessible.".into())); }
                if status != 200 { return Err(failed("Attestation storage did not return a complete bundle.")); }
                let max = crate::attestations::MAX_BUNDLE_BYTES;
                if response.content_length().is_some_and(|length| length > max as u64) { return Err(failed("Attestation bundle exceeds 1 MiB on the wire.")); }
                let mut bytes = Vec::with_capacity(response.content_length().unwrap_or(0).min(max as u64) as usize);
                while let Some(chunk) = response.chunk().await.map_err(|_| failed("Attestation bundle stream ended prematurely."))? {
                    if bytes.len().saturating_add(chunk.len()) > max { return Err(failed("Attestation bundle exceeds 1 MiB on the wire.")); }
                    bytes.extend_from_slice(&chunk);
                }
                return Ok(ApiResponse { status, headers: Default::default(), body: ApiBody::Bytes(bytes), validators: Validators::default(), truncation: None });
            }
            Err(failed("Attestation storage redirect limit exceeded."))
        };
        tokio::select! { biased;
            _ = cancel.cancelled() => Err(cancelled()),
            result = tokio::time::timeout(self.config.request_timeout, operation) => result.unwrap_or_else(|_| Err(failed("Attestation storage deadline expired."))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{BearerCredential, NativeTransport, TransportConfig};
    use noli_ui_api::{ForgeAccountId, ForgeKind};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn github_bundle_urls_and_redirects_are_anonymous_and_redacted() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for hop in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = vec![0; 8192];
                let length = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..length]).to_ascii_lowercase();
                assert!(!request.contains("authorization:"));
                assert!(!request.contains("cookie:"));
                assert!(!request.contains("referer:"));
                let response = if hop == 0 { "HTTP/1.1 302 Found\r\nLocation: /bundle?private=signed-token\r\nContent-Length: 0\r\nConnection: close\r\n\r\n" }
                    else { "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nbundle" };
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let origin = crate::origins::default_origin(ForgeKind::Github, &format!("http://{address}")).unwrap();
        let transport = NativeTransport::new(TransportConfig { allow_loopback_http: true, ..Default::default() }).unwrap();
        let client = transport.client(origin, None, ActorContext::Account { id: ForgeAccountId("account".into()), credential: BearerCredential::new("never-send-token").unwrap() }).unwrap();
        let request = ApiRequest::github_attestation_bundle(format!("http://{address}/start?private=signed-token"));
        assert!(request.rest_read_cache_key().is_none());
        assert!(!format!("{request:?}").contains("signed-token"));
        let response = client.request(request, &CancellationToken::new()).await.unwrap();
        assert_eq!(response.body.bytes().unwrap(), b"bundle");
        assert!(response.headers.is_empty());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn github_bundle_transport_rejects_private_hosts_credentials_and_fragments() {
        let origin = crate::origins::default_origin(ForgeKind::Github, "https://forge.fixture.invalid").unwrap();
        let transport = NativeTransport::new(TransportConfig::default()).unwrap();
        let client = transport.client(origin, None, ActorContext::Account { id: ForgeAccountId("account".into()), credential: BearerCredential::new("never-send-token").unwrap() }).unwrap();
        for url in ["https://127.0.0.1/bundle", "https://user:password@example.com/bundle", "https://example.com/bundle#secret", "http://example.com/bundle"] {
            assert!(client.request(ApiRequest::github_attestation_bundle(url.into()), &CancellationToken::new()).await.is_err(), "{url}");
        }
    }
}
