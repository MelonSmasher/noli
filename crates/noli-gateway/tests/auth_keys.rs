#![allow(clippy::expect_used, clippy::unwrap_used)]
#[allow(dead_code)]
mod support;
use http::{Method, StatusCode};
use noli_gateway::auth::keycheck::{Detection, KeyChecker, KeyOutcome, Refusal, detect};
use noli_gateway::provider::ProviderFamily as F;
use serde_json::json;
use std::collections::BTreeMap;
use support::mock_upstream::{MockUpstream, Reply};
use tokio_util::sync::CancellationToken;

#[test]
fn prefix_matrix_is_specific_and_subscription_tokens_require_sign_in() {
    for (key, expected) in [
        ("sk-ant-api-fixture", Detection::Provider(F::Anthropic)),
        ("sk-ant-oat-fixture", Detection::UseSignIn(F::Anthropic)),
        ("sk-proj-fixture", Detection::Provider(F::OpenAi)),
        ("sk-svcacct-fixture", Detection::Provider(F::OpenAi)),
        ("sk-or-fixture", Detection::OpenRouter),
        ("AIza-fixture", Detection::Provider(F::Gemini)),
        ("xai-fixture", Detection::Provider(F::Xai)),
        ("sk-kimi-fixture", Detection::Unknown),
        (
            "devin-session-token$fixture",
            Detection::Unknown,
        ),
        ("dca:fixture", Detection::Unknown),
        ("sk-fixture", Detection::OpenAiOrKimi),
        ("unrecognized", Detection::Unknown),
    ] {
        assert_eq!(detect(key), expected);
    }
}

#[tokio::test]
async fn anthropic_metered_key_check_lists_models_without_inference_or_emulated_identity() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::GET, "/v1/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"metered-fixture"}]})));
    let checker = KeyChecker::new().unwrap();
    for preview in [false, true] {
        let cancel = CancellationToken::new();
        let base = upstream.base_url();
        let report = if preview { checker.preview("sk-ant-api-fixture", Some(F::Anthropic), Some(&base), None, &cancel).await }
            else { checker.check("sk-ant-api-fixture", Some(F::Anthropic), Some(&base), None, &cancel).await };
        let KeyOutcome::Works(models) = report.result else { panic!("metered key check failed"); };
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "metered-fixture");
    }
    let requests = upstream.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.method, Method::GET);
        assert_eq!(request.path, "/v1/models");
        assert_eq!(request.headers.get("x-api-key").unwrap(), "sk-ant-api-fixture");
        assert_eq!(request.headers.get("anthropic-version").unwrap(), "2023-06-01");
        assert!(!request.headers.contains_key("authorization"));
        assert!(request.body.is_empty());
    }
}

// Organization-scoped Console keys must name a workspace on every Claude API
// request (platform.claude.com/docs/en/manage-claude/api-keys#select-a-workspace).
#[tokio::test]
async fn organization_scoped_anthropic_keys_name_their_workspace_on_every_model_page() {
    let upstream = MockUpstream::start().await;
    let checker = KeyChecker::new().unwrap().with_endpoints(BTreeMap::from([
        (F::Anthropic, format!("{}/v1/", upstream.base_url()).parse().unwrap()),
    ]));
    let workspace = noli_gateway::provider::WorkspaceId::try_from("wrkspc_01Fixture".to_owned()).unwrap();
    let error = |status, kind: &str, message: &str| Reply::json(status, &json!({"type":"error","error":{"type":kind,"message":message},"request_id":"req_fixture"}));
    let cases = [
        (error(StatusCode::BAD_REQUEST, "invalid_request_error", "This API key is not scoped to a workspace, so this request must include the anthropic-workspace-id header with the ID of the workspace to use. Add the header, or use an API key that is scoped to a workspace."), None, Refusal::WorkspaceRequired),
        (error(StatusCode::BAD_REQUEST, "invalid_request_error", "anthropic-workspace-id header must be a valid workspace ID."), Some(&workspace), Refusal::WorkspaceInvalid),
        (error(StatusCode::NOT_FOUND, "not_found_error", "Workspace `00000000-0000-0000-0000-000000000000` not found."), Some(&workspace), Refusal::WorkspaceUnavailable),
        (error(StatusCode::FORBIDDEN, "permission_error", "The account linked to this API key does not have permission for this endpoint."), Some(&workspace), Refusal::Permission),
        (error(StatusCode::UNAUTHORIZED, "authentication_error", "invalid x-api-key"), Some(&workspace), Refusal::Authentication),
        (error(StatusCode::BAD_REQUEST, "invalid_request_error", "Your credit balance is too low to access the Anthropic API."), Some(&workspace), Refusal::Billing),
        (Reply::json(StatusCode::TOO_MANY_REQUESTS, &json!({"type":"error","error":{"type":"rate_limit_error","message":"You have reached your API usage limits","details":{"error_code":"enforced_spend_limit_reached"}}})), Some(&workspace), Refusal::Billing),
    ];
    for (reply, workspace, expected) in cases {
        upstream.push(Method::GET, "/v1/models", reply);
        let report = checker.preview("sk-ant-api-fixture", None, None, workspace, &CancellationToken::new()).await;
        assert!(matches!(report.result, KeyOutcome::Refused(refusal) if refusal == expected), "{expected:?}: {:?}", report.result);
    }
    // Ordinary throttling is transient, not a billing refusal.
    upstream.push(Method::GET, "/v1/models", error(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", "Number of requests has exceeded your rate limit"));
    assert!(matches!(checker.preview("sk-ant-api-fixture", None, None, Some(&workspace), &CancellationToken::new()).await.result, KeyOutcome::CouldNotReach));
    upstream.push(Method::GET, "/v1/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"first"}],"has_more":true,"last_id":"first"})));
    upstream.push(Method::GET, "/v1/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"second"}],"has_more":false})));
    let report = checker.check("sk-ant-api-fixture", Some(F::Anthropic), None, Some(&workspace), &CancellationToken::new()).await;
    let KeyOutcome::Works(models) = report.result else { panic!("workspace key check failed: {:?}", report.result) };
    assert_eq!(models.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(), ["first", "second"]);
    assert!(report.base_url.is_none(), "the workspace account uses Anthropic's API route");
    let requests = upstream.requests();
    assert_eq!(requests.len(), 10);
    assert!(requests[0].header("anthropic-workspace-id").is_none());
    for request in &requests[1..] {
        assert_eq!(request.header("anthropic-workspace-id"), Some("wrkspc_01Fixture"));
    }
    // A workspace never travels to another provider or a custom endpoint.
    assert!(matches!(checker.check("sk-proj-fixture", Some(F::OpenAi), None, Some(&workspace), &CancellationToken::new()).await.result, KeyOutcome::Rejected));
    assert!(matches!(checker.check("sk-ant-api-fixture", Some(F::Anthropic), Some(&upstream.base_url()), Some(&workspace), &CancellationToken::new()).await.result, KeyOutcome::Rejected));
    assert_eq!(upstream.requests().len(), 10);
}

#[tokio::test]
async fn ambiguous_metered_prefix_probes_only_after_explicit_rejection() {
    let openai = MockUpstream::start().await;
    let kimi = MockUpstream::start().await;
    openai.repeat(Method::GET, "/v1/models", Reply::json(StatusCode::UNAUTHORIZED, &json!({"secret":"must not escape"})));
    kimi.repeat(Method::GET, "/v1/models", Reply::json(StatusCode::OK, &json!({"data":[]})));
    let checker = KeyChecker::new().unwrap().with_endpoints(BTreeMap::from([
        (F::OpenAi, format!("{}/v1", openai.base_url()).parse().unwrap()),
        (F::Kimi, format!("{}/v1", kimi.base_url()).parse().unwrap()),
    ]));
    let report = checker.check("sk-fixture", None, None, None, &CancellationToken::new()).await;
    assert!(matches!(report.result, KeyOutcome::Works(_)));
    assert_eq!(report.provider, Some(F::Kimi));
    assert_eq!(openai.requests().len(), 1);
    assert_eq!(kimi.requests().len(), 1);
    openai.push(Method::GET, "/v1/models", Reply::json(StatusCode::INTERNAL_SERVER_ERROR, &json!({})));
    assert!(matches!(checker.check("sk-fixture", None, None, None, &CancellationToken::new()).await.result, KeyOutcome::CouldNotReach));
    assert_eq!(kimi.requests().len(), 1, "transient rejection is not authority to try another credential endpoint");
}


#[tokio::test]
async fn unsupported_providers_and_plan_keys_are_rejected_without_dispatch() {
    let upstream = MockUpstream::start().await;
    let checker = KeyChecker::new().unwrap();
    for family in [F::Cursor, F::Devin, F::Meta, F::OpenCodeGo] {
        assert!(matches!(checker.check("synthetic-plan-key", Some(family), Some(&upstream.base_url()), None, &CancellationToken::new()).await.result, KeyOutcome::Rejected));
    }
    for key in ["sk-kimi-fixture", "devin-session-token$fixture", "dca:fixture"] {
        assert!(matches!(checker.check(key, Some(F::OpenAiCompatible), Some(&upstream.base_url()), None, &CancellationToken::new()).await.result, KeyOutcome::Rejected));
    }
    assert!(upstream.requests().is_empty());
}

#[tokio::test]
async fn token_rejection_unknown_prefix_and_bad_urls_never_send() {
    let upstream = MockUpstream::start().await;
    let checker = KeyChecker::new().unwrap();
    assert!(matches!(
        checker
            .check(
                "sk-ant-oat-fixture",
                Some(F::OpenAi),
                Some(&upstream.base_url()),
                None,
                &CancellationToken::new()
            )
            .await
            .result,
        KeyOutcome::UseSignIn
    ));
    assert!(matches!(
        checker
            .check("unknown-fixture", None, None, None, &CancellationToken::new())
            .await
            .result,
        KeyOutcome::NeedsProvider
    ));
    assert!(matches!(
        checker
            .check(
                "sk-proj-fixture",
                Some(F::OpenAi),
                Some("https://name:pass@localhost/v1"),
                None,
                &CancellationToken::new()
            )
            .await
            .result,
        KeyOutcome::Rejected
    ));
    assert!(upstream.requests().is_empty());
}

#[tokio::test]
async fn redirects_do_not_forward_credentials() {
    let upstream = MockUpstream::start().await;
    let destination = MockUpstream::start().await;
    upstream.repeat(
        Method::GET,
        "/v1/models",
        Reply::json(StatusCode::FOUND, &json!({}))
            .header("location", &format!("{}/stolen", destination.base_url())),
    );
    let report = KeyChecker::new()
        .unwrap()
        .check(
            "sk-proj-fixture",
            Some(F::OpenAi),
            Some(&upstream.base_url()),
            None,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(report.result, KeyOutcome::CouldNotReach));
    assert!(destination.requests().is_empty());
}

#[tokio::test]
async fn pasted_vendor_keys_and_generic_base_url_need_no_provider_choice() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(
        Method::GET,
        "/v1/models",
        Reply::json(StatusCode::OK, &json!({"data":[{"id":"model"}]})),
    );
    let base = format!("{}/v1/", upstream.base_url());
    let checker = KeyChecker::new().unwrap().with_endpoints(BTreeMap::from([
        (F::Xai, base.parse().unwrap()),
    ]));
    for (secret, family, url) in [
        ("xai-fixture", F::Xai, None),
        (
            "arbitrary-fixture",
            F::OpenAiCompatible,
            Some(base.as_str()),
        ),
    ] {
        let report = checker
            .check(secret, None, url, None, &CancellationToken::new())
            .await;
        assert_eq!(report.provider, Some(family));
        assert!(matches!(report.result, KeyOutcome::Works(_)));
    }
    assert_eq!(upstream.requests().len(), 2);
    assert!(
        upstream
            .requests()
            .iter()
            .all(|request| request.method == Method::GET && request.path == "/v1/models")
    );
}

#[tokio::test]
async fn empty_keys_are_accepted_only_for_explicit_custom_endpoints() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(
        Method::GET,
        "/v1/models",
        Reply::json(StatusCode::OK, &json!({"data":[{"id":"models/local"}]})),
    );
    let checker = KeyChecker::new().unwrap();
    for family in F::ALL
        .into_iter()
        .filter(|family| *family != F::OpenAiCompatible)
    {
        let report = checker
            .check(
                "",
                Some(family),
                Some(&upstream.base_url()),
                None,
                &CancellationToken::new(),
            )
            .await;
        assert!(matches!(report.result, KeyOutcome::Rejected));
    }
    assert!(upstream.requests().is_empty());
    assert!(matches!(
        checker
            .check(
                "",
                Some(F::OpenAiCompatible),
                None,
                None,
                &CancellationToken::new()
            )
            .await
            .result,
        KeyOutcome::Rejected
    ));
    for family in [None, Some(F::OpenAiCompatible)] {
        let report = checker
            .check(
                "",
                family,
                Some(&upstream.base_url()),
                None,
                &CancellationToken::new(),
            )
            .await;
        let KeyOutcome::Works(models) = report.result else {
            panic!("custom rejected");
        };
        assert_eq!(models[0].id, "models/local");
    }
    assert!(
        upstream
            .requests()
            .iter()
            .all(|request| !request.headers.contains_key("authorization"))
    );
}

#[test]
fn custom_credentials_accept_local_endpoints_without_changing_policy_portability() {
    for raw in [
        "http://localhost/v1",
        "http://host.local/v1",
        "http://host.local./v1",
        "http://localhost./v1",
        "http://loop.localhost/v1",
        "http://lan/v1",
        "http://10.0.0.2/v1",
        "http://172.16.1.2/v1",
        "http://192.168.1.2/v1",
        "http://127.0.0.1/v1",
        "http://[::1]/v1",
        "http://[::ffff:127.0.0.1]/v1",
        "http://[fc00::1]/v1",
        "http://[fe80::1]/v1",
    ] {
        let url = noli_gateway::auth::keycheck::validated_base_url(raw).unwrap();
        assert!(!noli_gateway::policy::settings::portable_endpoint(&url), "{raw}");
    }
}
