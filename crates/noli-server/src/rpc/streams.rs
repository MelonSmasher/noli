//! Open streams: credit, bounded buffers, overflow, and stream dispatch
//! (`terminal` is in `terminal_stream`).
//!
//! Durable streams (`shell`, `thread`) pull journal entries by position
//! (from the hub's ring, or SQLite for older ones) only while their buffer
//! has room, so the journal itself is their backlog and a slow client costs
//! no memory. What can't be pulled again is a thread's live events: a
//! thread stream whose buffer of those exceeds the limits ends with
//! `overflow` at the last position it delivered, and the client reopens it
//! from there (getting the whole live state back first).
//!
//! Latest-state streams keep at most one pending item: a newer state
//! replaces an unsent one.
//!
//! Every stream subscribes to the hub before it reads its first state, so
//! nothing that happens in between is lost.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use noli_core::{Cursor, JournalEntry, ThreadId};
use noli_ui_api::{
    ErrorClass, Fold, LiveEvent, Retry, ShellItem, SnapshotReason, StreamItem, StreamRequest,
    ThreadItem, UiError,
};
use noli_wire::{RequestId, ServerMessage, StreamEnd};
use tokio::sync::{Notify, broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use super::Shared;
use super::connection::Registry;
use super::requests::error;
use crate::hub::{HubEvent, Selection, Subscription};

/// Most items in one `items` frame, and roughly most bytes. A position's
/// items always go in one frame, so a frame can exceed these.
const FRAME_ITEMS: usize = 256;
const FRAME_BYTES: usize = 1 << 20;
/// Journal entries read at once.
const PULL_BATCH: usize = 512;
/// How often an open workspace stream re-reads changes made outside Noli.
const WORKSPACE_POLL: Duration = Duration::from_secs(10);
/// Re-reads of a workspace are at least this far apart.
const WORKSPACE_DEBOUNCE: Duration = Duration::from_millis(750);
/// Consecutive workspace reads ending in `workspace_observation_changed`
/// (each already retried inside the server) that end the stream. Fewer keep
/// the last published state and re-read after a backoff.
pub(crate) const WORKSPACE_CONFLICTS: u32 = 3;
/// Delay before re-reading after the first such read; doubled for each next one.
const WORKSPACE_CONFLICT_BACKOFF: Duration = Duration::from_secs(1);

/// Frames a stream may still send.
#[derive(Debug, Default)]
pub(crate) struct Credit {
    frames: AtomicU64,
    pub(super) granted: Notify,
}

impl Credit {
    pub fn new(frames: u32) -> Self {
        Self {
            frames: AtomicU64::new(u64::from(frames)),
            granted: Notify::new(),
        }
    }

    pub fn grant(&self, frames: u32) {
        self.frames.fetch_add(u64::from(frames), Ordering::AcqRel);
        self.granted.notify_one();
    }

    pub(super) fn available(&self) -> bool {
        self.frames.load(Ordering::Acquire) > 0
    }

    pub(super) fn take(&self) {
        self.frames.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What a stream task needs from its connection.
#[derive(Debug, Clone)]
pub(crate) struct StreamCtx {
    pub shared: Arc<Shared>,
    pub id: RequestId,
    pub token: u64,
    pub out: mpsc::Sender<String>,
    pub credit: Arc<Credit>,
    pub cancel: CancellationToken,
    pub registry: Arc<Registry>,
    pub session_id: String,
    /// What this connection negotiated: items it can't decode are
    /// projected (`noli_wire::features::Projection`).
    pub projection: noli_wire::features::Projection,
}

/// Why a stream stopped early.
pub(super) enum Stop {
    /// The connection is gone; nothing more can be sent.
    Closed,
    End(StreamEnd),
}

/// Runs a stream until it ends, then sends its `end` (if the connection is
/// still there).
pub(crate) async fn run(ctx: StreamCtx, request: StreamRequest) {
    let result = match request {
        StreamRequest::Shell { after } => durable(&ctx, Selection::Shell, after).await,
        StreamRequest::Thread { thread_id, after } => {
            durable(&ctx, Selection::Thread(ThreadId::new(thread_id)), after).await
        }
        StreamRequest::Server => latest(&ctx, Latest::Server).await,
        StreamRequest::Gateway {} => gateway(&ctx).await,
        StreamRequest::Settings => latest(&ctx, Latest::Settings).await,
        StreamRequest::Preferences => latest(&ctx, Latest::Preferences).await,
        StreamRequest::Workspace { thread_id } => latest(&ctx, Latest::Workspace(ThreadId::new(thread_id))).await,
        StreamRequest::Access => latest(&ctx, Latest::Access).await,
        StreamRequest::Terminal { terminal_id, after } => {
            super::terminal_stream::run(&ctx, &terminal_id, after).await
        }
    };
    ctx.registry.remove(ctx.id, ctx.token);
    if let Stop::End(end) = result {
        send_end(&ctx.out, ctx.id, end).await;
    }
}

pub(crate) async fn send_end(out: &mpsc::Sender<String>, id: RequestId, end: StreamEnd) {
    match noli_wire::encode(&ServerMessage::End { id, end }) {
        Ok(text) => {
            let _ = out.send(text).await;
        }
        Err(e) => tracing::error!(error = %e, "stream end could not be encoded"),
    }
}

pub(super) fn failed(error: UiError) -> Stop {
    Stop::End(StreamEnd::Failed { error })
}

// -- Buffer ------------------------------------------------------------------

/// One buffered item. A live event stays decoded until it is sent, so a
/// later text delta, cumulative edit start or tool output can fold into it.
struct Buffered {
    position: Option<Cursor>,
    /// The encoding of a non-live item.
    json: String,
    live: Option<LiveEvent>,
    /// Encoded size; exact for live events after folding, since
    /// [`Fold::Merged`] reports the changed serialized bytes.
    bytes: usize,
}

impl Buffered {
    fn encoded(self) -> Result<String, Stop> {
        match self.live {
            Some(event) => encode(&StreamItem::Thread(ThreadItem::Live { event })),
            None => Ok(self.json),
        }
    }
}

fn encode(item: &StreamItem) -> Result<String, Stop> {
    noli_wire::encode(item).map_err(|e| {
        failed(error(
            ErrorClass::Internal,
            "stream.encode",
            e.to_string(),
            "",
            Retry::Never,
        ))
    })
}

/// Items encoded and waiting for credit.
struct Buffer {
    items: VecDeque<Buffered>,
    /// Sum of the items' encoded sizes.
    bytes: usize,
    item_limit: usize,
    byte_limit: usize,
    /// The highest position sent so far.
    delivered: Cursor,
}

impl Buffer {
    fn new(ctx: &StreamCtx, delivered: Cursor) -> Self {
        let limits = &ctx.shared.limits;
        Self {
            items: VecDeque::new(),
            bytes: 0,
            item_limit: usize::try_from(limits.stream_buffer_items).unwrap_or(usize::MAX),
            byte_limit: usize::try_from(limits.stream_buffer_bytes).unwrap_or(usize::MAX),
            delivered,
        }
    }

    fn push(&mut self, position: Option<Cursor>, item: &StreamItem) -> Result<(), Stop> {
        let json = encode(item)?;
        self.push_encoded(position, json);
        Ok(())
    }

    fn push_encoded(&mut self, position: Option<Cursor>, json: String) {
        self.bytes += json.len();
        self.items.push_back(Buffered {
            position,
            bytes: json.len(),
            json,
            live: None,
        });
    }

    /// Buffers a live event, folding it into unsent ones where that gives
    /// the client exactly the same state ([`LiveEvent::fold_into`]).
    fn push_live(&mut self, event: LiveEvent) -> Result<(), Stop> {
        let pending = self.items.iter_mut().map(|item| item.live.as_mut());
        match event.fold_into(pending) {
            Fold::Merged {
                back,
                removed,
                added,
            } => {
                let index = self.items.len() - 1 - back;
                if let Some(item) = self.items.get_mut(index) {
                    item.bytes = item.bytes - removed + added;
                }
                self.bytes = self.bytes - removed + added;
            }
            Fold::Kept(event) => {
                let item = StreamItem::Thread(ThreadItem::Live { event });
                let bytes = encode(&item)?.len();
                self.bytes += bytes;
                let StreamItem::Thread(ThreadItem::Live { event }) = item else {
                    return Ok(());
                };
                self.items.push_back(Buffered {
                    position: None,
                    json: String::new(),
                    live: Some(event),
                    bytes,
                });
            }
        }
        Ok(())
    }

    /// Items that may still be pulled from the journal.
    fn room(&self) -> usize {
        if self.bytes >= self.byte_limit {
            0
        } else {
            self.item_limit.saturating_sub(self.items.len())
        }
    }

    fn over(&self) -> bool {
        self.items.len() > self.item_limit || self.bytes > self.byte_limit
    }

    /// Sends frames while there is credit.
    async fn flush(&mut self, ctx: &StreamCtx) -> Result<(), Stop> {
        while !self.items.is_empty() && ctx.credit.available() {
            let mut joined = String::new();
            let mut count = 0;
            let mut highest = None;
            while let Some(first) = self.items.front() {
                let group = first.position;
                if count > 0
                    && (count >= FRAME_ITEMS || joined.len() >= FRAME_BYTES)
                    && (group.is_none() || group != highest)
                {
                    break;
                }
                // Every item of one position goes into this frame.
                let group_start_count = count;
                while let Some(item) = self.items.front() {
                    if count > group_start_count && (item.position != group || group.is_none()) {
                        break;
                    }
                    let Some(item) = self.items.pop_front() else {
                        break;
                    };
                    self.bytes -= item.bytes;
                    let json = item.encoded()?;
                    if count > 0 {
                        joined.push(',');
                    }
                    joined.push_str(&json);
                    count += 1;
                    if group.is_none() {
                        break;
                    }
                }
                if group.is_some() {
                    highest = group;
                }
            }
            let frame = format!(r#"{{"type":"items","id":{},"items":[{joined}]}}"#, ctx.id.0);
            tokio::select! {
                sent = ctx.out.send(frame) => sent.map_err(|_| Stop::Closed)?,
                () = ctx.cancel.cancelled() => return Err(Stop::End(StreamEnd::Cancelled)),
            }
            ctx.credit.take();
            if let Some(position) = highest {
                self.delivered = self.delivered.max(position);
            }
        }
        Ok(())
    }
}

// -- Durable streams ---------------------------------------------------------

async fn durable(ctx: &StreamCtx, selection: Selection, after: Option<Cursor>) -> Stop {
    match durable_inner(ctx, &selection, after).await {
        Ok(never) => match never {},
        Err(stop) => stop,
    }
}

enum Never {}

fn storage(e: impl std::fmt::Display) -> Stop {
    failed(error(
        ErrorClass::Storage,
        "stream.storage",
        format!("The stream could not be read: {e}"),
        "",
        Retry::Reconnect,
    ))
}

/// Guard all reads involved in rendering (including runtime overlays). A
/// tombstone committed between those reads is an authoritative removal,
/// not a storage failure that should terminate a healthy shell stream.
fn read_thread<T>(
    core: &noli_core::Core,
    id: &ThreadId,
    read: impl FnOnce() -> crate::runtime::Result<T>,
) -> Result<Option<T>, Stop> {
    if core.thread_deleted(id).map_err(storage)? {
        return Ok(None);
    }
    match read() {
        Ok(value) => Ok(Some(value)),
        Err(crate::runtime::Failure::Core(noli_core::CoreError::UnknownThread(_)))
            if core.thread_deleted(id).map_err(storage)? => Ok(None),
        Err(e) => Err(failed(e.to_ui(""))),
    }
}

fn deleted_item(selection: &Selection, id: &ThreadId, position: Cursor) -> StreamItem {
    match selection {
        Selection::Shell => StreamItem::Shell(ShellItem::ThreadDeleted {
            position, thread_id: id.to_string(),
        }),
        Selection::Thread(_) => StreamItem::Thread(ThreadItem::Deleted { position, reason: None }),
    }
}

async fn durable_inner(
    ctx: &StreamCtx,
    selection: &Selection,
    after: Option<Cursor>,
) -> Result<Never, Stop> {
    let shared = &ctx.shared;
    // Subscribe first: nothing between the snapshot and the first change
    // is lost. Only this selection's commits (and live events) arrive.
    let mut events = match selection {
        Selection::Shell => shared.hub.subscribe_shell(),
        Selection::Thread(id) => shared.hub.subscribe_thread(id.as_str()),
    };
    let thread = match selection {
        Selection::Thread(id) => {
            // A reopened tombstoned thread is still a valid subscription:
            // deliver Deleted below regardless of its replay cursor.
            read_thread(&shared.core, id, || shared.runtime.summary(id.as_str()))?;
            Some(id.clone())
        }
        Selection::Shell => None,
    };
    let head = shared.hub.current_head();
    let floor = shared.core.journal_floor().map_err(storage)?;
    let deleted = match selection {
        Selection::Thread(id) => shared.core.thread_deleted(id).map_err(storage)?,
        Selection::Shell => false,
    };
    let reason = match after {
        None => Some(SnapshotReason::Initial),
        Some(c) if c > head => Some(SnapshotReason::Ahead),
        Some(c) if c < floor => Some(SnapshotReason::Pruned),
        Some(c) => {
            let pending = shared
                .core
                .count_after(c, selection.filter())
                .map_err(storage)?;
            (pending > u64::from(shared.limits.max_replay_items)).then_some(SnapshotReason::TooMany)
        }
    };
    let mut buffer = Buffer::new(ctx, after.unwrap_or_default());
    let mut cursor;
    let mut synced = false;
    if thread.is_some() && deleted {
        cursor = head;
        buffer.push(Some(head), &StreamItem::Thread(ThreadItem::Deleted {
            position: head,
            reason: Some(reason.unwrap_or(SnapshotReason::Initial)),
        }))?;
        push_synced(&mut buffer, true, head)?;
        synced = true;
    } else {
        match reason {
        Some(reason) => {
            cursor = tokio::select! {
                result = snapshot(ctx, selection, reason, &mut buffer) => result?,
                () = ctx.cancel.cancelled() => return Err(Stop::End(StreamEnd::Cancelled)),
            };
            push_synced(&mut buffer, thread.is_some(), cursor)?;
            synced = true;
        }
        None => {
            cursor = after.unwrap_or_default();
            if let Some(id) = &thread {
                let live = shared.runtime.live(id.as_str());
                buffer.push(None, &StreamItem::Thread(ThreadItem::LiveState { live }))?;
            }
        }
    }
    }
    // Pull up to this position; later entries wait for their announcement,
    // so live events and changes keep their order. Every matching entry
    // above `target` is still announced on `events`.
    let mut target = head;
    loop {
        buffer.flush(ctx).await?;
        if cursor < target && buffer.room() > 0 {
            if cursor < shared.core.journal_floor().map_err(storage)? {
                // Pruned under a slow stream: resume through a snapshot.
                return Err(Stop::End(StreamEnd::Overflow {
                    position: buffer.delivered,
                }));
            }
            let room = buffer.room();
            cursor = pull(ctx, selection, cursor, target, room, &mut buffer)?;
            continue;
        }
        if !synced && cursor >= target {
            push_synced(&mut buffer, thread.is_some(), target)?;
            synced = true;
            continue;
        }
        tokio::select! {
            () = ctx.cancel.cancelled() => return Err(Stop::End(StreamEnd::Cancelled)),
            () = ctx.credit.granted.notified() => {}
            event = events.recv() => {
            #[cfg(test)]
            shared.hub.probe.wakeups[usize::from(thread.is_some())].fetch_add(1, Ordering::Relaxed);
            match event {
                Ok(HubEvent::Head { before, head }) => {
                    // Nothing in (target, before] matches: any match there
                    // was announced, and so taken, before this. A caught-up
                    // stream skips it instead of reading past it.
                    if cursor >= target {
                        cursor = cursor.max(before);
                    }
                    target = target.max(head);
                }
                Ok(HubEvent::Live(event)) => {
                    let event = match (&*event, &thread) {
                        // An older client replaces the whole roster on every
                        // roster event; give it the current one. Without a
                        // session there is none: it keeps what it has.
                        (LiveEvent::SubagentsChanged { .. }, Some(id)) if !ctx.projection.roster_deltas() => {
                            let Some(agents) = shared.runtime.subagents(id.as_str()) else { continue };
                            LiveEvent::Subagents { agents }
                        }
                        _ => Arc::unwrap_or_clone(event),
                    };
                    if !ctx.projection.live(&event) {
                        continue;
                    }
                    buffer.push_live(event)?;
                    // Live events are the only items that can't wait in
                    // the journal: past the limits, the client resumes
                    // from what it has.
                    if buffer.over() {
                        return Err(Stop::End(StreamEnd::Overflow {
                            position: buffer.delivered,
                        }));
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    target = target.max(shared.hub.current_head());
                    if let Some(id) = &thread {
                        let live = shared.runtime.live(id.as_str());
                        buffer.push(None, &StreamItem::Thread(ThreadItem::LiveState { live }))?;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return Err(Stop::Closed),
            }},
        }
    }
}

fn push_synced(buffer: &mut Buffer, thread: bool, position: Cursor) -> Result<(), Stop> {
    let item = if thread {
        StreamItem::Thread(ThreadItem::Synced { position })
    } else {
        StreamItem::Shell(ShellItem::Synced { position })
    };
    buffer.push(Some(position), &item)
}

/// Buffers a snapshot and returns its position. Thread reads and encoding
/// execute off-worker; the event subscription precedes their committed cut.
async fn snapshot(
    ctx: &StreamCtx,
    selection: &Selection,
    reason: SnapshotReason,
    buffer: &mut Buffer,
) -> Result<Cursor, Stop> {
    let runtime = &ctx.shared.runtime;
    match selection {
        Selection::Shell => {
            // The head first: the data read after it is at least that new,
            // and whatever follows it is sent again (items are upserts).
            let position = ctx.shared.hub.current_head();
            let (projects, threads) = runtime.inbox().map_err(|e| failed(e.to_ui("")))?;
            buffer.push(
                Some(position),
                &StreamItem::Shell(ShellItem::Snapshot {
                    reason,
                    position,
                    projects,
                    threads,
                }),
            )?;
            Ok(position)
        }
        Selection::Thread(id) => {
            let id = id.clone();
            let shared = ctx.shared.clone();
            let projection = ctx.projection;
            let buffered = runtime.transcript_read(move |runtime| {
                let (position, mut item) = match read_thread(&shared.core, &id, || runtime.thread_snapshot(id.as_str()))? {
                    Some(snapshot) => (snapshot.position, StreamItem::Thread(ThreadItem::Snapshot { reason, snapshot })),
                    None => {
                        let position = shared.hub.current_head();
                        (position, StreamItem::Thread(ThreadItem::Deleted { position, reason: Some(reason) }))
                    }
                };
                projection.stream_item(&mut item);
                let json = noli_wire::encode(&item).map_err(|e| failed(error(
                    ErrorClass::Internal, "stream.encode", e.to_string(), "", Retry::Never,
                )))?;
                Ok::<_, Stop>((position, json))
            }).await.map_err(|error| failed(error.to_ui("")))??;
            let (position, json) = buffered;
            buffer.push_encoded(Some(position), json);
            Ok(position)
        }
    }
}

/// Buffers at most about `room` of the changes after `cursor` up to
/// `target`, and returns the cursor they reach. Never stops inside a
/// position: all of a position's entries are buffered, or none.
fn pull(
    ctx: &StreamCtx,
    selection: &Selection,
    cursor: Cursor,
    target: Cursor,
    room: usize,
    buffer: &mut Buffer,
) -> Result<Cursor, Stop> {
    let shared = &ctx.shared;
    let mut limit = room.clamp(1, PULL_BATCH);
    let (entries, reached) = loop {
        let mut entries = shared
            .hub
            .entries_after(&shared.core, cursor, selection.filter(), limit)
            .map_err(storage)?;
        let fetched = entries.len();
        let beyond = entries.iter().any(|e| e.position() > target);
        entries.retain(|e| e.position() <= target);
        if beyond || fetched < limit {
            // Everything up to `target` is in hand.
            break (entries, target);
        }
        // A full batch may end inside a position: leave that position for
        // the next pull, unless it is the only one, then read more of it.
        let last = entries[entries.len() - 1].position();
        if entries[0].position() == last {
            limit = limit.saturating_mul(2);
            continue;
        }
        entries.retain(|e| e.position() < last);
        let reached = entries[entries.len() - 1].position();
        break (entries, reached);
    };
    for entry in &entries {
        if let Some(mut item) = render(ctx, selection, entry)?
            && ctx.projection.stream_item(&mut item)
        {
            buffer.push(Some(entry.position()), &item)?;
        }
    }
    Ok(reached)
}

/// The item for one journal entry. Entity upserts read current state;
/// queue replacements retain the historical payload at their position.
fn render(
    ctx: &StreamCtx,
    selection: &Selection,
    entry: &JournalEntry,
) -> Result<Option<StreamItem>, Stop> {
    let runtime = &ctx.shared.runtime;
    let core = &ctx.shared.core;
    Ok(match entry {
        JournalEntry::Project {
            position,
            project_id,
        } => match runtime.project(project_id.as_str()) {
            Ok(project) => Some(StreamItem::Shell(ShellItem::Project {
                position: *position,
                project,
            })),
            // Removed since; its `project_removed` entry follows.
            Err(_) => None,
        },
        JournalEntry::ProjectRemoved {
            position,
            project_id,
        } => Some(StreamItem::Shell(ShellItem::ProjectRemoved {
            position: *position,
            project_id: project_id.to_string(),
        })),
        JournalEntry::CloneFinished {
            position,
            project_id,
            thread_id,
        } => {
            if core.thread_deleted(thread_id).map_err(storage)? {
                None
            } else {
                Some(StreamItem::Shell(ShellItem::CloneFinished {
                    position: *position,
                    project_id: project_id.to_string(),
                    thread_id: thread_id.to_string(),
                }))
            }
        }
        JournalEntry::Thread {
            position,
            thread_id,
        } => {
            let Some(thread) = read_thread(core, thread_id, || runtime.summary(thread_id.as_str()))? else {
                return Ok(Some(deleted_item(selection, thread_id, *position)));
            };
            match selection {
                Selection::Shell if thread.state == noli_ui_api::ThreadState::Archived => {
                    Some(StreamItem::Shell(ShellItem::ThreadRemoved {
                        position: *position,
                        thread_id: thread.id,
                    }))
                }
                Selection::Shell => Some(StreamItem::Shell(ShellItem::Thread {
                    position: *position,
                    thread,
                })),
                Selection::Thread(_) => Some(StreamItem::Thread(ThreadItem::Summary {
                    position: *position,
                    thread,
                })),
            }
        }
        JournalEntry::Timeline {
            position,
            thread_id,
            item_id,
        } => core
            .timeline_item(thread_id, item_id)
            .map_err(storage)?
            .map(|item| {
                StreamItem::Thread(ThreadItem::Timeline {
                    position: *position,
                    item,
                })
            }),
        JournalEntry::Queued { position, thread_id, queue } => match selection {
            Selection::Thread(id) if id == thread_id => Some(StreamItem::Thread(ThreadItem::Queued {
                position: *position,
                queue: queue.clone(),
            })),
            Selection::Shell | Selection::Thread(_) => None,
        },
        JournalEntry::Settings { .. } => None,
    })
}

// -- Latest-state streams ----------------------------------------------------

/// Retain one pending value per gateway domain/login, rather than allowing
/// unrelated status updates to overwrite each other under backpressure.
async fn gateway(ctx: &StreamCtx) -> Stop {
    match gateway_inner(ctx).await {
        Ok(never) => match never {},
        Err(stop) => stop,
    }
}

async fn gateway_inner(ctx: &StreamCtx) -> Result<Never, Stop> {
    let service = &ctx.shared.runtime.gateway;
    let mut updates = service.subscribe();
    let stopped = service.cancellation();
    let mut seen = crate::gateway::GatewaySnapshot::new();
    let mut pending = std::collections::BTreeMap::new();
    let mut dirty = true;
    loop {
        if dirty || updates.has_changed().map_err(|_| Stop::Closed)? {
            let snapshot = updates.borrow_and_update();
            pending.retain(|key, _| snapshot.contains_key(key));
            seen.retain(|key, _| snapshot.contains_key(key));
            for (key, item) in snapshot.iter() {
                if seen.get(key) != Some(item) {
                    pending.insert(key.clone(), encode(&StreamItem::Gateway(item.clone()))?);
                    seen.insert(key.clone(), item.clone());
                }
            }
            dirty = false;
        }
        if ctx.credit.available()
            && let Some((_, json)) = pending.pop_first()
        {
            let frame = format!(r#"{{"type":"items","id":{},"items":[{json}]}}"#, ctx.id.0);
            tokio::select! {
                sent = ctx.out.send(frame) => sent.map_err(|_| Stop::Closed)?,
                () = ctx.cancel.cancelled() => return Err(Stop::End(StreamEnd::Cancelled)),
                () = stopped.cancelled() => return Err(Stop::Closed),
            }
            ctx.credit.take();
            continue;
        }
        tokio::select! {
            () = ctx.cancel.cancelled() => return Err(Stop::End(StreamEnd::Cancelled)),
            () = stopped.cancelled() => return Err(Stop::Closed),
            () = ctx.credit.granted.notified() => {},
            changed = updates.changed() => {
                changed.map_err(|_| Stop::Closed)?;
                dirty = true;
            }
        }
    }
}


enum Latest {
    Server,
    Settings,
    Preferences,
    Workspace(ThreadId),
    Access,
}

async fn latest(ctx: &StreamCtx, kind: Latest) -> Stop {
    match latest_inner(ctx, kind).await {
        Ok(never) => match never {},
        Err(stop) => stop,
    }
}

async fn latest_inner(ctx: &StreamCtx, kind: Latest) -> Result<Never, Stop> {
    let shared = &ctx.shared;
    let runtime = &shared.runtime;
    let mut pending: Option<String> = None;
    let set = |pending: &mut Option<String>, item: StreamItem| -> Result<(), Stop> {
        let json = noli_wire::encode(&item).map_err(storage)?;
        *pending = Some(json);
        Ok(())
    };
    // Each source is subscribed before its first read.
    let mut server = runtime.server_info();
    let mut settings = shared.hub.settings();
    let mut preferences = runtime.native_settings.preference_updates();
    let mut access = shared.sessions.changes();
    // Only the workspace's own thread: its commits and live events.
    let mut events = match &kind {
        Latest::Workspace(thread) => Some(shared.hub.subscribe_thread(thread.as_str())),
        _ => None,
    };
    #[cfg(test)]
    if events.is_some() {
        shared.hub.probe.workspace_ready.notify_one();
    }
    let mut poll = tokio::time::interval(WORKSPACE_POLL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut dirty = true;
    let mut last_read: Option<tokio::time::Instant> = None;
    let mut workspace_observation: Option<noli_ui_api::WorkspaceState> = None;
    let mut workspace_conflicts = 0;
    let mut workspace_retry: Option<tokio::time::Instant> = None;
    let mut preference_observation: Option<noli_ui_api::PreferencesSnapshot> = None;
    if let Latest::Workspace(thread) = &kind
        && read_thread(&shared.core, thread, || runtime.summary(thread.as_str()))?.is_none()
    {
        return Err(Stop::End(StreamEnd::Completed));
    }
    loop {
        if matches!(kind, Latest::Preferences) && preferences.has_changed().map_err(|_| Stop::Closed)? {
            dirty = true;
        }
        if dirty {
            match &kind {
                Latest::Server => {
                    if let Some(info) = server.borrow_and_update().clone() {
                        let mut item = StreamItem::Server(info);
                        ctx.projection.stream_item(&mut item);
                        set(&mut pending, item)?;
                    }
                }
                Latest::Settings => {
                    settings.borrow_and_update();
                    let value = runtime.settings().await.map_err(|e| failed(e.to_ui("")))?;
                    set(&mut pending, StreamItem::Settings(value))?;
                }
                Latest::Preferences => {
                    preferences.borrow_and_update();
                    let value = runtime.get_preferences().await.map_err(|e| failed(e.to_ui("")))?;
                    if preference_observation.as_ref() != Some(&value) {
                        #[derive(serde::Serialize)]
                        struct PreferenceItem<'a> { stream: &'static str, item: &'a noli_ui_api::PreferencesSnapshot }
                        pending = Some(noli_wire::encode(&PreferenceItem { stream: "preferences", item: &value }).map_err(storage)?);
                        preference_observation = Some(value);
                    }
                }
                Latest::Access => {
                    access.borrow_and_update();
                    let sessions = shared.sessions.list(&ctx.session_id);
                    set(&mut pending, StreamItem::Access(sessions))?;
                }
                // While a conflict backoff runs, thread events and poll ticks
                // fold into the read already scheduled for its deadline.
                Latest::Workspace(_) if workspace_retry.is_some_and(|at| at > tokio::time::Instant::now()) => {}
                Latest::Workspace(thread) => {
                    if let Some(at) = last_read
                        && at.elapsed() < WORKSPACE_DEBOUNCE
                    {
                        tokio::time::sleep(WORKSPACE_DEBOUNCE - at.elapsed()).await;
                    }
                    last_read = Some(tokio::time::Instant::now());
                    let state = runtime.workspace_state(thread.as_str()).await;
                    let conflict = state.as_ref().is_err_and(crate::git_actions::is_observation_changed);
                    workspace_conflicts = if conflict { workspace_conflicts + 1 } else { 0 };
                    // A read that spanned a repository context change publishes
                    // nothing: the last observation stays current and the read
                    // is repeated after a backoff. Only a persistent conflict
                    // ends the stream.
                    let state = if conflict && workspace_conflicts < WORKSPACE_CONFLICTS {
                        workspace_retry = Some(tokio::time::Instant::now() + WORKSPACE_CONFLICT_BACKOFF * 2u32.pow(workspace_conflicts - 1));
                        Ok(None)
                    } else {
                        workspace_retry = None;
                        state.map(Some)
                    };
                    match read_thread(&shared.core, thread, || state)? {
                        Some(Some(state)) => {
                            if workspace_observation.as_ref().is_none_or(|previous| !previous.same_observation(&state)) {
                                #[derive(serde::Serialize)]
                                struct WorkspaceItem<'a> { stream: &'static str, item: &'a noli_ui_api::WorkspaceState }
                                let json = noli_wire::encode(&WorkspaceItem { stream: "workspace", item: &state }).map_err(storage)?;
                                pending = Some(json);
                                workspace_observation = Some(state);
                            }
                        }
                        Some(None) => {}
                        None => return Err(Stop::End(StreamEnd::Completed)),
                    }
                }
            }
            dirty = false;
        }
        if ctx.credit.available()
            && let Some(json) = pending.take()
        {
            let frame = format!(r#"{{"type":"items","id":{},"items":[{json}]}}"#, ctx.id.0);
            tokio::select! {
                sent = ctx.out.send(frame) => sent.map_err(|_| Stop::Closed)?,
                () = ctx.cancel.cancelled() => return Err(Stop::End(StreamEnd::Cancelled)),
            }
            ctx.credit.take();
            continue;
        }
        tokio::select! {
            () = ctx.cancel.cancelled() => return Err(Stop::End(StreamEnd::Cancelled)),
            () = ctx.credit.granted.notified() => {}
            changed = server.changed(), if matches!(kind, Latest::Server) => {
                changed.map_err(|_| Stop::Closed)?;
                dirty = true;
            }
            changed = settings.changed(), if matches!(kind, Latest::Settings) => {
                changed.map_err(|_| Stop::Closed)?;
                dirty = true;
            }
            changed = preferences.changed(), if matches!(kind, Latest::Preferences) => {
                changed.map_err(|_| Stop::Closed)?;
                dirty = true;
            }
            changed = access.changed(), if matches!(kind, Latest::Access) => {
                changed.map_err(|_| Stop::Closed)?;
                dirty = true;
            }
            event = thread_event(&mut events) => {
                #[cfg(test)]
                {
                    shared.hub.probe.wakeups[2].fetch_add(1, Ordering::Relaxed);
                    if let Ok(event) = &event
                        && let Some(observer) = shared.hub.probe.workspace_events.lock().as_ref()
                    {
                        assert!(observer.try_send(event.clone()).is_ok(), "workspace consumption observer must keep up");
                    }
                }
                match event {
                    // A change to the thread (a turn ended, a tool ran, its
                    // timeline grew) may have changed its files; a lagged
                    // receiver may have missed one.
                    Ok(HubEvent::Head { .. }) | Err(broadcast::error::RecvError::Lagged(_)) => dirty = true,
                    Ok(HubEvent::Live(live)) => {
                        dirty |= matches!(*live, noli_ui_api::LiveEvent::ToolEnded { .. });
                    }
                    Err(broadcast::error::RecvError::Closed) => return Err(Stop::Closed),
                }
            }
            _ = poll.tick(), if matches!(kind, Latest::Workspace(_)) => dirty = true,
            () = tokio::time::sleep_until(workspace_retry.unwrap_or_else(tokio::time::Instant::now)), if workspace_retry.is_some() => {
                workspace_retry = None;
                dirty = true;
            }
        }
    }
}

/// The next event of an optional subscription; never ready without one.
async fn thread_event(
    events: &mut Option<Subscription>,
) -> Result<HubEvent, broadcast::error::RecvError> {
    match events {
        Some(events) => events.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use noli_core::{CommandId, DecidedEvent, ProjectId};
    use noli_ui_api::{ApprovalMode, ThreadSettings, Workspace, WorkspaceKind};
    use std::sync::Barrier;

    fn seed(core: &noli_core::Core, id: &ThreadId) {
        core.apply(Some(id), &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded {
                project_id: ProjectId::new(id.as_str()), name: "p".into(), path: format!("/tmp/{}", id.as_str()),
                is_git: false, default_branch: None,
            },
            DecidedEvent::ThreadCreated {
                project_id: Some(ProjectId::new(id.as_str())), title: "t".into(),
                workspace: Workspace { kind: WorkspaceKind::Checkout, path: "/tmp/p".into(), branch: None, base: None },
                settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None },
            },
        ], vec![]).unwrap();
    }

    #[tokio::test]
    async fn queue_journal_entries_render_only_for_the_selected_thread() {
        let fixture = super::super::hub_profile::Fixture::new();
        let thread_id = ThreadId::new(fixture.thread("queued render"));
        let queue = noli_ui_api::MessageQueue {
            revision: 1,
            items: vec![noli_ui_api::QueuedMessage {
                id: "message".into(), text: "Queued".into(), context_source: None, images: vec![],
                created_ms: 1, updated_ms: 1,
            }],
            held: Some(noli_ui_api::QueueHold::Restarted),
        };
        let entry = JournalEntry::Queued { position: Cursor(7), thread_id: thread_id.clone(), queue: queue.clone() };
        let (out, _rx) = mpsc::channel(1);
        let ctx = StreamCtx {
            shared: fixture.shared.clone(), id: RequestId(1), token: 0, out,
            credit: Arc::new(Credit::new(1)), cancel: CancellationToken::new(),
            registry: Arc::new(Registry::default()), session_id: "queued-render".into(), projection: noli_wire::features::Projection::ALL,
        };
        assert!(matches!(render(&ctx, &Selection::Thread(thread_id), &entry),
            Ok(Some(StreamItem::Thread(ThreadItem::Queued { position: Cursor(7), queue: rendered }))) if rendered == queue));
        assert!(matches!(render(&ctx, &Selection::Shell, &entry), Ok(None)));
        assert!(matches!(render(&ctx, &Selection::Thread(ThreadId::new("other")), &entry), Ok(None)));
        fixture.stop();
    }


    #[test]
    fn deletion_between_guard_and_summary_or_overlay_recovers_and_keeps_reading() {
        for during_overlay in [false, true] {
            let core = Arc::new(noli_core::Core::open_in_memory().unwrap());
            let id = ThreadId::new("deleted");
            seed(&core, &id);
            let entered = Arc::new(Barrier::new(2));
            let resume = Arc::new(Barrier::new(2));
            let reader = {
                let core = core.clone();
                let id = id.clone();
                let entered = entered.clone();
                let resume = resume.clone();
                std::thread::spawn(move || read_thread(&core, &id, || {
                    // Both guarded reads are the real core reads used by
                    // Runtime::summary and its no-session overlay path.
                    let summary = if during_overlay { Some(core.thread(&id)?) } else { None };
                    entered.wait();
                    resume.wait();
                    let summary = match summary { Some(summary) => summary, None => core.thread(&id)? };
                    core.last_turn_failed(&id)?;
                    Ok(summary)
                }).map_err(|_| "stream unexpectedly failed"))
            };
            entered.wait();
            core.apply(Some(&id), &CommandId::generate(), vec![DecidedEvent::ThreadDeleted], vec![]).unwrap();
            resume.wait();
            assert!(matches!(reader.join().unwrap(), Ok(None)));
            assert!(matches!(deleted_item(&Selection::Shell, &id, core.head().unwrap()),
                StreamItem::Shell(ShellItem::ThreadDeleted { thread_id, .. }) if thread_id == id.as_str()));
            let next = ThreadId::new("next");
            seed(&core, &next);
            assert!(matches!(read_thread(&core, &next, || Ok(core.thread(&next)?)), Ok(Some(summary)) if summary.id == next.as_str()));
        }
    }

    fn live(event: LiveEvent) -> StreamItem {
        StreamItem::Thread(ThreadItem::Live { event })
    }

    /// The overflow limits compare `bytes`, so it must equal what would be
    /// sent, with JSON escapes and cumulative outputs that shrink.
    #[test]
    fn buffered_bytes_equal_encoded_bytes_after_folding() {
        let mut buffer = Buffer {
            items: VecDeque::new(),
            bytes: 0,
            item_limit: usize::MAX,
            byte_limit: usize::MAX,
            delivered: Cursor(0),
        };
        let delta = |text: &str| LiveEvent::StreamDelta {
            message_id: "m".into(),
            block: 0,
            kind: noli_ui_api::StreamKind::Text,
            text: text.into(),
        };
        let output = |text: String| LiveEvent::ToolOutput { call_id: "c".into(), output: text };
        assert!(buffer.push(Some(Cursor(4)), &StreamItem::Thread(ThreadItem::Synced { position: Cursor(4) })).is_ok());
        for _ in 0..40 {
            assert!(buffer.push_live(delta("\"\\\n\u{3}é😀")).is_ok());
        }
        assert!(buffer.push_live(output("\"".repeat(4000))).is_ok());
        assert!(buffer.push_live(delta("after a tool")).is_ok());
        assert!(buffer.push_live(output("\u{1}tiny".into())).is_ok());
        let expected: Vec<StreamItem> = vec![
            StreamItem::Thread(ThreadItem::Synced { position: Cursor(4) }),
            live(delta(&"\"\\\n\u{3}é😀".repeat(40))),
            live(output("\u{1}tiny".into())),
            live(delta("after a tool")),
        ];
        let encoded: usize = expected.iter().map(|item| noli_wire::encode(item).unwrap().len()).sum();
        assert_eq!(buffer.items.len(), expected.len());
        assert_eq!(buffer.bytes, encoded);
        let sizes: usize = buffer.items.iter().map(|item| item.bytes).sum();
        assert_eq!(sizes, encoded);
    }

    fn edit_start(call: &str, name: &str, text: &str, preview: bool) -> LiveEvent {
        LiveEvent::ToolStarted {
            tool: noli_ui_api::RunningTool {
                call_id: call.into(), name: name.into(),
                arguments: if preview {
                    serde_json::json!({"new_text": text, "previewDiff": {"diff": text}})
                } else { serde_json::json!({"new_text": text}) },
                intent: Some(format!("Update {call}")), output: String::new(),
            },
        }
    }

    fn paused_buffer() -> Buffer {
        Buffer {
            items: VecDeque::new(), bytes: 0,
            item_limit: 1024, byte_limit: 8 << 20, delivered: Cursor(0),
        }
    }

    #[test]
    fn paused_credit_retains_bounded_growing_edit_args_deltas_and_native_previews() {
        for name in ["edit", "apply_patch", "functions.edit", "namespace:apply_patch", "namespace/edit"] {
            let mut buffer = paused_buffer();
            let mut args = "x".repeat(64 << 10);
            let fragment = "\"\\\n\u{1}é😀".repeat(16);
            let delta = |text: &str| LiveEvent::StreamDelta {
                message_id: "m".into(), block: 0,
                kind: noli_ui_api::StreamKind::ToolArguments, text: text.into(),
            };
            let other = edit_start("other", "apply_patch", "unrelated", true);
            for step in 0..320 {
                args.push_str(&fragment);
                for event in [
                    edit_start("c", name, &args, false), delta(&fragment),
                    edit_start("c", name, &args, true), other.clone(),
                ] {
                    assert!(buffer.push_live(event).is_ok());
                    assert!(!buffer.over(), "step {step} must not force reconnect overflow");
                }
                assert_eq!(buffer.items.len(), 3);
                let actual: usize = buffer.items.iter().map(|item| {
                    let event = item.live.as_ref().expect("live event");
                    let bytes = noli_wire::encode(&live(event.clone())).unwrap().len();
                    assert_eq!(item.bytes, bytes);
                    bytes
                }).sum();
                assert_eq!(buffer.bytes, actual);
                assert!(buffer.bytes < 512 << 10, "step {step}: {}", buffer.bytes);
            }
            let expected = vec![
                live(edit_start("c", name, &args, true)),
                live(delta(&fragment.repeat(320))),
                live(other),
            ];
            let sent: Vec<StreamItem> = buffer.items.into_iter().map(|item| {
                serde_json::from_str(&item.encoded().ok().expect("buffered edit encodes")).unwrap()
            }).collect();
            assert_eq!(sent, expected, "encoding deferred folded events preserves the final tool and exact args stream");
        }
    }

    #[test]
    fn buffered_edit_starts_never_cross_execution_lifetime_or_nonlive_barriers() {
        let barriers = [
            live(LiveEvent::ToolOutput { call_id: "c".into(), output: "execution".into() }),
            live(LiveEvent::ToolEnded { call_id: "c".into(), is_error: false, interruption: None }),
            live(LiveEvent::Process { state: noli_ui_api::ProcessState::Exited, detail: None }),
            live(edit_start("c", "apply_patch", "different tool", false)),
            StreamItem::Thread(ThreadItem::Synced { position: Cursor(3) }),
        ];
        for barrier in barriers {
            let mut buffer = paused_buffer();
            let first = edit_start("c", "edit", "first", true);
            let last = edit_start("c", "edit", "latest", true);
            assert!(buffer.push_live(first.clone()).is_ok());
            match &barrier {
                StreamItem::Thread(ThreadItem::Live { event }) => assert!(buffer.push_live(event.clone()).is_ok()),
                item => assert!(buffer.push(Some(Cursor(3)), item).is_ok()),
            }
            assert!(buffer.push_live(edit_start("c", "edit", "middle", false)).is_ok());
            assert!(buffer.push_live(last.clone()).is_ok());
            let expected = vec![live(first), barrier, live(last)];
            let bytes: usize = expected.iter().map(|item| noli_wire::encode(item).unwrap().len()).sum();
            assert_eq!(buffer.bytes, bytes);
            let sent: Vec<StreamItem> = buffer.items.into_iter().map(|item| {
                serde_json::from_str(&item.encoded().ok().expect("buffered edit encodes")).unwrap()
            }).collect();
            assert_eq!(sent, expected);
        }
    }
}
