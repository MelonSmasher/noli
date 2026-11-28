//! Boundary C contract tests.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;

use noli_ui_api::{
    Change, CommandId, CommandRequest, Cursor, Effect, EnvelopeError,
    PromptDelivery, Scope, SettingsPatch, StreamRequest, UiCommand,
};

fn committed_schema_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol/noli-ui.schema.json")
}

#[test]
fn committed_schema_is_current() {
    let generated = noli_ui_api::schema_json();
    if std::env::var_os("NOLI_UPDATE_SCHEMAS").is_some() {
        std::fs::write(committed_schema_path(), &generated).expect("write schema");
        return;
    }
    let committed = std::fs::read_to_string(committed_schema_path()).unwrap_or_default();
    assert!(
        committed == generated,
        "protocol/noli-ui.schema.json is stale; rerun with NOLI_UPDATE_SCHEMAS=1 and review the diff"
    );
}

#[test]
fn queue_revision_is_required_on_the_wire() {
    let schema: serde_json::Value = serde_json::from_str(&noli_ui_api::schema_json()).unwrap();
    assert!(schema["$defs"]["MessageQueue"]["required"].as_array().unwrap().iter().any(|field| field == "revision"));
}

#[test]
fn native_callback_failure_reasons_round_trip_and_unknown_reasons_remain_failures() {
    use noli_ui_api::{ForgeLoginFailureReason as Reason, ForgeLoginState};
    for (name, reason) in [
        ("callback_busy", Reason::CallbackBusy),
        ("callback_resource_exhausted", Reason::CallbackResourceExhausted),
        ("callback_unavailable", Reason::CallbackUnavailable),
    ] {
        let value = serde_json::json!({"state":"failed", "reason":name});
        let state: ForgeLoginState = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(state, ForgeLoginState::Failed { reason });
        assert_eq!(serde_json::to_value(state).unwrap(), value);
    }
    let state: ForgeLoginState = serde_json::from_value(serde_json::json!({"state":"failed", "reason":"future_failure_reason"})).unwrap();
    assert_eq!(state, ForgeLoginState::Failed { reason: Reason::Provider });
}

#[test]
fn thread_summary_agent_counts_default_to_zero_and_serialize_as_numbers() {
    let mut value = serde_json::json!({
        "id": "thread", "revision": 0, "project_id": null, "title": "Thread",
        "state": "active", "activity": "idle", "unread": false,
        "needs_attention": false, "attention_reason": null,
        "last_activity_ms": 0, "created_ms": 0,
        "workspace": { "kind": "checkout", "path": "/workspace", "branch": null, "base": null },
        "settings": { "approval": "never", "model": null, "thinking": null, "profile": null },
        "preview": null, "settlement": { "settled": false, "settled_ms": null, "reason": null,
            "kept_active": false, "auto_settle_disabled": false },
        "changes": [], "git": null, "archived_ms": null, "binding_id": null
    });
    let summary: noli_ui_api::ThreadSummary = serde_json::from_value(value.clone()).unwrap();
    assert_eq!((summary.active_agent_count, summary.waiting_agent_count), (0, 0));
    let encoded = serde_json::to_value(summary).unwrap();
    assert_eq!(encoded["active_agent_count"], 0);
    assert_eq!(encoded["waiting_agent_count"], 0);
    value["active_agent_count"] = serde_json::json!(3);
    value["waiting_agent_count"] = serde_json::json!(1);
    let summary: noli_ui_api::ThreadSummary = serde_json::from_value(value).unwrap();
    assert_eq!((summary.active_agent_count, summary.waiting_agent_count), (3, 1));
}

#[test]
fn workspace_context_accepts_only_file_preview_requests() {
    let file = serde_json::json!({
        "command": "workspace.context", "thread_id": "thread",
        "request": { "kind": "file", "path": "source.rs", "line_start": 2, "line_end": 3 }
    });
    let command: UiCommand = serde_json::from_value(file.clone()).unwrap();
    assert!(matches!(&command, UiCommand::WorkspaceContext {
        request: noli_ui_api::WorkspaceContextRequest::File { path, line_start: Some(2), line_end: Some(3) }, ..
    } if path == "source.rs"));
    assert_eq!(serde_json::to_value(command).unwrap(), file);
    for request in [
        serde_json::json!({ "kind": "git", "view": "status" }),
        serde_json::json!({ "kind": "symbols", "path": "source.rs", "query": null }),
        serde_json::json!({ "kind": "diagnostics", "path": "source.rs" }),
    ] {
        assert!(serde_json::from_value::<UiCommand>(serde_json::json!({
            "command": "workspace.context", "thread_id": "thread", "request": request
        })).is_err());
    }
    for command in [
        serde_json::json!({ "command": "context.forge", "thread_id": "thread", "reference": "42" }),
        serde_json::json!({ "command": "context.forge_search", "thread_id": "thread", "query": "42" }),
    ] {
        assert!(serde_json::from_value::<UiCommand>(command).is_err());
    }
}

#[test]
fn legacy_public_settings_default_to_comfortable_chat_width() {
    let mut legacy = serde_json::json!({
        "revision": 0, "auto_settle_on_merge": true, "auto_settle_on_close": true,
        "auto_settle_after_days": null, "refresh_interval_secs": 60,
        "project_base_dir": null,
        "secret_store": { "kind": "file", "location": "fixture" }
    });
    let settings: noli_ui_api::Settings = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(settings.chat_width, noli_ui_api::ChatWidth::Comfortable);
    legacy["chat_width"] = serde_json::json!("narrow");
    assert!(serde_json::from_value::<noli_ui_api::Settings>(legacy).is_err());
}

#[test]
fn chat_width_settings_patch_accepts_only_supported_layouts() {
    assert_eq!(SettingsPatch::default().chat_width, None);
    for (name, width) in [("comfortable", noli_ui_api::ChatWidth::Comfortable), ("wide", noli_ui_api::ChatWidth::Wide), ("full", noli_ui_api::ChatWidth::Full)] {
        let patch: SettingsPatch = serde_json::from_value(serde_json::json!({ "chat_width": name })).unwrap();
        assert_eq!(patch.chat_width, Some(width));
        assert_eq!(serde_json::to_value(patch).unwrap(), serde_json::json!({ "chat_width": name }));
    }
    for name in ["narrow", "Comfortable", ""] {
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({ "chat_width": name })).is_err());
    }
}

#[test]
fn explicit_profile_import_actions_are_not_public_requests() {
    for action in ["migration_preview", "migration_apply", "migration_resume", "migration_cancel"] {
        let legacy = serde_json::json!({
            "action": action, "id": "legacy-import", "selected": [],
            "trust_config": true, "trust_code": true,
            "confirmed_source_stopped": true, "confirmed": true
        });
        assert!(serde_json::from_value::<noli_ui_api::NativeControlRequest>(legacy.clone()).is_err());
        assert!(serde_json::from_value::<UiCommand>(serde_json::json!({
            "command": "omp.control", "profile": "default", "request": legacy
        })).is_err());
    }
}


#[test]
fn server_info_defaults_missing_terminal_editors_and_round_trips_available_commands() {
    let old_peer = serde_json::json!({
        "server_id": "server", "server_version": "0.1.0", "wire_version": 1,
        "ui_api_version": 1, "agent_protocol_version": 1, "hostname": "host",
        "os": "linux", "arch": "aarch64", "home": "/home/user", "started_ms": 0,
        "database": { "schema_version": 1, "head": 0 }, "agents": [], "forges": [],
        "checked_ms": 0, "model_catalogs": {}, "omp_setup": {}
    });
    let mut info: noli_ui_api::ServerInfo = serde_json::from_value(old_peer).unwrap();
    assert!(info.terminal_editors.is_empty());
    assert!(info.mesh_machine_id.is_none());
    assert_eq!(info.context_reference_api, 0);
    info.terminal_editors = vec!["vim".into(), "nvim".into()];
    let encoded = serde_json::to_value(&info).unwrap();
    assert_eq!(encoded["terminal_editors"], serde_json::json!(["vim", "nvim"]));
    assert!(encoded.get("account_usage").is_none());
    assert_eq!(serde_json::from_value::<noli_ui_api::ServerInfo>(encoded).unwrap(), info);
}

#[test]
fn assistant_timeline_serializes_without_omp_usage() {
    let assistant = noli_ui_api::TimelineBody::Assistant {
        blocks: vec![noli_ui_api::AssistantBlock::Text {
            text: "Hello".into(),
        }],
        model: Some("gateway-model".into()),
        response_id: Some("resp-upstream".into()),
        error: None,
        aborted: false,
    };
    let encoded = serde_json::to_value(&assistant).unwrap();
    assert_eq!(encoded["kind"], "assistant");
    assert_eq!(encoded["response_id"], "resp-upstream");
    assert!(encoded.get("usage").is_none());
    assert_eq!(
        serde_json::from_value::<noli_ui_api::TimelineBody>(encoded).unwrap(),
        assistant
    );
}

#[test]
fn old_assistant_timeline_defaults_missing_response_identity() {
    let old = serde_json::json!({"kind":"assistant","blocks":[],"model":null,"error":null,"aborted":false});
    assert!(matches!(
        serde_json::from_value::<noli_ui_api::TimelineBody>(old).unwrap(),
        noli_ui_api::TimelineBody::Assistant {
            response_id: None,
            ..
        }
    ));
}

#[test]
fn workspace_semantics_ignore_only_observation_times_and_keep_contents_and_context() {
    let legacy = serde_json::json!({"thread_id":"t", "changes":[], "checked_ms":1});
    let mut state: noli_ui_api::WorkspaceState = serde_json::from_value(legacy).unwrap();
    assert!(state.git.is_none()); assert!(state.content_id.is_none());
    let git: noli_ui_api::WorkspaceGitState = serde_json::from_value(serde_json::json!({
        "is_git":true, "has_commits":true, "branch":"main", "default_branch":null,
        "upstream":null,"ahead":0,"behind":0,"dirty":false,"remotes":[],"target":null,"error":null,"checked_ms":1
    })).unwrap();
    state.git = Some(git); state.content_id = Some("contents".into());
    let mut timestamp = state.clone(); timestamp.checked_ms = 2;
    timestamp.git.as_mut().unwrap().checked_ms = 3;
    assert!(state.same_observation(&timestamp));
    for change in 0..6 {
        let mut next = timestamp.clone();
        match change {
            0 => next.content_id = Some("same-stat-edit".into()),
            1 => next.git.as_mut().unwrap().head = Some("new-commit".into()),
            2 => next.git.as_mut().unwrap().branch = Some("external".into()),
            3 => next.git.as_mut().unwrap().error = Some("unavailable".into()),
            4 => next.git = None,
            _ => next.thread_id = "another".into(),
        }
        assert!(!state.same_observation(&next), "consumer-visible change {change}");
    }
}

#[test]
fn native_repository_refs_reject_extra_identity_fields() {
    use noli_ui_api::{ForgeOriginId, ForgeRepositoryRef, StableRepositoryId};

    for id in [
        StableRepositoryId::Github { repository_id: "42".into(), node_id: "R_42".into() },
        StableRepositoryId::Gitlab { project_id: "42".into() },
    ] {
        let expected = ForgeRepositoryRef { origin: ForgeOriginId("https://forge.example".into()), id };
        let encoded = serde_json::to_value(&expected).unwrap();
        assert_eq!(serde_json::from_value::<ForgeRepositoryRef>(encoded.clone()).unwrap(), expected);

        let mut extra_ref = encoded.clone();
        extra_ref["account"] = serde_json::json!("unselected-account");
        assert!(serde_json::from_value::<ForgeRepositoryRef>(extra_ref).is_err());

        let mut extra_id = encoded;
        extra_id["id"]["path"] = serde_json::json!("another/repository");
        assert!(serde_json::from_value::<ForgeRepositoryRef>(extra_id).is_err());
    }
}

fn send(text: &str) -> UiCommand {
    UiCommand::TurnsSend {
        thread_id: "t1".into(),
        turn_id: "00000000-0000-7000-8000-000000000001".into(),
        text: text.into(),
        context_source: None,
        images: vec![],
        delivery: PromptDelivery::Prompt,
    }
}

fn request(command: UiCommand, id: Option<&str>, expected: Option<u64>) -> CommandRequest {
    CommandRequest {
        command_id: id.map(|i| CommandId(i.into())),
        expected: expected.map(Cursor),
        command,
    }
}

#[test]
fn mutations_need_a_command_id_and_reads_refuse_one() {
    assert_eq!(
        request(send("x"), None, None).validate(),
        Err(EnvelopeError::MissingCommandId)
    );
    assert!(request(send("x"), Some("c1"), Some(7)).validate().is_ok());
    assert_eq!(
        request(UiCommand::ServerInfo, Some("c1"), None).validate(),
        Err(EnvelopeError::UnexpectedCommandId)
    );
    // A refresh is idempotent: no id, and no revision check.
    let refresh = UiCommand::ThreadsRefreshRemote {
        thread_id: "t1".into(),
    };
    assert_eq!(refresh.meta().effect, Effect::Refresh);
    assert!(request(refresh, None, None).validate().is_ok());
}

#[test]
fn standalone_thread_creation_uses_server_preconditions_without_losing_project_targets() {
    let standalone: UiCommand = serde_json::from_value(serde_json::json!({
        "command": "threads.create", "project_id": null, "title": null, "worktree": false,
        "settings": { "approval": "agent_default", "model": null, "thinking": null }
    })).unwrap();
    assert_eq!(standalone.meta().target, noli_ui_api::Target::Server);
    assert_eq!(standalone.meta().scope, Scope::Operate);
    assert_eq!(request(standalone.clone(), None, None).validate(), Err(EnvelopeError::MissingCommandId));
    let mut project = serde_json::to_value(&standalone).unwrap();
    project["project_id"] = serde_json::json!("p");
    assert_eq!(serde_json::from_value::<UiCommand>(project).unwrap().meta().target, noli_ui_api::Target::Project("p".into()));
}

#[test]
fn project_icons_are_project_targeted_reads_and_round_trip() {
    let command = UiCommand::ProjectsIcon { project_id: "p1".into() };
    assert_eq!(command.meta().name, "projects.icon");
    assert_eq!(command.meta().effect, Effect::Read);
    assert_eq!(command.meta().scope, Scope::Read);
    assert_eq!(command.meta().target, noli_ui_api::Target::Project("p1".into()));
    assert!(request(command.clone(), None, None).validate().is_ok());
    assert_eq!(request(command.clone(), Some("id"), None).validate(), Err(EnvelopeError::UnexpectedCommandId));
    let encoded = serde_json::to_value(&command).unwrap();
    assert_eq!(encoded, serde_json::json!({ "command": "projects.icon", "project_id": "p1" }));
    assert_eq!(serde_json::from_value::<UiCommand>(encoded).unwrap(), command);
    for icon in [None, Some(noli_ui_api::ProjectIconAsset {
        path: "public/brand.svg".into(), data_url: "data:image/svg+xml;base64,PHN2Zy8+".into(),
        source_hash: "a".repeat(64), variants: Vec::new(),
    })] {
        let result = noli_ui_api::UiCommandResult::ProjectsIcon(icon);
        let encoded = serde_json::to_value(&result).unwrap();
        assert_eq!(encoded["command"], "projects.icon");
        assert_eq!(serde_json::from_value::<noli_ui_api::UiCommandResult>(encoded).unwrap(), result);
    }
}

#[test]
fn project_icon_cache_is_a_project_targeted_idempotent_refresh() {
    let command = UiCommand::ProjectsIconCache {
        project_id: "p1".into(),
        asset: noli_ui_api::ProjectIconAsset { path: "logo.svg".into(), data_url: String::new(), source_hash: "a".repeat(64), variants: Vec::new() },
        replaces_source_hash: Some("b".repeat(64)), removed: Some(true),
    };
    assert_eq!(command.meta().name, "projects.icon_cache");
    assert_eq!(command.meta().effect, Effect::Refresh);
    assert_eq!(command.meta().scope, Scope::Read);
    assert_eq!(command.meta().target, noli_ui_api::Target::Project("p1".into()));
    assert!(request(command.clone(), None, None).validate().is_ok());
    assert_eq!(request(command.clone(), Some("id"), None).validate(), Err(EnvelopeError::UnexpectedCommandId));
    let encoded = serde_json::to_value(&command).unwrap();
    assert_eq!(serde_json::from_value::<UiCommand>(encoded).unwrap(), command);
}

#[test]
fn snooze_commands_are_guarded_thread_mutations_and_round_trip() {
    for command in [
        UiCommand::ThreadsSnooze {
            thread_id: "t1".into(),
            until_ms: 8_640_000_000_000_000,
        },
        UiCommand::ThreadsUnsnooze {
            thread_id: "t1".into(),
        },
    ] {
        let encoded = serde_json::to_string(&command).unwrap();
        assert_eq!(
            serde_json::from_str::<UiCommand>(&encoded).unwrap(),
            command
        );
        assert_eq!(command.meta().effect, Effect::Mutate);
        assert_eq!(command.meta().scope, Scope::Operate);
        assert_eq!(
            command.meta().target,
            noli_ui_api::Target::Thread("t1".into())
        );
        assert_eq!(
            request(command.clone(), None, None).validate(),
            Err(EnvelopeError::MissingCommandId)
        );
        assert!(
            request(command, Some("snooze-command"), Some(3))
                .validate()
                .is_ok()
        );
    }
}

#[test]
fn a_revision_check_needs_an_aggregate_target() {
    // `projects.add` creates its aggregate, so there is nothing to compare.
    let add = UiCommand::ProjectsAdd {
        source: noli_ui_api::ProjectSource::LocalFolder {
            path: "/p".into(),
            create: false,
        },
        settings: noli_ui_api::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: noli_ui_api::ApprovalMode::AgentDefault, model: None,
        thinking: None,
        profile: None, },
    };
    assert_eq!(
        request(add, Some("c1"), Some(3)).validate(),
        Err(EnvelopeError::UnexpectedRevision)
    );
    let patch = UiCommand::SettingsPatch {
        patch: SettingsPatch::default(),
    };
    assert!(request(patch, Some("c1"), Some(3)).validate().is_ok());
}

#[test]
fn settings_and_access_need_admin() {
    let patch = UiCommand::SettingsPatch {
        patch: SettingsPatch::default(),
    };
    assert_eq!(patch.meta().scope, Scope::Admin);
    assert_eq!(StreamRequest::Access.scope(), Scope::Admin);
    assert_eq!(send("x").meta().scope, Scope::Operate);
}

#[test]
fn terminal_output_requires_operate_and_input_is_ephemeral() {
    let read = UiCommand::TerminalRead {
        terminal_id: "pty".into(),
        after: 0,
    };
    assert_eq!(read.meta().scope, Scope::Operate);
    assert_eq!(read.meta().effect, Effect::Read);
    assert_eq!(
        request(read, Some("id"), None).validate(),
        Err(EnvelopeError::UnexpectedCommandId)
    );
    for input in [
        UiCommand::TerminalWrite {
            terminal_id: "pty".into(),
            sequence: 1,
            data: b"exit\n".to_vec(),
        },
        UiCommand::TerminalInterrupt {
            terminal_id: "pty".into(),
            sequence: 2,
        },
    ] {
        assert_eq!(input.meta().scope, Scope::Operate);
        assert!(request(input.clone(), None, None).validate().is_ok());
        assert_eq!(
            request(input, Some("id"), None).validate(),
            Err(EnvelopeError::UnexpectedCommandId)
        );
    }
}

#[test]
fn terminal_stream_requires_operate_and_round_trips() {
    use noli_ui_api::{
        SnapshotReason, StreamItem, TerminalDiscipline, TerminalInputState, TerminalItem,
    };
    let request = StreamRequest::Terminal { terminal_id: "pty".into(), after: Some(Cursor(7)) };
    assert_eq!(request.scope(), Scope::Operate);
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        serde_json::json!({ "stream": "terminal", "terminal_id": "pty", "after": 7 })
    );
    let items = [
        (
            TerminalItem::Reset { reason: SnapshotReason::Pruned, offset: Cursor(3), data: "abc".into() },
            serde_json::json!({ "type": "reset", "reason": "pruned", "offset": 3, "data": "abc" }),
        ),
        (
            TerminalItem::Output {
                offset: Cursor(4),
                data: "d".into(),
                echo_fence: 2,
                discipline: TerminalDiscipline { canonical: false, echo: false, echo_erase: false, erase: Some(0x7f) },
            },
            serde_json::json!({
                "type": "output", "offset": 4, "data": "d", "echo_fence": 2,
                "discipline": { "canonical": false, "echo": false, "echo_erase": false, "erase": 127 }
            }),
        ),
        (
            TerminalItem::Input(TerminalInputState {
                accepted: 5,
                delivered: 4,
                settled: 3,
                muted: 1,
                discipline: TerminalDiscipline { canonical: true, echo: false, echo_erase: true, erase: None },
            }),
            serde_json::json!({
                "type": "input", "accepted": 5, "delivered": 4, "settled": 3, "muted": 1,
                "discipline": { "canonical": true, "echo": false, "echo_erase": true, "erase": null }
            }),
        ),
        (
            TerminalItem::Exited { offset: Cursor(9) },
            serde_json::json!({ "type": "exited", "offset": 9 }),
        ),
    ];
    for (item, json) in items {
        let item = StreamItem::Terminal(item);
        let wrapped = serde_json::json!({ "stream": "terminal", "item": json });
        assert_eq!(serde_json::to_value(&item).unwrap(), wrapped);
        assert_eq!(serde_json::from_value::<StreamItem>(wrapped).unwrap(), item);
    }
}

#[test]
fn a_fingerprint_matches_the_same_command_and_only_it() {
    let a = request(send("hello"), Some("c1"), Some(4));
    // Same command arriving with its keys in another order.
    let reordered: CommandRequest = serde_json::from_value(serde_json::json!({
        "command": { "text": "hello", "turn_id": "00000000-0000-7000-8000-000000000001", "delivery": "prompt", "thread_id": "t1", "command": "turns.send" },
        "expected": 4,
        "command_id": "c1"
    }))
    .unwrap();
    assert_eq!(a.fingerprint(), reordered.fingerprint());
    assert_ne!(
        a.fingerprint(),
        request(send("hello!"), Some("c1"), Some(4)).fingerprint()
    );
    assert_ne!(
        a.fingerprint(),
        request(send("hello"), Some("c1"), Some(5)).fingerprint()
    );
}

#[test]
fn a_settings_patch_says_only_what_changes() {
    let patch = SettingsPatch { project_base_dir: Some(Change::Clear), ..SettingsPatch::default() };
    assert_eq!(serde_json::to_value(&patch).unwrap(), serde_json::json!({"project_base_dir":"clear"}));
    assert_eq!(serde_json::from_str::<SettingsPatch>("{}").unwrap(), SettingsPatch::default());
}

#[test]
fn workspace_settings_decode_legacy_payloads_and_round_trip_preferences() {
    use noli_ui_api::{PreferenceChange, PreferenceEdit, PreferenceKey, PreferenceScope, PreferenceValue, PreferencesApply, Settings, SubmodulePolicy, WorkspaceKind};
    let legacy = serde_json::json!({
        "revision": 0, "auto_settle_on_merge": true, "auto_settle_on_close": true,
        "auto_settle_after_days": null, "refresh_interval_secs": 60,
        "project_base_dir": null, "secret_store": {"kind":"file", "location":"/tmp/secrets"}
    });
    let settings: Settings = serde_json::from_value(legacy).unwrap();
    assert_eq!(settings.default_workspace, WorkspaceKind::Worktree);
    assert!(settings.remote_branch_preferences.is_empty());
    for (policy, value) in [(SubmodulePolicy::Skip, "skip"), (SubmodulePolicy::TopLevel, "top_level"), (SubmodulePolicy::Recursive, "recursive")] {
        let request = PreferencesApply { expected: "7".into(), scope: PreferenceScope::Fleet, edits: vec![
            PreferenceEdit { key: PreferenceKey::DefaultWorkspace, change: PreferenceChange::Set(PreferenceValue::DefaultWorkspace(WorkspaceKind::Checkout)) },
            PreferenceEdit { key: PreferenceKey::SubmodulePolicy, change: PreferenceChange::Set(PreferenceValue::SubmodulePolicy(policy)) },
        ] };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["edits"][0]["change"]["value"], serde_json::json!({"field":"default_workspace", "value":"checkout"}));
        assert_eq!(json["edits"][1]["change"]["value"], serde_json::json!({"field":"submodule_policy", "value":value}));
        assert_eq!(serde_json::from_value::<PreferencesApply>(json).unwrap(), request);
    }
}

#[test]
fn remote_branch_preferences_retain_full_refs_and_historical_repository_keys() {
    use noli_ui_api::{PreferenceChange, PreferenceEdit, PreferenceKey, PreferenceScope, PreferenceValue, PreferencesApply, RemoteBranchPreference};
    let repository = "[2001:db8::1]:8443/team/nested/repo.git";
    let reference = "refs/remotes/upstream/feature/topic";
    let request = PreferencesApply { expected: "9".into(), scope: PreferenceScope::ThisMachine, edits: vec![
        PreferenceEdit { key: PreferenceKey::RemoteBranch { repository: repository.into() }, change: PreferenceChange::Set(PreferenceValue::RemoteBranch(Some(reference.into()))) }
    ] };
    assert_eq!(serde_json::from_value::<PreferencesApply>(serde_json::to_value(&request).unwrap()).unwrap(), request);
    let historical: RemoteBranchPreference = serde_json::from_value(serde_json::json!({"reference":reference, "selected_ms":123})).unwrap();
    assert_eq!(historical.reference, reference);
    assert_eq!(serde_json::to_value(historical).unwrap(), serde_json::json!({"reference":reference}));
}

#[test]
fn settings_patches_cannot_bypass_the_durable_preference_owner() {
    for (key, value) in [
        ("default_workspace", serde_json::json!("checkout")), ("submodule_policy", serde_json::json!("skip")),
        ("auto_settle_on_merge", serde_json::json!(false)), ("auto_settle_on_close", serde_json::json!(false)),
        ("auto_settle_after_days", serde_json::json!("clear")), ("refresh_interval_secs", serde_json::json!(300)),
        ("task_dismissal", serde_json::json!({"seconds":0,"selected_ms":123})),
        ("remote_branch_preferences", serde_json::json!({"github.com/team/repo":{"reference":"refs/remotes/origin/main","selected_ms":123}})),
    ] {
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({(key):value})).is_err(), "obsolete field {key} accepted");
    }
    for (key, value) in [("worktree_on_delete", serde_json::json!(true)), ("worktree_after_days", serde_json::json!(7)), ("worktree_on_merge", serde_json::json!(true)), ("worktree_unchanged", serde_json::json!(true))] {
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({"storage_cleanup":{(key):value}})).is_err(), "durable cleanup field {key} accepted");
    }
}

#[test]
fn task_dispatch_items_omit_the_server_retry_deadline() {
    // The dispatcher reads its retry deadline from its own table; the wire
    // snapshot the UI diffs on every refresh does not repeat it.
    let schema: serde_json::Value = serde_json::from_str(&noli_ui_api::schema_json()).unwrap();
    let properties = schema["$defs"]["TaskDispatchItem"]["properties"].as_object().expect("TaskDispatchItem properties");
    let mut names = properties.keys().map(String::as_str).collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["attempt_id", "detail", "issue", "revision", "state", "updated_ms"]);
}

#[test]
fn preference_reads_and_streams_need_read_but_changes_need_admin() {
    use noli_ui_api::{PreferenceChange, PreferenceEdit, PreferenceKey, PreferenceScope, PreferencesApply};
    assert_eq!(UiCommand::PreferencesGet.meta().scope, Scope::Read);
    assert_eq!(UiCommand::PreferencesGet.meta().effect, Effect::Read);
    assert_eq!(StreamRequest::Preferences.scope(), Scope::Read);
    let change = UiCommand::PreferencesApply { request: PreferencesApply { expected: "7".into(), scope: PreferenceScope::ThisMachine,
        edits: vec![PreferenceEdit { key: PreferenceKey::TaskDismissal, change: PreferenceChange::Default }] } };
    assert_eq!(change.meta().scope, Scope::Admin);
    assert_eq!(change.meta().effect, Effect::Mutate);
    assert_eq!(change.meta().target, noli_ui_api::Target::Settings);
    assert_eq!(request(change.clone(), None, None).validate(), Err(EnvelopeError::MissingCommandId));
    assert!(request(change, Some("preference-edit"), None).validate().is_ok());
}

#[test]
fn agent_output_is_a_thread_scoped_read_without_a_mutation_receipt() {
    let output = UiCommand::AgentsOutput {
        thread_id: "t1".into(),
        agent_id: "child".into(),
        offset: Some(800),
        limit: Some(200),
    };
    assert_eq!(output.meta().scope, Scope::Read);
    assert_eq!(output.meta().effect, Effect::Read);
    assert_eq!(
        output.meta().target,
        noli_ui_api::Target::Thread("t1".into())
    );
    assert!(request(output.clone(), None, None).validate().is_ok());
    assert_eq!(
        request(output.clone(), Some("id"), None).validate(),
        Err(EnvelopeError::UnexpectedCommandId)
    );
    assert_eq!(
        serde_json::from_value::<UiCommand>(serde_json::to_value(&output).unwrap()).unwrap(),
        output
    );
    for invalid in [serde_json::json!(-1), serde_json::json!(1.5)] {
        assert!(
            serde_json::from_value::<UiCommand>(serde_json::json!({
                "command":"agents.output", "thread_id":"t1", "agent_id":"child", "offset":invalid
            }))
            .is_err()
        );
    }
}

#[test]
fn attachment_download_is_thread_scoped_read_with_metadata_only_timeline() {
    let command = UiCommand::AttachmentsRead { thread_id: "owner".into(), attachment_id: "opaque".into(), offset: 12 };
    assert_eq!(command.meta().name, "attachments.read");
    assert_eq!(command.meta().effect, Effect::Read);
    assert_eq!(command.meta().scope, Scope::Read);
    assert_eq!(command.meta().target, noli_ui_api::Target::Thread("owner".into()));
    assert!(request(command.clone(), None, None).validate().is_ok());
    assert_eq!(request(command.clone(), Some("mutation"), None).validate(), Err(EnvelopeError::UnexpectedCommandId));
    assert_eq!(serde_json::from_value::<UiCommand>(serde_json::to_value(&command).unwrap()).unwrap(), command);
    let result = noli_ui_api::UiCommandResult::AttachmentsRead(noli_ui_api::AttachmentChunk {
        data: "AP8=".into(), offset: 12, total: 14,
    });
    let encoded = serde_json::to_value(&result).unwrap();
    assert_eq!(encoded, serde_json::json!({"command":"attachments.read","result":{"data":"AP8=","offset":12,"total":14}}));
    assert_eq!(serde_json::from_value::<noli_ui_api::UiCommandResult>(encoded).unwrap(), result);
    let body = noli_ui_api::TimelineBody::Attachment { attachment_id: "opaque".into(), name: "report.html".into(), size: 0, caption: None };
    let encoded = serde_json::to_value(&body).unwrap();
    assert_eq!(encoded, serde_json::json!({"kind":"attachment","attachment_id":"opaque","name":"report.html","size":0,"caption":null}));
    assert_eq!(serde_json::from_value::<noli_ui_api::TimelineBody>(encoded).unwrap(), body);
}

fn edit_start(call: &str, name: &str, text: &str) -> noli_ui_api::LiveEvent {
    noli_ui_api::LiveEvent::ToolStarted {
        tool: noli_ui_api::RunningTool {
            call_id: call.into(),
            name: name.into(),
            arguments: serde_json::json!({"new_text": text, "previewDiff": {"diff": text}}),
            intent: Some(format!("Edit {text}")),
            output: text.into(),
        },
    }
}

fn live_item(event: noli_ui_api::LiveEvent) -> noli_ui_api::StreamItem {
    noli_ui_api::StreamItem::Thread(noli_ui_api::ThreadItem::Live { event })
}

#[test]
fn edit_starts_replace_the_full_tool_with_exact_json_byte_accounting() {
    use noli_ui_api::{LiveEvent, StreamItem};
    for name in ["edit", "apply_patch", "functions.edit", "namespace:apply_patch", "namespace/edit"] {
        let initial = live_item(edit_start("c", name, &"\"\\\n".repeat(300)));
        let unrelated = live_item(LiveEvent::ToolOutput { call_id: "other".into(), output: "keep".into() });
        let mut pending = vec![initial, unrelated.clone()];
        for text in ["\u{1}é😀", "longer\n\"replacement", ""] {
            let next = live_item(edit_start("c", name, text));
            let before = serde_json::to_vec(&pending).unwrap().len();
            let (removed, added) = StreamItem::push_folded(&mut pending, next.clone()).expect("edit folded");
            let after = serde_json::to_vec(&pending).unwrap().len();
            assert_eq!(before - removed + added, after);
            assert_eq!(pending, vec![next, unrelated.clone()]);
        }
    }
}

#[test]
fn edit_start_folding_preserves_output_end_process_reset_and_name_barriers() {
    use noli_ui_api::{Cursor, LiveEvent, ProcessState, StreamItem, ThreadItem};
    let barriers = [
        live_item(LiveEvent::ToolOutput { call_id: "c".into(), output: "execution output".into() }),
        live_item(LiveEvent::ToolEnded { call_id: "c".into(), is_error: false, interruption: None }),
        live_item(LiveEvent::Process { state: ProcessState::Exited, detail: None }),
        live_item(edit_start("c", "apply_patch", "different name")),
        live_item(edit_start("c", "functions.edit", "same basename different full name")),
        live_item(edit_start("c", "my_edit", "non-edit same call")),
        StreamItem::Thread(ThreadItem::Synced { position: Cursor(3) }),
    ];
    for barrier in barriers {
        let initial = live_item(edit_start("c", "edit", "first"));
        let next = live_item(edit_start("c", "edit", "new lifetime"));
        let mut pending = vec![initial.clone(), barrier.clone()];
        assert_eq!(StreamItem::push_folded(&mut pending, next.clone()), None);
        assert_eq!(pending, vec![initial, barrier, next]);
    }
    for name in ["bash", "read", "Edit", "my_edit", "edit_extra"] {
        let mut pending = vec![live_item(edit_start("c", name, "first"))];
        assert_eq!(StreamItem::push_folded(&mut pending, live_item(edit_start("c", name, "second"))), None);
        assert_eq!(pending.len(), 2, "non-edit starts are not cumulative: {name}");
    }
}

#[test]
fn edit_interleaved_deltas_keep_first_observed_order_and_existing_barriers() {
    use noli_ui_api::{Cursor, LiveEvent, ProcessState, StreamItem, StreamKind, ThreadItem};
    let delta = |text: &str, block| live_item(LiveEvent::StreamDelta {
        message_id: "m".into(), block, kind: StreamKind::ToolArguments, text: text.into(),
    });
    let start = live_item(edit_start("c", "edit", "args"));
    let mut pending = vec![start.clone()];
    assert_eq!(StreamItem::push_folded(&mut pending, delta("first", 0)), None);
    let other = live_item(edit_start("d", "apply_patch", "preview"));
    assert_eq!(StreamItem::push_folded(&mut pending, other.clone()), None);
    assert!(StreamItem::push_folded(&mut pending, delta(" second", 0)).is_some());
    assert_eq!(pending, vec![start, delta("first second", 0), other]);
    let barriers = [
        delta("another block", 1),
        live_item(LiveEvent::StreamEnded { message_id: "m".into() }),
        live_item(LiveEvent::Process { state: ProcessState::Live, detail: None }),
        live_item(edit_start("d", "bash", "args")),
        StreamItem::Thread(ThreadItem::Synced { position: Cursor(4) }),
    ];
    for barrier in barriers {
        let mut pending = vec![delta("first", 0), barrier.clone()];
        assert_eq!(StreamItem::push_folded(&mut pending, delta("second", 0)), None);
        assert_eq!(pending, vec![delta("first", 0), barrier, delta("second", 0)]);
    }
}

fn roster_row(id: &str, tokens: u64) -> noli_ui_api::Subagent {
    serde_json::from_value(serde_json::json!({
        "id": id, "agent": id, "status": "running", "tool_count": 1, "tokens": tokens, "cost": 0.0, "duration_ms": 1,
        "last_intent": "Reading \"quoted\"\nlines é",
    })).unwrap()
}

fn roster_state(rows: Vec<noli_ui_api::Subagent>) -> noli_ui_api::LiveState {
    let mut live: noli_ui_api::LiveState = serde_json::from_value(serde_json::json!({
        "process": "live", "process_detail": null, "session": null, "capabilities": [],
        "queue": {"steering": [], "follow_up": []}, "statuses": [], "widgets": [], "subagents": [], "running_tools": [],
    })).unwrap();
    live.agent_controls = Some(serde_json::from_value(serde_json::json!({
        "agents": rows, "capabilities": {}, "definitions": [],
        "discovery": {"status": "not_requested", "reason": null, "detail": "", "restored": [], "pending": []},
    })).unwrap());
    live.subagents = rows;
    live
}

/// Roster deltas that wait unsent fold into one that brings a client to the
/// same roster, rows and order, as applying each of them would; removals
/// before re-added rows included. The buffers' byte accounting stays exact,
/// and a whole roster in between is a barrier.
#[test]
fn roster_deltas_fold_to_the_roster_applying_each_reaches() {
    use noli_ui_api::{LiveEvent, StreamItem, ThreadItem};
    let mut seed = 0x5eed_u32;
    let mut random = |below: u32| { seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (seed >> 8) % below };
    for _ in 0..200 {
        let initial: Vec<_> = (0..6).map(|i| roster_row(&format!("c{i}"), 0)).collect();
        let (mut pending, mut expected) = (Vec::new(), roster_state(initial.clone()));
        for step in 0..8_u64 {
            let agents: Vec<_> = (0..random(4)).map(|_| roster_row(&format!("c{}", random(9)), step)).collect();
            let mut unique: Vec<noli_ui_api::Subagent> = Vec::new();
            for agent in agents { if !unique.iter().any(|row| row.id == agent.id) { unique.push(agent); } }
            let removed: Vec<String> = (0..random(2)).map(|_| format!("c{}", random(9))).filter(|id| !unique.iter().any(|row| &row.id == id)).collect();
            expected.apply_subagents_changed(&unique, &removed);
            let before = serde_json::to_vec(&pending).unwrap().len();
            let event = live_item(LiveEvent::SubagentsChanged { agents: unique, removed });
            match StreamItem::push_folded(&mut pending, event) {
                Some((removed, added)) => assert_eq!(before - removed + added, serde_json::to_vec(&pending).unwrap().len()),
                None => assert_eq!(pending.len(), 1, "only the first delta is kept"),
            }
            if step % 3 == 0 {
                pending.push(live_item(LiveEvent::Status { key: "k".into(), text: Some("unrelated".into()) }));
            }
        }
        let mut folded = roster_state(initial);
        for item in &pending {
            if let StreamItem::Thread(ThreadItem::Live { event: LiveEvent::SubagentsChanged { agents, removed } }) = item {
                folded.apply_subagents_changed(agents, removed);
            }
        }
        assert_eq!(folded, expected);
    }
    let first = live_item(LiveEvent::SubagentsChanged { agents: vec![roster_row("a", 1)], removed: Vec::new() });
    let whole = live_item(LiveEvent::Subagents { agents: vec![roster_row("a", 2)] });
    let next = live_item(LiveEvent::SubagentsChanged { agents: vec![roster_row("a", 3)], removed: Vec::new() });
    let mut pending = vec![first.clone(), whole.clone()];
    assert_eq!(StreamItem::push_folded(&mut pending, next.clone()), None);
    assert_eq!(pending, vec![first, whole, next]);
}

#[test]
fn ask_prompt_retains_rich_options_without_changing_legacy_select() {
    let value = serde_json::json!({"kind":"ask","questions":[{"id":"q","question":"Pick","header":"Heading","recommended":0,"options":[{"label":"A","description":"Detail","preview":"Code"}]}]});
    let prompt: noli_ui_api::InputPrompt = serde_json::from_value(value).unwrap();
    let noli_ui_api::InputPrompt::Ask { questions } = prompt else { panic!("ask") };
    assert!(!questions[0].multi);
    assert_eq!(questions[0].options[0].preview.as_deref(), Some("Code"));
    assert_eq!(questions[0].recommended, Some(0));
    assert_eq!(questions[0].form, None);
    assert!(serde_json::to_value(&questions[0]).unwrap().get("form").is_none());
    let select: noli_ui_api::InputPrompt = serde_json::from_value(serde_json::json!({"kind":"select","options":[{"label":"A"}]})).unwrap();
    assert!(matches!(select, noli_ui_api::InputPrompt::Select { custom: false, .. }));
}

#[test]
fn form_prompt_retains_drafts_context_and_validation_errors() {
    let value = serde_json::json!({"kind":"ask","questions":[{
        "id":"q","question":"Pick","options":[{"label":"A"}],"form":{
            "required":false,"custom":true,"custom_value":"  other\n", "initial":["A"],
            "text":null,"context":"Context","error":"Invalid choice"
        }
    }]});
    let prompt: noli_ui_api::InputPrompt = serde_json::from_value(value).unwrap();
    let noli_ui_api::InputPrompt::Ask { questions } = &prompt else { panic!("ask") };
    let form = questions[0].form.as_ref().unwrap();
    assert_eq!(form.initial, ["A"]);
    assert_eq!(form.custom_value, "  other\n");
    assert_eq!(form.context.as_deref(), Some("Context"));
    assert_eq!(form.error.as_deref(), Some("Invalid choice"));
    assert_eq!(form.inactivity_timeout_ms, None);
    assert!(serde_json::to_value(form).unwrap().get("inactivity_timeout_ms").is_none());
    assert_eq!(serde_json::from_value::<noli_ui_api::InputPrompt>(serde_json::to_value(&prompt).unwrap()).unwrap(), prompt);
}

#[test]
fn input_activity_is_ephemeral_and_confined_to_its_thread() {
    let command = UiCommand::InputsActivity {
        thread_id: "thread".into(), request_id: "form".into(),
        answers: vec![noli_ui_api::AskAnswer {
            id: "body".into(), selected_options: vec![], custom_input: Some(" \n\t ".into()),
        }],
    };
    assert_eq!(command.meta().name, "inputs.activity");
    assert_eq!(command.meta().effect, Effect::Ephemeral);
    assert_eq!(command.meta().scope, Scope::Operate);
    assert_eq!(command.meta().target, noli_ui_api::Target::Thread("thread".into()));
    assert!(request(command.clone(), None, None).validate().is_ok());
    assert_eq!(request(command.clone(), Some("forged-receipt"), None).validate(), Err(EnvelopeError::UnexpectedCommandId));
    assert_eq!(request(command.clone(), None, Some(1)).validate(), Err(EnvelopeError::UnexpectedRevision));
    let encoded = serde_json::to_value(&command).unwrap();
    assert_eq!(encoded["command"], "inputs.activity");
    assert_eq!(serde_json::from_value::<UiCommand>(encoded).unwrap(), command);
    let field: noli_ui_api::AskFormField = serde_json::from_value(serde_json::json!({
        "required":true, "custom":false, "initial":[], "inactivity_timeout_ms":5000
    })).unwrap();
    assert_eq!(field.inactivity_timeout_ms, Some(5000));
    assert_eq!(serde_json::to_value(field).unwrap()["inactivity_timeout_ms"], 5000);
}

#[test]
fn only_supported_forges_decode_and_retired_credentials_are_not_settings_controls() {
    for provider in ["github", "gitlab"] {
        assert!(serde_json::from_value::<noli_ui_api::ForgeKind>(serde_json::json!(provider)).is_ok());
    }
    for provider in ["bitbucket", "azure_devops"] {
        assert!(serde_json::from_value::<noli_ui_api::ForgeKind>(serde_json::json!(provider)).is_err());
    }
    let schema = noli_ui_api::schema_json();
    assert!(!schema.contains("BitbucketCredential"));
    assert!(!schema.contains("azure_devops"));
    assert!(!schema.contains("\"bitbucket\""));
}
