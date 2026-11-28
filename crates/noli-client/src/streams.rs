//! Client-side stream bookkeeping: which positioned items to drop after a
//! resume or snapshot, where to resume from, and the per-stream queue whose
//! consumption grants the server more credit.

use std::collections::VecDeque;
use std::sync::Arc;

use noli_ui_api::{Cursor, ShellItem, StreamItem, StreamRequest, TerminalItem, ThreadItem};
use noli_wire::StreamEnd;
use parking_lot::Mutex;
use tokio::sync::Notify;

use crate::state::StreamEvent;

/// What an item does to a durable stream's cursor.
enum Position {
    /// Not positioned (live events, latest-state values): always applied.
    None,
    /// A snapshot: replaces what came before; the cursor becomes its position.
    Snapshot(Cursor),
    /// `synced`: always passed on; everything up to it has been delivered.
    Synced(Cursor),
    /// A change at this position.
    Change(Cursor),
}

fn position(item: &StreamItem) -> Position {
    match item {
        StreamItem::Shell(item) => match item {
            ShellItem::Snapshot { position, .. } => Position::Snapshot(*position),
            ShellItem::Synced { position } => Position::Synced(*position),
            ShellItem::Project { position, .. }
            | ShellItem::ProjectRemoved { position, .. }
            | ShellItem::Thread { position, .. }
            | ShellItem::ThreadRemoved { position, .. }
            | ShellItem::ThreadDeleted { position, .. }
            | ShellItem::CloneFinished { position, .. } => Position::Change(*position),
        },
        StreamItem::Thread(item) => match item {
            ThreadItem::Snapshot { snapshot, .. } => Position::Snapshot(snapshot.position),
            ThreadItem::Synced { position } => Position::Synced(*position),
            ThreadItem::Deleted { position, reason: Some(_) } => Position::Snapshot(*position),
            ThreadItem::Summary { position, .. }
            | ThreadItem::Queued { position, .. }
            | ThreadItem::Deleted { position, reason: None }
            | ThreadItem::Timeline { position, .. } => Position::Change(*position),
            ThreadItem::LiveState { .. } | ThreadItem::Live { .. } => Position::None,
        },
        // A terminal's positions are output byte offsets; one `output` item
        // is one position.
        StreamItem::Terminal(item) => match item {
            TerminalItem::Reset { offset, .. } => Position::Snapshot(*offset),
            TerminalItem::Output { offset, .. } => Position::Change(*offset),
            TerminalItem::Input(_) | TerminalItem::Exited { .. } => Position::None,
        },
        StreamItem::Server(_)
        | StreamItem::Gateway(_)
        | StreamItem::Settings(_)
        | StreamItem::Preferences(_)
        | StreamItem::Workspace(_)
        | StreamItem::Access(_) => Position::None,
    }
}

/// Whether a stream resumes from a position.
pub(crate) fn is_durable(request: &StreamRequest) -> bool {
    matches!(
        request,
        StreamRequest::Shell { .. } | StreamRequest::Thread { .. } | StreamRequest::Terminal { .. }
    )
}

/// `request` resuming after `cursor`.
pub(crate) fn resume(request: &StreamRequest, cursor: Option<Cursor>) -> StreamRequest {
    match request {
        StreamRequest::Shell { .. } => StreamRequest::Shell { after: cursor },
        StreamRequest::Thread { thread_id, .. } => StreamRequest::Thread {
            thread_id: thread_id.clone(),
            after: cursor,
        },
        StreamRequest::Terminal { terminal_id, .. } => StreamRequest::Terminal {
            terminal_id: terminal_id.clone(),
            after: cursor,
        },
        other => other.clone(),
    }
}

/// The resume position a request starts from.
pub(crate) fn initial_cursor(request: &StreamRequest) -> Option<Cursor> {
    match request {
        StreamRequest::Shell { after }
        | StreamRequest::Thread { after, .. }
        | StreamRequest::Terminal { after, .. } => *after,
        _ => None,
    }
}

/// Applies one `items` frame to a durable stream's `cursor`: drops changes
/// at or below what was already delivered (or below the frame's snapshot),
/// and moves the cursor to the frame's last position. A frame never splits
/// a position, so the cursor only moves at frame boundaries.
pub(crate) fn filter_frame(cursor: &mut Option<Cursor>, items: Vec<StreamItem>) -> Vec<StreamItem> {
    let mut floor = *cursor;
    let mut last = *cursor;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match position(&item) {
            Position::None => out.push(item),
            Position::Snapshot(p) => {
                floor = Some(p);
                last = Some(p);
                out.push(item);
            }
            Position::Synced(p) => {
                last = last.max(Some(p));
                out.push(item);
            }
            Position::Change(p) => {
                if floor.is_some_and(|f| p <= f) {
                    continue;
                }
                last = last.max(Some(p));
                out.push(item);
            }
        }
    }
    *cursor = last;
    out
}

/// Encoded bytes of `items` frames a stream may hold for its consumer
/// before it stops granting credit. One frame can exceed it.
pub(crate) const QUEUE_BYTES: usize = 2 << 20;

/// Where a durable stream resumes once a frame is applied: the id of the
/// server whose journal the position belongs to, and the position.
pub(crate) type Mark = (Arc<str>, Cursor);

/// Events waiting for the stream's consumer. `frames` counts the `items`
/// events, which is what credit is measured in; `bytes` is their encoded
/// size, which also limits credit.
#[derive(Debug, Default)]
pub(crate) struct StreamQueue {
    inner: Mutex<QueueInner>,
    ready: Notify,
}

#[derive(Debug)]
struct Queued {
    event: StreamEvent,
    bytes: usize,
    mark: Option<Mark>,
}

#[derive(Debug, Default)]
struct QueueInner {
    events: VecDeque<Queued>,
    frames: u32,
    bytes: usize,
    closed: bool,
}

impl StreamQueue {
    /// Queues an `items` frame of `bytes` encoded bytes, with the durable
    /// stream's resume point after it.
    pub(crate) fn push_items(&self, items: Vec<StreamItem>, bytes: usize, mark: Option<Mark>) {
        {
            let mut q = self.inner.lock();
            if q.closed {
                return;
            }
            q.frames += 1;
            q.bytes += bytes;
            q.events.push_back(Queued { event: StreamEvent::Items { items }, bytes, mark });
        }
        self.ready.notify_one();
    }

    /// Queues `interrupted`; one pending notice is enough.
    pub(crate) fn interrupted(&self, reason: String) {
        {
            let mut q = self.inner.lock();
            if q.closed || matches!(q.events.back(), Some(Queued { event: StreamEvent::Interrupted { .. }, .. })) {
                return;
            }
            q.events.push_back(Queued { event: StreamEvent::Interrupted { reason }, bytes: 0, mark: None });
        }
        self.ready.notify_one();
    }

    /// Queues the stream's end; nothing is queued after it.
    pub(crate) fn ended(&self, end: StreamEnd) {
        {
            let mut q = self.inner.lock();
            if q.closed {
                return;
            }
            q.closed = true;
            q.events.push_back(Queued { event: StreamEvent::Ended { end }, bytes: 0, mark: None });
        }
        self.ready.notify_one();
    }

    /// Frames waiting, and whether their bytes reached [`QUEUE_BYTES`].
    pub(crate) fn load(&self) -> (u32, bool) {
        let q = self.inner.lock();
        (q.frames, q.bytes >= QUEUE_BYTES)
    }

    /// Stops accepting events and drops waiting ones.
    pub(crate) fn close(&self) {
        {
            let mut q = self.inner.lock();
            q.closed = true;
            q.events.clear();
            q.frames = 0;
            q.bytes = 0;
        }
        self.ready.notify_one();
    }

    /// The next event with its resume point, or `None` once closed and
    /// drained. The bool says whether it was a frame (so more credit may be
    /// due).
    pub(crate) async fn pop(&self) -> Option<(StreamEvent, Option<Mark>, bool)> {
        loop {
            let notified = self.ready.notified();
            {
                let mut q = self.inner.lock();
                if let Some(Queued { event, bytes, mark }) = q.events.pop_front() {
                    let frame = matches!(event, StreamEvent::Items { .. });
                    if frame {
                        q.frames -= 1;
                        q.bytes -= bytes;
                    }
                    return Some((event, mark, frame));
                }
                if q.closed {
                    return None;
                }
            }
            notified.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use noli_ui_api::{LiveEvent, NoticeLevel};

    use super::*;

    #[test]
    fn gateway_latest_state_never_changes_or_uses_a_resume_cursor() {
        let request = StreamRequest::Gateway {};
        assert!(!is_durable(&request));
        assert_eq!(initial_cursor(&request), None);
        assert_eq!(resume(&request, Some(Cursor(42))), request);
        let item = StreamItem::Gateway(noli_ui_api::GatewayItem::Accounts(vec![]));
        let mut cursor = Some(Cursor(42));
        assert_eq!(filter_frame(&mut cursor, vec![item.clone()]), vec![item]);
        assert_eq!(cursor, Some(Cursor(42)));
    }

    fn removed(p: u64, id: &str) -> StreamItem {
        StreamItem::Shell(ShellItem::ThreadRemoved {
            position: Cursor(p),
            thread_id: id.into(),
        })
    }

    fn snapshot(p: u64) -> StreamItem {
        StreamItem::Shell(ShellItem::Snapshot {
            reason: noli_ui_api::SnapshotReason::Pruned,
            position: Cursor(p),
            projects: vec![],
            threads: vec![],
        })
    }

    fn live() -> StreamItem {
        StreamItem::Thread(ThreadItem::Live {
            event: LiveEvent::Notice {
                level: NoticeLevel::Info,
                message: "x".into(),
                source: None,
            },
        })
    }

    #[test]
    fn items_sharing_a_position_survive_and_older_ones_drop() {
        let mut cursor = Some(Cursor(5));
        let out = filter_frame(
            &mut cursor,
            vec![
                removed(4, "old"),
                removed(5, "same"),
                removed(6, "a"),
                removed(6, "b"),
                live(),
            ],
        );
        assert_eq!(out, vec![removed(6, "a"), removed(6, "b"), live()]);
        assert_eq!(cursor, Some(Cursor(6)));
    }

    #[test]
    fn deletion_advances_resume_cursor_and_drops_replayed_deletions() {
        for item in [
            StreamItem::Shell(ShellItem::ThreadDeleted { position: Cursor(6), thread_id: "t".into() }),
            StreamItem::Thread(ThreadItem::Deleted { position: Cursor(6), reason: None }),
        ] {
            let mut cursor = Some(Cursor(5));
            assert_eq!(filter_frame(&mut cursor, vec![item.clone()]), vec![item.clone()]);
            assert_eq!(cursor, Some(Cursor(6)));
            assert!(filter_frame(&mut cursor, vec![item]).is_empty());
        }
    }

    #[test]
    fn authoritative_deletion_resets_an_ahead_cursor_and_accepts_later_changes() {
        let deleted = StreamItem::Thread(ThreadItem::Deleted {
            position: Cursor(10),
            reason: Some(noli_ui_api::SnapshotReason::Ahead),
        });
        let synced = StreamItem::Thread(ThreadItem::Synced { position: Cursor(10) });
        let mut cursor = Some(Cursor(90));
        assert_eq!(
            filter_frame(&mut cursor, vec![deleted.clone(), synced.clone()]),
            vec![deleted, synced],
        );
        assert_eq!(cursor, Some(Cursor(10)));
        assert_eq!(
            resume(&StreamRequest::Thread { thread_id: "t".into(), after: None }, cursor),
            StreamRequest::Thread { thread_id: "t".into(), after: Some(Cursor(10)) },
        );
        let duplicate = StreamItem::Thread(ThreadItem::Deleted {
            position: Cursor(10), reason: None,
        });
        let later = StreamItem::Thread(ThreadItem::Deleted {
            position: Cursor(11), reason: None,
        });
        assert_eq!(filter_frame(&mut cursor, vec![duplicate, later.clone()]), vec![later]);
        assert_eq!(cursor, Some(Cursor(11)));
    }

    #[test]
    fn a_snapshot_resets_the_floor_even_below_the_cursor() {
        // The server's journal is behind what the client remembers (`ahead`):
        // the snapshot wins and later changes above it apply.
        let mut cursor = Some(Cursor(90));
        let out = filter_frame(
            &mut cursor,
            vec![snapshot(10), removed(10, "dup"), removed(11, "new")],
        );
        assert_eq!(out, vec![snapshot(10), removed(11, "new")]);
        assert_eq!(cursor, Some(Cursor(11)));
    }

    #[test]
    fn a_fresh_stream_takes_everything() {
        let mut cursor = None;
        let out = filter_frame(&mut cursor, vec![removed(1, "a")]);
        assert_eq!(out.len(), 1);
        assert_eq!(cursor, Some(Cursor(1)));
    }

    fn output(end: u64, data: &str) -> StreamItem {
        StreamItem::Terminal(TerminalItem::Output {
            offset: Cursor(end),
            data: data.into(),
            echo_fence: 0,
            discipline: noli_ui_api::TerminalDiscipline { canonical: true, echo: true, echo_erase: true, erase: Some(0x7f) },
        })
    }

    #[test]
    fn terminal_items_filter_by_byte_offset() {
        let input = StreamItem::Terminal(TerminalItem::Input(noli_ui_api::TerminalInputState {
            accepted: 1,
            delivered: 1,
            settled: 1,
            muted: 0,
            discipline: noli_ui_api::TerminalDiscipline { canonical: true, echo: true, echo_erase: true, erase: Some(0x7f) },
        }));
        let mut cursor = Some(Cursor(10));
        let out = filter_frame(&mut cursor, vec![output(10, "old"), input.clone(), output(13, "new")]);
        assert_eq!(out, vec![input.clone(), output(13, "new")]);
        assert_eq!(cursor, Some(Cursor(13)));
        // A reset moves the floor, even below the cursor (`ahead`).
        let reset = StreamItem::Terminal(TerminalItem::Reset {
            reason: noli_ui_api::SnapshotReason::Ahead,
            offset: Cursor(4),
            data: "abcd".into(),
        });
        let exited = StreamItem::Terminal(TerminalItem::Exited { offset: Cursor(6) });
        let out = filter_frame(&mut cursor, vec![reset.clone(), output(4, "dup"), output(6, "ef"), input.clone(), exited.clone()]);
        assert_eq!(out, vec![reset, output(6, "ef"), input, exited]);
        assert_eq!(cursor, Some(Cursor(6)));
    }

    #[test]
    fn terminal_stream_resumes_after_its_cursor() {
        let request = StreamRequest::Terminal { terminal_id: "t".into(), after: Some(Cursor(3)) };
        assert!(is_durable(&request));
        assert_eq!(initial_cursor(&request), Some(Cursor(3)));
        assert_eq!(
            resume(&request, Some(Cursor(42))),
            StreamRequest::Terminal { terminal_id: "t".into(), after: Some(Cursor(42)) },
        );
    }
}
