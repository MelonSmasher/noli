//! Boundary B contract tests: the committed schema is current, and real frames
//! validate against it.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;

use noli_protocol::{
    AdapterFrame, AgentEvent, Capabilities, Capability, CapabilityState, DeltaKind, HostFrame,
    NativeEntryId, NativeMessageId, Operation, RequestSeq, TurnId, UnavailableReason,
};

fn committed_schema_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol/noli-agent.schema.json")
}

#[test]
fn committed_schema_is_current() {
    let generated = noli_protocol::schema_json();
    if std::env::var_os("NOLI_UPDATE_SCHEMAS").is_some() {
        std::fs::write(committed_schema_path(), &generated).expect("write schema");
        return;
    }
    let committed = std::fs::read_to_string(committed_schema_path()).unwrap_or_default();
    assert!(
        committed == generated,
        "protocol/noli-agent.schema.json is stale; rerun with NOLI_UPDATE_SCHEMAS=1 and review the diff"
    );
}

fn validator() -> jsonschema::Validator {
    let schema: serde_json::Value =
        serde_json::from_str(&noli_protocol::schema_json()).expect("schema parses");
    jsonschema::validator_for(&schema).expect("schema compiles")
}

#[test]
fn real_frames_validate_against_the_schema() {
    let validator = validator();
    let mut caps = Capabilities::none(UnavailableReason::NotReady, "starting");
    caps.set(
        Capability::Steer,
        CapabilityState::Available {
            detail: "rpc steer".into(),
        },
    );
    let frames = vec![
        serde_json::to_value(HostFrame::Hello {
            protocol_version: 1,
        })
        .expect("serialize"),
        serde_json::to_value(HostFrame::Request {
            seq: RequestSeq(7),
            operation: Operation::Send {
                turn: TurnId::new("t-1"),
                text: "hi".into(),
                images: vec![],
            },
        })
        .expect("serialize"),
        serde_json::to_value(AdapterFrame::Event {
            event: AgentEvent::MessageDelta {
                message: NativeMessageId::new("m-1"),
                block: 0,
                kind: DeltaKind::Text,
                text: "par".into(),
            },
        })
        .expect("serialize"),
        serde_json::to_value(AdapterFrame::Event {
            event: AgentEvent::HistoryLeafChanged {
                leaf: Some(NativeEntryId::new("e-9")),
            },
        })
        .expect("serialize"),
        serde_json::to_value(AdapterFrame::Event {
            event: AgentEvent::CapabilitiesChanged { capabilities: caps },
        })
        .expect("serialize"),
    ];
    for frame in frames {
        let errors: Vec<String> = validator
            .iter_errors(&frame)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "frame {frame} failed schema: {errors:?}");
    }
}

#[test]
fn schema_rejects_an_unknown_event() {
    let frame = serde_json::json!({ "type": "event", "event": { "event": "session.teleported" } });
    assert!(!validator().is_valid(&frame));
}

#[test]
fn child_roster_accepts_mixed_host_api_versions_and_reads_newer_ones_as_unknown() {
    let mut roster = serde_json::json!({
        "agents": [],
        "capabilities": {
            "host.attach_file": {"available": true, "api": "main-only-v1", "detail": "main-only attachment guard"},
            "host.thread_read": {"available": true, "api": "main-only-v1", "detail": "scoped thread-read guard"},
            "host.model_roles": {"available": true, "api": "session-v1", "detail": "model roles"},
            "host.forge_read": {"available": true, "api": "session-v1", "detail": "forge read"},
            "gateway.native.provenance": {"available": true, "api": "native-provenance-v1", "detail": "native gateway"}
        },
        "discovery": {"status": "complete", "reason": null, "detail": "", "restored": [], "pending": []},
        "definitions": []
    });
    let parsed: noli_protocol::AgentsListResult =
        serde_json::from_value(roster.clone()).expect("published roster");
    assert_eq!(
        parsed.capabilities["host.attach_file"].api,
        noli_protocol::BridgeApi::MainOnlyV1
    );
    assert_eq!(
        parsed.capabilities["host.thread_read"].api,
        noli_protocol::BridgeApi::MainOnlyV1
    );
    assert_eq!(
        serde_json::to_value(parsed).expect("serialize roster"),
        roster
    );
    // From a newer bridge or server: the roster still reads, and only the
    // values this build doesn't know are unknown.
    roster["capabilities"]["host.thread_read"]["api"] = serde_json::json!("main-only-v3");
    roster["capabilities"]["host.thread_read"]["reason"] = serde_json::json!("quota_exhausted");
    roster["discovery"]["status"] = serde_json::json!("deferred");
    roster["discovery"]["reason"] = serde_json::json!("sandboxed");
    roster["definitions"] =
        serde_json::json!([{"name": "worker", "description": "", "source": "plugin"}]);
    let parsed: noli_protocol::AgentsListResult =
        serde_json::from_value(roster).expect("roster from a newer bridge");
    let thread_read = &parsed.capabilities["host.thread_read"];
    assert_eq!(thread_read.api, noli_protocol::BridgeApi::Unknown);
    assert_eq!(thread_read.reason, Some(noli_protocol::BridgeReason::Unknown));
    assert_eq!(
        parsed.capabilities["host.attach_file"].api,
        noli_protocol::BridgeApi::MainOnlyV1
    );
    assert_eq!(parsed.discovery.status, noli_protocol::DiscoveryStatus::Unknown);
    assert_eq!(parsed.discovery.reason, Some(noli_protocol::DiscoveryReason::Unknown));
    assert_eq!(parsed.definitions[0].source, noli_protocol::DefinitionSource::Unknown);
}

#[test]
fn child_lifecycle_values_from_a_newer_bridge_read_as_unknown() {
    use serde_json::{from_value, json};
    assert_eq!(from_value::<noli_protocol::ChildState>(json!("parked")).unwrap(), noli_protocol::ChildState::Parked);
    assert_eq!(from_value::<noli_protocol::ChildState>(json!("hibernating")).unwrap(), noli_protocol::ChildState::Unknown);
    assert_eq!(from_value::<noli_protocol::ChildKind>(json!("reviewer")).unwrap(), noli_protocol::ChildKind::Unknown);
    assert_eq!(from_value::<noli_protocol::KillMode>(json!("remote")).unwrap(), noli_protocol::KillMode::Unknown);
}

#[test]
fn non_idempotent_operations_are_never_marked_idempotent() {
    let send = Operation::Send {
        turn: TurnId::new("t"),
        text: "x".into(),
        images: vec![],
    };
    assert!(!send.is_idempotent());
    assert!(!Operation::Steer { text: "x".into(), images: vec![] }.is_idempotent());
    assert!(Operation::Status.is_idempotent());
    assert!(Operation::ReadHistory { since: None }.is_idempotent());
}

#[test]
fn a_fresh_capability_map_covers_every_capability() {
    assert!(Capabilities::none(UnavailableReason::NotReady, "x").is_complete());
}

#[test]
fn persisted_assistant_history_defaults_missing_response_identity() {
    let old = serde_json::json!({"kind":"assistant_message","blocks":[],"model":null,"stop":null,"error":null,"usage":null});
    assert!(matches!(
        serde_json::from_value::<noli_protocol::EntryContent>(old).unwrap(),
        noli_protocol::EntryContent::AssistantMessage {
            response_id: None,
            ..
        }
    ));
}

#[test]
fn native_ask_is_additive_and_single_defaults_false() {
    let value = serde_json::json!({"kind":"ask","questions":[{"id":"q","question":"Pick","options":[{"label":"A"}]}]});
    let input: noli_protocol::InputKind = serde_json::from_value(value).unwrap();
    let noli_protocol::InputKind::Ask { questions } = input else { panic!("ask") };
    assert!(!questions[0].multi);
    assert_eq!(questions[0].options[0].preview, None);
    assert_eq!(questions[0].form, None);
    assert!(serde_json::to_value(&questions[0]).unwrap().get("form").is_none());
    let select: noli_protocol::InputKind = serde_json::from_value(serde_json::json!({"kind":"select","options":[{"label":"A"}]})).unwrap();
    assert!(matches!(select, noli_protocol::InputKind::Select { custom: false, .. }));
    let answer = noli_protocol::InputAnswer::Ask { answers: vec![noli_protocol::AskAnswer {
        id: "q".into(), selected_options: vec!["A".into()], custom_input: None,
    }] };
    assert_eq!(serde_json::from_value::<noli_protocol::InputAnswer>(serde_json::to_value(&answer).unwrap()).unwrap(), answer);
}

#[test]
fn native_form_metadata_and_literal_answers_round_trip() {
    let value = serde_json::json!({"id":"body","question":"Describe","options":[],"form":{
        "required":false,"custom":false,"initial":[],
        "text":{"value":"  draft\n\t","placeholder":"Details","multiline":true},
        "context":"More context","error":"Try again"
    }});
    let question: noli_protocol::AskQuestion = serde_json::from_value(value).unwrap();
    let form = question.form.as_ref().unwrap();
    assert_eq!(form.custom_value, "");
    assert_eq!(form.text.as_ref().unwrap().value, "  draft\n\t");
    assert_eq!(form.context.as_deref(), Some("More context"));
    assert_eq!(form.error.as_deref(), Some("Try again"));
    assert_eq!(form.inactivity_timeout_ms, None);
    assert!(serde_json::to_value(form).unwrap().get("inactivity_timeout_ms").is_none());
    assert_eq!(serde_json::from_value::<noli_protocol::AskQuestion>(serde_json::to_value(&question).unwrap()).unwrap(), question);
    let answer = noli_protocol::AskAnswer {
        id: "body".into(), selected_options: vec![], custom_input: Some(" \n\t ".into()),
    };
    assert_eq!(serde_json::from_value::<noli_protocol::AskAnswer>(serde_json::to_value(&answer).unwrap()).unwrap(), answer);
}

#[test]
fn timed_form_activity_is_non_idempotent_and_requires_input_capability() {
    let field: noli_protocol::AskFormField = serde_json::from_value(serde_json::json!({
        "required":true, "custom":false, "initial":[], "inactivity_timeout_ms":5000
    })).unwrap();
    assert_eq!(field.inactivity_timeout_ms, Some(5000));
    assert_eq!(serde_json::to_value(field).unwrap()["inactivity_timeout_ms"], 5000);
    let activity = Operation::InputActivity {
        request: noli_protocol::NativeRequestId::new("form"),
        answers: vec![noli_protocol::AskAnswer {
            id: "body".into(), selected_options: vec![], custom_input: Some(" \n\t ".into()),
        }],
    };
    assert!(!activity.is_idempotent());
    assert_eq!(activity.required_capability(), Some(Capability::AnswerInput));
    assert_eq!(serde_json::from_value::<Operation>(serde_json::to_value(&activity).unwrap()).unwrap(), activity);
}
