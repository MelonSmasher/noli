//! Invariants of shared contracts, independent of later gateway algorithms.
#![allow(clippy::unwrap_used)]
use noli_gateway::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use zeroize::Zeroizing;

#[test]
fn gateway_ids_are_v7_and_machine_identity_is_preserved() {
    for id in [
        AccountId::generate().to_string(),
        PolicyId::generate().to_string(),
        RequestId::generate().to_string(),
        AttemptId::generate().to_string(),
        LoginId::generate().to_string(),
        TokenId::generate().to_string(),
    ] {
        assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 7);
        let account = AccountId::new(&id);
        assert_eq!(
            serde_json::to_string(&account).unwrap(),
            format!("\"{id}\"")
        );
    }
    let machine = MachineId::new("existing-sync-instance");
    assert_eq!(
        serde_json::from_str::<MachineId>(&serde_json::to_string(&machine).unwrap()).unwrap(),
        machine
    );
}

#[test]
fn canonical_tool_json_and_protocol_extensions_are_byte_faithful() {
    let raw = r#"{ "b":1e2, "a" : [true,null] }"#;
    let part = ContentPart::ToolCall {
        id: "call".into(),
        name: "test".into(),
        arguments: RawJson::from_string(raw.into()).unwrap(),
    };
    let encoded = serde_json::to_string(&part).unwrap();
    assert!(encoded.contains(raw));
    let decoded: ContentPart = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, part);
    let mut extensions = ProviderExtensions::default();
    extensions.bag_mut(WireProtocol::OpenAiResponses).insert(
        "future_field".into(),
        RawJson::from_string(raw.into()).unwrap(),
    );
    let decoded: ProviderExtensions =
        serde_json::from_str(&serde_json::to_string(&extensions).unwrap()).unwrap();
    assert_eq!(
        decoded.get(WireProtocol::OpenAiResponses).unwrap()["future_field"].get(),
        raw
    );
    assert!(decoded.get(WireProtocol::AnthropicMessages).is_none());
}

#[test]
fn usage_missing_is_not_reported_zero() {
    let report = UsageReport::default();
    assert_eq!(report.input, Count::Unknown);
    assert_ne!(report.input, Count::Reported(0));
    assert_eq!(
        serde_json::from_str::<UsageReport>(&serde_json::to_string(&report).unwrap()).unwrap(),
        report
    );
}

#[test]
fn unified_policy_defaults_and_schedule_modes_round_trip() {
    let policy = RoutingPolicy::default();
    assert_eq!(policy.schedule, ScheduleMode::ExpiringSoonest);
    assert!(policy.keep_conversations_together);
    assert!(policy.switch_models_when.limit_reached && policy.switch_models_when.unavailable);
    assert!(!policy.switch_models_when.overloaded);
    assert_eq!(policy.switch_back, SwitchBack::WhenAvailable);
    assert_eq!(policy.patience.max_wait_s, 30);
    assert_eq!(policy.patience.accounts_per_round, None);
    for mode in ScheduleMode::ALL {
        let mut policy = policy.clone();
        policy.schedule = mode;
        assert_eq!(
            serde_json::from_str::<RoutingPolicy>(&serde_json::to_string(&policy).unwrap())
                .unwrap(),
            policy
        );
    }
}

#[test]
fn missing_schedule_uses_expiring_soonest_but_explicit_choices_survive() {
    let mut document = serde_json::to_value(RoutingPolicy::default()).unwrap();
    document.as_object_mut().unwrap().remove("schedule");
    assert_eq!(serde_json::from_value::<RoutingPolicy>(document.clone()).unwrap().schedule, ScheduleMode::ExpiringSoonest);
    for mode in ScheduleMode::ALL {
        document["schedule"] = serde_json::to_value(mode).unwrap();
        assert_eq!(serde_json::from_value::<RoutingPolicy>(document.clone()).unwrap().schedule, mode);
    }
}

#[tokio::test]
async fn concurrency_permit_releases_its_slot_on_drop() {
    let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
    let permit = ConcurrencyPermit::limited(
        AccountId::new("a"),
        semaphore.clone().acquire_owned().await.unwrap(),
    );
    assert!(permit.is_limited());
    assert_eq!(semaphore.available_permits(), 0);
    drop(permit);
    assert_eq!(semaphore.available_permits(), 1);
}

#[test]
fn credential_debug_and_auth_headers_do_not_expose_material() {
    let token = "synthetic-credential-canary";
    let oauth = OAuthTokenSet { scopes: Default::default(), access: Zeroizing::new(token.into()),
    refresh: Some(Zeroizing::new(token.into())),
    expires_ms: 10,
    id_token: Some(Zeroizing::new(token.into())),
    extra: BTreeMap::from([("project".into(), token.into())]), };
    for secret in [
        SecretMaterial::ApiKey(Zeroizing::new(token.into())),
        SecretMaterial::OAuth(oauth),
        SecretMaterial::ServiceAccount(Zeroizing::new(token.into())),
    ] {
        assert!(!format!("{secret:?}").contains(token));
    }
    let grant = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer(Zeroizing::new(token.into())),
    expires_ms: Some(10),  };
    assert!(!format!("{grant:?}").contains(token));
    let (_, value) = grant.header.to_header().unwrap().unwrap();
    assert!(value.is_sensitive());
    let reference = SecretRef::for_account(&AccountId::new("account"));
    assert_eq!(reference.as_str(), "gateway.account.account");
    assert_eq!(reference.account(), Some(AccountId::new("account")));
}
