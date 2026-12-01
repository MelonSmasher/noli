//! These use the same controlled HTTP/TLS servers as the runnable smoke binary.
//! No provider account, system CLI, user database or external service is used.
#![allow(clippy::unwrap_used)]

#[path = "../examples/native_transport_smoke.rs"]
mod smoke;

#[tokio::test]
async fn rate_headers_retry_after_secondary_and_graphql_cost() {
    smoke::rate_limits().await.unwrap();
}

#[tokio::test]
async fn interactive_reserve_and_account_scoped_budgets() {
    smoke::priority_and_accounts().await.unwrap();
}

#[tokio::test]
async fn signed_redirects_do_not_receive_credentials() {
    smoke::redirects().await.unwrap();
}

#[tokio::test]
async fn custom_ca_trust_is_explicit_and_revision_scoped() {
    smoke::tls_trust().await.unwrap();
}

#[tokio::test]
async fn response_decompression_and_pagination_caps_are_visible() {
    smoke::bounds_and_pagination().await.unwrap();
}

#[tokio::test]
async fn conditional_reads_and_non_replayed_serialized_mutations() {
    smoke::validators_and_mutations().await.unwrap();
}

#[tokio::test]
async fn cancellation_stops_reads_and_preserves_unknown_mutations() {
    smoke::cancellation().await.unwrap();
}

#[tokio::test]
async fn pagination_rechecks_account_authorization_on_every_page() {
    smoke::requester_guards().await.unwrap();
}

#[test]
fn review_regression_immutable_intent_is_public_and_priority_independent() {
    smoke::immutable_mutation_intent().unwrap();
}

#[tokio::test]
async fn review_regression_graphql_null_bubbling_preserves_unknown_mutations() {
    smoke::graphql_null_bubbling().await.unwrap();
}

#[tokio::test]
async fn review_regression_priority_only_blocks_for_admissible_requests() {
    smoke::admissible_priority().await.unwrap();
}

#[tokio::test]
async fn primary_graphql_limit_does_not_hold_rest_writes() {
    smoke::primary_limit_holds_only_its_budget().await.unwrap();
}

#[tokio::test]
async fn review_regression_transport_applies_shared_origin_validation() {
    smoke::shared_origin_contract().await.unwrap();
}

#[test]
fn credential_material_is_absent_from_request_and_response_debug() {
    smoke::credential_debug_redaction().unwrap();
}

#[tokio::test]
async fn gitlab_oauth_lifecycle_uses_fixed_web_intents_and_shared_transport() {
    smoke::gitlab_oauth_lifecycle().await.unwrap();
}

const TRIGGER_TOKEN: &str = "private-trigger-echo-canary-256";

async fn provider_echo_error(request: noli_forge::transport::ApiRequest, status: u16) -> noli_forge::ForgeError {
    use noli_forge::transport::{ActorContext, BearerCredential, NativeTransport, TransportConfig};
    use noli_ui_api::{ForgeAccountId, ForgeKind, ForgeOrigin, ForgeOriginId};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0; 4096];
        let (header_end, content_length) = loop {
            let count = stream.read(&mut chunk).await.unwrap();
            assert_ne!(count, 0);
            bytes.extend_from_slice(&chunk[..count]);
            assert!(bytes.len() <= 64 * 1024);
            if let Some(end) = bytes.windows(4).position(|value| value == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&bytes[..end]);
                let length = headers.lines().filter_map(|line| line.split_once(':'))
                    .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                    .map(|(_, value)| value.trim().parse::<usize>().unwrap()).unwrap();
                break (end + 4, length);
            }
        };
        assert!(content_length <= 32 * 1024);
        while bytes.len() < header_end + content_length {
            let count = stream.read(&mut chunk).await.unwrap();
            assert_ne!(count, 0);
            bytes.extend_from_slice(&chunk[..count]);
        }
        let body: serde_json::Value = serde_json::from_slice(&bytes[header_end..header_end + content_length]).unwrap();
        let token = body["token"].as_str().or_else(|| body["variables"]["token"].as_str()).unwrap();
        assert_eq!(token, TRIGGER_TOKEN);
        // Exercise GraphQL errors at HTTP 200 and HTTP-only rejection otherwise.
        let errors = if body.get("query").is_some() && status != 200 {
            serde_json::json!([])
        } else {
            serde_json::json!([{"message": format!("Provider body echoed {token}")}])
        };
        let body = serde_json::to_vec(&serde_json::json!({
            "message": format!("Trigger {token} failed"),
            "errors": errors,
            "error": format!("Provider error echoed {token}"),
            "documentation_url": format!("https://provider.invalid/{token}"),
            "merged": false,
        })).unwrap();
        let headers = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Request-Id: provider-header-{token}\r\nX-Github-Request-Id: provider-header-{token}\r\nConnection: close\r\n\r\n", body.len());
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
        stream.shutdown().await.unwrap();
    });
    let origin = ForgeOrigin {
        id: ForgeOriginId(base.clone()), provider: ForgeKind::Gitlab,
        web_base: base.clone(), rest_base: format!("{base}/api/v4"),
        graphql_base: Some(format!("{base}/api/graphql")), artifact_registry_base: None, ca_policy: None, revision: 1,
    };
    let transport = NativeTransport::new(TransportConfig {
        allow_loopback_http: true, max_read_retries: 0,
        mutation_spacing: std::time::Duration::ZERO, ..Default::default()
    }).unwrap();
    let client = transport.client(origin, None, ActorContext::Account {
        id: ForgeAccountId("fixture-actor-256".into()),
        credential: BearerCredential::new("separate-bearer-canary").unwrap(),
    }).unwrap();
    let error = client.request(request, &CancellationToken::new()).await.unwrap_err();
    server.await.unwrap();
    error
}

fn trigger_request() -> noli_forge::transport::ApiRequest {
    use noli_forge::transport::{ApiRequest, MutationMethod};
    ApiRequest::mutation(MutationMethod::Post, "projects/71/trigger/pipeline", Some(
        serde_json::to_vec(&serde_json::json!({"token": TRIGGER_TOKEN, "ref": "topic"})).unwrap()
    ))
}

fn assert_private_diagnostic(error: &noli_forge::ForgeError) {
    for diagnostic in [error.to_string(), format!("{error:?}")] {
        assert!(!diagnostic.contains(TRIGGER_TOKEN), "{diagnostic}");
        assert!(!diagnostic.contains("provider-header"), "{diagnostic}");
        assert!(!diagnostic.contains("Provider body"), "{diagnostic}");
        assert!(!diagnostic.contains("Provider error"), "{diagnostic}");
        assert!(!diagnostic.contains("provider.invalid"), "{diagnostic}");
        assert!(!diagnostic.contains("Trigger "), "{diagnostic}");
        assert!(diagnostic.len() < 512, "{diagnostic}");
    }
}

#[tokio::test]
async fn sensitive_rest_provider_echo_is_status_only_across_error_classes() {
    for status in [400, 401, 403, 404, 409, 412, 422, 500, 501, 599] {
        let error = provider_echo_error(trigger_request(), status).await.to_string();
        assert!(error.contains(TRIGGER_TOKEN), "Generic provider context must remain available: {error}");
        assert!(error.contains("provider-header"), "{error}");
    }
    for status in [301, 302, 303, 307, 308, 400, 401, 403, 404, 405, 406, 409, 410, 412, 415, 418, 422, 429, 500, 501, 502, 503, 504, 599] {
        let request = trigger_request().sensitive();
        assert!(!format!("{request:?}").contains(TRIGGER_TOKEN));
        assert_private_diagnostic(&provider_echo_error(request, status).await);
    }
}

#[tokio::test]
async fn sensitive_graphql_and_merge_receipt_diagnostics_suppress_provider_echo() {
    use noli_forge::transport::ApiRequest;
    let graphql = ApiRequest::graphql_mutation("mutation($token: String!) { trigger(token: $token) { id } }",
        serde_json::json!({"token": TRIGGER_TOKEN}), 1).unwrap();
    for status in [200, 403, 500] {
        let baseline = provider_echo_error(graphql.clone(), status).await.to_string();
        assert!(baseline.contains(TRIGGER_TOKEN) && baseline.contains("provider-header"));
        assert_private_diagnostic(&provider_echo_error(graphql.clone().sensitive(), status).await);
    }
    let merge = trigger_request().require_github_merge_receipt();
    assert!(provider_echo_error(merge.clone(), 200).await.to_string().contains(TRIGGER_TOKEN));
    assert_private_diagnostic(&provider_echo_error(merge.sensitive(), 200).await);

    let mut read = ApiRequest::get("projects/71");
    read.query.push(("private".into(), TRIGGER_TOKEN.into()));
    assert!(read.clone().sensitive().rest_read_cache_key().is_none());
    assert!(read.rest_read_cache_key().unwrap().contains(TRIGGER_TOKEN));
    let query = ApiRequest::graphql_query("query($token: String!) { node(id: $token) { id } }",
        serde_json::json!({"token": TRIGGER_TOKEN}), 1).unwrap().sensitive();
    assert!(!query.is_graphql_read());
    assert_private_diagnostic(&provider_echo_error(query, 200).await);
}

#[tokio::test]
async fn distribution_secure_multipart_and_download_redirects_are_private() {
    smoke::distribution_private_transport().await.unwrap();
}

#[tokio::test]
async fn artifact_registry_exchange_is_private_noncacheable_and_never_replayed() {
    smoke::artifact_registry_exchange().await.unwrap();
}

#[tokio::test]
async fn native_registry_fetch_verifies_integrity_and_contains_credentials() {
    smoke::registry_package_retrieval().await.unwrap();
}

#[tokio::test]
async fn unknown_length_registry_stream_aborts_at_the_file_byte_limit() {
    smoke::registry_unknown_length_archive_is_bounded().await.unwrap();
}

#[tokio::test]
async fn unknown_length_generic_packages_stream_into_tickets_with_a_16_mib_cap() {
    smoke::distribution_unknown_length_downloads(false).await.unwrap();
}

#[tokio::test]
async fn unknown_length_secure_files_stream_into_tickets_with_a_16_mib_cap() {
    smoke::distribution_unknown_length_downloads(true).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn attachment_fingerprints_are_cached_through_send_and_final_revalidation() {
    smoke::attachment_fingerprint_revalidation().await.unwrap();
}

/// Loopback fixture with explicit arrival/release fences; no sleeps determine
/// whether a request has reached the provider.
struct AdmissionFixture {
    origin: noli_ui_api::ForgeOrigin,
    arrived: tokio::sync::mpsc::Receiver<()>,
    writes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for AdmissionFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl AdmissionFixture {
    async fn start(status: u16, headers: &'static str, gate: Option<std::sync::Arc<tokio::sync::Semaphore>>) -> Self {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let origin = noli_ui_api::ForgeOrigin {
            id: noli_ui_api::ForgeOriginId(base.clone()), provider: noli_ui_api::ForgeKind::Gitlab,
            web_base: base.clone(), rest_base: format!("{base}/api/v4"),
            graphql_base: None, artifact_registry_base: None, ca_policy: None, revision: 1,
        };
        let (sender, arrived) = tokio::sync::mpsc::channel(16);
        let writes = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn({
            let writes = writes.clone();
            async move {
                let mut connections = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        Some(result) = connections.join_next(), if !connections.is_empty() => { result.unwrap(); },
                        accepted = listener.accept() => {
                            let (mut stream, _) = accepted.unwrap();
                            let sender = sender.clone();
                            let writes = writes.clone();
                            let gate = gate.clone();
                            connections.spawn(async move {
                                let mut bytes = Vec::new();
                                let mut chunk = [0; 4096];
                                loop {
                                    let Ok(count) = stream.read(&mut chunk).await else { return; };
                                    if count == 0 { return; }
                                    bytes.extend_from_slice(&chunk[..count]);
                                    assert!(bytes.len() <= 64 * 1024);
                                    if bytes.windows(4).any(|value| value == b"\r\n\r\n") { break; }
                                }
                                if !bytes.starts_with(b"GET ") { writes.fetch_add(1, Ordering::SeqCst); }
                                sender.send(()).await.unwrap();
                                if let Some(gate) = gate { gate.acquire().await.unwrap().forget(); }
                                let response = format!("HTTP/1.1 {status} Fixture\r\nContent-Length: 2\r\nConnection: close\r\n{headers}\r\n{{}}");
                                let _ = stream.write_all(response.as_bytes()).await;
                                let _ = stream.shutdown().await;
                            });
                        }
                    }
                }
            }
        });
        Self { origin, arrived, writes, task }
    }

    fn client(&self, transport: &noli_forge::transport::NativeTransport, account: &str) -> noli_forge::transport::ForgeClient {
        use noli_forge::transport::{ActorContext, BearerCredential};
        transport.client(self.origin.clone(), None, ActorContext::Account {
            id: noli_ui_api::ForgeAccountId(account.into()),
            credential: BearerCredential::new("admission-credential-canary").unwrap(),
        }).unwrap()
    }

    async fn wait_for_dispatch(&mut self) {
        tokio::time::timeout(std::time::Duration::from_secs(3), self.arrived.recv()).await.unwrap().unwrap();
    }
}

fn admission_config() -> noli_forge::transport::TransportConfig {
    noli_forge::transport::TransportConfig {
        allow_loopback_http: true, max_read_retries: 2,
        request_timeout: std::time::Duration::from_secs(2),
        mutation_spacing: std::time::Duration::ZERO,
        ..Default::default()
    }
}

#[tokio::test]
async fn local_pressure_without_provider_headers_explains_reserve_and_cleans_cancelled_waiters() {
    use noli_forge::{ForgeError, transport::{ApiRequest, NativeTransport, Priority, TransportConfig}};
    use tokio_util::sync::CancellationToken;
    let fixture = AdmissionFixture::start(200, "", None).await;
    let transport = NativeTransport::new(TransportConfig {
        requests_per_window: 4, interactive_reserve: 1,
        budget_window: std::time::Duration::from_secs(30), ..admission_config()
    }).unwrap();
    let account = noli_ui_api::ForgeAccountId("local-pressure".into());
    assert!(transport.local_pressure(&fixture.origin.id, &account).is_none());
    assert!(transport.rate_headroom(&fixture.origin.id, &account).is_empty());
    let client = fixture.client(&transport, &account.0);
    let cancel = CancellationToken::new();
    let watch = || { let mut request = ApiRequest::get("watch"); request.priority = Priority::Watcher; request };
    for _ in 0..3 { client.request(watch(), &cancel).await.unwrap(); }
    let headroom = transport.rate_headroom(&fixture.origin.id, &account);
    assert_eq!(headroom.len(), 1);
    assert_eq!((headroom[0].budget, headroom[0].remaining, headroom[0].limit), ("local", 1, 4));
    assert!(headroom[0].reset_in > std::time::Duration::from_secs(20));
    let queued_cancel = CancellationToken::new();
    let mut queued = Box::pin(client.request(watch(), &queued_cancel));
    assert!(futures::poll!(&mut queued).is_pending());
    let pressure = transport.local_pressure(&fixture.origin.id, &account).unwrap();
    assert_eq!((pressure.active_requests, pressure.queued_requests, pressure.interactive_reserve), (0, 1, 1));
    assert!(!pressure.mutation_active);
    assert!(pressure.backoff_in.is_zero());
    // A queued watcher neither spends the interactive reserve nor another account's budget.
    client.request(ApiRequest::get("interactive"), &cancel).await.unwrap();
    fixture.client(&transport, "separate-account").request(watch(), &cancel).await.unwrap();
    queued_cancel.cancel();
    assert!(matches!(queued.await, Err(ForgeError::Cancelled(_))));
    assert_eq!(transport.local_pressure(&fixture.origin.id, &account).unwrap().queued_requests, 0);
    let before_reset = transport.rate_headroom(&fixture.origin.id, &account)[0].reset_in;
    let error = client.request(ApiRequest::get("secret-resource-canary"), &cancel).await.unwrap_err();
    let ForgeError::RateLimited { retry_after_ms: Some(delay), .. } = &error else { panic!("Missing local reset delay: {error:?}"); };
    let after_reset = transport.rate_headroom(&fixture.origin.id, &account)[0].reset_in;
    assert!(u128::from(*delay) >= after_reset.as_nanos().div_ceil(1_000_000));
    assert!(u128::from(*delay) <= before_reset.as_nanos().div_ceil(1_000_000));
    let text = error.to_string();
    assert!(text.contains("actor admission") && text.contains("local request window, 0 of 4 left") && text.contains("resets in"), "{text}");
    assert!(!text.contains("secret-resource-canary") && !text.contains("admission-credential-canary"));
    assert!(text.len() < 512);
    assert_eq!(transport.local_pressure(&fixture.origin.id, &account).unwrap().queued_requests, 0);
}

#[tokio::test]
async fn gated_before_send_timeout_and_cancellation_are_unsent_not_budget_or_unknown() {
    use noli_forge::{ForgeError, transport::{ApiRequest, MutationMethod, NativeTransport}};
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use tokio_util::sync::CancellationToken;
    for cancel_validation in [false, true] {
        let fixture = AdmissionFixture::start(200, "", None).await;
        let transport = NativeTransport::new(admission_config()).unwrap();
        let account = noli_ui_api::ForgeAccountId("validation-phase".into());
        let client = fixture.client(&transport, &account.0);
        let cancel = CancellationToken::new();
        let entered = Arc::new(AtomicBool::new(false));
        let hook_entered = entered.clone();
        let mut pending = Box::pin(client.request_with_before_send(
            ApiRequest::mutation(MutationMethod::Put, "must-not-send", None), &cancel,
            move || async move {
                hook_entered.store(true, Ordering::SeqCst);
                std::future::pending::<Result<(), ForgeError>>().await
            },
        ));
        assert!(futures::poll!(&mut pending).is_pending());
        assert!(entered.load(Ordering::SeqCst));
        let pressure = transport.local_pressure(&fixture.origin.id, &account).unwrap();
        assert!(pressure.mutation_active);
        assert_eq!((pressure.active_requests, pressure.queued_requests), (1, 0));
        if cancel_validation { cancel.cancel(); }
        let error = pending.await.unwrap_err();
        if cancel_validation {
            assert!(matches!(error, ForgeError::Cancelled(_)));
        } else {
            assert!(matches!(error, ForgeError::Failed(_)));
            assert!(error.to_string().contains("before-send validation; nothing was sent"));
        }
        assert_eq!(fixture.writes.load(Ordering::SeqCst), 0);
        let pressure = transport.local_pressure(&fixture.origin.id, &account).unwrap();
        assert!(!pressure.mutation_active);
        assert_eq!((pressure.active_requests, pressure.queued_requests), (0, 0));
    }
}

#[tokio::test]
async fn dispatched_mutation_timeout_and_cancellation_remain_unknown_without_replay() {
    use noli_forge::{ForgeError, transport::{ApiRequest, MutationMethod, NativeTransport}};
    use std::sync::{Arc, atomic::Ordering};
    use tokio_util::sync::CancellationToken;
    for cancel_dispatch in [false, true] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut fixture = AdmissionFixture::start(200, "", Some(gate.clone())).await;
        let transport = NativeTransport::new(admission_config()).unwrap();
        let account = noli_ui_api::ForgeAccountId("dispatch-phase".into());
        let client = fixture.client(&transport, &account.0);
        let cancel = CancellationToken::new();
        let running = tokio::spawn({
            let cancel = cancel.clone();
            async move { client.request(ApiRequest::mutation(MutationMethod::Put, "one-write", None), &cancel).await }
        });
        fixture.wait_for_dispatch().await;
        if cancel_dispatch { cancel.cancel(); }
        assert!(matches!(running.await.unwrap(), Err(ForgeError::UnknownOutcome(_))));
        gate.add_permits(1);
        assert_eq!(fixture.writes.load(Ordering::SeqCst), 1);
        let pressure = transport.local_pressure(&fixture.origin.id, &account).unwrap();
        assert!(!pressure.mutation_active);
        assert_eq!((pressure.active_requests, pressure.queued_requests), (0, 0));
    }
}

#[tokio::test]
async fn shared_backoff_diagnostic_reports_real_delay_without_provider_echo_or_write_replay() {
    use noli_forge::{ForgeError, transport::{ApiRequest, MutationMethod, NativeTransport}};
    use std::sync::atomic::Ordering;
    use tokio_util::sync::CancellationToken;
    for (headers, minimum, maximum) in [
        ("Retry-After: 30\r\n", 20_000, 30_100),
        ("Retry-After: 30\r\nRateLimit-Remaining: 0\r\nRateLimit-Limit: 50\r\n", 50_000, 60_000),
    ] {
        let fixture = AdmissionFixture::start(429, headers, None).await;
        let transport = NativeTransport::new(admission_config()).unwrap();
        let account = noli_ui_api::ForgeAccountId("backoff-pressure".into());
        let client = fixture.client(&transport, &account.0);
        let error = client.request(ApiRequest::mutation(MutationMethod::Put, "one-rejected-write", None), &CancellationToken::new()).await.unwrap_err();
        let ForgeError::RateLimited { retry_after_ms: Some(delay), .. } = &error else { panic!("Missing retained backoff: {error:?}"); };
        assert!((minimum..=maximum).contains(delay), "{error}");
        assert!(error.to_string().contains("backoff remaining 30"), "{error}");
        let pressure = transport.local_pressure(&fixture.origin.id, &account).unwrap();
        assert!(u128::from(*delay) >= pressure.backoff_in.as_nanos().div_ceil(1_000_000));
        assert!(pressure.backoff_in > std::time::Duration::from_secs(20));
        assert_eq!(pressure.active_requests, 0);
        assert_eq!(fixture.writes.load(Ordering::SeqCst), 1);
        assert!(error.to_string().len() < 512);
    }
}

#[tokio::test]
async fn local_headroom_retains_independent_provider_windows() {
    use noli_forge::{ForgeError, transport::{ApiRequest, NativeTransport}};
    use tokio_util::sync::CancellationToken;
    let fixture = AdmissionFixture::start(200, "RateLimit-Remaining: 0\r\nRateLimit-Limit: 50\r\n", None).await;
    let transport = NativeTransport::new(admission_config()).unwrap();
    let account = noli_ui_api::ForgeAccountId("both-windows".into());
    fixture.client(&transport, &account.0).request(ApiRequest::get("windows"), &CancellationToken::new()).await.unwrap();
    let windows = transport.rate_headroom(&fixture.origin.id, &account);
    assert_eq!(windows.len(), 2);
    assert_eq!((windows[0].budget, windows[0].remaining, windows[0].limit), ("local", 59, 60));
    assert_eq!((windows[1].budget, windows[1].remaining, windows[1].limit), ("rest", 0, 50));
    assert!(windows.iter().all(|window| !window.reset_in.is_zero()));
    let before_reset = windows[1].reset_in;
    let error = fixture.client(&transport, &account.0).request(ApiRequest::get("provider-blocked"), &CancellationToken::new()).await.unwrap_err();
    let ForgeError::RateLimited { retry_after_ms: Some(delay), .. } = error else { panic!("Missing provider reset delay"); };
    let after_reset = transport.rate_headroom(&fixture.origin.id, &account)[1].reset_in;
    assert!(u128::from(delay) >= after_reset.as_nanos().div_ceil(1_000_000));
    assert!(u128::from(delay) <= before_reset.as_nanos().div_ceil(1_000_000));
    // The provider window is actor-scoped, not a host-wide prohibition.
    fixture.client(&transport, "separate-provider-budget").request(ApiRequest::get("independent"), &CancellationToken::new()).await.unwrap();
}

#[tokio::test]
async fn rejected_or_cancelled_final_fence_never_dispatches_or_replays() {
    use noli_forge::{ForgeError, transport::{ApiRequest, MutationMethod, NativeTransport}};
    use std::sync::atomic::Ordering;
    use tokio_util::sync::CancellationToken;
    for cancel_in_hook in [false, true] {
        let fixture = AdmissionFixture::start(200, "", None).await;
        let transport = NativeTransport::new(admission_config()).unwrap();
        let account = noli_ui_api::ForgeAccountId("rejected-fence".into());
        let client = fixture.client(&transport, &account.0);
        let cancel = CancellationToken::new();
        let hook_cancel = cancel.clone();
        let error = client.request_with_before_send(
            ApiRequest::mutation(MutationMethod::Put, "never-dispatch", None), &cancel,
            move || async move {
                if cancel_in_hook { hook_cancel.cancel(); Ok(()) }
                else { Err(ForgeError::PermissionDenied("Authority changed before send.".into())) }
            },
        ).await.unwrap_err();
        if cancel_in_hook { assert!(matches!(error, ForgeError::Cancelled(_))); }
        else { assert!(matches!(error, ForgeError::PermissionDenied(_))); }
        assert_eq!(fixture.writes.load(Ordering::SeqCst), 0);
        let pressure = transport.local_pressure(&fixture.origin.id, &account).unwrap();
        assert_eq!((pressure.active_requests, pressure.queued_requests), (0, 0));
        assert!(!pressure.mutation_active);
    }
}

#[tokio::test]
async fn concurrency_only_admission_has_no_invented_retry_deadline() {
    use noli_forge::{ForgeError, transport::{ApiRequest, NativeTransport, Priority}};
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;
    let fixture = AdmissionFixture::start(200, "", Some(Arc::new(tokio::sync::Semaphore::new(0)))).await;
    let transport = NativeTransport::new(admission_config()).unwrap();
    let account = noli_ui_api::ForgeAccountId("occupied-slots".into());
    let client = fixture.client(&transport, &account.0);
    let cancel = CancellationToken::new();
    let mut held = Vec::new();
    for _ in 0..4 {
        let mut running = Box::pin(client.request(ApiRequest::get("held-read"), &cancel));
        assert!(futures::poll!(&mut running).is_pending());
        held.push(running);
    }
    // Park the owning futures instead of spawning them. Their admission permits
    // stay occupied until dropped, regardless of wall-clock or task ordering.
    assert_eq!(transport.local_pressure(&fixture.origin.id, &account).unwrap().active_requests, 4);
    let mut request = ApiRequest::get("queued-watcher");
    request.priority = Priority::Watcher;
    let error = client.request(request, &cancel).await.unwrap_err();
    assert!(matches!(error, ForgeError::RateLimited { retry_after_ms: None, .. }));
    assert_eq!(transport.local_pressure(&fixture.origin.id, &account).unwrap().queued_requests, 0);
    drop(held);
    assert_eq!(transport.local_pressure(&fixture.origin.id, &account).unwrap().active_requests, 0);
}
