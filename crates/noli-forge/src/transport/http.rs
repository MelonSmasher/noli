use std::borrow::Cow;
use std::io::Read;
use std::sync::atomic::{AtomicU8, Ordering};

use reqwest::{Method, StatusCode, header};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::scheduler::{BudgetKind, retry_after_ms, text};
use super::trust::{parse_base, parse_url, within_base};
use super::*;

const ADMISSION: u8 = 0;
const VALIDATION: u8 = 1;
const DISPATCH: u8 = 2;

fn request_budget(request: &ApiRequest, provider: ForgeKind) -> (BudgetKind, u32) {
    match &request.intent {
        Intent::Graphql { estimated_cost, .. } if provider == ForgeKind::Github => (BudgetKind::Graphql, *estimated_cost),
        Intent::Rest { path, .. } if provider == ForgeKind::Github && path.starts_with("search/") => (BudgetKind::Search, 1),
        _ => (BudgetKind::Rest, 1),
    }
}

pub(super) fn build_client(
    config: &TransportConfig,
    trust: Option<&CaTrust>,
) -> Result<reqwest::Client, ForgeError> {
    client_builder(config, trust).build()
        .map_err(|_| ForgeError::Input("Could not construct the verified forge TLS client.".into()))
}

pub(super) fn client_builder(config: &TransportConfig, trust: Option<&CaTrust>) -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder()
        .tls_backend_rustls()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(config.connect_timeout)
        .timeout(config.request_timeout)
        .pool_idle_timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(config.concurrent_requests)
        .user_agent(concat!("noli/", env!("CARGO_PKG_VERSION")));
    if let Some(trust) = trust {
        builder = builder.tls_certs_merge(trust.certificates());
    }
    builder
}

/// Sensitive intents expose only HTTP status, never provider headers or body fields.
fn provider_diagnostic(response: &ApiResponse, actor: &ActorContext, request: &ApiRequest) -> String {
    if request.has_sensitive_diagnostics() {
        return format!("Forge returned HTTP {}.", response.status);
    }
    let bearer=match actor {ActorContext::Account{credential,..}=>credential.0.to_str().ok().and_then(|v|v.strip_prefix("Bearer ")),ActorContext::PublicMetadata=>None};
    fn clean(value: &serde_json::Value, bearer: Option<&str>) -> serde_json::Value {
        match value {
            serde_json::Value::String(s)=>{
                let mut s=if let Some(secret)=bearer {s.replace(secret,"[redacted]")}else{s.clone()};
                s.retain(|c|!c.is_control()||matches!(c,'\n'|'\t'));
                let mut cursor=0;
                while let Some(relative)=s[cursor..].find("https://").into_iter().chain(s[cursor..].find("http://")).min() {
                    let start=cursor+relative;
                    let end=s[start..].find(char::is_whitespace).map_or(s.len(),|n|start+n);
                    if let Ok(mut url)=Url::parse(&s[start..end]) {
                        let _=url.set_username("");let _=url.set_password(None);url.set_query(None);url.set_fragment(None);
                        let replacement=url.to_string();s.replace_range(start..end,&replacement);cursor=start+replacement.len();
                    }else{cursor=end;}
                    if cursor>=s.len(){break;}
                }
                serde_json::Value::String(s)
            },
            serde_json::Value::Array(a)=>serde_json::Value::Array(a.iter().map(|v|clean(v,bearer)).collect()),
            serde_json::Value::Object(m)=>serde_json::Value::Object(m.iter().map(|(k,v)|{
                let lower=k.to_ascii_lowercase();
                let secret=["token","secret","password","authorization","cookie","credential"].iter().any(|word|lower.contains(word));
                (k.clone(),if secret {serde_json::Value::String("[redacted]".into())}else{clean(v,bearer)})
            }).collect()),
            other=>other.clone(),
        }
    }
    let mut result=format!("Forge returned HTTP {}.",response.status);
    for key in ["x-github-request-id","x-request-id"] {
        if let Some(id)=text(&response.headers,key).filter(|s|s.len()<=256&&s.bytes().all(|b|b.is_ascii_graphic())) {
            let safe=clean(&serde_json::Value::String(id.to_owned()),bearer);
            result.push_str(&format!("\n{key}: {}",safe.as_str().unwrap_or("[redacted]")));
        }
    }
    if let Ok(body) = response.body.bytes() {
        if response.truncation.is_none() && body.len()<=64*1024 {
            if let Ok(value)=serde_json::from_slice::<serde_json::Value>(body) {
                for key in ["message","errors","error","documentation_url"] {
                    if let Some(value)=value.get(key) {
                        let safe=clean(value,bearer);
                        result.push('\n');
                        if let Some(message)=safe.as_str(){result.push_str(message);}else{result.push_str(&safe.to_string());}
                    }
                }
            }
        }else{result.push_str("\nProvider error context exceeded the safe diagnostic bound.");}
    }
    result
}

impl ForgeClient {
    pub(super) async fn execute(
        &self,
        request: ApiRequest,
        cancel: &CancellationToken,
    ) -> Result<ApiResponse, ForgeError> {
        if request.download.is_some() { return self.execute_download(request, cancel).await; }
        if request.attestation_bundle_url.is_some() { return self.execute_attestation_bundle(request, cancel).await; }
        self.execute_with_before_send(request, cancel, || std::future::ready(Ok(()))).await
    }

    pub(super) async fn execute_with_before_send<F, Fut>(
        &self,
        request: ApiRequest,
        cancel: &CancellationToken,
        before_send: F,
    ) -> Result<ApiResponse, ForgeError>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<(), ForgeError>> + Send,
    {
        if request.attestation_bundle_url.is_some() { return Err(ForgeError::Input("Anonymous attestation reads cannot use mutation dispatch.".into())); }
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let mutation = request.is_mutation();
        if self.oauth_only && !request.is_acquisition_oauth() {
            return Err(ForgeError::Input("Authorization clients accept only typed OAuth intents.".into()));
        }
        if mutation && matches!(self.actor, ActorContext::PublicMetadata)
            && !(self.oauth_only && request.is_acquisition_oauth())
        {
            return Err(ForgeError::Auth(
                "Forge mutations require an explicitly selected account.".into(),
            ));
        }
        if request.max_bytes == 0
            || request
                .body()
                .is_some_and(|body| body.len() > if matches!(request.intent,Intent::ReleaseUpload {..}) {32*1024*1024} else {self.config.max_request_bytes})
        {
            return Err(ForgeError::Input(
                "Forge request exceeds its configured bound.".into(),
            ));
        }
        let mut url = match &request.intent {
            Intent::GitlabArtifactToken {..} => {
                if self.origin.origin.provider != ForgeKind::Gitlab || !matches!(&self.actor, ActorContext::Account {..})
                    || !request.query.is_empty() || request.validators.etag.is_some() || request.validators.last_modified.is_some()
                    || !matches!(request.redirects, RedirectPolicy::SameOrigin) {
                    return Err(ForgeError::Input("Artifact Registry exchange requires the selected GitLab account without redirects, validators or caller parameters.".into()));
                }
                self.origin.rest_url("token_exchange")?
            },
            Intent::GitlabTokenInfo => {
                if !matches!(&self.actor, ActorContext::Account { .. }) {
                    return Err(ForgeError::Auth("Token grant verification requires a selected account.".into()));
                }
                if !request.query.is_empty() || request.validators.etag.is_some()
                    || request.validators.last_modified.is_some()
                    || !matches!(&request.redirects, RedirectPolicy::SameOrigin)
                {
                    return Err(ForgeError::Input("Token grant verification does not accept query parameters, validators or signed redirects.".into()));
                }
                let mut url = self.origin.gitlab_oauth_url(GitlabOAuthOperation::Refresh)?;
                url.path_segments_mut()
                    .map_err(|_| ForgeError::Input("Invalid GitLab OAuth deployment URL.".into()))?
                    .push("info");
                url
            }
            Intent::GitlabOAuth { operation, .. } => {
                if !request.query.is_empty() {
                    return Err(ForgeError::Input(
                        "OAuth lifecycle intents do not accept query parameters.".into(),
                    ));
                }
                self.origin.gitlab_oauth_url(*operation)?
            }
            Intent::OAuth { operation, .. } => {
                if !request.query.is_empty() {
                    return Err(ForgeError::Input("OAuth intents do not accept query parameters.".into()));
                }
                self.origin.oauth_url(*operation)?
            }
            Intent::ReleaseUpload {destination,..} => self.origin.release_upload_url(destination)?,
            Intent::GithubReleaseNotes {path,..} => {
                if self.origin.origin.provider != ForgeKind::Github || !request.query.is_empty() {
                    return Err(ForgeError::Input("Generated release notes require the selected GitHub repository.".into()));
                }
                self.origin.rest_url(path)?
            },
            Intent::Rest { path, .. } => self.origin.rest_url(path)?,
            Intent::Graphql { .. } => self.origin.graphql.clone().ok_or_else(|| {
                ForgeError::Unsupported("This origin has no configured GraphQL endpoint.".into())
            })?,
        };
        if !request.query.is_empty() {
            if request.query.len() > 128
                || request
                    .query
                    .iter()
                    .any(|(key, value)| key.len() + value.len() > 16 * 1024)
            {
                return Err(ForgeError::Input(
                    "Forge query exceeds its configured bound.".into(),
                ));
            }
            url.query_pairs_mut()
                .extend_pairs(request.query.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        }
        if url.as_str().len() > 32 * 1024 {
            return Err(ForgeError::Input(
                "Forge URL exceeds its configured bound.".into(),
            ));
        }
        // Header validation happens before any mutation can be dispatched.
        for value in [&request.validators.etag, &request.validators.last_modified]
            .into_iter()
            .flatten()
        {
            if !request.is_oauth()
                && (value.len() > 8192 || header::HeaderValue::from_str(value).is_err())
            {
                return Err(ForgeError::Input(
                    "Invalid forge conditional request validator.".into(),
                ));
            }
        }
        let allowed = match &request.redirects {
            RedirectPolicy::SameOrigin => Vec::new(),
            RedirectPolicy::SignedDownload { allowed_origins } => {
                if mutation || allowed_origins.len() > 16 {
                    return Err(ForgeError::Input(
                        "Signed redirects require a read and a bounded origin allowlist.".into(),
                    ));
                }
                allowed_origins
                    .iter()
                    .map(|origin| {
                        let url = parse_base(origin, self.config.allow_loopback_http)?;
                        if url.path() != "/" {
                            return Err(ForgeError::Input(
                                "Redirect allowlist entries must be exact origins, without paths."
                                    .into(),
                            ));
                        }
                        Ok(url)
                    })
                    .collect::<Result<Vec<_>, ForgeError>>()?
            }
        };
        let phase = AtomicU8::new(ADMISSION);
        let operation_cancel = cancel.child_token();
        let _cancel_on_drop = operation_cancel.clone().drop_guard();
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                if mutation && phase.load(Ordering::Relaxed) == DISPATCH { Err(unknown("cancelled after dispatch")) }
                else { Err(cancelled()) }
            },
            result = tokio::time::timeout(self.config.request_timeout, self.attempts(&request, url, &allowed, &operation_cancel, &phase, before_send)) => {
                result.unwrap_or_else(|_| match phase.load(Ordering::Relaxed) {
                    DISPATCH if mutation => Err(unknown("timed out after dispatch")),
                    ADMISSION => {
                        let (kind, cost) = request_budget(&request, self.origin.origin.provider);
                        Err(self.scheduler.admission_deadline(request.priority, mutation, kind, cost))
                    },
                    VALIDATION => Err(ForgeError::Failed("Forge request deadline expired during final before-send validation; nothing was sent.".into())),
                    _ => Err(ForgeError::Failed("Forge request deadline expired after dispatch.".into())),
                })
            },
        };
        // Also stops a bounded blocking decoder if its async waiter was dropped.
        operation_cancel.cancel();
        result
    }

    async fn attempts<F, Fut>(
        &self,
        request: &ApiRequest,
        url: Url,
        allowed: &[Url],
        cancel: &CancellationToken,
        phase: &AtomicU8,
        before_send: F,
    ) -> Result<ApiResponse, ForgeError>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<(), ForgeError>> + Send,
    {
        let mut before_send = Some(before_send);
        let mutation = request.is_mutation();
        let (kind, cost) = request_budget(request, self.origin.origin.provider);
        let max_read_retries=if matches!(request.intent,Intent::GitlabArtifactToken {..}) {0}else{self.config.max_read_retries};
        for attempt in 0..=max_read_retries {
            // A retry waiting for admission is not an in-flight HTTP request.
            // Keep deadline errors typed as RateLimited while queued.
            if !mutation {
                phase.store(ADMISSION, Ordering::Relaxed);
            }
            let _permit = self
                .scheduler
                .acquire(request.priority, mutation, kind, cost, cancel)
                .await?;
            let response = self
                .send(request, url.clone(), allowed, kind, cancel, phase, &mut before_send)
                .await;
            let response = match response {
                Ok(response) => response,
                Err(error) => return Err(error),
            };
            let json = if matches!(request.intent, Intent::Graphql { .. })
                && response.truncation.is_none()
            {
                serde_json::from_slice::<GraphqlEnvelope<'_>>(response.body.bytes()?).ok()
            } else {
                None
            };
            if self.origin.origin.provider == ForgeKind::Github
                && let Some(rate) = json
                    .as_ref()
                    .and_then(|json| json.data.as_ref())
                    .and_then(|data| data.rate_limit.as_ref())
            {
                self.scheduler.observe_graphql(
                    rate.cost.unwrap_or(cost),
                    rate.remaining,
                    rate.limit,
                    rate.reset_at.as_deref(),
                );
            }
            let secondary = matches!(response.status, 403 | 429)
                && ((response.status == 403 && response.headers.contains_key("retry-after"))
                    || response
                        .body.bytes()?
                        .windows(b"secondary rate limit".len())
                        .any(|s| s.eq_ignore_ascii_case(b"secondary rate limit"))
                    || response
                        .body.bytes()?
                        .windows(b"abuse detection".len())
                        .any(|s| s.eq_ignore_ascii_case(b"abuse detection")));
            let primary = response.status == 403
                && text(&response.headers, "x-ratelimit-remaining") == Some("0");
            let graphql_limited = json.as_ref().is_some_and(graphql_rate_limited);
            let limited = response.status == 429 || secondary || primary || graphql_limited;
            // A primary limit's headers already closed that one provider budget
            // until its reset (observed in `send`), whether it came as a 403/429
            // or as GraphQL `RATE_LIMITED`. An actor-wide backoff would also hold
            // requests that spend other budgets, such as REST writes behind a
            // spent GraphQL window. Secondary limits and throttling keep it.
            // GitHub also reports secondary limits as GraphQL errors on HTTP 200;
            // read the decoded error messages, never partial data.
            let graphql_secondary = limited && json.as_ref().is_some_and(|json| json.errors.iter().any(|error| {
                let message = error.message.to_ascii_lowercase();
                error.code() == Some("THROTTLED") || message.contains("secondary rate limit") || message.contains("abuse detection")
            }));
            // Same-origin requests observe every hop's headers; a signed
            // download target's limit never reached the actor's budgets.
            let budget_only = limited && !secondary && !graphql_secondary
                && matches!(request.redirects, RedirectPolicy::SameOrigin)
                && !response.headers.contains_key("retry-after")
                && text(&response.headers, "x-ratelimit-remaining") == Some("0");
            let retry_after = if limited && !budget_only {
                self.scheduler.backoff(&response.headers, attempt, secondary || graphql_limited)
            } else { Duration::ZERO };
            // Rate signals still update the shared scheduler, but cannot prove
            // that a one-use OAuth grant was not consumed. Let the private
            // protocol decoder distinguish pure rejection from mixed or
            // malformed receipts before generic rate-limit classification.
            if request.is_acquisition_oauth() && matches!(response.status, 400 | 401 | 403) {
                if response.truncation.is_some() {
                    return Err(unknown("OAuth receipt exceeded the response bound"));
                }
                return Ok(response);
            }
            if mutation && matches!(request.intent, Intent::Graphql { .. }) {
                // A later non-null field may erase all data after an earlier
                // field committed. Neither null data nor an error code proves
                // pre-execution rejection. We have no provider-specific proof
                // of non-execution at this transport boundary.
                if json.as_ref().is_some_and(|json| !json.errors.is_empty()) {
                    return Err(ForgeError::UnknownOutcome(format!("{}\nGraphQL may have applied part of this write. Reconcile without replay.", provider_diagnostic(&response,&self.actor,request))));
                }
                if !(200..=299).contains(&response.status) {
                    return Err(ForgeError::UnknownOutcome(format!("{}\nGraphQL did not establish whether the write ran.",provider_diagnostic(&response,&self.actor,request))));
                }
            }
            if limited {
                if !mutation && attempt < max_read_retries {
                    continue;
                }
                let retry_delay = self.scheduler.retry_delay(request.priority, mutation, kind, cost);
                return Err(ForgeError::RateLimited {
                    message: if budget_only {
                        // A local label, never provider header text: the budget `send` observed.
                        let budget = super::scheduler::observed_kind(kind, &response.headers).name();
                        format!("Provider {budget} rate budget exhausted; retry in {} ms. Other budgets stay available. Mutations are never replayed automatically.", retry_after_ms(retry_delay))
                    } else {
                        format!("Forge actor budget exhausted; shared backoff remaining {} ms. Mutations are never replayed automatically.", retry_after_ms(retry_after))
                    },
                    retry_after_ms: Some(retry_after_ms(retry_delay)),
                });
            }
            if response.status == 503 || response.status == 502 || response.status == 504 {
                if mutation {
                    return Err(unknown("server returned an ambiguous gateway failure"));
                }
                self.scheduler.backoff(&response.headers, attempt, false);
                if attempt < max_read_retries {
                    continue;
                }
            }
            // Other typed OAuth receipts use the same private response bound.
            if request.is_acquisition_oauth() {
                if response.truncation.is_some() {
                    return Err(unknown("OAuth receipt exceeded the response bound"));
                }
                match response.status {
                    200 => return Ok(response),
                    404 | 405 => return Err(ForgeError::Unsupported(
                        "This deployment does not expose the requested OAuth operation.".into(),
                    )),
                    _ => {}
                }
            }
            if matches!(request.intent,Intent::GitlabArtifactToken {..}) && matches!(response.status,404|405) {
                return Err(ForgeError::Unsupported("This GitLab deployment does not expose Artifact Registry token exchange; GitLab EE 19.1 and gate_token_exchange_endpoint are required.".into()));
            }
            let diagnostic=|| provider_diagnostic(&response,&self.actor,request);
            match response.status {
                200..=299 | 304 => {},
                401 => return Err(ForgeError::Auth(diagnostic())),
                403 => return Err(ForgeError::PermissionDenied(diagnostic())),
                404 => return Err(ForgeError::NotFound(diagnostic())),
                409 | 412 => return Err(ForgeError::Conflict(diagnostic())),
                // Legacy lifecycle forms keep generic validation failures; only
                // owned acquisition intents return private OAuth denial receipts.
                400 | 405 | 406 | 410 | 415 | 422 if matches!(&request.intent, Intent::GitlabOAuth { .. }) => return Err(ForgeError::Failed(diagnostic())),
                400 | 405 | 406 | 410 | 415 | 422 => return Err(ForgeError::Input(diagnostic())),
                500..=599 if mutation => return Err(ForgeError::UnknownOutcome(format!("{}\nThe server failed after dispatch. Reconcile without replay.",diagnostic()))),
                _ => return Err(ForgeError::Failed(diagnostic())),
            }
            if request.github_merge_receipt {
                let value:serde_json::Value=response.json().map_err(|_|unknown("merge receipt is incomplete"))?;
                match value["merged"].as_bool() {
                    Some(true)=>{},
                    Some(false)=>return Err(ForgeError::Conflict(diagnostic())),
                    None=>return Err(unknown("merge receipt omitted its outcome")),
                }
            }
            if mutation && response.truncation.is_some() {
                return Err(unknown("mutation receipt exceeded the response bound"));
            }
            if matches!(request.intent, Intent::Graphql { .. })
                && response.truncation.is_none()
                && json
                    .as_ref()
                    .is_none_or(|json| json.data.is_none() && json.errors.is_empty())
            {
                return Err(if mutation {
                    unknown("invalid GraphQL response after dispatch")
                } else {
                    ForgeError::Failed("Forge returned an invalid GraphQL response.".into())
                });
            }
            if !mutation && let Some(json) = &json {
                graphql_errors(json, mutation)?;
            }
            return Ok(response);
        }
        Err(ForgeError::RateLimited {
            message: "Forge read retry budget exhausted.".into(), retry_after_ms: None,
        })
    }

    async fn send<F, Fut>(
        &self,
        request: &ApiRequest,
        mut url: Url,
        allowed: &[Url],
        kind: BudgetKind,
        cancel: &CancellationToken,
        phase: &AtomicU8,
        before_send: &mut Option<F>,
    ) -> Result<ApiResponse, ForgeError>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<(), ForgeError>> + Send,
    {
        let mutation = request.is_mutation();
        let method = match &request.intent {
            Intent::Rest { method, .. } => match method {
                None => Method::GET,
                Some(MutationMethod::Post) => Method::POST,
                Some(MutationMethod::Put) => Method::PUT,
                Some(MutationMethod::Patch) => Method::PATCH,
                Some(MutationMethod::Delete) => Method::DELETE,
            },
            Intent::GitlabTokenInfo => Method::GET,
            Intent::Graphql { .. } | Intent::GitlabOAuth { .. } | Intent::OAuth { .. } | Intent::GithubReleaseNotes {..} | Intent::GitlabArtifactToken {..} => Method::POST,
            Intent::ReleaseUpload {destination:ReleaseUploadDestination::Github {..}|ReleaseUploadDestination::GitlabIssueAttachment {..}|ReleaseUploadDestination::GithubIssueAttachment {..},..} => Method::POST,
            Intent::ReleaseUpload {destination:ReleaseUploadDestination::Gitlab {..},..} => Method::PUT,
            Intent::ReleaseUpload {destination:ReleaseUploadDestination::GitlabSecureFile {..},..} => Method::POST,
        };
        let mut credential_allowed = true;
        let mut download_client = None;
        for hop in 0..=self.config.max_redirects {
            if cancel.is_cancelled() {
                return Err(if mutation && phase.load(Ordering::Relaxed) == DISPATCH {
                    unknown("cancelled after dispatch")
                } else {
                    cancelled()
                });
            }
            let client = if request.is_oauth() || same_origin(&self.origin.rest, &url) {
                &self.http
            } else {
                if download_client.is_none() {
                    download_client = Some(build_client(&self.config, None)?);
                }
                download_client
                    .as_ref()
                    .ok_or_else(|| ForgeError::Failed("Missing download client.".into()))?
            };
            let mut builder = client
                .request(method.clone(), url.clone())
                .header(header::ACCEPT_ENCODING, "gzip")
                .header(header::ACCEPT, match request.private_response {Some(super::PrivateResponse::NpmMetadata)=>"application/vnd.npm.install-v1+json",Some(super::PrivateResponse::SelectedFile)=>"application/octet-stream",None=>"application/json"});
            if credential_allowed {
                if !request.is_oauth() {
                    if let ActorContext::Account { credential, .. } = &self.actor {
                        builder = builder.header(header::AUTHORIZATION, credential.0.clone());
                    }
                    if self.origin.origin.provider == ForgeKind::Github {
                        builder = builder.header("X-GitHub-Api-Version", "2022-11-28");
                    }
                    if let Some(etag) = &request.validators.etag {
                        builder = builder.header(header::IF_NONE_MATCH, etag);
                    } else if let Some(modified) = &request.validators.last_modified {
                        builder = builder.header(header::IF_MODIFIED_SINCE, modified);
                    }
                }
                if let Some(body) = request.body() {
                    builder = builder
                        .header(
                            header::CONTENT_TYPE,
                            if request.is_oauth() {
                                "application/x-www-form-urlencoded"
                            } else if let Intent::ReleaseUpload {content_type,..} = &request.intent {
                                content_type.as_str()
                            } else {
                                "application/json"
                            },
                        )
                        .body(body.clone());
                }
            }
            let built = builder
                .build()
                .map_err(|_| ForgeError::Input("Invalid forge HTTP intent.".into()))?;
            // Serialization and transport admission have finished. Mutations never retry
            // or redirect, so this consumes exactly one final authority fence.
            if let Some(before_send) = before_send.take() {
                phase.store(VALIDATION, Ordering::Relaxed);
                before_send().await?;
            }
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            phase.store(DISPATCH, Ordering::Relaxed);
            let response = client.execute(built).await.map_err(|error| {
                // A failed connection means not one byte of this request left, so even
                // a mutation has no unknown outcome. A certificate outside the origin's
                // trust policy stays a failure: retrying cannot fix it.
                if error.is_connect() {
                    phase.store(ADMISSION, Ordering::Relaxed);
                    return if certificate_rejected(&error) {
                        ForgeError::Failed("The forge's certificate does not match this origin's trust policy; nothing was sent.".into())
                    } else {
                        ForgeError::Unavailable("Could not connect to the forge; nothing was sent.".into())
                    };
                }
                if mutation {
                    unknown("connection or TLS failed during dispatch")
                } else {
                    ForgeError::Failed(
                        "Forge connection, TLS verification or response failed.".into(),
                    )
                }
            })?;
            if credential_allowed {
                self.scheduler.observe_headers(kind, response.headers());
            }
            if matches!(
                response.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                if matches!(request.intent, Intent::GitlabTokenInfo | Intent::GitlabArtifactToken {..}) {
                    return Err(ForgeError::PermissionDenied("Private token operation redirects are not permitted.".into()));
                }
                if mutation {
                    return Err(unknown("mutation redirect refused without replay"));
                }
                // Read-only POSTs never replay their body at a redirected endpoint.
                if method != Method::GET {
                    return Err(ForgeError::PermissionDenied(
                        "Read-only POST redirects are not permitted.".into(),
                    ));
                }
                if hop == self.config.max_redirects {
                    return Err(ForgeError::Failed("Forge redirect limit exceeded.".into()));
                }
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        ForgeError::Failed("Forge redirect has no valid location.".into())
                    })?;
                if location.len() > 16 * 1024 {
                    return Err(ForgeError::Failed(
                        "Forge redirect location exceeds its bound.".into(),
                    ));
                }
                let next = url
                    .join(location)
                    .map_err(|_| ForgeError::Failed("Invalid forge redirect location.".into()))?;
                let next = parse_url(next.as_str(), self.config.allow_loopback_http)?;
                let api =
                    same_origin(&self.origin.rest, &next) && within_base(&self.origin.rest, &next);
                if !api && !allowed.iter().any(|origin| same_origin(origin, &next)) {
                    return Err(ForgeError::PermissionDenied(
                        "Forge redirect target is outside the explicit origin allowlist.".into(),
                    ));
                }
                if url.scheme() == "https" && next.scheme() != "https" {
                    return Err(ForgeError::PermissionDenied(
                        "Forge redirect cannot downgrade TLS.".into(),
                    ));
                }
                credential_allowed &= api;
                url = next;
                continue;
            }
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let validators = Validators::from_headers(&headers);
            let (body, truncation) = read_body(
                response,
                request.max_bytes.min(self.config.max_decoded_bytes)
                    .min(if request.is_acquisition_oauth() || matches!(request.intent, Intent::GitlabTokenInfo | Intent::GitlabArtifactToken {..}) { 64 * 1024 } else { usize::MAX }),
                &self.config,
                cancel,
            )
            .await
            .map_err(|error| {
                if mutation {
                    unknown("response body was lost after dispatch")
                } else {
                    error
                }
            })?;
            return Ok(ApiResponse {
                status,
                headers,
                body: ApiBody::Bytes(body),
                validators,
                truncation,
            });
        }
        Err(ForgeError::Failed("Forge redirect limit exceeded.".into()))
    }
}

fn unknown(reason: &str) -> ForgeError {
    ForgeError::UnknownOutcome(format!(
        "Forge mutation outcome is unknown: {reason}. Reconcile before retrying."
    ))
}

/// Whether a connection failed because the server's certificate did not satisfy
/// the origin's trust policy, rather than because the network failed.
fn certificate_rejected(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(tls) = error.downcast_ref::<rustls::Error>() {
            return matches!(tls, rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented);
        }
        // An I/O error's own `source` skips the error it wraps.
        current = match error.downcast_ref::<std::io::Error>().and_then(std::io::Error::get_ref) {
            Some(inner) => Some(inner as &(dyn std::error::Error + 'static)),
            None => error.source(),
        };
    }
    false
}

// Ignore resource payloads while inspecting rate/error metadata. Parsing a full
// Value here would duplicate every GraphQL result before the adapter decodes it.
#[derive(serde::Deserialize)]
struct GraphqlEnvelope<'a> {
    #[serde(borrow)]
    data: Option<GraphqlData<'a>>,
    #[serde(default, borrow)]
    errors: Vec<GraphqlError<'a>>,
}

#[derive(serde::Deserialize)]
struct GraphqlData<'a> {
    #[serde(rename = "rateLimit", borrow)]
    rate_limit: Option<GraphqlRate<'a>>,
}

#[derive(serde::Deserialize)]
struct GraphqlRate<'a> {
    cost: Option<u32>,
    remaining: Option<u32>,
    limit: Option<u32>,
    #[serde(rename = "resetAt", borrow)]
    reset_at: Option<Cow<'a, str>>,
}

#[derive(serde::Deserialize)]
struct GraphqlError<'a> {
    #[serde(default, borrow)]
    message: Cow<'a, str>,
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    extensions: Option<GraphqlExtensions<'a>>,
}

#[derive(serde::Deserialize)]
struct GraphqlExtensions<'a> {
    #[serde(borrow)]
    code: Option<Cow<'a, str>>,
}

impl GraphqlError<'_> {
    fn code(&self) -> Option<&str> {
        self.extensions
            .as_ref()
            .and_then(|value| value.code.as_deref())
            .or(self.kind.as_deref())
    }
}

fn graphql_rate_limited(json: &GraphqlEnvelope<'_>) -> bool {
    json.errors
        .iter()
        .any(|error| matches!(error.code(), Some("RATE_LIMITED" | "THROTTLED")))
}

fn graphql_errors(json: &GraphqlEnvelope<'_>, mutation: bool) -> Result<(), ForgeError> {
    if json.errors.is_empty() {
        return Ok(());
    }
    if mutation {
        return Err(unknown(
            "GraphQL mutation returned errors; null data cannot exclude committed effects",
        ));
    }
    if json.errors.iter().all(|error| matches!(error.code(), Some("undefinedField" | "undefinedType"))) {
        return Err(ForgeError::Unsupported("This deployment does not expose the requested GraphQL schema fields or types.".into()));
    }
    for error in &json.errors {
        let message = error.message.as_ref();
        // GitLab reports complexity analysis failures without a stable error code.
        if message.contains("exceeds max complexity")
            || message.contains("exceeds maximum complexity")
            || message.contains("Query has complexity")
        {
            return Err(ForgeError::Unsupported("GraphQL query exceeds this GitLab origin's complexity limit; request a smaller page or fewer fields.".into()));
        }
        match error.code() {
            Some("FORBIDDEN" | "INSUFFICIENT_SCOPES") => {
                return Err(ForgeError::PermissionDenied(
                    "Selected forge account cannot execute this GraphQL operation.".into(),
                ));
            }
            Some("UNAUTHENTICATED") => {
                return Err(ForgeError::Auth(
                    "Forge rejected the selected GraphQL account.".into(),
                ));
            }
            Some("NOT_FOUND") => {
                return Err(ForgeError::NotFound(
                    "GraphQL resource is absent or not visible.".into(),
                ));
            }
            Some("CONFLICT") => {
                return Err(ForgeError::Conflict(
                    "GraphQL mutation conflicted with upstream state.".into(),
                ));
            }
            _ => {}
        }
    }
    Err(ForgeError::Failed(
        "Forge GraphQL query returned errors; partial data was not accepted.".into(),
    ))
}

async fn read_body(
    mut response: reqwest::Response,
    decoded_limit: usize,
    config: &TransportConfig,
    cancel: &CancellationToken,
) -> Result<(Vec<u8>, Option<Truncation>), ForgeError> {
    let encoding = text(response.headers(), "content-encoding")
        .unwrap_or("identity")
        .trim()
        .to_ascii_lowercase();
    if !matches!(encoding.as_str(), "identity" | "gzip" | "deflate") {
        return Err(ForgeError::Unsupported(
            "Forge response uses an unsupported content encoding.".into(),
        ));
    }
    let wire_limit = if encoding == "identity" {
        config.max_wire_bytes.min(decoded_limit)
    } else {
        config.max_wire_bytes
    };
    let capacity = response
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .unwrap_or(8192)
        .min(wire_limit)
        .min(64 * 1024);
    let mut body = Vec::with_capacity(capacity);
    let mut truncation = None;
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        ForgeError::Failed("Forge response ended before its declared body was complete.".into())
    })? {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let remaining = wire_limit.saturating_sub(body.len());
        body.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if chunk.len() > remaining {
            truncation = Some(
                if encoding == "identity" && decoded_limit < config.max_wire_bytes {
                    Truncation::DecodedBytes
                } else {
                    Truncation::WireBytes
                },
            );
            break;
        }
    }
    if encoding == "identity" || body.is_empty() {
        return Ok((body, truncation));
    }
    let ratio_limit = body.len().saturating_mul(config.max_expansion_ratio);
    let limit = decoded_limit.min(ratio_limit);
    let cap_reason = if ratio_limit < decoded_limit {
        Truncation::ExpansionRatio
    } else {
        Truncation::DecodedBytes
    };
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let decoder: Box<dyn Read> = if encoding == "gzip" {
            Box::new(flate2::read::MultiGzDecoder::new(body.as_slice()))
        } else {
            Box::new(flate2::read::ZlibDecoder::new(body.as_slice()))
        };
        let mut decoder = decoder.take(limit.saturating_add(1) as u64);
        let mut decoded = Vec::with_capacity(limit.min(8192));
        let mut chunk = [0u8; 8192];
        loop {
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            match decoder.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    let remaining = limit.saturating_sub(decoded.len());
                    decoded.extend_from_slice(&chunk[..count.min(remaining)]);
                    if count > remaining {
                        truncation = Some(cap_reason);
                        break;
                    }
                }
                Err(_) if truncation.is_some() => break,
                Err(_) => {
                    return Err(ForgeError::Failed(
                        "Forge returned an invalid compressed body.".into(),
                    ));
                }
            }
        }
        Ok((decoded, truncation))
    })
    .await
    .map_err(|_| ForgeError::Failed("Forge body decoder stopped.".into()))?
}
