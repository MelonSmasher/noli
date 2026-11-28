//! RPC 18.8 contracts: only edit calls gain cumulative ToolStarted projections.
use super::*;

pub(super) fn rpc() -> Arc<Rpc> {
    let (history, _) = mpsc::unbounded_channel();
    let (_, exited) = watch::channel(false);
    Arc::new(Rpc {
        hub: Arc::new(Hub::default()), state: Mutex::new(RpcState::default()),
        stdin: tokio::sync::Mutex::new(None), next_id: AtomicU64::new(0), history,
        state_refresh: Arc::new(Notify::new()), exited, pid: None, bridge: None,
    })
}

fn block(call: &str, name: &str, arguments: Value) -> Value {
    json!({"type":"toolCall","id":call,"name":name,"arguments":arguments})
}

fn update(kind: &str, tool: Value, delta: &str) -> Value {
    json!({"type":"message_update","messageId":"parent-message",
        "assistantMessageEvent":{"type":kind,"contentIndex":1,"delta":delta,
            "partial":{"role":"assistant","content":[{"type":"text","text":"Before edit"},tool]}}})
}

fn started(call: &str, name: &str, arguments: Value) -> AgentEvent {
    AgentEvent::ToolStarted { call: NativeToolCallId::new(call), name: name.into(),
        intent: arguments.get("i").and_then(Value::as_str).map(str::to_owned), arguments }
}

fn completed(call: &str) -> AgentEvent {
    AgentEvent::ToolCompleted { call: NativeToolCallId::new(call), is_error: false, interruption: None }
}

#[tokio::test]
async fn changing_multifile_payload_starts_before_execution_and_keeps_final_id() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    let first = json!({"i":"Updating two files","input":"[first.rs#A1B2]\nPUT 1.=1:\n+one"});
    let second = json!({"i":"Updating two files","input":"[first.rs#A1B2]\nPUT 1.=1:\n+one\n[second.rs#C3D4]\nPUT 2.=2:\n+tw"});
    let final_args = json!({"i":"Updating two files","input":"[first.rs#A1B2]\nPUT 1.=1:\n+one\n[second.rs#C3D4]\nPUT 2.=2:\n+two\n"});
    handle_frame(&rpc, &update("toolcall_start", block("edit-1", "functions.edit", json!({})), ""));
    handle_frame(&rpc, &update("toolcall_delta", block("edit-1", "functions.edit", first.clone()), "first fragment"));
    // Provider parse throttling repeats a cumulative snapshot; keep the raw delta,
    // but do not publish an identical tool projection a second time.
    handle_frame(&rpc, &update("toolcall_delta", block("edit-1", "functions.edit", first.clone()), "second fragment"));
    handle_frame(&rpc, &update("toolcall_delta", block("edit-1", "functions.edit", second.clone()), "third fragment"));
    let mut end = update("toolcall_end", block("edit-1", "functions.edit", second.clone()), "");
    end["assistantMessageEvent"]["toolCall"] = block("edit-1", "functions.edit", final_args.clone());
    handle_frame(&rpc, &end);
    handle_frame(&rpc, &json!({"type":"tool_execution_start","toolCallId":"edit-1",
        "toolName":"functions.edit","args":final_args,"intent":"Updating two files"}));
    handle_frame(&rpc, &json!({"type":"tool_execution_end","toolCallId":"edit-1","toolName":"functions.edit","isError":false}));
    rpc.hub.close();
    let observed = events.collect::<Vec<_>>().await;
    let tools: Vec<_> = observed.iter().filter(|event| matches!(event, AgentEvent::ToolStarted { .. })).cloned().collect();
    assert_eq!(tools, vec![started("edit-1","functions.edit",json!({})),
        started("edit-1","functions.edit",first), started("edit-1","functions.edit",second),
        started("edit-1","functions.edit",final_args.clone()), started("edit-1","functions.edit",final_args)]);
    let deltas: Vec<_> = observed.iter().filter_map(|event| match event {
        AgentEvent::MessageDelta { kind: DeltaKind::ToolArguments, text, block: 1, .. } => Some(text.as_str()),
        _ => None,
    }).collect();
    assert_eq!(deltas, ["first fragment", "second fragment", "third fragment"]);
    assert_eq!(observed.last(), Some(&completed("edit-1")));
}

#[tokio::test]
async fn nonedit_streaming_and_child_envelopes_do_not_start_root_tools() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    for name in ["read", "write", "credit", "my_edit", "edit_extra"] {
        handle_frame(&rpc, &update("toolcall_start", block("call", name, json!({})), ""));
        handle_frame(&rpc, &update("toolcall_delta", block("call", name, json!({"input":"not an edit"})), name));
    }
    let child = update("toolcall_delta", block("child-edit", "edit", json!({"input":"child"})), "child delta");
    handle_frame(&rpc, &json!({"type":"subagent_event","id":"child","event":child}));
    handle_frame(&rpc, &json!({"type":"subagent_event","id":"child","event":{
        "type":"tool_stream_update","toolCallId":"call","toolName":"edit","update":{
            "generation":1,"files":[{"path":"child.rs","diff":"+child"}]}}}));
    handle_frame(&rpc, &json!({"type":"tool_execution_start","toolCallId":"call","toolName":"read","args":{"path":"a"}}));
    rpc.hub.close();
    let observed = events.collect::<Vec<_>>().await;
    assert_eq!(observed.iter().filter(|event| matches!(event, AgentEvent::MessageDelta { .. })).count(), 5);
    assert_eq!(observed.iter().filter(|event| matches!(event, AgentEvent::ToolStarted { .. })).cloned().collect::<Vec<_>>(),
        vec![started("call", "read", json!({"path":"a"}))]);
    assert!(rpc.state.lock().streamed_edits.calls.is_empty());
}

#[tokio::test]
async fn missing_identity_invalid_index_and_empty_delta_never_guess_a_tool() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    for tool in [json!({"type":"toolCall","name":"edit","arguments":{}}),
        block("", "edit", json!({})), block(" ", "edit", json!({})),
        json!({"type":"toolCall","id":"real","arguments":{}})] {
        handle_frame(&rpc, &update("toolcall_start", tool, ""));
    }
    for index in [json!(-1), json!(1.5), json!(100), Value::Null] {
        let mut frame = update("toolcall_start", block("real", "edit", json!({})), "");
        frame["assistantMessageEvent"]["contentIndex"] = index;
        handle_frame(&rpc, &frame);
    }
    handle_frame(&rpc, &update("toolcall_delta", block("real", "edit", json!({"input":"final even without delta"})), ""));
    rpc.hub.close();
    assert_eq!(events.collect::<Vec<_>>().await,
        vec![started("real", "edit", json!({"input":"final even without delta"}))]);
}

#[tokio::test]
async fn native_previews_preserve_input_normalize_files_and_ignore_stale_generations() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    let args = json!({"input":"truthful raw payload"});
    let preview = |generation, files: Value| json!({"type":"tool_stream_update",
        "toolCallId":"preview-call","toolName":"edit","update":{"generation":generation,"streaming":true,"files":files}});
    // Native callbacks can arrive before message_update; this is not enough to
    // synthesize tool arguments or a root identity at a guessed content index.
    handle_frame(&rpc, &preview(1, json!([{"path":"a.rs","diff":"-1: old\n+1: new","firstChangedLine":1,"op":"update"}])));
    handle_frame(&rpc, &update("toolcall_start", block("preview-call", "edit", args.clone()), ""));
    let mut single = args.clone();
    single["perFileDiffPreview"] = json!([{"path":"a.rs","diff":"-1: old\n+1: new","firstChangedLine":1}]);
    single["previewDiff"] = json!("-1: old\n+1: new");
    let files = json!([{"path":"a.rs","diff":"-1: old\n+1: new","firstChangedLine":1},
        {"path":"b.rs","error":"Incomplete anchor"}]);
    handle_frame(&rpc, &preview(2, files.clone()));
    handle_frame(&rpc, &preview(1, json!([{"path":"stale.rs","diff":"wrong"}])));
    handle_frame(&rpc, &preview(3, files.clone()));
    let mut multi = args.clone();
    multi["perFileDiffPreview"] = files.clone();
    handle_frame(&rpc, &json!({"type":"tool_execution_start","toolCallId":"preview-call","toolName":"edit","args":args}));
    // A final native preview can settle after execution starts; retain exact args.
    handle_frame(&rpc, &preview(4, json!([{"path":"a.rs","diff":"+1: finalized"}])));
    handle_frame(&rpc, &json!({"type":"tool_execution_end","toolCallId":"preview-call","toolName":"edit","isError":false}));
    handle_frame(&rpc, &preview(5, files));
    rpc.hub.close();
    let mut late = args.clone();
    late["perFileDiffPreview"] = json!([{"path":"a.rs","diff":"+1: finalized"}]);
    late["previewDiff"] = json!("+1: finalized");
    assert_eq!(events.collect::<Vec<_>>().await, vec![started("preview-call","edit",single),
        started("preview-call","edit",multi.clone()), started("preview-call","edit",multi),
        started("preview-call","edit",late), completed("preview-call")]);
}

#[tokio::test]
async fn finalized_payload_revision_clears_preview_before_execution_and_rejects_late_generations() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    let partial = json!({"input":"payload"});
    let finalized = json!({"input":"payload completed"});
    let revised = json!({"input":"replacement payload"});
    let files = json!([{"path":"old.rs","diff":"+1: old payload preview"}]);
    let preview = |generation| json!({"type":"tool_stream_update","toolCallId":"call","toolName":"edit",
        "update":{"generation":generation,"files":files}});
    let with_preview = |mut args: Value| {
        args["perFileDiffPreview"] = files.clone();
        args["previewDiff"] = json!("+1: old payload preview");
        args
    };
    handle_frame(&rpc, &update("toolcall_start", block("call", "edit", partial.clone()), ""));
    handle_frame(&rpc, &preview(1));
    // Native stream.end starts final preview work before forwarding the final
    // parse. Ordinary growth must keep working while that callback is pending.
    let mut end = update("toolcall_end", block("call", "edit", partial.clone()), "");
    end["assistantMessageEvent"]["toolCall"] = block("call", "edit", finalized.clone());
    handle_frame(&rpc, &end);
    handle_frame(&rpc, &preview(2));
    // beforeToolCall hooks revise finalized args before message_end, not at
    // tool_execution_start. Invalidation must happen at this first observation.
    handle_frame(&rpc, &json!({"type":"message_end","messageId":"parent-message","message":{
        "role":"assistant","stopReason":"toolUse","content":[{},block("call", "edit", revised.clone())]}}));
    {
        let state = rpc.state.lock();
        let edit = &state.streamed_edits.calls["call"];
        assert_eq!(edit.arguments.as_ref(), Some(&revised));
        assert!(edit.preview.is_none());
        assert!(edit.preview_invalidated);
        assert!(!edit.executing);
    }
    // A higher generation does not identify its args. Old native work may
    // settle before or after execution starts and must never resurrect its diff.
    handle_frame(&rpc, &preview(99));
    handle_frame(&rpc, &json!({"type":"tool_execution_start","toolCallId":"call","toolName":"edit","args":revised}));
    handle_frame(&rpc, &preview(100));
    handle_frame(&rpc, &json!({"type":"tool_execution_end","toolCallId":"call","toolName":"edit","isError":false}));
    rpc.hub.close();
    let observed: Vec<_> = events.collect::<Vec<_>>().await.into_iter().filter(|event|
        matches!(event, AgentEvent::ToolStarted { .. } | AgentEvent::ToolCompleted { .. })).collect();
    assert_eq!(observed, vec![started("call","edit",partial.clone()),
        started("call","edit",with_preview(partial)), started("call","edit",with_preview(finalized)),
        started("call","edit",revised.clone()), started("call","edit",revised), completed("call")]);
}

#[tokio::test]
async fn rekeyed_revised_payload_does_not_inherit_or_resurrect_old_preview() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    let old = json!({"input":"original payload"});
    let revised = json!({"input":"replacement payload"});
    let files = json!([{"path":"old.rs","diff":"+1: old payload preview"}]);
    let preview = |call, generation| json!({"type":"tool_stream_update","toolCallId":call,"toolName":"edit",
        "update":{"generation":generation,"files":files}});
    handle_frame(&rpc, &update("toolcall_end", block("temporary", "edit", old.clone()), ""));
    handle_frame(&rpc, &preview("temporary", 1));
    handle_frame(&rpc, &json!({"type":"message_end","messageId":"parent-message","message":{
        "role":"assistant","stopReason":"toolUse","content":[{},block("final", "edit", revised.clone())]}}));
    handle_frame(&rpc, &preview("temporary", 2));
    handle_frame(&rpc, &preview("final", 99));
    handle_frame(&rpc, &json!({"type":"tool_execution_start","toolCallId":"final","toolName":"edit","args":revised}));
    handle_frame(&rpc, &preview("final", 100));
    rpc.hub.close();
    let mut old_preview = old.clone();
    old_preview["perFileDiffPreview"] = files;
    old_preview["previewDiff"] = json!("+1: old payload preview");
    let observed: Vec<_> = events.collect::<Vec<_>>().await.into_iter().filter(|event|
        matches!(event, AgentEvent::ToolStarted { .. } | AgentEvent::ToolCompleted { .. })).collect();
    assert_eq!(observed, vec![started("temporary","edit",old), started("temporary","edit",old_preview),
        completed("temporary"), started("final","edit",revised.clone()), started("final","edit",revised)]);
}

#[tokio::test]
async fn final_message_rekeys_and_retires_aborted_or_removed_projections() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    handle_frame(&rpc, &update("toolcall_start", block("provisional", "edit", json!({"input":"partial"})), ""));
    handle_frame(&rpc, &json!({"type":"message_end","messageId":"parent-message","message":{
        "role":"assistant","stopReason":"toolUse","content":[{"type":"text","text":"Before edit"},
            block("final", "edit", json!({"input":"authoritative"}))]}}));
    handle_frame(&rpc, &json!({"type":"tool_execution_start","toolCallId":"final","toolName":"edit","args":{"input":"authoritative"}}));
    handle_frame(&rpc, &update("toolcall_start", block("aborted", "edit", json!({})), ""));
    handle_frame(&rpc, &json!({"type":"message_end","messageId":"parent-message","message":{
        "role":"assistant","stopReason":"aborted","content":[{},block("aborted", "edit", json!({}))]}}));
    handle_frame(&rpc, &update("toolcall_start", block("removed", "apply_patch", json!({"input":"patch"})), ""));
    handle_frame(&rpc, &json!({"type":"message_end","messageId":"parent-message","message":{"role":"assistant","content":[]}}));
    rpc.hub.close();
    let observed: Vec<_> = events.collect::<Vec<_>>().await.into_iter().filter(|event|
        matches!(event, AgentEvent::ToolStarted { .. } | AgentEvent::ToolCompleted { .. })).collect();
    assert_eq!(observed, vec![started("provisional","edit",json!({"input":"partial"})),
        completed("provisional"), started("final","edit",json!({"input":"authoritative"})),
        started("final","edit",json!({"input":"authoritative"})), started("aborted","edit",json!({})),
        completed("aborted"), started("removed","apply_patch",json!({"input":"patch"})),completed("removed")]);
    assert!(rpc.state.lock().streamed_edits.blocks.is_empty());
}

#[tokio::test]
async fn changed_execution_args_invalidate_preview_and_agent_end_retires_unexecuted_calls() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    handle_frame(&rpc, &update("toolcall_start", block("call", "edit", json!({"input":"before"})), ""));
    handle_frame(&rpc, &json!({"type":"tool_execution_start","toolCallId":"call","toolName":"edit","args":{"input":"after"},"intent":"Native intent"}));
    handle_frame(&rpc, &json!({"type":"tool_stream_update","toolCallId":"call","toolName":"edit",
        "update":{"generation":99,"files":[{"path":"wrong.rs","diff":"+wrong"}]}}));
    handle_frame(&rpc, &update("toolcall_start", block("never-executes", "edit", json!({})), ""));
    // A new stream at the same message/index is not allowed to finish an
    // already executing call; only its actual execution end owns completion.
    assert!(rpc.state.lock().streamed_edits.calls.get("call").is_some_and(|edit| edit.executing));
    handle_frame(&rpc, &json!({"type":"agent_end"}));
    rpc.hub.close();
    let observed: Vec<_> = events.collect::<Vec<_>>().await.into_iter().filter(|event|
        matches!(event, AgentEvent::ToolStarted { .. } | AgentEvent::ToolCompleted { .. })).collect();
    let mut executed = started("call", "edit", json!({"input":"after"}));
    if let AgentEvent::ToolStarted { intent, .. } = &mut executed { *intent = Some("Native intent".into()); }
    assert_eq!(observed, vec![started("call","edit",json!({"input":"before"})),executed,
        started("never-executes","edit",json!({})),completed("never-executes")]);
    assert!(rpc.state.lock().streamed_edits.calls.is_empty());
}

#[tokio::test]
async fn preview_migrates_to_final_identity_and_survives_native_intent_stripping() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    let args = json!({"i":"Updating file", "input":"anchored payload"});
    handle_frame(&rpc, &update("toolcall_start", block("temporary", "edit", args.clone()), ""));
    handle_frame(&rpc, &json!({"type":"tool_stream_update","toolCallId":"temporary","toolName":"edit",
        "update":{"generation":1,"files":[{"path":"file.rs","diff":"+1: actual preview"}]}}));
    handle_frame(&rpc, &update("toolcall_delta", block("final", "edit", args.clone()), ""));
    handle_frame(&rpc, &json!({"type":"message_end","messageId":"parent-message","message":{
        "role":"assistant","stopReason":"toolUse","content":[{},
            block("final", "edit", json!({"input":"anchored payload"}))]}}));
    handle_frame(&rpc, &json!({"type":"tool_execution_start","toolCallId":"final","toolName":"edit",
        "args":{"input":"anchored payload"},"intent":"Updating file"}));
    rpc.hub.close();
    let observed = events.collect::<Vec<_>>().await;
    assert_eq!(observed.iter().filter(|event| **event == completed("temporary")).count(), 1);
    let Some(AgentEvent::ToolStarted { call, arguments, intent, .. }) = observed.last() else { panic!("execution projection") };
    assert_eq!(call.as_str(), "final");
    assert_eq!(arguments["input"], "anchored payload");
    assert_eq!(arguments["previewDiff"], "+1: actual preview");
    assert!(arguments.get("i").is_none());
    assert_eq!(intent.as_deref(), Some("Updating file"));
}

#[tokio::test]
async fn blank_or_nonedit_revisions_retire_old_identity_without_guessing_replacements() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    handle_frame(&rpc, &update("toolcall_start", block("was-edit", "edit", json!({})), ""));
    handle_frame(&rpc, &update("toolcall_delta", block("", "edit", json!({})), ""));
    handle_frame(&rpc, &update("toolcall_delta", block("now-edit", "edit", json!({})), ""));
    handle_frame(&rpc, &update("toolcall_delta", block("now-read", "read", json!({})), ""));
    rpc.hub.close();
    assert_eq!(events.collect::<Vec<_>>().await, vec![started("was-edit","edit",json!({})),
        completed("was-edit"),started("now-edit","edit",json!({})),completed("now-edit")]);
}

#[tokio::test]
async fn blank_identity_revision_does_not_complete_an_executing_call() {
    let rpc = rpc();
    let events = rpc.hub.subscribe();
    let args = json!({"input":"payload"});
    handle_frame(&rpc, &update("toolcall_start", block("executing", "edit", args.clone()), ""));
    handle_frame(&rpc, &json!({"type":"tool_execution_start","toolCallId":"executing","toolName":"edit","args":args}));
    handle_frame(&rpc, &update("toolcall_delta", block("", "edit", json!({})), ""));
    assert!(rpc.state.lock().streamed_edits.calls.get("executing").is_some_and(|edit| edit.executing));
    handle_frame(&rpc, &json!({"type":"tool_execution_end","toolCallId":"executing","toolName":"edit","isError":false}));
    rpc.hub.close();
    assert_eq!(events.collect::<Vec<_>>().await, vec![started("executing","edit",args.clone()),
        started("executing","edit",args),completed("executing")]);
}
