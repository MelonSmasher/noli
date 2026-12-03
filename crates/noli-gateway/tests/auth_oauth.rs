#![allow(clippy::expect_used, clippy::unwrap_used)]
#[allow(dead_code)]
mod support;
use noli_gateway::auth::native::{self, OAuthError};
use noli_gateway::provider::{Channel, ProviderFamily};
use serde_json::json;

#[test]
fn native_subscription_admission_is_closed_to_removed_providers_and_plan_keys() {
    for family in ProviderFamily::ALL {
        assert_eq!(native::supported(family, &Channel::Subscription), matches!(family, ProviderFamily::Anthropic | ProviderFamily::OpenAi));
        assert!(!native::supported(family, &Channel::ApiKey { workspace_id: None }));
    }
}

#[test]
fn exported_native_credentials_preserve_opaque_state_in_the_secret_material() {
    let export = json!({"format":"claude-code","data":{"claudeAiOauth":{
        "accessToken":"synthetic-access-canary","refreshToken":"synthetic-refresh-canary",
        "expiresAt":4102444800000_i64,"scopes":["user:inference"],"opaque":{"future":"preserved"}
    }}});
    let tokens = native::from_export(ProviderFamily::Anthropic, &export, Some(&json!({"email":"synthetic@example.invalid","planType":"fixture"}))).unwrap();
    assert_eq!(tokens.scopes.contains("user:inference"), Some(true));
    assert_eq!(tokens.extra.get("email").map(String::as_str), Some("synthetic@example.invalid"));
    assert_eq!(native::export(ProviderFamily::Anthropic, &tokens).unwrap(), export);
    let debug = format!("{tokens:?}");
    assert!(!debug.contains("synthetic-access-canary"));
    assert!(!debug.contains("synthetic-refresh-canary"));
}

#[test]
fn native_credential_import_rejects_wrong_formats_missing_access_and_unbounded_state() {
    for export in [
        json!({"format":"codex","data":{"accessToken":"synthetic","expiresAt":4102444800000_i64}}),
        json!({"format":"claude-code","data":{"refreshToken":"synthetic","expiresAt":4102444800000_i64}}),
        json!({"format":"claude-code","data":{"accessToken":"synthetic","expiresAt":0}}),
        json!({"format":"claude-code","data":{"accessToken":"synthetic","expiresAt":4102444800000_i64,"oversized":"x".repeat(256*1024)}}),
    ] {
        assert!(native::from_export(ProviderFamily::Anthropic, &export, None).is_err());
    }
    assert_eq!(native::from_export(ProviderFamily::Cursor, &json!({"data":{}}), None).unwrap_err(), OAuthError::Unsupported);
}

#[test]
fn codex_expiry_is_scheduling_metadata_and_native_export_retains_the_complete_object() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let payload = URL_SAFE_NO_PAD.encode(br#"{"exp":4102444800}"#);
    let export = json!({"format":"codex","data":{"auth_mode":"chatgpt","tokens":{
        "access_token":format!("synthetic.{payload}.signature"),"refresh_token":"synthetic-refresh",
        "id_token":"opaque-native-id","account_id":"synthetic-account"},"last_refresh":"opaque"}});
    let tokens = native::from_export(ProviderFamily::OpenAi, &export, None).unwrap();
    assert_eq!(tokens.expires_ms, 4102444800000);
    assert_eq!(native::export(ProviderFamily::OpenAi, &tokens).unwrap(), export);
    // Decoding expiry does not authenticate a JWT or add provider authority.
    assert_eq!(tokens.extra.get("account_id").map(String::as_str), Some("synthetic-account"));
}
