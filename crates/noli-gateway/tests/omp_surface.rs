//! Explicit regeneration: NOLI_RECORD_OMP=1 NOLI_OMP_SDK_ROOT=/path/to/sdk cargo test
//! -p noli-gateway --test omp_surface -- --ignored --nocapture.
//! The SDK root contains the exact 18.8.2 coding-agent/ai/agent-core packages and bun.lock.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[allow(dead_code)]
mod support;

use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};

use http::{Method, StatusCode};
use serde_json::{Value, json};
use support::mock_upstream::{MockUpstream, RecordedRequest, Reply, SseEvent};

const APIS: &[&str] = &[
    "anthropic-messages",
    "openai-completions",
    "openai-responses",
    "openai-codex-responses",
    "google-generative-ai",
    "openrouter",
    "google-gemini-cli",
    "google-vertex",
    "devin-agent",
    "responses-compact",
];

fn anthropic_events(first: bool) -> Vec<Value> {
    let mut events = vec![
        json!({"type":"message_start","message":{"id":if first {"msg_fixture_1"} else {"msg_fixture_2"},"type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[],"stop_reason":null,"usage":{"input_tokens":20,"output_tokens":0,"cache_creation_input_tokens":10,"cache_read_input_tokens":5}}}),
    ];
    if first {
        events.extend([
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Inspect both labels."}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"fixture-anthropic-signature"}}),
            json!({"type":"content_block_stop","index":0}),
        ]);
        for (index, label) in [(1, "first"), (2, "second")] {
            events.extend([
                json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":format!("tool_fixture_{index}"),"name":"inspect","input":{}}}),
                json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":"{\"label\":"}}),
                json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":format!("\"{label}\"}}")}}),
                json!({"type":"content_block_stop","index":index}),
            ]);
        }
    } else {
        events.extend([
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Both pixels inspected."}}),
            json!({"type":"content_block_stop","index":0}),
        ]);
    }
    events.extend([
        json!({"type":"message_delta","delta":{"stop_reason":if first {"tool_use"} else {"end_turn"},"stop_sequence":null},"usage":{"output_tokens":12}}),
        json!({"type":"message_stop"}),
    ]);
    events
}

fn response_events(first: bool) -> Vec<Value> {
    let id = if first {
        "resp_fixture_1"
    } else {
        "resp_fixture_2"
    };
    let mut output = vec![];
    let mut events = vec![
        json!({"type":"response.created","response":{"id":id,"object":"response","status":"in_progress","output":[]}}),
    ];
    if first {
        let reasoning = json!({"id":"rs_fixture_1","type":"reasoning","summary":[{"type":"summary_text","text":"Inspect both labels."}],"encrypted_content":"fixture-encrypted-reasoning"});
        events.push(json!({"type":"response.output_item.added","output_index":0,"item":reasoning}));
        events.push(json!({"type":"response.output_item.done","output_index":0,"item":reasoning}));
        output.push(reasoning);
        for (index, label) in [(1, "first"), (2, "second")] {
            let mut item = json!({"type":"function_call","id":format!("fc_fixture_{index}"),"call_id":format!("call_fixture_{index}"),"name":"inspect","arguments":"","status":"in_progress"});
            events.push(
                json!({"type":"response.output_item.added","output_index":index,"item":item}),
            );
            events.push(json!({"type":"response.function_call_arguments.delta","output_index":index,"item_id":item["id"],"delta":"{\"label\":"}));
            events.push(json!({"type":"response.function_call_arguments.delta","output_index":index,"item_id":item["id"],"delta":format!("\"{label}\"}}")}));
            item["arguments"] = json!(format!("{{\"label\":\"{label}\"}}"));
            item["status"] = json!("completed");
            events.push(json!({"type":"response.function_call_arguments.done","output_index":index,"item_id":item["id"],"arguments":item["arguments"]}));
            events
                .push(json!({"type":"response.output_item.done","output_index":index,"item":item}));
            output.push(item);
        }
    } else {
        let item = json!({"type":"message","id":"message_fixture_2","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Both pixels inspected.","annotations":[]}]});
        events.push(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"message_fixture_2","role":"assistant","content":[]}}));
        events.push(json!({"type":"response.content_part.added","output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}));
        events.push(json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"Both pixels inspected."}));
        events.push(json!({"type":"response.output_item.done","output_index":0,"item":item}));
        output.push(item);
    }
    events.push(json!({"type":"response.completed","response":{"id":id,"object":"response","status":"completed","output":output,"usage":{"input_tokens":30,"output_tokens":12,"input_tokens_details":{"cached_tokens":5},"output_tokens_details":{"reasoning_tokens":3}}}}));
    events
}

fn chat_events(first: bool) -> Vec<Value> {
    let delta = if first {
        json!({"role":"assistant","reasoning_content":"Inspect both labels.","tool_calls":[{"index":0,"id":"call_fixture_1","type":"function","function":{"name":"inspect","arguments":"{\"label\":\"first\"}"}},{"index":1,"id":"call_fixture_2","type":"function","function":{"name":"inspect","arguments":"{\"label\":\"second\"}"}}]})
    } else {
        json!({"role":"assistant","content":"Both pixels inspected."})
    };
    vec![
        json!({"id":"chat_fixture","object":"chat.completion.chunk","created":1700000000,"model":"gpt-5.4","choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
        json!({"id":"chat_fixture","object":"chat.completion.chunk","created":1700000000,"model":"gpt-5.4","choices":[{"index":0,"delta":{},"finish_reason":if first {"tool_calls"} else {"stop"}}],"usage":{"prompt_tokens":30,"completion_tokens":12,"total_tokens":42,"prompt_tokens_details":{"cached_tokens":5}}}),
    ]
}

fn google_events(first: bool) -> Vec<Value> {
    let parts = if first {
        json!([
            {"text":"Inspect both labels.","thought":true,"thoughtSignature":"Zml4dHVyZS1nb29nbGUtdGhvdWdodA=="},
            {"functionCall":{"name":"inspect","args":{"label":"first"}},"thoughtSignature":"Zml4dHVyZS1nb29nbGUtY2FsbC0x"},
            {"functionCall":{"name":"inspect","args":{"label":"second"}},"thoughtSignature":"Zml4dHVyZS1nb29nbGUtY2FsbC0y"}
        ])
    } else {
        json!([{"text":"Both pixels inspected.","thoughtSignature":"Zml4dHVyZS1nb29nbGUtdGV4dA=="}])
    };
    vec![
        json!({"responseId":if first {"gemini_fixture_1"} else {"gemini_fixture_2"},"candidates":[{"content":{"role":"model","parts":parts},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":30,"candidatesTokenCount":12,"thoughtsTokenCount":3,"cachedContentTokenCount":5,"totalTokenCount":45}}),
    ]
}

fn stream_reply(events: &[Value], named: bool, chat: bool) -> Reply {
    let mut frames: Vec<_> = events
        .iter()
        .map(|event| {
            if named {
                SseEvent::named(event["type"].as_str().unwrap(), event.to_string())
            } else {
                SseEvent::data(event.to_string())
            }
        })
        .collect();
    if chat {
        frames.push(SseEvent::data("[DONE]"));
    }
    Reply::sse(frames)
}

fn record(request: &RecordedRequest) -> Value {
    let headers: BTreeMap<_, _> = request
        .headers
        .iter()
        .map(|(name, value)| {
            let value = match name.as_str() {
                "authorization" | "x-api-key" | "x-goog-api-key" | "cookie"
                | "chatgpt-account-id" => "[REDACTED]".to_owned(),
                "host" => "127.0.0.1:MOCK_PORT".to_owned(),
                _ => value.to_str().expect("UTF-8 SDK header").to_owned(),
            };
            (name.as_str(), value)
        })
        .collect();
    let raw = std::str::from_utf8(&request.body).expect("JSON request");
    json!({"method":request.method.as_str(),"path":request.path,"query":request.query,"headers":headers,"body":serde_json::from_str::<Value>(raw).expect("SDK request JSON"),"bodyRaw":raw})
}

// Normalize only SDK-generated identities and measured clocks. The synthetic
// provider IDs, signatures, ciphertext, payload ordering and nulls stay intact.
fn normalize(mut fixture: Value) -> Value {
    let mut replacements = BTreeMap::new();
    for (turn, result) in fixture["provenance"]["results"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        let result = result.as_object_mut().unwrap();
        result.insert(
            "timestamp".into(),
            json!(1_700_000_000_100_u64 + turn as u64),
        );
        for key in ["duration", "ttft"] {
            if let Some(value) = result.get_mut(key) {
                *value = json!(0);
            }
        }
        for (index, part) in result["content"].as_array().unwrap().iter().enumerate() {
            if let Some(id) = part["id"].as_str().filter(|id| id.starts_with("inspect_")) {
                replacements.insert(id.to_owned(), format!("inspect_GENERATED_{index}"));
            }
        }
    }
    for request in fixture["requests"].as_array().unwrap() {
        if let Some(metadata) = request["headers"]["x-codex-turn-metadata"].as_str() {
            let metadata: Value = serde_json::from_str(metadata).unwrap();
            for key in ["installation_id", "thread_id", "turn_id", "window_id"] {
                if let Some(id) = metadata[key].as_str()
                    && !replacements.contains_key(id)
                {
                    assert!(uuid::Uuid::parse_str(id).is_ok());
                    let symbol = format!("00000000-0000-4000-8000-{:012}", replacements.len() + 1);
                    replacements.insert(id.to_owned(), symbol);
                }
            }
        }
    }
    let serialized = fixture.to_string();
    let normalized = replacements
        .into_iter()
        .fold(serialized, |text, (original, symbol)| {
            text.replace(&original, &symbol)
        });
    serde_json::from_str(&normalized).unwrap()
}

#[tokio::test]
#[ignore = "requires opt-in, Bun, and the exact downloaded managed OMP 18.8.2 SDK"]
async fn record_managed_omp_surface() {
    assert_eq!(
        std::env::var("NOLI_RECORD_OMP").as_deref(),
        Ok("1"),
        "set NOLI_RECORD_OMP=1 to rewrite reviewed fixtures"
    );
    let root = PathBuf::from(
        std::env::var_os("NOLI_OMP_SDK_ROOT")
            .expect("set NOLI_OMP_SDK_ROOT to pinned SDK installation"),
    );
    let fixture_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/omp");
    for api in APIS {
        let upstream = MockUpstream::start().await;
        let google = api.starts_with("google-");
        let chat = matches!(*api, "openai-completions" | "openrouter" | "devin-agent");
        let anthropic = *api == "anthropic-messages";
        let compact = *api == "responses-compact";
        let path = if google {
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent"
        } else if chat {
            "/v1/chat/completions"
        } else if anthropic {
            "/v1/messages"
        } else if *api == "openai-codex-responses" {
            "/codex/responses"
        } else {
            "/v1/responses"
        };
        let first = if google {
            google_events(true)
        } else if chat {
            chat_events(true)
        } else if anthropic {
            anthropic_events(true)
        } else {
            response_events(!compact)
        };
        let second = if google {
            google_events(false)
        } else if chat {
            chat_events(false)
        } else if anthropic {
            anthropic_events(false)
        } else {
            response_events(false)
        };
        upstream.push(
            Method::POST,
            path,
            stream_reply(&first, !google && !chat, chat),
        );
        upstream.push(
            Method::POST,
            path,
            stream_reply(&second, !google && !chat, chat),
        );
        let compact_response = json!({"id":"compact_fixture_1","object":"response.compaction","output":[{"type":"compaction","id":"cmp_fixture_1","encrypted_content":"fixture-encrypted-compaction"}],"usage":{"input_tokens":30,"output_tokens":8}});
        if compact {
            upstream.push(
                Method::POST,
                "/v1/responses/compact",
                Reply::json(StatusCode::OK, &compact_response),
            );
        }
        let home = tempfile::tempdir().unwrap();
        let mut child = tokio::process::Command::new("bun");
        child
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/omp_surface.ts"))
            .arg(&root)
            .arg(upstream.base_url())
            .arg(api)
            .current_dir(home.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .env("PI_CODING_AGENT_DIR", home.path().join("agent"))
            .env("OMP_NO_UPDATE_CHECK", "1")
            .kill_on_drop(true)
            .stdin(Stdio::null());
        let output = tokio::time::timeout(Duration::from_secs(60), child.output())
            .await
            .expect("SDK recorder timeout")
            .expect("launch Bun");
        assert!(
            output.status.success(),
            "{api}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let provenance: Value = serde_json::from_slice(&output.stdout).expect("SDK result JSON");
        let requests = upstream.requests();
        assert_eq!(
            requests.len(),
            if compact { 3 } else { 2 },
            "{api}: unexpected retry or missing SDK turn"
        );
        assert!(
            requests
                .iter()
                .all(|request| request.method == Method::POST)
        );
        assert_eq!(requests[0].path, path);
        assert_eq!(requests.last().unwrap().path, path);
        if compact {
            assert_eq!(requests[1].path, "/v1/responses/compact");
            assert!(
                std::str::from_utf8(&requests[2].body)
                    .unwrap()
                    .contains("fixture-encrypted-compaction"),
                "SDK must replay actual compact output"
            );
        }
        let mut inventory = vec!["GW-INV-044", "GW-INV-045"];
        inventory.push(if anthropic {
            "GW-INV-022"
        } else if google {
            "GW-INV-023"
        } else if chat {
            "GW-INV-019"
        } else {
            "GW-INV-021"
        });
        let mut gates = vec!["GW81-RECORD", "GW-84-LOSSLESS"];
        match *api {
            "openrouter" | "devin-agent" => inventory.push("GW-INV-043"),
            "google-vertex" => inventory.push("GW-INV-036"),
            "google-gemini-cli" => inventory.push("GW-INV-037"),
            "openai-codex-responses" => inventory.push("GW-INV-033"),
            "responses-compact" => {
                inventory.push("GW-INV-117");
                gates.push("GW-86-COMPACT");
            }
            _ => {}
        }
        let fixture = json!({"schemaVersion":1,"api":api,"inventory":inventory,"gates":gates,"provenance":provenance,"requests":requests.iter().map(record).collect::<Vec<_>>(),"scriptedResponses":{"first":first,"second":second,"compact":if compact {compact_response} else {Value::Null},"framing":if chat {"data SSE plus [DONE]"} else if google {"data SSE"} else {"named SSE"}}});
        let directory = fixture_root.join(api);
        std::fs::create_dir_all(&directory).unwrap();
        let fixture = normalize(fixture);
        let encoded = fixture.to_string();
        assert!(
            !encoded.contains("noli-loopback-recorder-not-a-provider-credential"),
            "local caller marker must be redacted before writing"
        );
        let path = directory.join("tool-cycle.json");
        let encoded = format!("{}\n", serde_json::to_string_pretty(&fixture).unwrap());
        if std::env::var("NOLI_OMP_CHECK").as_deref() == Ok("1") {
            assert_eq!(
                std::fs::read_to_string(path).unwrap(),
                encoded,
                "{api}: capture changed; review before regeneration"
            );
        } else {
            std::fs::write(path, encoded).unwrap();
        }
        upstream.shutdown().await;
        eprintln!("recorded {api}");
    }
}

#[test]
fn committed_corpus_has_every_adopted_api() {
    for api in APIS {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/omp")
            .join(api)
            .join("tool-cycle.json");
        let bytes = std::fs::read(path).expect("committed real SDK capture");
        let fixture: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(fixture["api"], *api);
        assert_eq!(
            fixture["provenance"]["versions"]["pi-coding-agent"],
            "18.8.2"
        );
        assert_eq!(fixture["provenance"]["egressPositiveControl"], true);
        assert_eq!(
            fixture["requests"].as_array().unwrap().len(),
            if *api == "responses-compact" { 3 } else { 2 }
        );
        for request in fixture["requests"].as_array().unwrap() {
            assert_eq!(
                serde_json::from_str::<Value>(request["bodyRaw"].as_str().unwrap()).unwrap(),
                request["body"]
            );
            for key in [
                "authorization",
                "x-api-key",
                "x-goog-api-key",
                "cookie",
                "chatgpt-account-id",
            ] {
                if let Some(value) = request["headers"].get(key) {
                    assert_eq!(value, "[REDACTED]");
                }
            }
        }
        assert!(
            !String::from_utf8(bytes)
                .unwrap()
                .contains("noli-loopback-recorder-not-a-provider-credential")
        );
        let results = fixture["provenance"]["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[1]["stopReason"], "stop");
        if *api != "responses-compact" {
            assert_eq!(results[0]["stopReason"], "toolUse");
            assert_eq!(
                results[0]["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|part| part["type"] == "toolCall")
                    .count(),
                2
            );
        } else {
            assert_eq!(fixture["requests"][1]["path"], "/v1/responses/compact");
            assert!(
                fixture["requests"][2]["bodyRaw"]
                    .as_str()
                    .unwrap()
                    .contains("fixture-encrypted-compaction")
            );
        }
        if api.starts_with("google-") {
            assert_eq!(fixture["requests"][0]["query"], "alt=sse");
            assert!(
                fixture["requests"][1]["bodyRaw"]
                    .as_str()
                    .unwrap()
                    .contains("Zml4dHVyZS1nb29nbGUtY2FsbC0x")
            );
        }
    }
}

#[test]
fn normalization_preserves_opaque_values_and_repeated_identity() {
    let id = "11111111-1111-4111-8111-111111111111";
    let opaque = "22222222-2222-4222-8222-222222222222";
    let fixture = json!({"provenance":{"results":[{"timestamp":42,"duration":0.25,"ttft":0.1,"content":[{"signature":opaque}]}]},"requests":[{"headers":{"x-codex-turn-metadata":json!({"thread_id":id}).to_string()},"body":{"thread_id":id,"encrypted_content":opaque,"missing_vs_null":null},"bodyRaw":json!({"thread_id":id,"encrypted_content":opaque,"missing_vs_null":null}).to_string()}]});
    let normalized = normalize(fixture.clone());
    assert_eq!(normalized, normalize(fixture));
    assert_eq!(
        normalized["requests"][0]["body"]["encrypted_content"],
        opaque
    );
    assert_eq!(
        normalized["provenance"]["results"][0]["content"][0]["signature"],
        opaque
    );
    assert_ne!(normalized["requests"][0]["body"]["thread_id"], id);
    assert_eq!(
        serde_json::from_str::<Value>(normalized["requests"][0]["bodyRaw"].as_str().unwrap())
            .unwrap(),
        normalized["requests"][0]["body"]
    );
}
