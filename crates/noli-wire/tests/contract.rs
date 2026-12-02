//! Boundary D contract: the committed schema matches the types, and messages
//! keep their wire shape.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeSet;

use noli_ui_api::{CommandRequest, Cursor, StreamRequest, UiCommand};
use noli_wire::{ClientMessage, RequestId, ServerMessage, StreamEnd, decode, encode};

const SCHEMA_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../protocol/noli-wire.schema.json"
);

#[test]
fn committed_schema_matches_types() {
    let current = noli_wire::schema_json();
    if std::env::var_os("NOLI_UPDATE_SCHEMAS").is_some() {
        std::fs::write(SCHEMA_PATH, &current).expect("write schema");
        return;
    }
    let committed = std::fs::read_to_string(SCHEMA_PATH)
        .expect("protocol/noli-wire.schema.json is missing; run with NOLI_UPDATE_SCHEMAS=1");
    assert_eq!(
        committed, current,
        "schema is stale; run with NOLI_UPDATE_SCHEMAS=1"
    );
}

const CAPABILITIES_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../protocol/noli-capabilities.json"
);

/// The capability declarations shipped in the TypeScript contracts package
/// (`packages/contracts`) and returned by the mobile facade follow the Rust
/// registry; drift fails here.
#[test]
fn committed_capabilities_match_constants() {
    let current = serde_json::to_string_pretty(&noli_wire::features::capabilities())
        .expect("serialize capabilities")
        + "\n";
    if std::env::var_os("NOLI_UPDATE_SCHEMAS").is_some() {
        std::fs::write(CAPABILITIES_PATH, &current).expect("write capabilities");
        return;
    }
    let committed = std::fs::read_to_string(CAPABILITIES_PATH)
        .expect("protocol/noli-capabilities.json is missing; run with NOLI_UPDATE_SCHEMAS=1");
    assert_eq!(
        committed, current,
        "capabilities are stale; run with NOLI_UPDATE_SCHEMAS=1"
    );
}

/// The tags a tagged union's branches carry in `property`.
fn tags(schema: &serde_json::Value, definition: &str, property: &str) -> BTreeSet<String> {
    let branches = schema["$defs"][definition]["oneOf"]
        .as_array()
        .unwrap_or_else(|| panic!("{definition} is not a union"));
    branches
        .iter()
        .map(|branch| {
            branch["properties"][property]["const"]
                .as_str()
                .unwrap_or_else(|| panic!("{definition} branch without {property}: {branch}"))
                .to_owned()
        })
        .collect()
}

fn assert_partition(kind: &str, schema: BTreeSet<String>, listed: Vec<&'static str>) {
    let mut seen = BTreeSet::new();
    for name in &listed {
        assert!(seen.insert(*name), "{kind} {name} is classified twice");
        assert!(schema.contains(*name), "{kind} {name} is classified but doesn't exist");
    }
    let missing: Vec<&String> = schema.iter().filter(|name| !seen.contains(name.as_str())).collect();
    assert!(
        missing.is_empty(),
        "classify these {kind}s as baseline or behind a feature in noli-wire/src/features.rs: {missing:?}"
    );
}

/// Every command and stream is either baseline or behind exactly one
/// feature, so a new command family can't ship unannounced.
#[test]
fn every_command_and_stream_is_classified_once() {
    use noli_wire::{BASELINE_COMMANDS, BASELINE_STREAMS, FEATURES};
    let schema: serde_json::Value = serde_json::from_str(&noli_ui_api::schema_json()).unwrap();
    let commands = FEATURES.iter().flat_map(|f| f.commands.iter()).chain(BASELINE_COMMANDS).copied().collect();
    assert_partition("command", tags(&schema, "UiCommand", "command"), commands);
    let streams = FEATURES.iter().flat_map(|f| f.streams.iter()).chain(BASELINE_STREAMS).copied().collect();
    assert_partition("stream", tags(&schema, "StreamRequest", "stream"), streams);
}

/// The stream item variants a feature declares exist under those names.
#[test]
fn declared_items_exist() {
    let schema: serde_json::Value = serde_json::from_str(&noli_ui_api::schema_json()).unwrap();
    for feature in noli_wire::FEATURES {
        for item in feature.items {
            let (union, kind) = item.split_once('.').unwrap();
            let (definition, tag) = match union {
                "timeline_body" => ("TimelineBody", "kind"),
                "input_prompt" => ("InputPrompt", "kind"),
                "input_answer" => ("InputAnswer", "kind"),
                "live_event" => ("LiveEvent", "event"),
                other => panic!("{} declares an item of unknown type {other}", feature.name),
            };
            assert!(
                tags(&schema, definition, tag).contains(kind),
                "{} declares {item}, which doesn't exist",
                feature.name
            );
        }
    }
}

/// `UiCommand::name` and `StreamRequest::name` are the serialized tags the
/// declarations use, including nested requests and unit variants.
#[test]
fn names_are_the_serialized_tags() {
    let commands = [
        UiCommand::ServerInfo,
        UiCommand::PreferencesGet,
        UiCommand::Gateway { request: noli_ui_api::GatewayRequest::AccountsList },
        UiCommand::ForgeLogin { request: noli_ui_api::ForgeLoginRequest::Cancel { id: "l".into() } },
        UiCommand::QueuedResume { thread_id: "t".into() },
        UiCommand::TaskDispatcher { project_id: "p".into() },
    ];
    for command in commands {
        let json = serde_json::to_value(&command).unwrap();
        assert_eq!(json["command"], command.name(), "{command:?}");
    }
    let streams = [
        StreamRequest::Server,
        StreamRequest::Gateway {},
        StreamRequest::Preferences,
        StreamRequest::Terminal { terminal_id: "x".into(), after: None },
        StreamRequest::Thread { thread_id: "t".into(), after: Some(Cursor(1)) },
    ];
    for stream in streams {
        let json = serde_json::to_value(&stream).unwrap();
        assert_eq!(json["stream"], stream.name(), "{stream:?}");
    }
}

/// What a client's gate keys on: the families mobile needs are each behind
/// their own feature, and thread operations stay baseline.
#[test]
fn mobile_families_need_their_features() {
    use noli_wire::features::{command_feature, stream_feature};
    let feature = |command: UiCommand| command_feature(&command).map(|f| f.name);
    assert_eq!(feature(UiCommand::QueuedResume { thread_id: "t".into() }), Some(noli_wire::FEATURE_QUEUE));
    assert_eq!(feature(UiCommand::PreferencesGet), Some(noli_wire::FEATURE_PREFERENCES));
    assert_eq!(feature(UiCommand::TaskDispatcher { project_id: "p".into() }), Some(noli_wire::FEATURE_TASKS));
    assert_eq!(
        feature(UiCommand::Gateway { request: noli_ui_api::GatewayRequest::AccountsList }),
        Some(noli_wire::FEATURE_GATEWAY)
    );
    assert_eq!(
        feature(UiCommand::Gateway { request: noli_ui_api::GatewayRequest::UsageProjects { keys: vec![] } }),
        Some(noli_wire::FEATURE_GATEWAY_USAGE_PROJECTS),
        "project metadata is newer than the Gateway family that carries it"
    );
    assert_eq!(feature(UiCommand::ThreadsSettle { thread_id: "t".into() }), None);
    assert_eq!(feature(UiCommand::InputsActivity { thread_id:"t".into(), request_id:"r".into(), answers:vec![] }), Some(noli_wire::FEATURE_INPUT_ACTIVITY));
    let terminal = StreamRequest::Terminal { terminal_id: "x".into(), after: None };
    assert_eq!(stream_feature(&terminal).map(|f| f.name), Some(noli_wire::FEATURE_TERMINAL_STREAM));
    assert_eq!(stream_feature(&StreamRequest::Gateway {}).map(|f| f.name), Some(noli_wire::FEATURE_GATEWAY));
    assert_eq!(stream_feature(&StreamRequest::Shell { after: None }), None);
}

/// noli#325: the controller list is its own feature, and a client's kind is
/// optional in both directions, so neither older clients nor older servers
/// see a changed `hello`.
#[test]
fn client_kind_is_optional_and_the_controller_list_is_gated() {
    use noli_wire::{ClientInfo, ClientKind};
    let feature = noli_wire::features::command_feature(&UiCommand::MeshControllers).map(|f| f.name);
    assert_eq!(feature, Some(noli_wire::FEATURE_MESH_CONTROLLERS));
    let older: ClientInfo = serde_json::from_value(serde_json::json!({"name": "Noli", "version": "1", "device": "d"})).unwrap();
    assert_eq!(older.kind, None);
    assert_eq!(serde_json::to_value(&older).unwrap(), serde_json::json!({"name": "Noli", "version": "1", "device": "d"}));
    let phone = ClientInfo { kind: Some(ClientKind::Mobile), ..older };
    assert_eq!(serde_json::to_value(&phone).unwrap()["kind"], "mobile");
}

#[test]
fn a_request_carries_its_command_envelope() {
    let msg = ClientMessage::Request {
        id: RequestId(3),
        trace_id: None,
        timeout_ms: None,
        request: CommandRequest {
            command_id: Some(noli_ui_api::CommandId("c-1".into())),
            expected: Some(Cursor(41)),
            command: UiCommand::ThreadsSettle {
                thread_id: "t1".into(),
            },
        },
    };
    let json: serde_json::Value = serde_json::from_str(&encode(&msg).unwrap()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "type": "request",
            "id": 3,
            "trace_id": null,
            "timeout_ms": null,
            "request": {
                "command_id": "c-1",
                "expected": 41,
                "command": { "command": "threads.settle", "thread_id": "t1" }
            }
        })
    );
    assert_eq!(
        decode::<ClientMessage>(&encode(&msg).unwrap()).unwrap(),
        msg
    );
}

#[test]
fn a_thread_stream_resumes_from_a_position() {
    let msg = ClientMessage::Open {
        id: RequestId(9),
        stream: StreamRequest::Thread {
            thread_id: "t1".into(),
            after: Some(Cursor(120)),
        },
        credit: 256,
    };
    let json: serde_json::Value = serde_json::from_str(&encode(&msg).unwrap()).unwrap();
    assert_eq!(
        json["stream"],
        serde_json::json!({ "stream": "thread", "thread_id": "t1", "after": 120 })
    );
    let end = ServerMessage::End {
        id: RequestId(9),
        end: StreamEnd::Overflow {
            position: Cursor(130),
        },
    };
    assert_eq!(
        decode::<ServerMessage>(&encode(&end).unwrap()).unwrap(),
        end
    );
}

#[test]
fn features_round_trip_in_hello_and_welcome() {
    use noli_ui_api::{AuthMethod, Scope};
    use noli_wire::{
        AuthDescriptor, ClientInfo, FEATURE_TERMINAL_STREAM, Limits, ServerDescriptor,
        SessionGrant, WIRE_VERSION,
    };
    let hello = ClientMessage::Hello {
        wire_version: WIRE_VERSION,
        client: ClientInfo { name: "Noli".into(), version: "1".into(), device: "d".into(), kind: None },
        credential: None,
        features: vec![FEATURE_TERMINAL_STREAM.into()],
    };
    let json: serde_json::Value = serde_json::from_str(&encode(&hello).unwrap()).unwrap();
    assert_eq!(json["features"], serde_json::json!(["terminal.stream"]));
    assert_eq!(decode::<ClientMessage>(&encode(&hello).unwrap()).unwrap(), hello);
    let welcome = ServerMessage::Welcome {
        wire_version: WIRE_VERSION,
        server: ServerDescriptor {
            wire_versions: vec![WIRE_VERSION],
            server_version: "1".into(),
            server_id: "s".into(),
            label: "l".into(),
            hostname: "h".into(),
            os: "linux".into(),
            arch: "aarch64".into(),
            auth: AuthDescriptor { methods: vec![AuthMethod::PeerCredentials] },
            ui_api_versions: vec![1],
            features: noli_wire::features::feature_names(),
        },
        session: SessionGrant {
            session_id: "x".into(),
            method: AuthMethod::PeerCredentials,
            scopes: vec![Scope::Read, Scope::Operate],
            expires_ms: None,
        },
        limits: Limits::DEFAULT,
        features: vec![FEATURE_TERMINAL_STREAM.into()],
    };
    let json: serde_json::Value = serde_json::from_str(&encode(&welcome).unwrap()).unwrap();
    assert_eq!(json["features"], serde_json::json!(["terminal.stream"]));
    assert_eq!(decode::<ServerMessage>(&encode(&welcome).unwrap()).unwrap(), welcome);
}

/// A descriptor as servers before negotiation sent it: no UI API versions
/// and no features. It still decodes; it speaks UI API 1 and advertises
/// nothing.
#[test]
fn an_old_servers_descriptor_decodes_without_capabilities() {
    let old = r#"{"wire_versions":[1],"server_version":"0.9.0","server_id":"s","label":"l",
        "hostname":"h","os":"macos","arch":"aarch64","auth":{"methods":["peer_credentials"]}}"#;
    let descriptor: noli_wire::ServerDescriptor = serde_json::from_str(old).unwrap();
    assert!(descriptor.features.is_empty());
    assert!(descriptor.ui_api_versions.is_empty());
    assert_eq!(descriptor.spoken_ui_api_versions(), &[1]);
}

/// A newer server's descriptor and welcome: extra fields and features this
/// build doesn't know decode, and negotiation keeps only known, offered
/// features.
#[test]
fn a_newer_servers_capabilities_decode_and_unknown_ones_are_ignored() {
    let newer = r#"{"wire_versions":[1,2],"server_version":"9.0.0","server_id":"s","label":"l",
        "hostname":"h","os":"macos","arch":"aarch64","auth":{"methods":["paired_key"]},
        "ui_api_versions":[1,2],"features":["terminal.stream","tasks@1","tasks@2","holograms@1"],
        "compression":"zstd"}"#;
    let descriptor: noli_wire::ServerDescriptor = serde_json::from_str(newer).unwrap();
    assert_eq!(descriptor.spoken_ui_api_versions(), &[1, 2]);
    let offered = noli_wire::features::feature_names();
    let names: Vec<&str> = noli_wire::features::negotiated(&offered, &descriptor.features)
        .iter()
        .map(|feature| feature.name)
        .collect();
    assert_eq!(names, ["terminal.stream", "tasks@1"]);
    assert_eq!(noli_wire::features::select_version(&descriptor.wire_versions, noli_wire::VersionRange::WIRE), Ok(1));
}

#[test]
fn unknown_messages_are_errors_not_ignored() {
    assert!(decode::<ServerMessage>(r#"{"type":"surprise"}"#).is_err());
    assert!(decode::<ClientMessage>(r#"{"type":"call","id":1}"#).is_err());
}

/// A minimal instance of a schema node: required properties only, the
/// first union branch (or the one whose `tag` is `want`), empty arrays.
fn minimal(defs: &serde_json::Value, node: &serde_json::Value, want: Option<(&str, &str)>) -> serde_json::Value {
    use serde_json::{Value, json};
    if let Some(reference) = node["$ref"].as_str() {
        return minimal(defs, &defs[reference.trim_start_matches("#/$defs/")], want);
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(branches) = node[key].as_array() {
            if key == "allOf" {
                let mut merged = serde_json::Map::new();
                for branch in branches {
                    if let Value::Object(part) = minimal(defs, branch, want) {
                        merged.extend(part);
                    }
                }
                return Value::Object(merged);
            }
            let chosen = want
                .and_then(|(tag, kind)| branches.iter().find(|b| b["properties"][tag]["const"] == kind))
                .or_else(|| branches.iter().find(|b| b["type"] != "null"))
                .unwrap_or(&branches[0]);
            return minimal(defs, chosen, None);
        }
    }
    if let Some(value) = node.get("const") {
        return value.clone();
    }
    if let Some(values) = node["enum"].as_array() {
        return values[0].clone();
    }
    let kind = match &node["type"] {
        Value::Array(types) => types.iter().find(|t| *t != "null").cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    match kind.as_str() {
        Some("object") => {
            let mut out = serde_json::Map::new();
            for name in node["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                out.insert(name.to_owned(), minimal(defs, &node["properties"][name], None));
            }
            Value::Object(out)
        }
        Some("array") => json!([]),
        Some("string") => json!("x"),
        Some("integer" | "number") => json!(node["minimum"].as_f64().map_or(0, |m| m.max(0.0) as i64)),
        Some("boolean") => json!(false),
        _ => Value::Null,
    }
}

/// A timeline item whose body is the `kind` variant, `prompt` choosing the
/// input prompt variant for `input`.
fn timeline(kind: &str, prompt: Option<&str>) -> noli_ui_api::TimelineItem {
    let schema: serde_json::Value = serde_json::from_str(&noli_ui_api::schema_json()).unwrap();
    let defs = &schema["$defs"];
    let mut body = minimal(defs, &defs["TimelineBody"], Some(("kind", kind)));
    if let Some(prompt) = prompt {
        body["prompt"] = minimal(defs, &defs["InputPrompt"], Some(("kind", prompt)));
    }
    let mut item = minimal(defs, &defs["TimelineItem"], None);
    item["body"] = body;
    serde_json::from_value(item.clone()).unwrap_or_else(|e| panic!("timeline fixture {kind}: {e}: {item}"))
}

/// A client that didn't negotiate a feature never receives the item
/// variants it declares: timeline items become the baseline `unrecognized`
/// placeholder naming the feature, in place (id and order kept), and
/// task-watch live events aren't sent. A client that negotiated them gets
/// them unchanged.
#[test]
fn ungranted_items_are_projected_to_the_baseline_placeholder() {
    use noli_ui_api::{HistoryPage, LiveEvent, StreamItem, ThreadItem, TimelineBody, UiCommandResult};
    use noli_wire::features::Projection;
    let snapshot = timeline("task_snapshot", None);
    let approval = timeline("input", Some("forge_approval"));
    let ordinary = timeline("input", Some("confirm"));
    let marker = timeline("marker", None);
    assert!(matches!(snapshot.body, TimelineBody::TaskSnapshot { .. }));
    assert!(matches!(&approval.body, TimelineBody::Input { prompt: noli_ui_api::InputPrompt::ForgeApproval { .. }, .. }));

    let unrecognized = |native: &str| TimelineBody::Unrecognized { native_kind: native.into() };
    let old = Projection::for_granted(&[noli_wire::FEATURE_TERMINAL_STREAM.to_owned()]);
    let mut page = UiCommandResult::ThreadsHistory(HistoryPage {
        items: vec![marker.clone(), snapshot.clone(), approval.clone(), ordinary.clone()],
        before: None,
    });
    old.result(&mut page);
    let UiCommandResult::ThreadsHistory(page) = page else { unreachable!() };
    let bodies: Vec<&TimelineBody> = page.items.iter().map(|item| &item.body).collect();
    assert_eq!(
        bodies,
        [&marker.body, &unrecognized("feature:tasks@1"), &unrecognized("feature:forge.approvals@1"), &ordinary.body]
    );
    assert_eq!(page.items[1].id, snapshot.id, "the placeholder keeps the item's identity");

    let mut live = StreamItem::Thread(ThreadItem::Timeline { position: noli_ui_api::Cursor(3), item: snapshot.clone() });
    assert!(old.stream_item(&mut live));
    assert!(matches!(&live, StreamItem::Thread(ThreadItem::Timeline { item, .. }) if item.body == unrecognized("feature:tasks@1")));
    assert!(!old.live(&LiveEvent::TaskWatches { watches: Vec::new() }), "task watch events aren't sent");
    let delta = LiveEvent::SubagentsChanged { agents: Vec::new(), removed: vec!["gone".into()] };
    assert!(!old.live(&delta) && !old.roster_deltas(), "roster deltas are replaced by the whole roster");

    let current = Projection::for_granted(&noli_wire::features::feature_names());
    let mut item = StreamItem::Thread(ThreadItem::Timeline { position: noli_ui_api::Cursor(3), item: approval.clone() });
    assert!(current.stream_item(&mut item));
    assert!(matches!(&item, StreamItem::Thread(ThreadItem::Timeline { item, .. }) if item.body == approval.body));
    assert!(current.live(&LiveEvent::TaskWatches { watches: Vec::new() }));
    assert!(current.live(&delta) && current.roster_deltas());
}

/// `inputs.answer` is baseline, except a forge approval answer, which needs
/// `forge.approvals@1`.
#[test]
fn a_forge_approval_answer_needs_its_feature() {
    let schema: serde_json::Value = serde_json::from_str(&noli_ui_api::schema_json()).unwrap();
    let defs = &schema["$defs"];
    let answer = |kind: &str| -> UiCommand {
        let command = serde_json::json!({
            "command": "inputs.answer", "thread_id": "t", "request_id": "r",
            "answer": minimal(defs, &defs["InputAnswer"], Some(("kind", kind))),
        });
        serde_json::from_value(command).unwrap()
    };
    let feature = |command: UiCommand| noli_wire::features::command_feature(&command).map(|f| f.name);
    assert_eq!(feature(answer("forge_approval")), Some(noli_wire::FEATURE_FORGE_APPROVALS));
    assert_eq!(feature(answer("approve")), None);
    assert_eq!(feature(answer("confirmed")), None);
}

/// `server.info`, `server.rescan` and the `server` stream carry pending forge
/// approvals as timeline bodies: a client without forge.approvals@1 gets
/// the placeholder there too, including when it negotiated other features
/// (a partial grant), while a client with it gets them unchanged.
#[test]
fn server_info_approval_inputs_are_projected_in_results_and_the_server_stream() {
    use noli_ui_api::{ServerInfo, StreamItem, TimelineBody, UiCommandResult};
    use noli_wire::features::Projection;
    let schema: serde_json::Value = serde_json::from_str(&noli_ui_api::schema_json()).unwrap();
    let defs = &schema["$defs"];
    let approval = timeline("input", Some("forge_approval")).body;
    let mut input = minimal(defs, &defs["ForgeApprovalInput"], None);
    input["body"] = serde_json::to_value(&approval).unwrap();
    let mut info = minimal(defs, &defs["ServerInfo"], None);
    info["forge_approval_inputs"] = serde_json::json!([input]);
    let info: ServerInfo = serde_json::from_value(info.clone()).unwrap_or_else(|e| panic!("server info fixture: {e}: {info}"));
    let bodies = |info: &ServerInfo| info.forge_approval_inputs.iter().map(|input| input.body.clone()).collect::<Vec<_>>();
    let placeholder = TimelineBody::Unrecognized { native_kind: "feature:forge.approvals@1".into() };

    // Partial grant: tasks and the queue, but not forge approvals.
    let partial = Projection::for_granted(&[noli_wire::FEATURE_TASKS.to_owned(), noli_wire::FEATURE_QUEUE.to_owned()]);
    for wrap in [UiCommandResult::ServerInfo, UiCommandResult::ServerRescan] {
        let mut result = wrap(info.clone());
        partial.result(&mut result);
        let (UiCommandResult::ServerInfo(projected) | UiCommandResult::ServerRescan(projected)) = result else { unreachable!() };
        assert_eq!(bodies(&projected), [placeholder.clone()]);
    }
    let mut published = StreamItem::Server(info.clone());
    assert!(partial.stream_item(&mut published));
    let StreamItem::Server(projected) = &published else { unreachable!() };
    assert_eq!(bodies(projected), [placeholder.clone()]);
    // Partial grant the other way: forge approvals pass, task snapshots don't.
    let approvals_only = Projection::for_granted(&[noli_wire::FEATURE_FORGE_APPROVALS.to_owned()]);
    let mut published = StreamItem::Server(info.clone());
    assert!(approvals_only.stream_item(&mut published));
    assert_eq!(published, StreamItem::Server(info.clone()));
    let mut snapshot = timeline("task_snapshot", None);
    approvals_only.timeline(&mut snapshot);
    assert_eq!(snapshot.body, TimelineBody::Unrecognized { native_kind: "feature:tasks@1".into() });
    // Everything granted: unchanged.
    let mut result = UiCommandResult::ServerInfo(info.clone());
    Projection::ALL.result(&mut result);
    assert_eq!(result, UiCommandResult::ServerInfo(info));
}

#[test]
fn provider_cli_offers_are_an_additive_negotiated_extension() {
    use noli_ui_api::{ServerInfo, StreamItem, UiCommand};
    use noli_wire::features::{FEATURE_PROVIDER_CLI_UPDATE_OFFERS as OFFERS, Projection, command_feature, feature_names, grant, negotiated};
    let base = "provider_cli_updates@1";
    assert!(negotiated(&feature_names(), &grant(vec![base.to_owned(), OFFERS.to_owned()], &feature_names())).iter().any(|feature| feature.name == OFFERS));
    for name in ["codex.update", "claude_code.update"] {
        let legacy = serde_json::json!({"command": name});
        let command: UiCommand = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(command_feature(&command).unwrap().name, base);
        assert_eq!(serde_json::to_value(command).unwrap(), legacy);
        let extended = serde_json::json!({"command": name, "offer": "fingerprint", "operation_id": "op"});
        let command: UiCommand = serde_json::from_value(extended.clone()).unwrap();
        assert_eq!(command_feature(&command).unwrap().name, OFFERS);
        assert_eq!(serde_json::to_value(command).unwrap(), extended);
    }
    let schema: serde_json::Value = serde_json::from_str(&noli_ui_api::schema_json()).unwrap();
    let defs = &schema["$defs"];
    let mut info: ServerInfo = serde_json::from_value(minimal(defs, &defs["ServerInfo"], None)).unwrap();
    let provider = &mut info.omp_setup.claude_code_update;
    provider.available_version = Some("2.1.327".into());
    provider.offer = serde_json::from_value(serde_json::json!({"id": "new", "version": "2.1.327", "sdk_version": "0.3.327"})).unwrap();
    provider.operation = serde_json::from_value(serde_json::json!({"id": "op", "offer": "previous", "state": "stale", "started_ms": 1, "finished_ms": 2})).unwrap();
    let mut published = StreamItem::Server(info.clone());
    assert!(Projection::for_granted(&[base.to_owned(), OFFERS.to_owned()]).stream_item(&mut published));
    assert_eq!(published, StreamItem::Server(info));
    assert!(Projection::for_granted(&[base.to_owned()]).stream_item(&mut published));
    let StreamItem::Server(info) = published else { unreachable!() };
    let legacy = serde_json::to_value(info.omp_setup.claude_code_update).unwrap();
    assert_eq!(legacy["available_version"], "2.1.327");
    assert!(legacy.get("offer").is_none());
    assert!(legacy.get("operation").is_none());
}

#[test]
fn ci_content_consent_requires_its_negotiated_prompt_feature() {
    use noli_wire::features::Projection;
    let consent = timeline("input", Some("forge_read_consent"));
    let mut old = consent.clone();
    Projection::for_granted(&[noli_wire::FEATURE_FORGE_APPROVALS.into()]).timeline(&mut old);
    assert_eq!(old.body, noli_ui_api::TimelineBody::Unrecognized { native_kind:"feature:forge.read_consent@1".into() });
    let mut current = consent.clone();
    Projection::for_granted(&[noli_wire::FEATURE_FORGE_READ_CONSENT.into()]).timeline(&mut current);
    assert_eq!(current, consent);
}
