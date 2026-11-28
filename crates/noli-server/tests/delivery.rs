//! Bounded delivery through the real server and the Rust client connection:
//! a bursty agent, folding of unsent live events, a stream that stops
//! reading, overflow and resume. The pool's per-consumer outbox is covered
//! by `noli-client`'s `delivery` tests.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod support;

use std::sync::Arc;
use std::time::Duration;

use noli_adapter_fake::FakeAgent;
use noli_client::{ClientInfo, ConnectOptions, LocalSocket, Machine, ServerConnection, StreamEvent};
use noli_protocol::{
    Agent, AgentEvent, ContentBlock, DeltaKind, EntryContent, HistoryEntry, MessageRole,
    NativeEntryId, NativeMessageId, NativeToolCallId, Operation, TurnEnd,
};
use noli_server::paths::ServerPaths;
use noli_server::runtime::AgentFactory;
use noli_server::{Config, Running};
use noli_ui_api::{
    ApprovalMode, AssistantBlock, LiveEvent, ProjectSource, PromptDelivery, StreamItem, StreamRequest,
    ThreadItem, ThreadSettings, TimelineBody, UiCommand, UiCommandResult,
};
use noli_wire::Limits;

const WAIT: Duration = Duration::from_secs(30);

struct Fixture {
    _dir: tempfile::TempDir,
    running: Option<Running>,
    agent: Arc<FakeAgent>,
    conn: ServerConnection,
    folder: String,
}

async fn fixture(limits: Limits) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let paths = ServerPaths::new(dir.path().join("srv"), dir.path().join("data"));
    support::managed_selection(&paths.data);
    let agent = Arc::new(FakeAgent::new());
    let shared = Arc::clone(&agent);
    let factory: AgentFactory = Arc::new(move |_| Arc::clone(&shared) as Arc<dyn Agent>);
    let running = noli_server::start(Config {
        paths: paths.clone(),
        secret_store: noli_ui_api::SecretStoreKind::File,
        limits,
        agent: Some(factory),
    })
    .await
    .unwrap();
    let mut options = ConnectOptions::new(ClientInfo { name: "test".into(), version: "0".into(), device: "here".into(), kind: None });
    options.stream_window = 32;
    let conn = ServerConnection::start(
        Machine::this_device(),
        Arc::new(LocalSocket::connect_only(paths.socket())),
        options,
    );
    Fixture {
        folder: dir.path().join("project").to_string_lossy().into_owned(),
        _dir: dir,
        running: Some(running),
        agent,
        conn,
    }
}

impl Fixture {
    async fn thread(&self) -> String {
        let result = self
            .conn
            .call(
                UiCommand::ProjectsAdd {
                    source: ProjectSource::LocalFolder { path: self.folder.clone(), create: true },
                    settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None },
                },
                None,
            )
            .await
            .unwrap();
        let UiCommandResult::ProjectsAdd(added) = result else { panic!("{result:?}") };
        let thread = added.thread.unwrap().id;
        // Starts the fake agent's session.
        self.conn
            .call(UiCommand::TurnsSend { thread_id: thread.clone(), turn_id: uuid::Uuid::now_v7().to_string(), text: "go".into(), images: vec![], delivery: PromptDelivery::Prompt, context_source: None }, None)
            .await
            .unwrap();
        // turns.send acknowledges durable acceptance, not native startup. Do
        // not inject the burst until the session's event receiver is attached
        // and the initial prompt has reached the fake adapter.
        tokio::time::timeout(WAIT, async {
            while !self.agent.received().iter().any(|operation| matches!(operation, Operation::Send { .. })) {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        thread
    }

    async fn stop(mut self) {
        self.conn.shutdown().await;
        let running = self.running.take().unwrap();
        running.shutdown();
        running.wait().await.unwrap();
    }
}

/// Deterministic text: no JSON-special characters are avoided on purpose.
fn chunk(i: usize) -> String {
    format!("{i:05}:\"q\\\n\t é😀 ")
}

/// Emits one message of `deltas` chunks, a cumulative tool output growing
/// to `tool_bytes`, and their durable history entries. Returns the exact
/// final assistant text and tool output.
fn burst(agent: &FakeAgent, deltas: usize, tool_updates: usize, tool_bytes: usize) -> (String, String) {
    let message = NativeMessageId::new("m1");
    let call = NativeToolCallId::new("c1");
    agent.push_event(AgentEvent::TurnStarted { turn: None });
    agent.push_event(AgentEvent::MessageStarted { message: message.clone(), role: MessageRole::Assistant });
    let mut text = String::new();
    for i in 0..deltas {
        let piece = chunk(i);
        text.push_str(&piece);
        agent.push_event(AgentEvent::MessageDelta { message: message.clone(), block: 0, kind: DeltaKind::Text, text: piece });
    }
    agent.push_event(AgentEvent::MessageCompleted { message: message.clone() });
    agent.push_event(AgentEvent::ToolStarted { call: call.clone(), name: "bash".into(), arguments: serde_json::Value::Null, intent: None });
    let full: String = (0..tool_bytes).map(|i| if i % 97 == 0 { '"' } else { 'x' }).collect();
    for u in 1..=tool_updates {
        agent.push_event(AgentEvent::ToolUpdated { call: call.clone(), output: full[..tool_bytes * u / tool_updates].to_owned() });
    }
    agent.push_event(AgentEvent::ToolCompleted { call: call.clone(), is_error: false, interruption: None });
    agent.push_event(AgentEvent::HistoryAppended { entry: HistoryEntry {
        id: NativeEntryId::new("e1"), parent: None, timestamp_ms: None,
        content: EntryContent::AssistantMessage { blocks: vec![ContentBlock::Text { text: text.clone() }], model: None, response_id: None, stop: None, error: None, usage: None },
    } });
    agent.push_event(AgentEvent::HistoryAppended { entry: HistoryEntry {
        id: NativeEntryId::new("e2"), parent: Some(NativeEntryId::new("e1")), timestamp_ms: None,
        content: EntryContent::ToolResult { call, tool: "bash".into(), text: full.clone(), is_error: false, images: 0, interruption: None },
    } });
    agent.push_event(AgentEvent::TurnEnded { turn: None, end: TurnEnd::Completed, error: None });
    (text, full)
}

/// What a consumer applying events would show.
#[derive(Default, Debug)]
struct View {
    draft: String,
    tool_live: String,
    assistant: Option<String>,
    tool_result: Option<String>,
    overflows: usize,
    items: usize,
}

impl View {
    fn apply(&mut self, event: StreamEvent) {
        let StreamEvent::Items { items } = event else { return };
        for item in items {
            self.items += 1;
            let StreamItem::Thread(item) = item else { continue };
            match item {
                ThreadItem::LiveState { .. } => {
                    // A resumed stream restarts live state: drafts restart.
                    self.overflows += 1;
                    self.draft.clear();
                }
                ThreadItem::Live { event: LiveEvent::StreamStarted { .. } } => self.draft.clear(),
                ThreadItem::Live { event: LiveEvent::StreamDelta { text, .. } } => self.draft.push_str(&text),
                ThreadItem::Live { event: LiveEvent::ToolOutput { output, .. } } => self.tool_live = output,
                ThreadItem::Timeline { item, .. } => match item.body {
                    TimelineBody::Assistant { blocks, .. } => {
                        self.assistant = Some(blocks.into_iter().filter_map(|block| match block {
                            AssistantBlock::Text { text } => Some(text),
                            _ => None,
                        }).collect());
                    }
                    TimelineBody::ToolResult { text, .. } => self.tool_result = Some(text),
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_burst_folds_on_the_wire_and_arrives_exactly() {
    let f = fixture(Limits::DEFAULT).await;
    let thread = f.thread().await;
    let handle = f.conn.open(StreamRequest::Thread { thread_id: thread, after: None });
    let mut view = View::default();
    // Let the snapshot arrive, then hold the consumer while the burst runs.
    while view.items == 0 {
        view.apply(tokio::time::timeout(WAIT, handle.next()).await.unwrap().unwrap());
    }
    let (text, tool) = burst(&f.agent, 3000, 300, 200_000);
    tokio::time::sleep(Duration::from_millis(300)).await;
    while view.tool_result.is_none() || view.assistant.is_none() {
        view.apply(tokio::time::timeout(WAIT, handle.next()).await.unwrap().unwrap());
    }
    assert_eq!(view.assistant.as_deref(), Some(text.as_str()));
    assert_eq!(view.tool_result.as_deref(), Some(tool.as_str()));
    // While nothing was read, unsent deltas and outputs folded: unfolded,
    // the 3300 live events alone would be at least that many items.
    assert!(view.items < 3300, "{} items for 3300 live events", view.items);
    if view.overflows == 0 {
        assert_eq!(view.draft, text, "without a resume, the live draft is the exact text");
    }
    handle.close();
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn overflow_resumes_with_exact_durable_state() {
    // A tiny server buffer: a consumer that stops reading overflows it.
    let f = fixture(Limits { stream_buffer_items: 4, stream_buffer_bytes: 4096, ..Limits::DEFAULT }).await;
    let thread = f.thread().await;
    let handle = f.conn.open(StreamRequest::Thread { thread_id: thread, after: None });
    let mut view = View::default();
    while view.items == 0 {
        view.apply(tokio::time::timeout(WAIT, handle.next()).await.unwrap().unwrap());
    }
    // Interleave events that cannot fold so the buffer must overflow.
    let message = NativeMessageId::new("m0");
    for i in 0..200 {
        f.agent.push_event(AgentEvent::MessageDelta { message: message.clone(), block: i % 2, kind: DeltaKind::Text, text: chunk(i as usize) });
    }
    let (text, tool) = burst(&f.agent, 500, 50, 50_000);
    tokio::time::sleep(Duration::from_millis(300)).await;
    while view.tool_result.is_none() || view.assistant.is_none() {
        view.apply(tokio::time::timeout(WAIT, handle.next()).await.unwrap().unwrap());
    }
    assert!(view.overflows > 0, "the stream overflowed and resumed");
    assert_eq!(view.assistant.as_deref(), Some(text.as_str()));
    assert_eq!(view.tool_result.as_deref(), Some(tool.as_str()));
    handle.close();
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frozen_stream_does_not_hold_back_another_and_recovers_exactly() {
    let f = fixture(Limits::DEFAULT).await;
    let thread = f.thread().await;
    let request = StreamRequest::Thread { thread_id: thread, after: None };
    let frozen = f.conn.open(request.clone());
    let live = f.conn.open(request);
    let (text, tool) = burst(&f.agent, 6000, 400, 1 << 20);
    // One stream is read to the end while the other is never read.
    let mut view = View::default();
    while view.tool_result.is_none() || view.assistant.is_none() {
        view.apply(tokio::time::timeout(WAIT, live.next()).await.unwrap().unwrap());
    }
    assert_eq!(view.assistant.as_deref(), Some(text.as_str()));
    assert_eq!(view.tool_result.as_deref(), Some(tool.as_str()));
    // The frozen stream thaws: whatever it held or missed, it reaches the
    // same exact durable state (by replay, or overflow and resume).
    let mut thawed = View::default();
    while thawed.tool_result.is_none() || thawed.assistant.is_none() {
        thawed.apply(tokio::time::timeout(WAIT, frozen.next()).await.unwrap().unwrap());
    }
    assert_eq!(thawed.assistant.as_deref(), Some(text.as_str()));
    assert_eq!(thawed.tool_result.as_deref(), Some(tool.as_str()));
    frozen.close();
    live.close();
    f.stop().await;
}
