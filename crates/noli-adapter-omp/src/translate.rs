//! Translation of OMP payloads (entries, state, models, commands) into
//! protocol types. OMP shapes are read loosely from `serde_json::Value` so an
//! unexpected field never rejects a whole frame (OMP-RPC-REFERENCE.md section 15).

use noli_protocol::{
    ContentBlock, ContextUsage, EntryContent, HistoryEntry, HistoryPage, ModelInfo, ModelRef,
    NativeEntryId, NativeSettlement, NativeToolCallId, QueueState, SessionState, SessionStatus,
    SlashCommand, StopReason, Usage,
};
use serde_json::Value;

pub(crate) fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub(crate) fn owned(value: &Value, key: &str) -> Option<String> {
    str_field(value, key).map(str::to_owned)
}

pub(crate) fn tool_interruption(result: &Value) -> Option<noli_protocol::ToolInterruption> {
    let details = result.get("details")?;
    if str_field(details, "source") != Some("interrupt_skipped") { return None; }
    match (details.get("__interrupted"), details.get("__synthetic")) {
        (Some(Value::Bool(true)), None | Some(Value::Bool(false))) if str_field(details, "execution") == Some("started") => Some(noli_protocol::ToolInterruption::Started),
        (None | Some(Value::Bool(false)), Some(Value::Bool(true))) if details.get("executed").and_then(Value::as_bool) == Some(false) => Some(noli_protocol::ToolInterruption::NotStarted),
        _ => None,
    }
}

fn u64_field(value: &Value, key: &str) -> u64 {
    value
        .get(key)
        .and_then(Value::as_f64)
        .map_or(0, |n| n as u64)
}

pub(crate) fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Text of `content` (a string or a block array) and its image count.
fn text_and_images(content: Option<&Value>) -> (String, u32) {
    match content {
        Some(Value::String(text)) => (text.clone(), 0),
        Some(Value::Array(blocks)) => {
            let mut text = String::new();
            let mut images = 0;
            for block in blocks {
                match str_field(block, "type") {
                    Some("text") => {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(str_field(block, "text").unwrap_or_default());
                    }
                    Some("image") => images += 1,
                    _ => {}
                }
            }
            (text, images)
        }
        _ => (String::new(), 0),
    }
}

/// The text blocks of a tool result (`{content:[...]}`), concatenated.
pub(crate) fn tool_output(result: &Value) -> String {
    let mut text = text_and_images(result.get("content")).0;
    append_native_edit_diffs(&mut text, result);
    text
}

fn append_native_edit_diffs(text: &mut String, result: &Value) {
    if str_field(result, "toolName").is_some_and(crate::edit_tool)
        && let Some(details) = result.get("details")
    {
        // Native edit content can be a summary while its actual computed diff
        // lives only in details. Retain that diff in the existing durable text.
        let original_len = text.len();
        if let Some(files) = details.get("perFileResults").and_then(Value::as_array) {
            for file in files { append_edit_diff(text, original_len, file); }
        } else { append_edit_diff(text, original_len, details); }
    }
}

fn append_edit_diff(text: &mut String, original_len: usize, file: &Value) {
    let Some(diff) = str_field(file, "diff").filter(|diff| !diff.is_empty()) else { return; };
    let path = str_field(file, "path");
    // Only the native content can already contain this file's diff. Appending
    // another file with identical changes must not erase its distinct path.
    let original = &text[..original_len];
    let included = match path {
        Some(path) => original.match_indices(path).any(|(index, _)| {
            (index == 0 || original.as_bytes()[index - 1] == b'\n')
                && original[index + path.len()..].strip_prefix('\n')
                    .is_some_and(|rest| rest.starts_with(diff))
        }),
        None => original.contains(diff),
    };
    if included { return; }
    if !text.is_empty() { text.push_str("\n\n"); }
    if let Some(path) = path { text.push_str(path); text.push('\n'); }
    text.push_str(diff);
}

pub(crate) fn page(data: &Value) -> HistoryPage {
    HistoryPage {
        entries: data
            .get("entries")
            .and_then(Value::as_array)
            .map(|entries| entries.iter().filter_map(entry).collect())
            .unwrap_or_default(),
        leaf: owned(data, "leafId").map(NativeEntryId),
    }
}

/// One `SessionEntry`. `None` only when it has no `id`.
pub(crate) fn entry(raw: &Value) -> Option<HistoryEntry> {
    let id = str_field(raw, "id")?;
    Some(HistoryEntry {
        id: NativeEntryId::new(id),
        parent: owned(raw, "parentId").map(NativeEntryId),
        timestamp_ms: str_field(raw, "timestamp").and_then(parse_iso_ms),
        content: entry_content(raw),
    })
}

fn hidden(kind: &str) -> EntryContent {
    EntryContent::Hidden {
        native_kind: kind.to_owned(),
    }
}

fn unrecognized(kind: &str) -> EntryContent {
    EntryContent::Unrecognized {
        native_kind: kind.to_owned(),
    }
}

fn custom(value: &Value, kind: &str) -> EntryContent {
    if value.get("display").and_then(Value::as_bool) != Some(true) {
        return hidden(kind);
    }
    if str_field(value, "customType") == Some("noli.image") {
        return assistant(value);
    }
    // Only native user-invoked skills carry the submitted draft. Autoloaded
    // skills and other custom messages must not be presented as user input.
    if str_field(value, "customType") == Some("skill-prompt")
        && str_field(value, "attribution") == Some("user")
        && let Some(prompt) = value.get("details").and_then(|details| str_field(details, "prompt"))
    {
        let images = value.get("content").and_then(Value::as_array).map_or(0, |blocks| {
            blocks.iter().filter(|block| str_field(block, "type") == Some("image")).count() as u32
        });
        return EntryContent::UserMessage { text: prompt.to_owned(), images };
    }
    EntryContent::CustomMessage {
        custom_type: owned(value, "customType").unwrap_or_default(),
        text: text_and_images(value.get("content")).0,
    }
}

fn compaction(value: &Value) -> EntryContent {
    EntryContent::Compaction {
        summary: owned(value, "summary").unwrap_or_default(),
        tokens_before: value.get("tokensBefore").and_then(Value::as_u64),
    }
}

fn entry_content(raw: &Value) -> EntryContent {
    let kind = str_field(raw, "type").unwrap_or_default();
    match kind {
        "message" => match raw.get("message") {
            Some(message) => message_content(message),
            None => unrecognized(kind),
        },
        "compaction" => compaction(raw),
        "branch_summary" => EntryContent::BranchSummary {
            summary: owned(raw, "summary").unwrap_or_default(),
        },
        "model_change" => EntryContent::ModelChange {
            model: owned(raw, "model").unwrap_or_default(),
        },
        "thinking_level_change" => EntryContent::ThinkingChange {
            level: owned(raw, "thinkingLevel"),
        },
        "custom_message" => custom(raw, kind),
        "custom"
        | "model_usage"
        | "label"
        | "session_init"
        | "title_change"
        | "ttsr_injection"
        | "credential_pin"
        | "mode_change"
        | "reset_boundary"
        | "service_tier_change" => hidden(kind),
        _ => unrecognized(kind),
    }
}

fn message_content(message: &Value) -> EntryContent {
    let role = str_field(message, "role").unwrap_or_default();
    match role {
        "user" => {
            let (text, images) = text_and_images(message.get("content"));
            EntryContent::UserMessage { text, images }
        }
        "assistant" => assistant(message),
        "toolResult" => {
            let (mut text, images) = text_and_images(message.get("content"));
            append_native_edit_diffs(&mut text, message);
            EntryContent::ToolResult {
                call: NativeToolCallId::new(str_field(message, "toolCallId").unwrap_or_default()),
                tool: owned(message, "toolName").unwrap_or_default(),
                text,
                is_error: message
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                interruption: tool_interruption(message),
                images,
            }
        }
        "bashExecution" => EntryContent::BashExecution {
            command: owned(message, "command").unwrap_or_default(),
            output: owned(message, "output").unwrap_or_default(),
            exit_code: message.get("exitCode").and_then(Value::as_i64),
            cancelled: message
                .get("cancelled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "compactionSummary" => compaction(message),
        "branchSummary" => EntryContent::BranchSummary {
            summary: owned(message, "summary").unwrap_or_default(),
        },
        "custom" | "hookMessage" => custom(message, &format!("message:{role}")),
        "developer" | "fileMention" => hidden(&format!("message:{role}")),
        _ => unrecognized(&format!("message:{role}")),
    }
}

fn assistant(message: &Value) -> EntryContent {
    let blocks = message
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| blocks.iter().map(block).collect())
        .unwrap_or_default();
    let model = match (str_field(message, "provider"), str_field(message, "model")) {
        (Some(provider), Some(model)) => Some(format!("{provider}/{model}")),
        (None, Some(model)) => Some(model.to_owned()),
        _ => None,
    };
    let stop = str_field(message, "stopReason").and_then(|reason| match reason {
        "stop" => Some(StopReason::Stop),
        "length" => Some(StopReason::Length),
        "toolUse" => Some(StopReason::ToolUse),
        "error" => Some(StopReason::Error),
        "aborted" => Some(StopReason::Aborted),
        _ => None,
    });
    let usage = message
        .get("usage")
        .filter(|u| u.is_object())
        .map(|u| Usage {
            input: u64_field(u, "input"),
            output: u64_field(u, "output"),
            cache_read: u64_field(u, "cacheRead"),
            cache_write: u64_field(u, "cacheWrite"),
            total: u64_field(u, "totalTokens"),
            cost: u
                .get("cost")
                .and_then(|c| c.get("total"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        });
    EntryContent::AssistantMessage {
        blocks,
        model,
        response_id: owned(message, "responseId"),
        stop,
        error: owned(message, "errorMessage"),
        usage,
    }
}

fn block(raw: &Value) -> ContentBlock {
    let kind = str_field(raw, "type").unwrap_or_default();
    match kind {
        "text" => ContentBlock::Text {
            text: owned(raw, "text").unwrap_or_default(),
        },
        "thinking" => ContentBlock::Thinking {
            text: owned(raw, "thinking").unwrap_or_default(),
        },
        "toolCall" => ContentBlock::ToolCall {
            call: NativeToolCallId::new(str_field(raw, "id").unwrap_or_default()),
            name: owned(raw, "name").unwrap_or_default(),
            arguments: raw.get("arguments").cloned().unwrap_or(Value::Null),
            intent: owned(raw, "intent"),
        },
        "image" => ContentBlock::Image {
            mime_type: owned(raw, "mimeType").unwrap_or_default(),
            data: owned(raw, "data").unwrap_or_default(),
        },
        _ => ContentBlock::Other {
            native_kind: kind.to_owned(),
        },
    }
}

/// `provider/id` and display name of an OMP `Model` object.
fn model_ref(model: &Value) -> Option<ModelRef> {
    let id = str_field(model, "id")?;
    let provider = str_field(model, "provider")?;
    Some(ModelRef {
        id: format!("{provider}/{id}"),
        name: str_field(model, "name").unwrap_or(id).to_owned(),
    })
}

/// The adapter's view of `get_state` data.
pub(crate) fn session_state(data: &Value) -> SessionState {
    let flag = |key| data.get(key).and_then(Value::as_bool).unwrap_or(false);
    let status = if flag("isCompacting") {
        SessionStatus::Compacting
    } else if flag("isStreaming") {
        SessionStatus::Running
    } else {
        SessionStatus::Idle
    };
    let queued = data.get("queuedMessages");
    SessionState {
        status,
        model: data.get("model").and_then(model_ref),
        thinking: owned(data, "thinkingLevel"),
        queue: QueueState {
            steering: strings(queued.and_then(|q| q.get("steering"))),
            follow_up: strings(queued.and_then(|q| q.get("followUp"))),
        },
        context: data.get("contextUsage").and_then(|c| {
            Some(ContextUsage {
                tokens: c.get("tokens")?.as_u64()?,
                window: c.get("contextWindow")?.as_u64()?,
                percent: c.get("percent")?.as_f64()?,
            })
        }),
        session_name: owned(data, "sessionName"),
        tokens_per_second: data.get("tokensPerSecond").and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0),
        native_settlement: data.get("isSettled").and_then(Value::as_bool).map(|settled| NativeSettlement {
            settled,
            queued: data.get("queuedMessageCount").and_then(Value::as_u64).map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
            pending_async_work: flag("hasPendingAsyncWork"),
        }),
        todo_phases: data
            .get("todoPhases")
            .and_then(Value::as_array)
            .map(|phases| {
                phases
                    .iter()
                    .filter_map(|phase| {
                        <noli_protocol::TodoPhase as serde::Deserialize>::deserialize(phase).ok()
                    })
                    .collect()
            })
            .unwrap_or_default(),
        goal: data.get("goal").filter(|goal| !goal.is_null()).and_then(|goal| {
            <noli_protocol::NativeGoalState as serde::Deserialize>::deserialize(goal).ok().map(Box::new)
        }),
    }
}

pub(crate) fn models(data: &Value) -> Vec<ModelInfo> {
    let Some(models) = data.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    models
        .iter()
        .filter_map(|model| {
            let ModelRef { id, name } = model_ref(model)?;
            let reasoning = model
                .get("reasoning")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let thinking_levels = if reasoning {
                std::iter::once("off".to_owned())
                    .chain(strings(
                        model.get("thinking").and_then(|t| t.get("efforts")),
                    ))
                    .collect()
            } else {
                Vec::new()
            };
            Some(ModelInfo {
                id,
                name,
                provider: owned(model, "provider").unwrap_or_default(),
                reasoning,
                thinking_levels,
                context_window: model.get("contextWindow").and_then(Value::as_u64),
            })
        })
        .collect()
}

pub(crate) fn commands(data: &Value) -> Vec<SlashCommand> {
    let Some(commands) = data.get("commands").and_then(Value::as_array) else {
        return Vec::new();
    };
    commands
        .iter()
        .filter_map(|command| {
            Some(SlashCommand {
                name: owned(command, "name")?,
                description: owned(command, "description"),
                hint: command.get("input").and_then(|input| owned(input, "hint")),
                source: owned(command, "source").unwrap_or_default(),
            })
        })
        .collect()
}

/// Milliseconds since the epoch for an ISO 8601 UTC timestamp as written by
/// JavaScript's `toISOString` (`YYYY-MM-DDTHH:MM:SS[.fff]Z`).
pub(crate) fn parse_iso_ms(text: &str) -> Option<i64> {
    let text = text.strip_suffix('Z')?;
    let (date, time) = text.split_once('T')?;
    let mut date_parts = date.splitn(3, '-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: i64 = date_parts.next()?.parse().ok()?;
    let day: i64 = date_parts.next()?.parse().ok()?;
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    let mut clock_parts = clock.splitn(3, ':');
    let hour: i64 = clock_parts.next()?.parse().ok()?;
    let minute: i64 = clock_parts.next()?.parse().ok()?;
    let second: i64 = clock_parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let millis = if fraction.is_empty() {
        0
    } else {
        if !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let digits = &fraction[..fraction.len().min(3)];
        let value: i64 = digits.parse().ok()?;
        value * 10_i64.pow(3 - digits.len() as u32)
    };
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn queued_activity_requires_complete_native_interruption_metadata() {
        use noli_protocol::ToolInterruption::{NotStarted, Started};
        let cases = [
            (json!({"__interrupted":true,"source":"interrupt_skipped","execution":"started"}), Some(Started)),
            (json!({"__synthetic":true,"source":"interrupt_skipped","executed":false}), Some(NotStarted)),
            (json!({"__synthetic":true,"source":"assistant_stop_error","executed":false}), None),
            (json!({"__synthetic":true,"source":"assistant_stop_aborted","executed":false}), None),
            (json!({"__interrupted":true,"source":"interrupt_skipped"}), None),
            (json!({"__synthetic":true,"source":"interrupt_skipped","executed":true}), None),
            (json!({"__interrupted":true,"__synthetic":true,"source":"interrupt_skipped","execution":"started","executed":false}), None),
            (json!({"source":"interrupt_skipped","execution":"started"}), None),
            (json!({"__interrupted":true,"__synthetic":"false","source":"interrupt_skipped","execution":"started"}), None),
            (json!({"__interrupted":"false","__synthetic":true,"source":"interrupt_skipped","executed":false}), None),
            (json!({}), None),
        ];
        for (details, expected) in cases {
            assert_eq!(tool_interruption(&json!({"details": details})), expected);
        }
        assert_eq!(tool_interruption(&json!({"content":[{"type":"text","text":"Wait interrupted by messages."}]})), None);
    }

    #[test]
    fn completed_edits_retain_native_diff_details_without_duplicating_content() {
        let first = "-1: before\n+1: after";
        let second = "-2: old\n+2: new";
        let message = json!({"role":"toolResult", "toolName":"edit", "toolCallId":"edit-1",
            "content":[{"type":"text","text":"Updated two files."}],
            "details":{"perFileResults":[{"path":"a.rs","diff":first},{"path":"b.rs","diff":second}]}});
        let expected = format!("Updated two files.\n\na.rs\n{first}\n\nb.rs\n{second}");
        assert_eq!(tool_output(&message), expected);
        assert!(matches!(message_content(&message), EntryContent::ToolResult { text, .. } if text == expected));
        let mut included = message.clone();
        included["content"] = json!([{"type":"text","text":expected}]);
        assert_eq!(tool_output(&included), expected);
        included["toolName"] = json!("read");
        included["content"] = json!([{"type":"text","text":"Ordinary output"}]);
        assert_eq!(tool_output(&included), "Ordinary output");
        let single = json!({"toolName":"functions.apply_patch","content":[],"details":{"path":"a.rs","diff":first}});
        assert_eq!(tool_output(&single), format!("a.rs\n{first}"));
    }

    #[test]
    fn completed_edits_preserve_distinct_paths_with_identical_diffs() {
        let diff = "-1: before\n+1: after";
        let mut message = json!({"role":"toolResult", "toolName":"edit", "toolCallId":"edit-1",
            "content":[{"type":"text","text":"Updated two files."}],
            "details":{"perFileResults":[{"path":"a.rs","diff":diff},{"path":"b.rs","diff":diff}]}});
        let expected = format!("Updated two files.\n\na.rs\n{diff}\n\nb.rs\n{diff}");
        assert_eq!(tool_output(&message), expected);
        assert!(matches!(message_content(&message), EntryContent::ToolResult { text, .. } if text == expected));
        // Native content already includes only the first file. The identical
        // second diff still needs its own path, while the first stays unique.
        message["content"] = json!([{"type":"text","text":format!("Updated two files.\n\na.rs\n{diff}")}]);
        assert_eq!(tool_output(&message), expected);
        message["content"] = json!([{"type":"text","text":expected}]);
        assert_eq!(tool_output(&message), expected);
        assert!(matches!(message_content(&message), EntryContent::ToolResult { text, .. } if text == expected));
    }

    #[test]
    fn native_user_skills_preserve_submitted_source_and_images_in_both_entry_shapes() {
        let prompt = "Review [lib.rs](src/lib.rs) /skill:team/review carefully";
        for content in [
            json!("Expanded private skill instructions"),
            json!([
                {"type":"text", "text":"Expanded private skill instructions"},
                {"type":"image", "mimeType":"image/png", "data":"aW1hZ2U="},
                {"type":"image", "mimeType":"image/jpeg", "data":"aW1hZ2U="}
            ]),
        ] {
            let images = if content.is_array() { 2 } else { 0 };
            let mut message = json!({"role":"custom", "customType":"skill-prompt", "display":true,
                "attribution":"user", "details":{"name":"team/review", "args":"Review carefully", "prompt":prompt},
                "content":content});
            let wrapped = json!({"id":"skill", "type":"message", "message":message});
            message["id"] = json!("skill");
            message["type"] = json!("custom_message");
            for raw in [message, wrapped] {
                assert_eq!(entry(&raw).unwrap().content, EntryContent::UserMessage {
                    text: prompt.into(), images,
                });
            }
        }
    }

    #[test]
    fn skill_source_requires_display_user_attribution_and_a_string_prompt() {
        let base = json!({"id":"skill", "type":"custom_message", "customType":"skill-prompt",
            "display":true, "attribution":"user", "details":{"prompt":"/skill:review"},
            "content":"Expanded instructions"});
        let note = EntryContent::CustomMessage {
            custom_type: "skill-prompt".into(), text: "Expanded instructions".into(),
        };
        for attribution in [Value::Null, json!("agent"), json!("autoload")] {
            let mut raw = base.clone();
            raw["attribution"] = attribution;
            assert_eq!(entry(&raw).unwrap().content, note);
        }
        for details in [Value::Null, json!({"args":"/skill:review"}), json!({"prompt":42})] {
            let mut raw = base.clone();
            raw["details"] = details;
            assert_eq!(entry(&raw).unwrap().content, note);
        }
        let mut raw = base.clone();
        raw["customType"] = json!("other.custom");
        assert_eq!(entry(&raw).unwrap().content, EntryContent::CustomMessage {
            custom_type: "other.custom".into(), text: "Expanded instructions".into(),
        });
        let mut raw = base;
        raw["display"] = json!(false);
        assert_eq!(entry(&raw).unwrap().content, hidden("custom_message"));
    }

    #[test]
    fn displayed_bridge_images_preserve_blocks_for_live_and_replayed_entries() {
        let content = json!([
            {"type":"text", "text":"Screenshot"},
            {"type":"image", "mimeType":"image/png", "data":"aW1hZ2U="}
        ]);
        for raw in [
            json!({"id":"image", "type":"custom_message", "customType":"noli.image", "display":true, "content":content}),
            json!({"id":"image", "type":"message", "message":{"role":"custom", "customType":"noli.image", "display":true, "content":content}}),
        ] {
            let translated = entry(&raw).expect("entry");
            assert_eq!(translated.content, EntryContent::AssistantMessage {
                blocks: vec![
                    ContentBlock::Text { text: "Screenshot".into() },
                    ContentBlock::Image { mime_type: "image/png".into(), data: "aW1hZ2U=".into() },
                ],
                model: None, response_id: None, stop: None, error: None, usage: None,
            });
        }
    }

    #[test]
    fn assistant_response_id_is_exact_and_optional() {
        for response_id in [json!("resp-upstream"), Value::Null, json!(42)] {
            let raw = json!({"id":"entry", "type":"message", "message":{
                "role":"assistant", "content":[{"type":"text","text":"Answer"}],
                "responseId":response_id,
            }});
            let EntryContent::AssistantMessage {
                response_id: parsed,
                ..
            } = entry(&raw).unwrap().content
            else {
                panic!("assistant entry");
            };
            assert_eq!(parsed.as_deref(), response_id.as_str());
        }
        let raw =
            json!({"id":"old", "type":"message", "message":{"role":"assistant", "content":[]}});
        assert!(matches!(
            entry(&raw).unwrap().content,
            EntryContent::AssistantMessage {
                response_id: None,
                ..
            }
        ));
    }

    #[test]
    fn undisplayed_images_stay_hidden_and_other_custom_messages_stay_notes() {
        let mut raw = json!({"id":"image", "type":"custom_message", "customType":"noli.image", "display":false, "content":[{"type":"image","mimeType":"image/png","data":"aW1hZ2U="}]});
        assert_eq!(entry(&raw).expect("entry").content, hidden("custom_message"));
        raw["display"] = json!(true);
        raw["customType"] = json!("other.custom");
        raw["content"] = json!([{"type":"text","text":"A note"}]);
        assert_eq!(entry(&raw).expect("entry").content, EntryContent::CustomMessage { custom_type: "other.custom".into(), text: "A note".into() });
    }
}
