//! Paging of timeline history and archived threads.

use noli_protocol::{
    AgentEvent, EntryContent, HistoryEntry, NativeEntryId, NativeSessionId, ResumeHandle,
};
use noli_ui_api::{ApprovalMode, MAX_HISTORY_PAGE, ThreadSettings, Workspace, WorkspaceKind};

use crate::{
    BindingId, CommandId, Core, CoreError, DecidedEvent, ObservedEvent, ProjectId, ThreadId,
};

fn thread(core: &Core, project: &ProjectId, id: &str) -> ThreadId {
    let thread = ThreadId::new(id);
    core.apply(
        Some(&thread),
        &CommandId::generate(),
        vec![DecidedEvent::ThreadCreated {
            project_id: Some(project.clone()),
            title: id.into(),
            workspace: Workspace {
                kind: WorkspaceKind::Checkout,
                path: "/tmp".into(),
                branch: None,
                base: None,
            },
            settings: ThreadSettings {
                approval: ApprovalMode::AgentDefault,
                model: None,
                thinking: None,
                profile: None,
                auto_compaction: None,
                extended_context: None,
                prewalk: None,
            },
        }],
        Vec::new(),
    )
    .unwrap();
    thread
}

fn setup() -> (Core, ProjectId) {
    let core = Core::open_in_memory().unwrap();
    let project = ProjectId::new("p");
    core.apply(
        None,
        &CommandId::generate(),
        vec![DecidedEvent::ProjectAdded {
            project_id: project.clone(),
            name: "p".into(),
            path: "/tmp/p".into(),
            is_git: false,
            default_branch: None,
        }],
        Vec::new(),
    )
    .unwrap();
    (core, project)
}

/// Appends `n` visible items to the thread, in one commit.
fn items(core: &Core, thread: &ThreadId, n: usize) {
    let binding = BindingId::new(format!("b-{thread}"));
    core.decide(
        thread,
        &[DecidedEvent::BindingActivated {
            binding_id: binding.clone(),
            session: NativeSessionId::new("s"),
            handle: ResumeHandle(serde_json::json!({})),
            parent: None,
            branched_from: None,
        }],
    )
    .unwrap();
    let events: Vec<_> = (0..n)
        .map(|i| ObservedEvent {
            binding_id: binding.clone(),
            generation: None,
            event: AgentEvent::HistoryAppended {
                entry: HistoryEntry {
                    id: NativeEntryId::new(format!("e{i}")),
                    parent: None,
                    timestamp_ms: None,
                    content: EntryContent::BashExecution {
                        command: format!("cmd {i}"),
                        output: String::new(),
                        cancelled: false,
                        exit_code: None,
                    },
                },
            },
        })
        .collect();
    core.record_observed(thread, &events).unwrap();
}

fn commands(items: &[noli_ui_api::TimelineItem]) -> Vec<String> {
    items
        .iter()
        .map(|i| match &i.body {
            noli_ui_api::TimelineBody::Bash { command, .. } => command.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn resume_cursor_survives_reopen_and_tracks_append_order_not_leaf() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let core = Core::open(&path).unwrap();
    let project = ProjectId::new("p");
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
        project_id: project.clone(), name: "p".into(), path: "/tmp/p".into(), is_git: false, default_branch: None,
    }], vec![]).unwrap();
    let t = thread(&core, &project, "history");
    let other = thread(&core, &project, "other");
    items(&core, &t, 3);
    items(&core, &other, 1);
    let binding = BindingId::new("b-history");
    let empty = BindingId::new("empty");
    core.decide(&t, &[DecidedEvent::BindingActivated {
        binding_id: empty.clone(), session: NativeSessionId::new("empty"), handle: ResumeHandle(serde_json::json!({})), parent: Some(binding.clone()), branched_from: None,
    }]).unwrap();
    core.record_observed(&t, &[ObservedEvent {
        binding_id: binding.clone(), generation: None,
        event: AgentEvent::HistoryLeafChanged { leaf: Some(NativeEntryId::new("e0")) },
    }]).unwrap();
    let before = core.binding_history(&t, &binding, None, MAX_HISTORY_PAGE).unwrap();
    assert_eq!(core.recent_entries(&t, &binding, 2).unwrap(), [NativeEntryId::new("e1"), NativeEntryId::new("e2")]);
    assert_eq!(core.recent_entries(&t, &empty, 2).unwrap(), []);
    assert!(core.recent_entries(&other, &binding, 2).is_err());
    drop(core);
    let reopened = Core::open(&path).unwrap();
    assert_eq!(reopened.recent_entries(&t, &binding, 1).unwrap(), [NativeEntryId::new("e2")]);
    assert_eq!(reopened.binding_history(&t, &binding, None, MAX_HISTORY_PAGE).unwrap(), before);
    assert_eq!(reopened.entries(&t, &binding).unwrap().iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["e0", "e1", "e2"]);
}


#[test]
fn history_pages_walk_back_without_gaps_or_overlap() {
    let (core, p) = setup();
    let t = thread(&core, &p, "t");
    let total = MAX_HISTORY_PAGE as usize + 3;
    items(&core, &t, total);

    let (_, newest, before, head) = core.snapshot(&t).unwrap();
    assert_eq!(head, core.head().unwrap());
    assert_eq!(newest.len(), MAX_HISTORY_PAGE as usize);
    assert_eq!(commands(&newest)[0], "cmd 3", "oldest first");
    let before = before.expect("older items remain");

    let (page, next) = core.history(&t, &before, 2).unwrap();
    assert_eq!(commands(&page), ["cmd 1", "cmd 2"]);
    let (page, next) = core.history(&t, &next.unwrap(), 2).unwrap();
    assert_eq!(commands(&page), ["cmd 0"]);
    assert_eq!(next, None, "beginning of the thread");

    // Limit 0 and oversized limits mean the maximum page.
    let (page, _) = core.history(&t, &before, 0).unwrap();
    assert_eq!(page.len(), 3);
    let (page, _) = core.history(&t, &before, u32::MAX).unwrap();
    assert_eq!(page.len(), 3);
}

#[test]
fn a_thread_that_fits_one_page_has_no_before_token() {
    let (core, p) = setup();
    let t = thread(&core, &p, "t");
    items(&core, &t, MAX_HISTORY_PAGE as usize);
    let (_, all, before, _) = core.snapshot(&t).unwrap();
    assert_eq!((all.len(), before), (MAX_HISTORY_PAGE as usize, None));
}

/// #312: a thread whose only thinking change sits before the newest page
/// still reports that level on every assistant item of the page, a later
/// change applies from its entry on, and a rebuild keeps both.
#[test]
fn assistant_items_carry_the_effort_of_a_change_on_an_older_page() {
    let (core, p) = setup();
    let t = thread(&core, &p, "effort");
    let binding = BindingId::new("b-effort");
    core.decide(&t, &[DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new("s"),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    }]).unwrap();
    let total = MAX_HISTORY_PAGE as usize + 20;
    let assistant = || EntryContent::AssistantMessage {
        blocks: vec![noli_protocol::ContentBlock::Thinking { text: "Reasoning".into() }],
        model: None, response_id: None, stop: None, error: None, usage: None,
    };
    let mut events = vec![(NativeEntryId::new("change"), EntryContent::ThinkingChange { level: Some("xhigh".into()) })];
    for i in 0..total {
        if i == total - 5 { events.push((NativeEntryId::new("max"), EntryContent::ThinkingChange { level: Some("max".into()) })); }
        events.push((NativeEntryId::new(format!("a{i}")), assistant()));
    }
    let observed: Vec<_> = events.iter().enumerate().map(|(index, (id, content))| ObservedEvent {
        binding_id: binding.clone(), generation: None,
        event: AgentEvent::HistoryAppended { entry: HistoryEntry {
            id: id.clone(), parent: index.checked_sub(1).map(|parent| events[parent].0.clone()), timestamp_ms: None, content: content.clone(),
        }},
    }).collect();
    core.record_observed(&t, &observed).unwrap();

    let check = |core: &Core| {
        let (_, newest, before, _) = core.snapshot(&t).unwrap();
        assert!(before.is_some(), "the change is on an older page");
        assert!(!newest.iter().any(|item| matches!(&item.body, noli_ui_api::TimelineBody::Marker { text } if text == "Thinking: xhigh")));
        let efforts: Vec<_> = newest.iter().filter_map(|item| match &item.body {
            noli_ui_api::TimelineBody::Assistant { .. } => Some(item.effort.as_deref()),
            noli_ui_api::TimelineBody::Marker { .. } => { assert_eq!(item.effort, None, "markers carry their own text"); None }
            _ => None,
        }).collect();
        let changed = efforts.len() - 5;
        assert!(efforts[..changed].iter().all(|effort| *effort == Some("xhigh")), "{efforts:?}");
        assert!(efforts[changed..].iter().all(|effort| *effort == Some("max")), "{efforts:?}");
    };
    check(&core);
    core.rebuild_projections().unwrap();
    check(&core);
}

#[test]
fn bad_tokens_are_input_errors() {
    let (core, p) = setup();
    let t = thread(&core, &p, "t");
    for token in ["", "x", "1:", ":a", "x:a"] {
        assert!(
            matches!(core.history(&t, token, 1), Err(CoreError::InvalidInput(_))),
            "{token:?}"
        );
        assert!(
            matches!(
                core.list_archived_threads(Some(token), 1),
                Err(CoreError::InvalidInput(_))
            ),
            "{token:?}"
        );
    }
}

#[test]
fn archived_pages_are_newest_archive_first_and_stable_on_ties() {
    let (core, p) = setup();
    let ids = ["a", "b", "c"];
    for id in ids {
        let t = thread(&core, &p, id);
        core.decide(&t, &[DecidedEvent::ThreadArchived]).unwrap();
    }
    let mut seen = Vec::new();
    let mut before: Option<String> = None;
    loop {
        let (page, next) = core.list_archived_threads(before.as_deref(), 1).unwrap();
        assert!(page.len() <= 1);
        seen.extend(page.into_iter().map(|t| (t.archived_ms.unwrap(), t.id)));
        match next {
            Some(token) => before = Some(token),
            None => break,
        }
    }
    let mut expected = seen.clone();
    expected.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    assert_eq!(seen, expected);
    assert_eq!(seen.len(), ids.len(), "every thread exactly once");
}

#[test]
fn assistant_images_survive_persistence_and_projection_rebuild() {
    let (core, project) = setup();
    let thread = thread(&core, &project, "image-thread");
    let binding = BindingId::new("image-binding");
    core.decide(&thread, &[DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new("image-session"),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    }]).unwrap();
    core.record_observed(&thread, &[ObservedEvent {
        binding_id: binding, generation: None,
        event: AgentEvent::HistoryAppended { entry: HistoryEntry {
            id: NativeEntryId::new("image-entry"), parent: None, timestamp_ms: None,
            content: EntryContent::AssistantMessage {
                blocks: vec![noli_protocol::ContentBlock::Image {
                    mime_type: "image/png".into(), data: "aW1hZ2U=".into(),
                }], model: None, response_id: None, stop: None, error: None, usage: None,
            },
        }},
    }]).unwrap();
    let (_, before, _, _) = core.snapshot(&thread).unwrap();
    core.rebuild_projections().unwrap();
    let (_, after, _, _) = core.snapshot(&thread).unwrap();
    assert_eq!(before, after);
    let noli_ui_api::TimelineBody::Assistant { blocks, .. } = &after[0].body else {
        panic!("image must remain an assistant message");
    };
    assert_eq!(blocks, &vec![noli_ui_api::AssistantBlock::Image {
        mime_type: "image/png".into(), data: "aW1hZ2U=".into(),
    }]);
}

#[test]
fn consumed_queued_inputs_follow_native_order_through_replay_and_pagination() {
    let (core, project) = setup();
    let thread = thread(&core, &project, "queued-order");
    let binding = BindingId::new("queued-binding");
    core.decide(&thread, &[DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new("queued-session"),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    }]).unwrap();
    for (id, delivery) in [
        ("normal", noli_ui_api::PromptDelivery::Prompt),
        ("steer", noli_ui_api::PromptDelivery::Steer),
        ("follow", noli_ui_api::PromptDelivery::FollowUp),
    ] {
        core.decide(&thread, &[DecidedEvent::TurnSubmitted {
            turn_id: noli_protocol::TurnId::new(id), binding_id: binding.clone(), text: id.into(),
            images: Vec::new(), delivery, context_source: None, origin: None,
        }]).unwrap();
    }
    let normal_created = core.snapshot(&thread).unwrap().1[0].created_ms;
    let entries = [
        ("normal-entry", EntryContent::UserMessage { text: "normal".into(), images: 0 }),
        ("before", EntryContent::AssistantMessage {
            blocks: vec![noli_protocol::ContentBlock::Thinking { text: "Before reasoning".into() }, noli_protocol::ContentBlock::Text { text: "Before output".into() }],
            model: None, response_id: None, stop: None, error: None, usage: None,
        }),
        ("steer-entry", EntryContent::UserMessage { text: "steer".into(), images: 0 }),
        ("middle", EntryContent::AssistantMessage {
            blocks: vec![noli_protocol::ContentBlock::Thinking { text: "Middle reasoning".into() }],
            model: None, response_id: None, stop: None, error: None, usage: None,
        }),
        ("follow-entry", EntryContent::UserMessage { text: "follow".into(), images: 0 }),
        ("after", EntryContent::AssistantMessage {
            blocks: vec![noli_protocol::ContentBlock::Text { text: "After output".into() }],
            model: None, response_id: None, stop: None, error: None, usage: None,
        }),
    ];
    let observed: Vec<_> = entries.into_iter().enumerate().map(|(index, (id, content))| ObservedEvent {
        binding_id: binding.clone(), generation: None,
        event: AgentEvent::HistoryAppended { entry: HistoryEntry {
            id: NativeEntryId::new(id), parent: None,
            // Deliberately inverted timestamps: native append order is authoritative.
            timestamp_ms: Some(100 - index as i64), content,
        }},
    }).collect();
    core.record_observed(&thread, &observed).unwrap();
    let expected = vec![
        "turn:normal".to_owned(), "entry:queued-binding:before".to_owned(),
        "turn:steer".to_owned(), "entry:queued-binding:middle".to_owned(),
        "turn:follow".to_owned(), "entry:queued-binding:after".to_owned(),
    ];
    let (_, durable, _, _) = core.snapshot(&thread).unwrap();
    assert_eq!(ids(&durable), expected);
    assert_eq!(durable[0].created_ms, normal_created, "normal prompts retain submission time");
    assert_eq!(durable[2].created_ms, 98, "steers use native consumption time");
    assert_eq!(durable[4].created_ms, 96, "follow-ups use native consumption time");
    assert_eq!(durable[2].entry_id.as_deref(), Some("steer-entry"));
    core.rebuild_projections().unwrap();
    assert_eq!(core.snapshot(&thread).unwrap().1, durable);
    let mut cursor = None;
    let mut paged = Vec::new();
    loop {
        let (page, before) = core.binding_history(&thread, &binding, cursor.as_deref(), 1).unwrap();
        paged.splice(0..0, ids(&page));
        cursor = before;
        if cursor.is_none() { break; }
    }
    assert_eq!(paged, expected, "every consumption boundary remains reachable exactly once");
}

/// A snapshot's turn marks are exactly the prompts the pages before it bring,
/// oldest first, each previewing the first characters of its text.
#[test]
fn turn_marks_name_the_prompts_of_unloaded_pages() {
    let (core, project) = setup();
    let thread = thread(&core, &project, "marks");
    let binding = BindingId::new("marks-binding");
    core.decide(&thread, &[DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new("marks-session"),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    }]).unwrap();
    let text = |turn: usize| format!("prompt {turn} {}", "é".repeat(300));
    for turn in 0..6 {
        core.decide(&thread, &[DecidedEvent::TurnSubmitted {
            turn_id: noli_protocol::TurnId::new(format!("t{turn}")), binding_id: binding.clone(), text: text(turn),
            images: Vec::new(), delivery: noli_ui_api::PromptDelivery::Prompt, context_source: None, origin: None,
        }]).unwrap();
        let mut observed = vec![ObservedEvent {
            binding_id: binding.clone(), generation: None,
            event: AgentEvent::HistoryAppended { entry: HistoryEntry {
                id: NativeEntryId::new(format!("u{turn}")), parent: None, timestamp_ms: None,
                content: EntryContent::UserMessage { text: text(turn), images: 0 },
            }},
        }];
        observed.extend((0..150).map(|i| ObservedEvent {
            binding_id: binding.clone(), generation: None,
            event: AgentEvent::HistoryAppended { entry: HistoryEntry {
                id: NativeEntryId::new(format!("b{turn}-{i}")), parent: None, timestamp_ms: None,
                content: EntryContent::BashExecution { command: format!("cmd {i}"), output: String::new(), cancelled: false, exit_code: None },
            }},
        }));
        core.record_observed(&thread, &observed).unwrap();
    }
    let (_, newest, before, _) = core.snapshot(&thread).unwrap();
    let prompts = |items: &[noli_ui_api::TimelineItem]| items.iter().filter_map(|item| match &item.body {
        noli_ui_api::TimelineBody::Prompt { text, .. } => Some((item.id.clone(), text.chars().take(240).collect::<String>())),
        _ => None,
    }).collect::<Vec<_>>();
    let loaded = prompts(&newest);
    assert_eq!(loaded.len(), 3, "the newest page holds the last three turns");
    let before = before.expect("earlier turns are on older pages");
    let mut unloaded = Vec::new();
    let mut cursor = Some(before.clone());
    while let Some(at) = cursor {
        let (page, next) = core.history(&thread, &at, 0).unwrap();
        unloaded.splice(0..0, prompts(&page));
        cursor = next;
    }
    assert_eq!(unloaded.len(), 3);
    let marks: Vec<_> = core.turn_marks(&thread, Some(binding.as_str()), &before).unwrap()
        .into_iter().map(|mark| (mark.item_id, mark.preview)).collect();
    assert_eq!(marks, unloaded);
    assert!(marks[0].1.starts_with("prompt 0 é") && marks[0].1.chars().count() == 240);
    // Another binding's transcript marks nothing of this one.
    assert_eq!(core.turn_marks(&thread, Some("other"), &before).unwrap(), []);
}

/// The identity check seeks `timeline_attachments` instead of scanning
/// every timeline, and still spans threads.
#[test]
fn attachment_identity_stays_unique_across_threads() {
    let (core, project) = setup();
    let first = thread(&core, &project, "attachment-first");
    let second = thread(&core, &project, "attachment-second");
    items(&core, &first, 1);
    items(&core, &second, 1);
    let add = |thread: &ThreadId| core.decide(thread, &[DecidedEvent::AttachmentAdded {
        binding_id: BindingId::new(format!("b-{thread}")), attachment_id: "shared".into(),
        name: "a.txt".into(), size: 1, caption: None,
    }]);
    add(&first).unwrap();
    assert!(add(&second).is_err(), "attachment identifiers are unique across threads");
}

#[test]
fn attachment_decision_survives_history_leaf_changes_replay_and_binding_replacement() {
    let (core, project) = setup();
    let thread = thread(&core, &project, "attachment-thread");
    items(&core, &thread, 2);
    let binding = BindingId::new(format!("b-{thread}"));
    let changes = core.decide(&thread, &[DecidedEvent::AttachmentAdded {
        binding_id: binding.clone(), attachment_id: "retained".into(), name: "report.pdf".into(), size: 9,
        caption: Some("Report".into()),
    }]).unwrap();
    assert_eq!(changes.timeline.len(), 1);
    let item = changes.timeline[0].item.clone();
    assert!(item.on_path);
    assert!(item.entry_id.is_none());
    assert!(core.decide(&thread, &[DecidedEvent::AttachmentAdded {
        binding_id: binding.clone(), attachment_id: "retained".into(), name: "replace.pdf".into(), size: 0, caption: None,
    }]).is_err());
    core.record_observed(&thread, &[ObservedEvent { binding_id: binding.clone(), generation: None,
        event: AgentEvent::HistoryLeafChanged { leaf: Some(NativeEntryId::new("e0")) },
    }]).unwrap();
    assert_eq!(core.timeline_item(&thread, "attachment:retained").unwrap(), Some(item.clone()));
    core.decide(&thread, &[DecidedEvent::BindingActivated {
        binding_id: BindingId::new("replacement"), session: NativeSessionId::new("replacement-session"),
        handle: ResumeHandle(serde_json::json!({})), parent: Some(binding.clone()), branched_from: None,
    }]).unwrap();
    assert!(!core.snapshot(&thread).unwrap().1.iter().any(|item| matches!(item.body, noli_ui_api::TimelineBody::Attachment { .. })));
    assert!(core.binding_history(&thread, &binding, None, MAX_HISTORY_PAGE).unwrap().0.contains(&item));
    core.rebuild_projections().unwrap();
    assert_eq!(core.timeline_item(&thread, "attachment:retained").unwrap(), Some(item.clone()));
    assert!(core.binding_history(&thread, &binding, None, MAX_HISTORY_PAGE).unwrap().0.contains(&item));
}

fn ids(items: &[noli_ui_api::TimelineItem]) -> Vec<String> {
    items.iter().map(|item| item.id.clone()).collect()
}

#[test]
fn tied_order_cursors_survive_removed_items_and_binding_switches() {
    let (core, project) = setup();
    let t = thread(&core, &project, "ties");
    items(&core, &t, 6);
    let old = BindingId::new(format!("b-{t}"));
    let mut expected = ids(&core.snapshot(&t).unwrap().1);
    expected.sort();
    core.conn()
        .execute(
            "UPDATE timeline SET ord = 42 WHERE thread_id = ?1",
            [t.as_str()],
        )
        .unwrap();
    let (newest, before) = core.binding_history(&t, &old, None, 2).unwrap();
    assert_eq!(ids(&newest), expected[4..]);
    let before = before.unwrap();
    // The cursor is an ordering boundary, not a foreign key: removing its row
    // or another older row must not invalidate it or repeat the newer page.
    core.conn()
        .execute(
            "DELETE FROM timeline WHERE thread_id = ?1 AND item_id IN (?2, ?3)",
            rusqlite::params![t.as_str(), expected[4], expected[1]],
        )
        .unwrap();
    core.conn()
        .execute(
            "UPDATE timeline SET on_path = 0 WHERE thread_id = ?1 AND item_id = ?2",
            rusqlite::params![t.as_str(), expected[2]],
        )
        .unwrap();
    let replacement = BindingId::new("ties-replacement");
    core.decide(
        &t,
        &[DecidedEvent::BindingActivated {
            binding_id: replacement.clone(),
            session: NativeSessionId::new("replacement"),
            handle: ResumeHandle(serde_json::json!({})),
            parent: Some(old.clone()),
            branched_from: None,
        }],
    )
    .unwrap();
    core.decide(
        &t,
        &[DecidedEvent::AttachmentAdded {
            binding_id: replacement.clone(),
            attachment_id: "new".into(),
            name: "new.txt".into(),
            size: 3,
            caption: None,
        }],
    )
    .unwrap();
    let (summary, current, _, _) = core.snapshot(&t).unwrap();
    assert_eq!(summary.binding_id.as_deref(), Some(replacement.as_str()));
    assert_eq!(ids(&current), ["attachment:new"]);
    let (older, next) = core.binding_history(&t, &old, Some(&before), 2).unwrap();
    assert_eq!(ids(&older), [expected[0].clone(), expected[3].clone()]);
    assert_eq!(next, None);
    let (remaining, next) = core.binding_history(&t, &old, None, 1).unwrap();
    assert_eq!(ids(&remaining), [expected[5].clone()]);
    let (remaining, next) = core.binding_history(&t, &old, next.as_deref(), 1).unwrap();
    assert_eq!(ids(&remaining), [expected[3].clone()]);
    let (remaining, next) = core.binding_history(&t, &old, next.as_deref(), 1).unwrap();
    assert_eq!(ids(&remaining), [expected[0].clone()]);
    assert_eq!(next, None);
    core.decide(&t, &[DecidedEvent::ThreadDeleted]).unwrap();
    assert!(matches!(
        core.snapshot(&t),
        Err(CoreError::UnknownThread(_))
    ));
    assert!(matches!(
        core.history(&t, &before, 2),
        Err(CoreError::UnknownThread(_))
    ));
    assert!(matches!(
        core.binding_history(&t, &old, Some(&before), 2),
        Err(CoreError::UnknownThread(_))
    ));
}

fn sized_body(core: &Core, thread: &ThreadId, item: &str, bytes: usize) {
    let body = noli_ui_api::TimelineBody::Bash {
        command: "sized".into(),
        output: String::new(),
        exit_code: None,
    };
    let overhead = serde_json::to_string(&body).unwrap().len();
    let noli_ui_api::TimelineBody::Bash {
        command, exit_code, ..
    } = body
    else {
        unreachable!()
    };
    let payload_bytes = bytes - overhead;
    let mut output = "é".repeat(payload_bytes / 2);
    if !payload_bytes.is_multiple_of(2) {
        output.push('x');
    }
    let body = noli_ui_api::TimelineBody::Bash {
        command,
        output,
        exit_code,
    };
    let body = serde_json::to_string(&body).unwrap();
    assert_eq!(body.len(), bytes);
    core.conn()
        .execute(
            "UPDATE timeline SET body = ?3 WHERE thread_id = ?1 AND item_id = ?2",
            rusqlite::params![thread.as_str(), item, body],
        )
        .unwrap();
}

#[test]
fn history_byte_boundary_and_oversized_item_keep_every_older_item_reachable() {
    const BUDGET: usize = 30 << 20;
    let (core, project) = setup();
    let t = thread(&core, &project, "bytes");
    items(&core, &t, 4);
    let expected = ids(&core.snapshot(&t).unwrap().1);
    for id in &expected {
        sized_body(&core, &t, id, BUDGET / 2 - 1024);
    }
    let (_, newest, before, _) = core.snapshot(&t).unwrap();
    assert_eq!(
        ids(&newest),
        expected[2..],
        "exact byte boundary includes both items"
    );
    let (older, next) = core.history(&t, &before.unwrap(), 500).unwrap();
    assert_eq!(ids(&older), expected[..2]);
    assert_eq!(next, None);
    sized_body(&core, &t, &expected[2], BUDGET / 2 - 1024 + 1);
    let (_, newest, mut before, _) = core.snapshot(&t).unwrap();
    assert_eq!(
        ids(&newest),
        expected[3..],
        "one byte beyond boundary defers the whole older item"
    );
    let mut seen = ids(&newest);
    while let Some(cursor) = before {
        let (page, next) = core.history(&t, &cursor, 500).unwrap();
        let mut prefix = ids(&page);
        prefix.extend(seen);
        seen = prefix;
        before = next;
    }
    assert_eq!(seen, expected);
    sized_body(&core, &t, &expected[3], BUDGET + 1);
    let (_, newest, before, _) = core.snapshot(&t).unwrap();
    assert_eq!(
        ids(&newest),
        expected[3..],
        "an oversized newest item is still returned intact"
    );
    let noli_ui_api::TimelineBody::Bash { output, .. } = &newest[0].body else {
        panic!("bash item")
    };
    assert!(output.len() > BUDGET - 1024);
    let (older, next) = core.history(&t, &before.unwrap(), 1).unwrap();
    assert_eq!(ids(&older), expected[2..3]);
    let (oldest, next) = core.history(&t, &next.unwrap(), 500).unwrap();
    assert_eq!(ids(&oldest), expected[..2]);
    assert_eq!(next, None);
}

#[test]
fn snapshot_consistency_during_concurrent_binding_item_and_summary_commits() {
    use std::sync::{Arc, Barrier};
    let (core, project) = setup();
    let t = thread(&core, &project, "consistent");
    let core = Arc::new(core);
    let publish = |core: &Core, generation: usize| {
        let binding = BindingId::new(format!("consistent-{generation}"));
        core.decide(
            &t,
            &[
                DecidedEvent::ThreadRenamed {
                    title: generation.to_string(),
                },
                DecidedEvent::BindingActivated {
                    binding_id: binding.clone(),
                    session: NativeSessionId::new(format!("session-{generation}")),
                    handle: ResumeHandle(serde_json::json!({})),
                    parent: None,
                    branched_from: None,
                },
                DecidedEvent::AttachmentAdded {
                    binding_id: binding,
                    attachment_id: generation.to_string(),
                    name: generation.to_string(),
                    size: generation as u64,
                    caption: None,
                },
            ],
        )
        .unwrap();
    };
    publish(&core, 0);
    let barrier = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for generation in 1..=100 {
                barrier.wait();
                publish(&core, generation);
                barrier.wait();
            }
        });
        for generation in 1..=100 {
            barrier.wait();
            let (summary, page, before, head) = core.snapshot(&t).unwrap();
            let observed: usize = summary.title.parse().unwrap();
            assert!(observed == generation || observed == generation - 1);
            assert_eq!(summary.binding_id, Some(format!("consistent-{observed}")));
            assert_eq!(ids(&page), [format!("attachment:{observed}")]);
            assert_eq!(page[0].binding_id, format!("consistent-{observed}"));
            assert_eq!(
                summary.revision, head,
                "the journal head belongs to the same commit as summary/items"
            );
            assert_eq!(before, None);
            barrier.wait();
        }
    });
}

#[test]
fn snapshot_does_not_decode_the_older_lookahead_item() {
    let (core, project) = setup();
    let t = thread(&core, &project, "lookahead");
    items(&core, &t, MAX_HISTORY_PAGE as usize + 1);
    let oldest = format!("entry:b-{t}:e0");
    // An unreadable older body must not prevent opening the valid newest page.
    core.conn()
        .execute(
            "UPDATE timeline SET body = ?3 WHERE thread_id = ?1 AND item_id = ?2",
            rusqlite::params![t.as_str(), oldest, r#"{"kind":"unsupported"}"#],
        )
        .unwrap();
    let (_, page, before, _) = core.snapshot(&t).unwrap();
    assert_eq!(
        commands(&page),
        (1..=MAX_HISTORY_PAGE)
            .map(|i| format!("cmd {i}"))
            .collect::<Vec<_>>()
    );
    assert!(
        core.history(&t, &before.unwrap(), 1).is_err(),
        "the error is surfaced when the older row is requested"
    );
}

#[test]
fn unbound_thread_is_empty_and_lost_binding_remains_fully_browsable() {
    let (core, project) = setup();
    let t = thread(&core, &project, "lost");
    let (summary, page, before, head) = core.snapshot(&t).unwrap();
    assert_eq!(summary.binding_id, None);
    assert_eq!((page, before, head), (vec![], None, core.head().unwrap()));
    items(&core, &t, 3);
    let expected = core.snapshot(&t).unwrap().1;
    let binding = BindingId::new(format!("b-{t}"));
    core.decide(
        &t,
        &[DecidedEvent::BindingLost {
            binding_id: binding.clone(),
            detail: None,
        }],
    )
    .unwrap();
    let (summary, page, before, _) = core.snapshot(&t).unwrap();
    assert_eq!(summary.binding_id.as_deref(), Some(binding.as_str()));
    assert_eq!(page, expected);
    assert_eq!(before, None);
    let (newest, cursor) = core.binding_history(&t, &binding, None, 1).unwrap();
    assert_eq!(newest, expected[2..]);
    let (older, cursor) = core.history(&t, &cursor.unwrap(), 2).unwrap();
    assert_eq!(older, expected[..2]);
    assert_eq!(cursor, None);
}

/// A watch wake is the agent's input, not the human's. Its prompt row keeps the
/// typed origin through the native echo and a replay, shows the watch status
/// instead of the agent's envelope, and never restores an older human request.
/// A human prompt with the same bytes stays a plain user prompt.
#[test]
fn watch_wake_prompts_keep_their_origin_and_never_become_human_turns() {
    let (core, project) = setup();
    let thread = thread(&core, &project, "watch-wake");
    let binding = BindingId::new("wake-binding");
    core.decide(&thread, &[DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new("wake-session"),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    }]).unwrap();
    let envelope = r#"[{"author_role":"system","class":"ci_state","count":1,"event_id":10,"watch_id":"watch"}]"#;
    let origin = noli_ui_api::TurnOrigin::ForgeWatch { wake_id: "wake-1".into(), events: vec![noli_ui_api::WatchWakeEvent {
        watch_id: "watch".into(), event_id: 10, class: noli_ui_api::EventClass::CiState, count: 1,
        summary: Some("Pipeline 46722176260: queued".into()), link: Some("https://github.com/o/r/actions/runs/46722176260".into()),
    }] };
    let entry = |id: &str, content: EntryContent| ObservedEvent {
        binding_id: binding.clone(), generation: None,
        event: AgentEvent::HistoryAppended { entry: HistoryEntry { id: NativeEntryId::new(id), parent: None, timestamp_ms: None, content } },
    };
    let reply = |text: &str| EntryContent::AssistantMessage {
        blocks: vec![noli_protocol::ContentBlock::Text { text: text.into() }], model: None, response_id: None, stop: None, error: None, usage: None,
    };
    for (turn, context_source, origin) in [("human", None, None), ("wake", Some(String::new()), Some(origin.clone()))] {
        core.decide(&thread, &[DecidedEvent::TurnSubmitted {
            turn_id: noli_protocol::TurnId::new(turn), binding_id: binding.clone(), text: envelope.into(),
            images: Vec::new(), delivery: noli_ui_api::PromptDelivery::Prompt, context_source, origin,
        }]).unwrap();
        core.record_observed(&thread, &[
            entry(&format!("u-{turn}"), EntryContent::UserMessage { text: envelope.into(), images: 0 }),
            entry(&format!("a-{turn}"), reply(turn)),
        ]).unwrap();
    }
    let (_, items, _, _) = core.snapshot(&thread).unwrap();
    assert_eq!(ids(&items), ["turn:human", "entry:wake-binding:a-human", "turn:wake", "entry:wake-binding:a-wake"], "each echo joins its prompt row; no second user row");
    let prompts: Vec<_> = items.iter().filter_map(|item| match &item.body {
        noli_ui_api::TimelineBody::Prompt { text, origin, .. } => Some((item.entry_id.clone(), text.clone(), origin.clone())),
        _ => None,
    }).collect();
    let status = "Forge watch: Pipeline 46722176260: queued";
    assert_eq!(prompts, [
        (Some("u-human".to_owned()), envelope.to_owned(), None),
        (Some("u-wake".to_owned()), status.to_owned(), Some(origin)),
    ], "history shows the wake's status, never the envelope the agent received");
    core.rebuild_projections().unwrap();
    assert_eq!(core.snapshot(&thread).unwrap().1, items, "the origin is durable across replay");
    let (history, _) = core.binding_history(&thread, &binding, None, 10).unwrap();
    assert_eq!(history, items, "referenced history reads the same rows");
    let marks = core.turn_marks(&thread, Some(binding.as_str()), &format!("{}:~", i64::MAX)).unwrap();
    assert_eq!(marks.into_iter().map(|mark| mark.preview).collect::<Vec<_>>(), [envelope, status]);
    let directive = core.latest_user_directive(&thread, &binding).unwrap();
    assert!(directive.as_ref().is_none_or(|(turn, text)| turn == "wake" && text.is_empty()), "a wake never restores the human request: {directive:?}");
}
