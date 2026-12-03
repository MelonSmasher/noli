#![allow(clippy::unwrap_used)]
use super::*;
use noli_gateway::provider::native_cli::{RequestContext, RequestPurpose};
use serde_json::json;

pub(crate) const PROMPT: &str = "00000000-0000-4000-8000-000000000003";
pub(crate) const NEXT_PROMPT: &str = "00000000-0000-4000-8000-000000000007";
const SHA: &str = "2e52cff0ad7fa9912ebbeb49bb277f061719ac664f95a3a741b74e180e29a5ba";

/// Out-of-band `producer.session` parameters.
pub(crate) fn announce(session: &str, parent: Option<&str>) -> Value {
    json!({"ompSessionId":session,"parentOmpSessionId":parent,"agentKind":if parent.is_some() { "sub" } else { "main" },
        "agentId":format!("{session}-agent"),"epochEntryId":"epoch","ompVersion":"18.13.2",
        "systemPrefix":{"sha256":SHA,"len":752}})
}
/// Out-of-band main-loop facts for `session` (facts version 1, no ownership).
pub(crate) fn facts(session: &str) -> Value {
    json!({"version":1,"producerSessionId":session,"parentProducerSessionId":null,"producerAgentId":format!("{session}-agent"),
        "branchAnchor":"entry-a","historyRevision":1,"requestClass":"main","querySource":"agent",
        "firstEligible":{"messageId":"source-a","textBlockIndex":0,"sample":"abc"},
        "prompt":{"id":PROMPT,"origin":"human","position":{"promptIndex":1,"turnIndex":1}}})
}
/// Native compaction fork facts of `facts` (`compactionKind` is required on compaction).
fn fork(mut value: Value, kind: &str) -> Value {
    value["requestClass"] = json!("compaction"); value["querySource"] = json!("compaction");
    value["prompt"] = json!({"id":null,"origin":null,"position":null});
    value["compactionKind"] = json!(kind);
    value
}
fn child(session: &str, parent: &str) -> Value {
    let mut value = facts(session);
    value["parentProducerSessionId"] = json!(parent); value["requestClass"] = json!("subagent");
    value["querySource"] = json!("task"); value["firstEligible"]["sample"] = json!("def");
    value["prompt"] = json!({"id":null,"origin":null,"position":null});
    value
}
fn tag(session: &str, reference: Option<&str>, warm: bool) -> Tag {
    Tag { session: session.into(), reference: reference.map(str::to_owned), warm }
}
fn registry() -> RequestRegistry {
    let mut registry = RequestRegistry::default();
    registry.producer_session("root", &announce("root", None), [1; 8]).unwrap();
    registry
}
fn register(registry: &mut RequestRegistry, session: &str, facts: &Value) -> String {
    registry.register("root", session, facts, fresh_reference().unwrap()).unwrap()
}
fn admit(registry: &mut RequestRegistry, session: &str, reference: &str) -> RequestContext {
    registry.admit("root", Some(&tag(session, Some(reference), false)), Some(session), false).unwrap().context
}

#[test]
fn tag_is_stripped_by_raw_span_and_malformed_tags_are_rejected() {
    for (body, expected) in [
        (r#"{"model":"m","noli_request":{"session":"s","ref":null,"warm":false},"stream":true}"#, r#"{"model":"m","stream":true}"#),
        (r#"{"noli_request":{"session":"s","ref":null,"warm":true},"model":"m"}"#, r#"{"model":"m"}"#),
        (r#"{"model":"m","noli_request":{"session":"s","ref":null,"warm":false}}"#, r#"{"model":"m"}"#),
        (r#"{"noli_request":{"session":"s","ref":null,"warm":false}}"#, r#"{}"#),
    ] {
        let (stripped, tag, metadata) = strip_tag(Bytes::from(body), None).unwrap();
        assert_eq!(std::str::from_utf8(&stripped).unwrap(), expected);
        assert_eq!(tag.unwrap().session, "s");
        assert!(!metadata);
    }
    let untagged = Bytes::from_static(br#"{"model":"m","text":"noli_request"}"#);
    let (same, none, metadata) = strip_tag(untagged.clone(), None).unwrap();
    assert!(none.is_none() && same.as_ptr() == untagged.as_ptr());
    assert!(!metadata);
    // Malformed or non-object bodies are left for protocol parsing (400).
    for body in ["not-json", "[1]", r#"{"noli_request":{"session":"s""#] {
        let (same, none, metadata) = strip_tag(Bytes::from(body), None).unwrap();
        assert!(none.is_none() && same == body.as_bytes(), "{body}");
        assert!(!metadata);
    }
    for body in [
        r#"{"noli_request":null}"#,
        r#"{"noli_request":{"session":"s","ref":null}}"#,
        r#"{"noli_request":{"session":"s","ref":null,"warm":false,"extra":1}}"#,
        r#"{"noli_reque\u0073t":{"session":"s","ref":null,"warm":false}}"#,
        r#"{"noli_request":{"session":"s","ref":null,"warm":false},"noli_request":{"session":"t","ref":null,"warm":false}}"#,
    ] {
        assert!(strip_tag(Bytes::from(body), None).is_err(), "{body}");
    }
}

#[test]
fn session_metadata_inspection_rejects_ambiguous_shapes_without_rewriting_bytes() {
    for (metadata, expected) in [
        (r#"{"user_id":"{\"session_id\":\"root\"}"}"#, true),
        (r#"{"user_id":" { \"session_id\" : \"root\" } "}"#, true),
        (r#"null"#, false),
        (r#"[]"#, false),
        (r#"{}"#, false),
        (r#"{"user_id":null}"#, false),
        (r#"{"user_id":"not-json"}"#, false),
        (r#"{"user_id":"{\"session_id\":\"\"}"}"#, false),
        (r#"{"user_id":"{\"session_id\":\"foreign\"}"}"#, false),
        (r#"{"user_id":"{\"session_id\":3}"}"#, false),
        (r#"{"user_id":"[\"root\"]"}"#, false),
        (r#"["{\"session_id\":\"root\"}"]"#, false),
        (r#"{"user_id":"{\"session_id\":\"root\",\"account_uuid\":\"extra\"}"}"#, false),
        (r#"{"user_id":"{\"session_id\":\"root\"}","extra":null}"#, false),
        (r#"{"user_id":"{\"session_id\":\"foreign\",\"session_id\":\"root\"}"}"#, false),
        (r#"{"user_id":"{\"session_id\":\"root\",\"session_id\":\"root\"}"}"#, false),
        (r#"{"user_id":"{\"session_id\":\"foreign\",\"session_\\u0069d\":\"root\"}"}"#, false),
        (r#"{"user_id":"bad","user_id":"{\"session_id\":\"root\"}"}"#, false),
        (r#"{"user_id":"bad","user_\u0069d":"{\"session_id\":\"root\"}"}"#, false),
    ] {
        let original = format!(r#"{{ "model" : "m", "metadata" : {metadata}, "messages":[] }}"#);
        let tagged = format!(r#"{{"noli_request":{{"session":"root","ref":"owned","warm":false}},{rest}"#, rest = &original[1..]);
        let (stripped, _, matched) = strip_tag(Bytes::from(tagged), Some("root")).unwrap();
        assert_eq!(matched, expected, "{metadata}");
        assert_eq!(stripped.as_ref(), original.as_bytes());
    }
    // Top-level duplicates must not be collapsed by serde_json::Value's
    // last-wins behavior, including when a key uses an escaped spelling.
    for duplicate in ["metadata", "metad\\u0061ta"] {
        let original = format!(r#"{{"metadata":null,"{duplicate}":{{"user_id":"{{\"session_id\":\"root\"}}"}}}}"#);
        let tagged = format!(r#"{{"noli_request":{{"session":"root","ref":"owned","warm":false}},{rest}"#, rest = &original[1..]);
        let (stripped, _, matched) = strip_tag(Bytes::from(tagged), Some("root")).unwrap();
        assert!(!matched, "{original}");
        assert_eq!(stripped.as_ref(), original.as_bytes());
    }
    // Untagged helpers (OMP's judgments) match only their own exact session:
    // never a side form, which needs an owned reference.
    for (metadata, header, expected) in [
        (r#"{"user_id":"{\"session_id\":\"root\"}"}"#, "root", true),
        (r#"{"user_id":"{\"session_id\":\"root\"}"}"#, "child", false),
        (r#"{"user_id":"{\"session_id\":\"root\"}"}"#, "root:side:conversation:topic", false),
        (r#"{"user_id":"{\"session_id\":\"root\",\"account_uuid\":\"extra\"}"}"#, "root", false),
    ] {
        let original = Bytes::from(format!(r#"{{"metadata":{metadata}}}"#));
        let (same, tag, matched) = strip_tag(original.clone(), Some(header)).unwrap();
        assert!(tag.is_none());
        assert_eq!(matched, expected, "{metadata} / {header}");
        assert_eq!(same.as_ptr(), original.as_ptr());
    }
    // A hint far beyond any producer session is rejected before decoding.
    let padded = format!(r#"{{"metadata":{{"user_id":"{{\"session_id\":\"root\"}}{}"}}}}"#, " ".repeat(16 * 1024));
    let (_, _, matched) = strip_tag(Bytes::from(padded), Some("root")).unwrap();
    assert!(!matched);
}

#[test]
fn registered_main_reference_is_session_bound_reusable_until_settled_and_bounded() {
    let mut registry = registry();
    let reference = register(&mut registry, "root", &facts("root"));
    assert_eq!(reference.len(), 43);
    let context = admit(&mut registry, "root", &reference);
    assert_eq!(context.purpose, RequestPurpose::Main);
    assert_eq!(context.session, conversation("root", None));
    assert_ne!(context.session, "root");
    assert!(!context.omit_omp_session_metadata);
    // Retry rungs may present it again until success, then it is spent.
    registry.finish(Some(&reference), false);
    assert!(registry.admit("root", Some(&tag("root", Some(&reference), false)), Some("root"), false).is_ok());
    registry.finish(Some(&reference), true);
    assert!(registry.admit("root", Some(&tag("root", Some(&reference), false)), Some("root"), false).is_err());
    let bounded = register(&mut registry, "root", &facts("root"));
    for _ in 0..MAX_PRESENTATIONS {
        admit(&mut registry, "root", &bounded);
        registry.finish(Some(&bounded), false);
    }
    assert!(registry.admit("root", Some(&tag("root", Some(&bounded), false)), Some("root"), false).is_err());
    // A tagged main loop without a usable registration fails closed.
    assert!(registry.admit("root", Some(&tag("root", None, false)), Some("root"), false).is_err());
    assert!(registry.admit("root", Some(&tag("root", Some(&"X".repeat(43)), false)), Some("root"), false).is_err());
    // The next turn keeps the authenticated conversation.
    let mut next = facts("root");
    next["historyRevision"] = json!(2);
    let reference = register(&mut registry, "root", &next);
    let next_context = admit(&mut registry, "root", &reference);
    assert_eq!(next_context.session, context.session);
    registry.finish(Some(&reference), false);
    while registry.references.len() < MAX_REFERENCES { register(&mut registry, "root", &facts("root")); }
    register(&mut registry, "root", &facts("root")); // Reclaims the settled first turn, not a pending reference.
    assert!(registry.register("root", "root", &facts("root"), fresh_reference().unwrap()).is_err());
    for reference in registry.references.values_mut() { reference.expires = Instant::now(); }
    register(&mut registry, "root", &facts("root"));
    assert_eq!(registry.references.len(), 1);
}

#[test]
fn detached_helpers_keep_settled_lineage_without_reopening_main_or_foreign_requests() {
    let mut registry = registry();
    registry.producer_session("root", &announce("child", Some("root")), [2; 8]).unwrap();
    let pending = register(&mut registry, "root", &facts("root"));
    let first = register(&mut registry, "root", &facts("root"));
    registry.finish(Some(&first), true);
    for header in [Some("advisor"), Some("root:side:conversation:topic"), None] {
        let admission = registry.admit("root", Some(&tag("root", Some(&first), false)), header, false).unwrap();
        assert_eq!(admission.context.purpose, RequestPurpose::Auxiliary);
        assert!(admission.reference.is_none());
        assert!(registry.admit("root", Some(&tag("child", Some(&first), false)), header, false).is_err());
    }
    assert!(registry.admit("root", Some(&tag("root", Some(&first), false)), Some("root"), false).is_err());
    for _ in 0..MAX_REFERENCES {
        let reference = register(&mut registry, "root", &facts("root"));
        registry.finish(Some(&reference), true);
        assert_eq!(registry.admit("root", Some(&tag("root", Some(&reference), false)), Some("advisor"), false).unwrap().context.purpose, RequestPurpose::Auxiliary);
    }
    assert_eq!(registry.admit("root", Some(&tag("root", Some(&first), false)), Some("advisor"), false).unwrap().context.purpose, RequestPurpose::Auxiliary);
    assert_eq!(admit(&mut registry, "root", &pending).purpose, RequestPurpose::Main);
}

#[test]
fn helper_ownership_survives_reference_expiry_and_capacity_reclaim_without_main_replay() {
    let mut registry = registry();
    registry.producer_session("root", &announce("child", Some("root")), [2; 8]).unwrap();
    let reference = register(&mut registry, "root", &facts("root"));
    registry.finish(Some(&reference), true);
    registry.references.get_mut(&reference).unwrap().expires = Instant::now();
    for header in [Some("advisor"), Some("root:side:conversation:late"), None] {
        let helper = registry.admit("root", Some(&tag("root", Some(&reference), false)), header, false).unwrap();
        assert_eq!(helper.context.purpose, RequestPurpose::Auxiliary);
        assert_eq!(helper.context.session, conversation("root", None));
        assert!(helper.reference.is_none());
    }
    assert!(!registry.references.contains_key(&reference));
    assert!(registry.admit("root", Some(&tag("root", Some(&reference), false)), Some("root"), false).is_err());
    let reclaimed = register(&mut registry, "root", &facts("root"));
    registry.finish(Some(&reclaimed), true);
    for _ in 0..MAX_REFERENCES {
        let current = register(&mut registry, "root", &facts("root"));
        registry.finish(Some(&current), true);
    }
    assert!(!registry.references.contains_key(&reclaimed));
    assert_eq!(registry.references.len(), MAX_REFERENCES);
    assert_eq!(registry.admit("root", Some(&tag("root", Some(&reclaimed), false)), Some("advisor"), false).unwrap().context.purpose, RequestPurpose::Auxiliary);
    assert!(registry.admit("root", Some(&tag("root", Some(&reclaimed), false)), Some("root"), false).is_err());
    let mut tampered = reference.clone().into_bytes();
    tampered[0] = if tampered[0] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();
    let mut other = RequestRegistry::default();
    other.producer_session("root", &announce("root", None), [1; 8]).unwrap();
    register(&mut other, "root", &facts("root"));
    for bad in [&tampered, &"X".repeat(43), &"A".repeat(4096), &format!("{reference}=")] {
        assert!(registry.admit("root", Some(&tag("root", Some(bad), false)), Some("advisor"), false).is_err());
    }
    assert!(registry.admit("root", Some(&tag("child", Some(&reference), false)), Some("advisor"), false).is_err());
    assert!(other.admit("root", Some(&tag("root", Some(&reference), false)), Some("advisor"), false).is_err());
}

#[test]
fn main_retry_after_long_inflight_response_keeps_bounded_live_admission() {
    let mut registry = registry();
    let reference = register(&mut registry, "root", &facts("root"));
    assert_eq!(admit(&mut registry, "root", &reference).purpose, RequestPurpose::Main);
    // Deterministic clock boundary: the first response outlives registration TTL.
    registry.references.get_mut(&reference).unwrap().expires = Instant::now();
    assert_eq!(admit(&mut registry, "root", &reference).purpose, RequestPurpose::Main);
    assert_eq!(registry.references.len(), 1);
    registry.finish(Some(&reference), false);
    assert_eq!(registry.references[&reference].active, 1, "overlapping admission remains active");
    registry.finish(Some(&reference), false);
    assert_eq!(registry.references[&reference].active, 0);
    assert!(registry.references[&reference].expires > Instant::now(), "retry window starts at completion, not registration");
    assert_eq!(admit(&mut registry, "root", &reference).purpose, RequestPurpose::Main);
    registry.finish(Some(&reference), true);
    assert!(registry.admit("root", Some(&tag("root", Some(&reference), false)), Some("root"), false).is_err());
}

#[test]
fn active_overlap_cancellation_and_terminal_replay_keep_state_bounded() {
    let mut registry = registry();
    let reference = register(&mut registry, "root", &facts("root"));
    admit(&mut registry, "root", &reference);
    admit(&mut registry, "root", &reference);
    registry.finish(Some(&reference), true);
    registry.references.get_mut(&reference).unwrap().expires = Instant::now();
    for _ in 0..MAX_REFERENCES {
        let other = register(&mut registry, "root", &facts("root"));
        registry.finish(Some(&other), true);
    }
    assert_eq!(registry.references.len(), MAX_REFERENCES);
    assert_eq!(registry.references[&reference].active, 1, "an overlapping response remains owned even after another succeeds");
    registry.finish(Some(&reference), false);
    registry.references.get_mut(&reference).unwrap().expires = Instant::now();
    let replay = register(&mut registry, "root", &facts("root"));
    assert!(!registry.references.contains_key(&reference), "completed/cancelled idle state can expire");
    let digest = [9; 32];
    registry.record_exhausted("root", digest, noli_gateway::canonical::GatewayError::Internal);
    for _ in 0..(usize::from(MAX_PRESENTATIONS) * 2) {
        assert!(registry.replay(Some(&tag("root", Some(&replay), false)), Some("root"), &digest).unwrap().is_some());
    }
    assert_eq!(registry.references[&replay].active, 0);
    assert_eq!(registry.references[&replay].presentations, 0);
    admit(&mut registry, "root", &replay);
    registry.finish(Some(&replay), true);
    assert!(registry.admit("root", Some(&tag("root", Some(&replay), false)), Some("root"), false).is_err());
}

#[test]
fn terminal_replay_at_presentation_limit_remains_authenticated_and_attempt_free() {
    let mut registry = registry();
    let reference = register(&mut registry, "root", &facts("root"));
    for _ in 0..MAX_PRESENTATIONS {
        admit(&mut registry, "root", &reference);
        registry.finish(Some(&reference), false);
    }
    let digest = [3; 32];
    registry.record_exhausted("root", digest, noli_gateway::canonical::GatewayError::Internal);
    for _ in 0..32 {
        assert!(registry.replay(Some(&tag("root", Some(&reference), false)), Some("root"), &digest).unwrap().is_some());
    }
    assert_eq!(registry.references[&reference].presentations, MAX_PRESENTATIONS);
    assert_eq!(registry.references[&reference].active, 0);
    assert!(registry.replay(Some(&tag("root", Some(&"X".repeat(43)), false)), Some("root"), &digest).is_err());
    assert!(registry.replay(Some(&tag("root", Some(&reference), false)), Some("advisor"), &digest).unwrap().is_none());
    assert!(registry.admit("root", Some(&tag("root", Some(&reference), false)), Some("root"), false).is_err());
}

#[test]
fn stale_compaction_bracket_cannot_capture_a_different_side_dispatch() {
    let mut registry = registry();
    registry.producer_compaction(&json!({"ompSessionId":"root","phase":"begin","facts":fork(facts("root"), "manual"),"dispatchSessionId":"root:side:summary"})).unwrap();
    assert_eq!(registry.admit("root", Some(&tag("root", None, false)), Some("root:side:summary"), false).unwrap().context.purpose, RequestPurpose::Compaction);
    // Simulate failed bracket-close delivery. A later side request is not that fork.
    assert_eq!(registry.admit("root", Some(&tag("root", None, false)), Some("root:side:conversation:later"), false).unwrap().context.purpose, RequestPurpose::Auxiliary);
    for bad in ["root", "root:side:", "child:side:summary"] {
        assert!(registry.producer_compaction(&json!({"ompSessionId":"root","phase":"begin","facts":fork(facts("root"), "manual"),"dispatchSessionId":bad})).is_err());
    }
}

#[test]
fn admission_rows_follow_the_tag_and_inbound_session_header() {
    let mut registry = registry();
    let reference = register(&mut registry, "root", &facts("root"));
    let side = "root:side:1234";
    // A sibling sharing the runner never consumes the pending main reference.
    for header in [Some(side), Some("019a0000-advisor"), None] {
        assert!(registry.admit("root", Some(&tag("root", Some(&"X".repeat(43)), false)), header, false).is_err());
        let admission = registry.admit("root", Some(&tag("root", Some(&reference), false)), header, false).unwrap();
        assert_eq!(admission.context.purpose, RequestPurpose::Auxiliary);
        assert!(admission.reference.is_none());
    }
    assert_eq!(registry.references[&reference].presentations, 0);
    let warm = registry.admit("root", Some(&tag("root", None, true)), Some("root"), false).unwrap().context;
    assert_eq!(warm.purpose, RequestPurpose::Auxiliary);
    // Untagged helpers: known header → owned helper, otherwise detached.
    for header in [Some("root"), Some("unknown"), None] {
        let context = registry.admit("root", None, header, false).unwrap().context;
        assert_eq!(context.purpose, RequestPurpose::Auxiliary);
        assert_eq!(context.session, conversation("root", None));
    }
    // Compaction bracket: only omp-noli's tagged `:side:` fork is compaction.
    let compaction = fork(facts("root"), "reactive");
    registry.producer_compaction(&json!({"ompSessionId":"root","phase":"begin","facts":compaction,"dispatchSessionId":side})).unwrap();
    let context = registry.admit("root", Some(&tag("root", None, false)), Some(side), false).unwrap().context;
    assert_eq!(context.purpose, RequestPurpose::Compaction);
    assert_eq!(context.session, conversation("root", None));
    // An untagged request on the session stays a helper inside the bracket.
    assert_eq!(registry.admit("root", None, Some("root"), false).unwrap().context.purpose, RequestPurpose::Auxiliary);
    registry.producer_compaction(&json!({"ompSessionId":"root","phase":"end","facts":null})).unwrap();
    registry.producer_compaction(&json!({"ompSessionId":"root","phase":"end","facts":null})).unwrap();
    assert_eq!(registry.admit("root", Some(&tag("root", None, false)), Some(side), false).unwrap().context.purpose, RequestPurpose::Auxiliary);
    if let Some(opened) = Instant::now().checked_sub(BRACKET_TTL) {
        let stale = fork(facts("root"), "manual");
        registry.producers.get_mut("root").unwrap().compaction = Some((Facts::parse(&stale, &["compaction"]).unwrap(), side.to_owned(), opened));
        assert_eq!(registry.admit("root", Some(&tag("root", None, false)), Some(side), false).unwrap().context.purpose, RequestPurpose::Auxiliary, "brackets expire");
    }
}

#[test]
fn compaction_kinds_are_versioned_facts_bound_to_their_class() {
    let mut registry = registry();
    for (value, why) in [
        (
            {
                let mut value = facts("root");
                value["version"] = json!(2);
                value
            },
            "non-current facts version",
        ),
        (
            {
                let mut value = facts("root");
                value["compactionKind"] = json!("manual");
                value
            },
            "kind is compaction-only",
        ),
        (
            {
                let mut value = facts("root");
                value["contextCompacted"] = json!("later");
                value
            },
            "unknown kind",
        ),
        (
            {
                let mut value = facts("root");
                value["contextCompacted"] = Value::Null;
                value
            },
            "explicit null",
        ),
    ] {
        assert!(registry.register("root", "root", &value, fresh_reference().unwrap()).is_err(), "{why}");
    }
    let missing = { let mut value = fork(facts("root"), "manual"); value.as_object_mut().unwrap().remove("compactionKind"); value };
    let child_marker = { let mut value = fork(facts("root"), "manual"); value["contextCompacted"] = json!("manual"); value };
    for (value, why) in [(missing, "every compaction is a fork with its kind"), (child_marker, "the one-shot marker is main-only"),
        (fork(facts("root"), "proactive"), "unknown fork kind")] {
        assert!(registry.producer_compaction(&json!({"ompSessionId":"root","phase":"begin","facts":value,"dispatchSessionId":"root:side:summary"})).is_err(), "{why}");
    }
    for kind in ["auto", "manual", "reactive"] {
        registry.producer_compaction(&json!({"ompSessionId":"root","phase":"begin","facts":fork(facts("root"), kind),"dispatchSessionId":"root:side:summary"})).unwrap();
        let admitted = registry.admit("root", Some(&tag("root", None, false)), Some("root:side:summary"), false).unwrap();
        assert_eq!(admitted.context.purpose, RequestPurpose::Compaction);
        registry.producer_compaction(&json!({"ompSessionId":"root","phase":"end","facts":null})).unwrap();
        let mut replaced = facts("root");
        replaced["contextCompacted"] = json!(kind);
        let reference = register(&mut registry, "root", &replaced);
        assert_eq!(admit(&mut registry, "root", &reference).purpose, RequestPurpose::Main);
        assert_eq!(registry.admit("root", Some(&tag("root", None, false)), Some("root:side:summary"), false).unwrap().context.purpose, RequestPurpose::Auxiliary);
    }
}

#[test]
fn subagents_keep_independent_native_histories_across_parent_turns() {
    let mut registry = registry();
    let root = register(&mut registry, "root", &facts("root"));
    let root_context = admit(&mut registry, "root", &root);
    registry.producer_session("root", &announce("child", Some("root")), [1; 8]).unwrap();
    registry.producer_session("root", &announce("child", Some("root")), [2; 8]).unwrap();
    let reference = register(&mut registry, "child", &child("child", "root"));
    let first = admit(&mut registry, "child", &reference);
    assert_eq!(first.purpose, RequestPurpose::Subagent);
    assert_ne!(first.session, root_context.session);
    let mut next = facts("root"); next["historyRevision"] = json!(2);
    register(&mut registry, "root", &next);
    let reference = register(&mut registry, "child", &child("child", "root"));
    assert_eq!(admit(&mut registry, "child", &reference), first);
    for (session, parent) in [("grandchild", "child"), ("sibling", "root")] {
        registry.producer_session("root", &announce(session, Some(parent)), [3; 8]).unwrap();
        let reference = register(&mut registry, session, &child(session, parent));
        let context = admit(&mut registry, session, &reference);
        assert_eq!(context.purpose, RequestPurpose::Subagent);
        assert_ne!(context.session, first.session);
        assert_ne!(context.session, root_context.session);
    }
    let compaction = fork(child("child", "root"), "reactive");
    registry.producer_compaction(&json!({"ompSessionId":"child","phase":"begin","facts":compaction,"dispatchSessionId":"child:side:1"})).unwrap();
    let context = registry.admit("root", Some(&tag("child", None, false)), Some("child:side:1"), false).unwrap().context;
    assert_eq!(context.purpose, RequestPurpose::Compaction);
    assert_eq!(context.session, first.session);
}

#[test]
fn producer_tree_and_facts_are_closed_and_consistent() {
    let mut registry = registry();
    for (params, why) in [
        (announce("orphan", Some("missing")), "unknown parent"),
        (announce("root", Some("root")), "root cannot have a parent"),
        ({ let mut value = announce("x", Some("root")); value["agentKind"] = json!("main"); value }, "only the root is main"),
        ({ let mut value = announce("x", Some("root")); value["systemPrefix"] = json!({"sha256":"ABC","len":1}); value }, "prefix grammar"),
        ({ let mut value = announce("x", Some("root")); value["extra"] = json!(1); value }, "closed shape"),
    ] {
        assert!(registry.producer_session("root", &params, [0; 8]).is_err(), "{why}");
    }
    let mut changed = announce("root", None); changed["agentId"] = json!("other");
    assert!(registry.producer_session("root", &changed, [0; 8]).is_err());
    for (field, value) in [("version", json!(3)), ("historyRevision", json!(-1)), ("extra", json!(true)), ("previousRequestId", Value::Null),
        ("requestClass", json!("subagent")), ("producerSessionId", json!("other")), ("producerAgentId", json!("forged")),
        ("previousMessageId", json!("req_wrong"))] {
        let mut bad = facts("root"); bad[field] = value;
        assert!(registry.register("root", "root", &bad, fresh_reference().unwrap()).is_err(), "{field}");
    }
    let mut bad = facts("root"); bad["firstEligible"]["sample"] = json!("x".repeat(1025));
    assert!(registry.register("root", "root", &bad, fresh_reference().unwrap()).is_err());
    bad = facts("root"); bad["ownership"] = json!({});
    assert!(registry.register("root", "root", &bad, fresh_reference().unwrap()).is_err(), "ownership is server-minted");
    assert!(registry.register("root", "unknown", &facts("unknown"), fresh_reference().unwrap()).is_err());
    // Resets mint a new conversation; the same branch keeps it.
    let before = registry.producers["root"].conversation.clone();
    registry.producer_branch(&json!({"ompSessionId":"root","leafId":"leaf","resetEntryIds":[]})).unwrap();
    assert_eq!(registry.producers["root"].conversation, before);
    registry.producer_branch(&json!({"ompSessionId":"root","leafId":"leaf","resetEntryIds":["reset-1"]})).unwrap();
    assert_ne!(registry.producers["root"].conversation, before);
    assert!(v4(&registry.producers["root"].conversation));
}


#[test]
fn tool_duration_facts_remain_bounded_and_main_or_subagent_only() {
    let mut registry = registry();
    let item = json!({"toolName":"read","durationMs":1});
    for bad in [json!(null), json!([]), json!(vec![item.clone(); 33]), json!([{"toolName":"","durationMs":1}]),
        json!([{"toolName":"r\u{1}","durationMs":1}]), json!([{"toolName":"r","durationMs":-1}]), json!([{"toolName":"r","durationMs":1.5}]),
        json!([{"toolName":"r","durationMs":9_007_199_254_740_992_u64}]), json!([{"toolName":"r"}]), json!([{"toolName":"r","durationMs":1,"extra":1}])] {
        let mut facts = facts("root");
        facts["prevToolDurations"] = bad.clone();
        assert!(registry.register("root", "root", &facts, fresh_reference().unwrap()).is_err(), "{bad}");
    }
    let mut maximal = facts("root");
    maximal["prevToolDurations"] = json!(vec![item; 32]);
    assert!(registry.register("root", "root", &maximal, fresh_reference().unwrap()).is_ok());
    // Subagent requests carry their own batch; compaction facts may not.
    registry.producer_session("root", &announce("child", Some("root")), [2; 8]).unwrap();
    let mut sub = child("child", "root");
    sub["prevToolDurations"] = json!([{"toolName":"bash","durationMs":7}]);
    assert!(registry.register("root", "child", &sub, fresh_reference().unwrap()).is_ok());
    let mut compaction = fork(facts("root"), "reactive");
    compaction["prevToolDurations"] = json!([{"toolName":"read","durationMs":5}]);
    assert!(registry.producer_compaction(&json!({"ompSessionId":"root","phase":"begin","facts":compaction,"dispatchSessionId":"root:side:summary"})).is_err());
}
