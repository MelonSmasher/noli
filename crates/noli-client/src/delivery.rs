//! Delivery of stream events to one application consumer (a desktop
//! webview, later a mobile JS runtime), bounded by what it has applied.
//!
//! Each consumer has one outbox and pulls from it: [`Outbox::next`] with
//! the sequence number of the last batch the consumer applied returns the
//! following batch. Asking for the next batch is the acknowledgement, and
//! it is sent only after the previous batch was applied, never on receipt.
//! A lost response is recovered by asking again with the same number, which
//! returns the same batch; a stale or repeated acknowledgement changes
//! nothing. One batch is unacknowledged at a time.
//!
//! Stream pumps read an event only while the outbox holds less than
//! [`PENDING_BYTES`] and no admission waits for room, then admit it
//! ([`Outbox::admit`]) once it fits within [`PENDING_BYTES`] on top of what
//! waits and is unacknowledged. A server frame carries many items, so
//! admitting a whole frame on any room would pass the bound by up to a
//! frame; an event larger than the bound is admitted alone, once nothing
//! else is held. A consumer that stops pulling (a frozen or hidden webview)
//! stops reading its streams: their client queues fill to the credit
//! window, the server stops sending, and a server buffer that then
//! overflows ends the stream with `overflow`, which the client resumes from
//! its cursor (with the current live state first). Nothing is dropped here.
//!
//! While a batch is out, later events wait in the outbox, where matching
//! text deltas join and cumulative edit starts or tool outputs replace
//! unsent updates of the same call ([`noli_ui_api::LiveEvent::fold_into`]).
//! Applying a folded batch gives exactly the state applying the separate
//! events would.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use noli_ui_api::StreamItem;
use parking_lot::Mutex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::state::{StreamCheckpoint, StreamEnvelope, StreamEvent};

/// Encoded bytes a consumer may have waiting or unacknowledged before its
/// streams stop being read. One event may exceed it (a large snapshot); the
/// outbox then holds that event and nothing more.
pub const PENDING_BYTES: usize = 4 << 20;
/// Most encoded bytes in one batch (a single larger event is sent alone).
pub const BATCH_BYTES: usize = 1 << 20;

/// Events for one consumer, in order. Pass `seq` to the next pull once
/// every envelope has been applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StreamBatch {
    pub seq: u64,
    pub envelopes: Vec<StreamEnvelope>,
}

/// A snapshot of an outbox, for diagnostics and measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeliveryStats {
    /// Envelopes waiting to be sent (after folding).
    pub pending_envelopes: usize,
    /// Encoded bytes waiting to be sent.
    pub pending_bytes: usize,
    /// Encoded bytes of the batch sent but not yet acknowledged.
    pub unacked_bytes: usize,
    /// Age of the oldest event the consumer has not acknowledged.
    pub oldest: Option<Duration>,
    /// Stream items folded into earlier unsent ones.
    pub folded: u64,
}

struct Pending {
    envelope: StreamEnvelope,
    bytes: usize,
    since: Instant,
}

struct InFlight {
    batch: StreamBatch,
    bytes: usize,
    since: Instant,
}

#[derive(Default)]
struct Inner {
    pending: VecDeque<Pending>,
    pending_bytes: usize,
    in_flight: Option<InFlight>,
    /// The sequence number of the last acknowledged batch.
    acked: u64,
    folded: u64,
    /// Admissions waiting for room. While one waits no pump reads more, so
    /// a large event isn't starved by smaller ones.
    waiting: usize,
    closed: bool,
}

impl Inner {
    /// Encoded bytes waiting or unacknowledged.
    fn held(&self) -> usize {
        self.pending_bytes + self.in_flight.as_ref().map_or(0, |b| b.bytes)
    }
}

/// One consumer's outbox. Shells that route streams to consumers (the
/// desktop pool, the mobile runtime) own one per consumer.
#[derive(Default)]
pub struct Outbox {
    inner: Mutex<Inner>,
    /// Signalled when room frees up, when events arrive and on close.
    changed: Notify,
}

impl std::fmt::Debug for Outbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outbox").field("stats", &self.stats()).finish()
    }
}

/// Counts encoded bytes without keeping them.
struct Counter(usize);

impl std::io::Write for Counter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn encoded_len<T: Serialize>(value: &T) -> usize {
    let mut counter = Counter(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

/// An envelope with its encoding measured before it is queued, so the
/// counting runs outside the outbox lock.
struct Measured {
    envelope: StreamEnvelope,
    /// Encoded bytes of an `items` envelope without its items; of the whole
    /// envelope for other events.
    base: usize,
    /// Encoded bytes of each item, in order.
    items: Vec<usize>,
    /// Encoded bytes of the whole envelope. Queuing it never adds more:
    /// folding adds at most an item's bytes and a comma per item, and a
    /// newer checkpoint replaces the older one.
    bytes: usize,
}

impl Measured {
    fn new(mut envelope: StreamEnvelope) -> Self {
        let items = match &mut envelope.event {
            StreamEvent::Items { items } => std::mem::take(items),
            _ => {
                let bytes = encoded_len(&envelope);
                return Self {
                    envelope,
                    base: bytes,
                    items: Vec::new(),
                    bytes,
                };
            }
        };
        // Exact: the envelope without items, then each item and a
        // separating comma.
        let base = encoded_len(&envelope);
        let sizes: Vec<usize> = items.iter().map(encoded_len).collect();
        let bytes = base + sizes.iter().sum::<usize>() + sizes.len().saturating_sub(1);
        envelope.event = StreamEvent::Items { items };
        Self {
            envelope,
            base,
            items: sizes,
            bytes,
        }
    }
}

/// Counts one admission as waiting for room until it is admitted, or until
/// it is dropped (a pump aborted while waiting) so it never holds back the
/// other pumps.
struct Waiting<'a> {
    outbox: &'a Outbox,
    counted: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.counted {
            self.outbox.inner.lock().waiting -= 1;
            self.outbox.changed.notify_waiters();
        }
    }
}

impl Outbox {
    /// Waits until a pump may read another event: the outbox holds less
    /// than [`PENDING_BYTES`] and no admission waits for room. `false` once
    /// closed.
    pub async fn reserve(&self) -> bool {
        loop {
            let notified = self.changed.notified();
            {
                let q = self.inner.lock();
                if q.closed {
                    return false;
                }
                if q.waiting == 0 && q.held() < PENDING_BYTES {
                    return true;
                }
            }
            notified.await;
        }
    }

    /// Queues a pump's `envelope` once it fits: what waits and is
    /// unacknowledged plus its encoded bytes stay within [`PENDING_BYTES`],
    /// or nothing else is held (a larger event is then held alone). Its
    /// live items fold as with [`push`](Self::push). While it waits,
    /// [`reserve`](Self::reserve) holds every pump back. `false` once
    /// closed; the envelope is then dropped with everything else.
    pub async fn admit(&self, envelope: StreamEnvelope) -> bool {
        let measured = Measured::new(envelope);
        let mut waiting = Waiting {
            outbox: self,
            counted: false,
        };
        loop {
            let notified = self.changed.notified();
            {
                let mut q = self.inner.lock();
                if q.closed {
                    return false;
                }
                let held = q.held();
                if held == 0 || held + measured.bytes <= PENDING_BYTES {
                    if waiting.counted {
                        q.waiting -= 1;
                        waiting.counted = false;
                    }
                    enqueue(&mut q, measured);
                    break;
                }
                if !waiting.counted {
                    q.waiting += 1;
                    waiting.counted = true;
                }
            }
            notified.await;
        }
        self.changed.notify_waiters();
        true
    }

    /// Queues `envelope` now, whatever the room (a stream's end, which must
    /// reach the consumer), folding its live items into the newest pending
    /// envelope when that belongs to the same stream.
    pub fn push(&self, envelope: StreamEnvelope) {
        let measured = Measured::new(envelope);
        {
            let mut q = self.inner.lock();
            if q.closed {
                return;
            }
            enqueue(&mut q, measured);
        }
        self.changed.notify_waiters();
    }

    /// Acknowledges every batch up to `applied` and returns the batch after
    /// it, waiting for one. Returns the unacknowledged batch again when
    /// `applied` is older (its response was lost). `None` once closed.
    pub async fn next(&self, applied: u64) -> Option<StreamBatch> {
        loop {
            let notified = self.changed.notified();
            {
                let mut q = self.inner.lock();
                if q.closed {
                    return None;
                }
                if let Some(out) = &q.in_flight {
                    if out.batch.seq > applied {
                        return Some(out.batch.clone());
                    }
                    q.acked = out.batch.seq;
                    q.in_flight = None;
                    // Room for the pumps.
                    self.changed.notify_waiters();
                }
                if let Some(batch) = take_batch(&mut q) {
                    return Some(batch);
                }
            }
            notified.await;
        }
    }

    /// Stops delivery and frees every queued event; pumps and pulls waiting
    /// on it end.
    pub fn close(&self) {
        {
            let mut q = self.inner.lock();
            q.closed = true;
            q.pending.clear();
            q.pending_bytes = 0;
            q.in_flight = None;
        }
        self.changed.notify_waiters();
    }

    pub fn stats(&self) -> DeliveryStats {
        let q = self.inner.lock();
        let now = Instant::now();
        let oldest = q
            .in_flight
            .as_ref()
            .map(|b| b.since)
            .or_else(|| q.pending.front().map(|p| p.since))
            .map(|since| now.saturating_duration_since(since));
        DeliveryStats {
            pending_envelopes: q.pending.len(),
            pending_bytes: q.pending_bytes,
            unacked_bytes: q.in_flight.as_ref().map_or(0, |b| b.bytes),
            oldest,
            folded: q.folded,
        }
    }
}

/// Encoded bytes `checkpoint` adds to an envelope: the field is omitted
/// when absent and comes last when present.
fn checkpoint_len(checkpoint: Option<&StreamCheckpoint>) -> usize {
    checkpoint.map_or(0, |checkpoint| ",\"checkpoint\":".len() + encoded_len(checkpoint))
}

fn enqueue(q: &mut Inner, measured: Measured) {
    let Measured {
        envelope:
            StreamEnvelope {
                machine_id,
                stream_id,
                event,
                checkpoint,
            },
        base,
        items: sizes,
        bytes,
    } = measured;
    let items = match event {
        StreamEvent::Items { items } => items,
        event => {
            let envelope = StreamEnvelope {
                machine_id,
                stream_id,
                event,
                checkpoint,
            };
            q.pending_bytes += bytes;
            q.pending.push_back(Pending {
                envelope,
                bytes,
                since: Instant::now(),
            });
            return;
        }
    };
    let last = q.pending.back_mut().filter(|last| {
        matches!(
            &last.envelope,
            StreamEnvelope { machine_id: m, stream_id: s, event: StreamEvent::Items { .. }, .. }
                if *s == stream_id && *m == machine_id
        )
    });
    if let Some(last) = last {
        // Folded: the envelope now resumes after the newest frame.
        if checkpoint.is_some() && last.envelope.checkpoint != checkpoint {
            let removed = checkpoint_len(last.envelope.checkpoint.as_ref());
            let added = checkpoint_len(checkpoint.as_ref());
            last.bytes = last.bytes + added - removed;
            q.pending_bytes = q.pending_bytes + added - removed;
            last.envelope.checkpoint = checkpoint;
        }
    } else {
        let envelope = StreamEnvelope {
            machine_id,
            stream_id,
            event: StreamEvent::Items { items: Vec::new() },
            checkpoint,
        };
        // Exact: an empty envelope, then each item adds its encoding and a
        // separating comma.
        q.pending_bytes += base;
        q.pending.push_back(Pending {
            envelope,
            bytes: base,
            since: Instant::now(),
        });
    }
    let Some(Pending {
        envelope: StreamEnvelope {
            event: StreamEvent::Items { items: pending },
            ..
        },
        bytes,
        ..
    }) = q.pending.back_mut()
    else {
        return;
    };
    for (item, size) in items.into_iter().zip(sizes) {
        let separator = usize::from(!pending.is_empty());
        let (removed, added) = match StreamItem::push_folded(pending, item) {
            Some(change) => {
                q.folded += 1;
                change
            }
            None => (0, size + separator),
        };
        *bytes = *bytes + added - removed;
        q.pending_bytes = q.pending_bytes + added - removed;
    }
}

fn take_batch(q: &mut Inner) -> Option<StreamBatch> {
    if q.in_flight.is_some() || q.pending.is_empty() {
        return None;
    }
    let mut envelopes = Vec::new();
    let mut bytes = 0;
    let mut since = None;
    while let Some(first) = q.pending.front() {
        if !envelopes.is_empty() && bytes + first.bytes > BATCH_BYTES {
            break;
        }
        let Some(next) = q.pending.pop_front() else {
            break;
        };
        bytes += next.bytes;
        since = since.or(Some(next.since));
        envelopes.push(next.envelope);
    }
    q.pending_bytes -= bytes;
    let batch = StreamBatch {
        seq: q.acked + 1,
        envelopes,
    };
    q.in_flight = Some(InFlight {
        batch: batch.clone(),
        bytes,
        since: since.unwrap_or_else(Instant::now),
    });
    Some(batch)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use futures_util::FutureExt;
    use noli_ui_api::{LiveEvent, RunningTool, StreamKind, ThreadItem};

    use super::*;

    fn envelope(stream_id: u64, items: Vec<StreamItem>) -> StreamEnvelope {
        StreamEnvelope {
            machine_id: "m".into(),
            stream_id,
            event: StreamEvent::Items { items },
            checkpoint: None,
        }
    }

    fn checkpointed(stream_id: u64, items: Vec<StreamItem>, server: &str, after: u64) -> StreamEnvelope {
        StreamEnvelope {
            checkpoint: Some(StreamCheckpoint { server_id: server.into(), after: noli_ui_api::Cursor(after) }),
            ..envelope(stream_id, items)
        }
    }

    fn live(event: LiveEvent) -> StreamItem {
        StreamItem::Thread(ThreadItem::Live { event })
    }

    fn delta(message: &str, block: u32, text: &str) -> StreamItem {
        live(LiveEvent::StreamDelta {
            message_id: message.into(),
            block,
            kind: StreamKind::Text,
            text: text.into(),
        })
    }

    fn output(call: &str, text: &str) -> StreamItem {
        live(LiveEvent::ToolOutput {
            call_id: call.into(),
            output: text.into(),
        })
    }

    fn started(call: &str) -> StreamItem {
        live(LiveEvent::ToolStarted {
            tool: RunningTool {
                call_id: call.into(),
                name: "bash".into(),
                arguments: serde_json::Value::Null,
                intent: None,
                output: String::new(),
            },
        })
    }

    fn edit(call: &str, name: &str, text: &str, preview: bool) -> StreamItem {
        live(LiveEvent::ToolStarted {
            tool: RunningTool {
                call_id: call.into(), name: name.into(),
                arguments: if preview {
                    serde_json::json!({"new_text": text, "perFileDiffPreview": {"file.rs": {"diff": text}}})
                } else {
                    serde_json::json!({"new_text": text})
                },
                intent: Some(format!("Update {call}")), output: String::new(),
            },
        })
    }

    fn argument_delta(text: &str) -> StreamItem {
        live(LiveEvent::StreamDelta {
            message_id: "m".into(), block: 0,
            kind: StreamKind::ToolArguments, text: text.into(),
        })
    }

    fn running_tools(items: &[(u64, StreamItem)]) -> std::collections::BTreeMap<String, RunningTool> {
        let mut tools = std::collections::BTreeMap::new();
        for (_, item) in items {
            match item {
                StreamItem::Thread(ThreadItem::Live { event: LiveEvent::ToolStarted { tool } }) => {
                    tools.insert(tool.call_id.clone(), tool.clone());
                }
                StreamItem::Thread(ThreadItem::Live { event: LiveEvent::ToolOutput { call_id, output } }) => {
                    if let Some(tool) = tools.get_mut(call_id) { tool.output.clone_from(output); }
                }
                StreamItem::Thread(ThreadItem::Live { event: LiveEvent::ToolEnded { call_id, .. } }) => {
                    tools.remove(call_id);
                }
                StreamItem::Thread(ThreadItem::Live { event: LiveEvent::Process { .. } }) => tools.clear(),
                StreamItem::Thread(ThreadItem::LiveState { live }) => {
                    tools = live.running_tools.iter().map(|tool| (tool.call_id.clone(), tool.clone())).collect();
                }
                _ => {}
            }
        }
        tools
    }

    fn synced(p: u64) -> StreamItem {
        StreamItem::Thread(ThreadItem::Synced {
            position: noli_ui_api::Cursor(p),
        })
    }

    fn items(batch: &StreamBatch) -> Vec<(u64, StreamItem)> {
        batch
            .envelopes
            .iter()
            .flat_map(|e| match &e.event {
                StreamEvent::Items { items } => items.iter().map(|i| (e.stream_id, i.clone())).collect(),
                _ => Vec::new(),
            })
            .collect()
    }

    /// Applies text deltas the way a consumer does: concatenation by
    /// message block, so folding can be checked against the original.
    fn transcript(items: &[(u64, StreamItem)]) -> Vec<(String, u32, String)> {
        let mut out: Vec<(String, u32, String)> = Vec::new();
        for (_, item) in items {
            if let StreamItem::Thread(ThreadItem::Live {
                event: LiveEvent::StreamDelta { message_id, block, text, .. },
            }) = item
            {
                match out.iter_mut().find(|(m, b, _)| m == message_id && b == block) {
                    Some((_, _, t)) => t.push_str(text),
                    None => out.push((message_id.clone(), *block, text.clone())),
                }
            }
        }
        out
    }

    #[tokio::test]
    async fn folded_deltas_keep_exact_text_and_never_cross_blocks_or_streams() {
        let outbox = Outbox::default();
        let first = outbox.next(0);
        tokio::pin!(first);
        outbox.push(envelope(1, vec![delta("a", 0, "he")]));
        let batch = first.await.expect("first batch");
        assert_eq!(batch.seq, 1);
        // While batch 1 is unacknowledged, these wait and fold.
        let sent = [
            delta("a", 0, "llo"),
            delta("a", 0, " wor"),
            delta("a", 1, "x"),
            delta("a", 0, "ld"),
        ];
        outbox.push(envelope(1, sent[..2].to_vec()));
        outbox.push(envelope(2, vec![delta("a", 0, "other stream")]));
        outbox.push(envelope(1, sent[2..].to_vec()));
        let next = outbox.next(1).await.expect("second batch");
        let got = items(&next);
        assert_eq!(
            got,
            vec![
                (1, delta("a", 0, "llo wor")),
                (2, delta("a", 0, "other stream")),
                (1, delta("a", 1, "x")),
                (1, delta("a", 0, "ld")),
            ]
        );
        let original: Vec<(u64, StreamItem)> = items(&batch)
            .into_iter()
            .chain(got.clone())
            .filter(|(s, _)| *s == 1)
            .collect();
        assert_eq!(
            transcript(&original),
            vec![("a".into(), 0, "hello world".into()), ("a".into(), 1, "x".into())]
        );
        assert_eq!(outbox.stats().folded, 1);
    }

    #[tokio::test]
    async fn cumulative_output_replaces_only_within_one_call_lifetime() {
        let outbox = Outbox::default();
        outbox.push(envelope(1, vec![synced(1)]));
        let _ = outbox.next(0).await.expect("hold a batch");
        outbox.push(envelope(
            1,
            vec![
                output("c", "1"),
                output("d", "x"),
                output("c", "12"),
                output("c", "123"),
                started("c"),
                output("c", "new"),
                synced(2),
                output("c", "after barrier"),
            ],
        ));
        let got: Vec<StreamItem> = items(&outbox.next(1).await.expect("batch")).into_iter().map(|(_, i)| i).collect();
        assert_eq!(
            got,
            vec![
                output("c", "123"),
                output("d", "x"),
                started("c"),
                output("c", "new"),
                synced(2),
                output("c", "after barrier"),
            ]
        );
    }

    #[tokio::test]
    async fn paused_delivery_bounds_hundreds_of_growing_edit_args_and_native_previews() {
        for name in ["edit", "apply_patch", "functions.edit", "namespace:apply_patch", "namespace/edit"] {
            let outbox = Outbox::default();
            outbox.push(envelope(1, vec![synced(1)]));
            let held = outbox.next(0).await.expect("paused batch");
            let mut text = "x".repeat(64 << 10);
            let fragment = "\"\\\n\u{1}é😀".repeat(16);
            let mut original = Vec::new();
            let other = edit("other", "apply_patch", "unrelated", true);
            for step in 0..320 {
                text.push_str(&fragment);
                let updates = [
                    edit("c", name, &text, false), argument_delta(&fragment),
                    edit("c", name, &text, true), other.clone(),
                ];
                for item in updates {
                    assert!(tokio::time::timeout(Duration::from_millis(100), outbox.reserve())
                        .await.expect("edit burst must not fill paused delivery"));
                    original.push((1, item.clone()));
                    outbox.push(envelope(1, vec![item]));
                }
                let q = outbox.inner.lock();
                let pending = q.pending.back().expect("pending edit envelope");
                let StreamEvent::Items { items } = &pending.envelope.event else { panic!("items") };
                assert_eq!(items.len(), 3, "step {step}: one start per call plus one delta");
                assert_eq!(q.pending.len(), 1);
                assert_eq!(q.pending_bytes, encoded_len(&pending.envelope));
                assert!(q.pending_bytes < 512 << 10, "step {step}: {}", q.pending_bytes);
            }
            assert_eq!(outbox.next(0).await, Some(held.clone()), "held batch is immutable");
            let batch = outbox.next(held.seq).await.expect("resume edits");
            let got = items(&batch);
            assert_eq!(running_tools(&got), running_tools(&original));
            assert_eq!(transcript(&got), transcript(&original));
            assert_eq!(got, vec![
                (1, edit("c", name, &text, true)),
                (1, argument_delta(&fragment.repeat(320))),
                (1, other),
            ]);
            assert_eq!(outbox.stats().pending_bytes, 0);
            assert_eq!(outbox.stats().unacked_bytes, batch.envelopes.iter().map(encoded_len).sum::<usize>());
            assert_eq!(outbox.stats().folded, 320 * 4 - 3);
        }
    }

    #[tokio::test]
    async fn paused_edit_delivery_preserves_execution_and_lifetime_barriers() {
        let barriers = [
            output("c", "execution output that the next start resets"),
            live(LiveEvent::ToolEnded { call_id: "c".into(), is_error: false, interruption: None }),
            live(LiveEvent::Process { state: noli_ui_api::ProcessState::Exited, detail: None }),
            edit("c", "apply_patch", "different tool name", true),
            synced(2),
            StreamItem::Thread(ThreadItem::LiveState {
                live: noli_ui_api::LiveState {
                    process: noli_ui_api::ProcessState::NotRunning, process_detail: None,
                    session: None, capabilities: vec![], queue: Default::default(),
                    statuses: vec![], widgets: vec![], subagents: vec![], agent_controls: None,
                    running_tools: vec![], work: None, progress_ms: None, progress_observed_ms: None,
                },
            }),
        ];
        for barrier in barriers {
            let outbox = Outbox::default();
            outbox.push(envelope(1, vec![synced(1)]));
            let held = outbox.next(0).await.expect("paused batch");
            let original = vec![
                (1, edit("c", "edit", "before", true)),
                (1, barrier),
                (1, edit("c", "edit", "after", false)),
                (1, edit("c", "edit", "latest", true)),
            ];
            for (_, item) in &original { outbox.push(envelope(1, vec![item.clone()])); }
            let pending_bytes = outbox.stats().pending_bytes;
            let batch = outbox.next(held.seq).await.expect("resume");
            let got = items(&batch);
            assert_eq!(got, vec![original[0].clone(), original[1].clone(), original[3].clone()]);
            assert_eq!(running_tools(&got), running_tools(&original));
            assert_eq!(pending_bytes, batch.envelopes.iter().map(encoded_len).sum::<usize>());
            let tools = running_tools(&got);
            assert_eq!(tools["c"].output, "", "later starts reset output");
            assert_eq!(tools["c"].arguments["new_text"], "latest");
        }
    }

    #[tokio::test]
    async fn a_lost_response_is_redelivered_and_stale_acks_change_nothing() {
        let outbox = Outbox::default();
        outbox.push(envelope(1, vec![synced(1)]));
        let first = outbox.next(0).await.expect("batch");
        // The response was lost: asking again with the old number repeats it.
        assert_eq!(outbox.next(0).await, Some(first.clone()));
        outbox.push(envelope(1, vec![synced(2)]));
        let second = outbox.next(first.seq).await.expect("next");
        assert_eq!(second.seq, 2);
        assert_eq!(items(&second), vec![(1, synced(2))]);
        // A late duplicate of the first acknowledgement does not skip batch 2.
        assert_eq!(outbox.next(first.seq).await, Some(second));
    }

    #[tokio::test]
    async fn an_unacknowledged_consumer_bounds_bytes_and_close_frees_them() {
        let outbox = std::sync::Arc::new(Outbox::default());
        let chunk = "x".repeat(64 << 10);
        let mut queued = 0;
        // Never pulled, like a frozen webview: pushes stop once full.
        while tokio::time::timeout(Duration::from_millis(20), outbox.reserve())
            .await
            .is_ok_and(|room| room)
        {
            outbox.push(envelope(queued, vec![delta("a", 0, &chunk)]));
            queued += 1;
        }
        let stats = outbox.stats();
        assert!(stats.pending_bytes < PENDING_BYTES + chunk.len() + 1024, "{stats:?}");
        assert!(stats.pending_bytes >= PENDING_BYTES, "{stats:?}");
        assert!(stats.oldest.is_some());
        let waiting = {
            let outbox = std::sync::Arc::clone(&outbox);
            tokio::spawn(async move { outbox.reserve().await })
        };
        let pulling = {
            let outbox = std::sync::Arc::clone(&outbox);
            tokio::spawn(async move { outbox.next(0).await })
        };
        let first = pulling.await.unwrap().expect("one batch");
        assert!(first.envelopes.len() > 1 && first.envelopes.len() < queued as usize);
        outbox.close();
        assert!(!waiting.await.unwrap(), "a blocked pump ends on close");
        assert_eq!(outbox.next(first.seq).await, None);
        let stats = outbox.stats();
        assert_eq!((stats.pending_bytes, stats.pending_envelopes, stats.unacked_bytes), (0, 0, 0));
    }

    /// Tracked bytes must equal the real encoding, including JSON escapes
    /// and cumulative outputs that shrink, or the bound is fiction.
    #[tokio::test]
    async fn tracked_bytes_equal_encoded_bytes_through_escapes_and_shrinking_output() {
        let outbox = Outbox::default();
        outbox.push(envelope(1, vec![synced(1)]));
        let _ = outbox.next(0).await.expect("hold a batch");
        let escaped = "q\"b\\n\n\t\u{1}\u{7f}é😀";
        outbox.push(envelope(1, vec![delta("a", 0, escaped)]));
        for _ in 0..50 {
            outbox.push(envelope(1, vec![delta("a", 0, escaped)]));
        }
        outbox.push(envelope(
            1,
            vec![
                output("c", &"\"".repeat(5000)),
                output("c", "\u{2}short"),
                output("c", &"x\\".repeat(30)),
            ],
        ));
        outbox.push(envelope(2, vec![delta("b", 0, escaped), synced(3)]));
        let pending = outbox.stats().pending_bytes;
        let batch = outbox.next(1).await.expect("batch");
        let encoded: usize = batch.envelopes.iter().map(encoded_len).sum();
        assert_eq!(pending, encoded);
        assert_eq!(outbox.stats().unacked_bytes, encoded);
        assert_eq!(outbox.stats().pending_bytes, 0);
    }

    /// A folded envelope resumes after its newest frame, so committing a
    /// batch with the last checkpoint per stream neither skips nor repeats a
    /// position; checkpoints never cross streams, a frame without one keeps
    /// the previous, and their bytes count toward the bound.
    #[tokio::test]
    async fn folded_envelopes_carry_the_newest_checkpoint_of_their_stream() {
        let outbox = Outbox::default();
        outbox.push(checkpointed(1, vec![synced(1)], "srv", 1));
        let held = outbox.next(0).await.expect("hold a batch");
        assert_eq!(held.envelopes[0].checkpoint.as_ref().map(|c| c.after.0), Some(1));
        outbox.push(checkpointed(1, vec![delta("a", 0, "x")], "srv", 1));
        outbox.push(checkpointed(1, vec![synced(2)], "srv", 2));
        // Live events only: no position, the resume point is unchanged.
        outbox.push(envelope(1, vec![delta("a", 0, "y")]));
        outbox.push(checkpointed(2, vec![synced(7)], "other-srv", 7));
        outbox.push(checkpointed(1, vec![synced(18_446_744_073_709_551_615)], "srv", u64::MAX));
        let pending = outbox.stats().pending_bytes;
        // The held batch is immutable while unacknowledged.
        assert_eq!(outbox.next(0).await, Some(held.clone()));
        let batch = outbox.next(held.seq).await.expect("batch");
        let marks: Vec<(u64, Option<(String, u64)>)> = batch
            .envelopes
            .iter()
            .map(|e| (e.stream_id, e.checkpoint.as_ref().map(|c| (c.server_id.clone(), c.after.0))))
            .collect();
        assert_eq!(
            marks,
            vec![
                (1, Some(("srv".into(), 2))),
                (2, Some(("other-srv".into(), 7))),
                (1, Some(("srv".into(), u64::MAX))),
            ]
        );
        assert_eq!(pending, batch.envelopes.iter().map(encoded_len).sum::<usize>());
        // Absent, the field is not encoded at all (desktop's envelopes).
        assert!(!serde_json::to_string(&envelope(1, vec![synced(1)])).unwrap().contains("checkpoint"));
    }

    /// A 200 KiB entry that never folds into another.
    fn entry(stream: u64, position: u64) -> StreamItem {
        delta(&format!("{stream}:{position}"), 0, &"x".repeat(200 << 10))
    }

    fn waiting(outbox: &Outbox) -> usize {
        outbox.inner.lock().waiting
    }

    /// A server frame carries several entries (up to its own 1 MiB), so
    /// pumps that queued a whole frame whenever any room was left held up
    /// to a frame more than the bound. Two pumps behind an unacknowledged
    /// batch stop within it; pulling again delivers every entry once and in
    /// order, and no frame is split: each envelope resumes after the last
    /// entry it carries.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stalled_pumps_admit_whole_frames_only_while_they_fit() {
        const FRAMES: [u64; 10] = [1, 2, 5, 3, 4, 2, 5, 1, 3, 4];
        let entries: u64 = FRAMES.iter().sum();
        let outbox = std::sync::Arc::new(Outbox::default());
        outbox.push(checkpointed(1, vec![synced(0)], "srv", 0));
        let held = outbox.next(0).await.expect("hold a batch");
        let pumps: Vec<_> = [1_u64, 2]
            .into_iter()
            .map(|stream| {
                let outbox = std::sync::Arc::clone(&outbox);
                tokio::spawn(async move {
                    let mut position = 0;
                    for size in FRAMES {
                        if !outbox.reserve().await {
                            return false;
                        }
                        let frame = (position + 1..=position + size).map(|p| entry(stream, p)).collect();
                        position += size;
                        if !outbox.admit(checkpointed(stream, frame, "srv", position)).await {
                            return false;
                        }
                    }
                    true
                })
            })
            .collect();
        tokio::time::timeout(Duration::from_secs(10), async {
            while waiting(&outbox) == 0 && outbox.inner.lock().held() < PENDING_BYTES {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the pumps stop once a frame no longer fits");
        let stalled = outbox.stats();
        let held_bytes = stalled.pending_bytes + stalled.unacked_bytes;
        let frame = 5 * encoded_len(&entry(2, entries)) + 1024;
        assert!(held_bytes <= PENDING_BYTES, "{held_bytes} bytes wait for a stalled consumer: {stalled:?}");
        assert!(held_bytes + frame > PENDING_BYTES, "the stall filled the outbox: {stalled:?}");
        assert_eq!(outbox.reserve().now_or_never(), None, "no pump reads while the outbox is full");

        let mut applied = held.seq;
        let mut seen = std::collections::BTreeMap::<u64, Vec<u64>>::new();
        while seen.values().map(Vec::len).sum::<usize>() < 2 * entries as usize {
            let batch = tokio::time::timeout(Duration::from_secs(10), outbox.next(applied))
                .await
                .expect("delivery resumes")
                .expect("open");
            for envelope in &batch.envelopes {
                let StreamEvent::Items { items } = &envelope.event else { panic!("not an items envelope") };
                let mut last = None;
                for item in items {
                    let StreamItem::Thread(ThreadItem::Live { event: LiveEvent::StreamDelta { message_id, .. } }) = item else {
                        panic!("not an entry");
                    };
                    let (stream, position) = message_id.split_once(':').expect("entry id");
                    assert_eq!(stream.parse::<u64>().unwrap(), envelope.stream_id);
                    let position = position.parse::<u64>().unwrap();
                    seen.entry(envelope.stream_id).or_default().push(position);
                    last = Some(position);
                }
                let resumes = envelope.checkpoint.as_ref().map(|c| c.after.0);
                assert_eq!(resumes, last, "an envelope resumes after its last whole frame");
            }
            applied = batch.seq;
        }
        for pump in pumps {
            assert!(pump.await.unwrap(), "every frame was admitted");
        }
        let expected: Vec<u64> = (1..=entries).collect();
        assert_eq!(seen.get(&1), Some(&expected), "stream 1 exactly once, in order");
        assert_eq!(seen.get(&2), Some(&expected), "stream 2 exactly once, in order");
        assert_eq!(outbox.stats().pending_bytes, 0);
        assert_eq!(outbox.stats().folded, 0);
    }

    /// An event larger than the bound (a big snapshot) is admitted alone: it
    /// waits until nothing is pending or unacknowledged, holds every pump
    /// back meanwhile, goes out as a batch of its own, and nothing joins it
    /// until it is acknowledged. An admission dropped while it waits (an
    /// aborted pump) releases the others; closing ends one.
    #[tokio::test]
    async fn an_oversized_frame_is_admitted_alone() {
        let outbox = Outbox::default();
        outbox.push(envelope(1, vec![synced(1)]));
        let first = outbox.next(0).await.expect("hold a batch");
        outbox.push(envelope(2, vec![delta("small", 0, "x")]));
        let big = envelope(1, vec![delta("big", 0, &"x".repeat(PENDING_BYTES))]);
        let admit = outbox.admit(big.clone());
        tokio::pin!(admit);
        assert_eq!((&mut admit).now_or_never(), None, "held behind what waits");
        assert_eq!(waiting(&outbox), 1);
        assert_eq!(outbox.reserve().now_or_never(), None, "no pump reads while it waits");

        let second = outbox.next(first.seq).await.expect("the small event goes first");
        assert_eq!(items(&second), vec![(2, delta("small", 0, "x"))]);
        assert_eq!((&mut admit).now_or_never(), None, "held behind the unacknowledged batch");
        let third = outbox.next(second.seq);
        tokio::pin!(third);
        assert_eq!((&mut third).now_or_never(), None, "nothing else is pending");
        assert_eq!(admit.now_or_never(), Some(true), "admitted once nothing is held");
        assert_eq!(waiting(&outbox), 0);
        let third = third.await.expect("the large event");
        assert_eq!(third.envelopes, vec![big.clone()], "sent alone");
        assert_eq!(outbox.stats().unacked_bytes, encoded_len(&big));
        assert!(outbox.stats().unacked_bytes > PENDING_BYTES);

        // Nothing joins it while it is unacknowledged.
        let small = envelope(2, vec![synced(2)]);
        {
            let admit = outbox.admit(small.clone());
            tokio::pin!(admit);
            assert_eq!((&mut admit).now_or_never(), None);
            assert_eq!(waiting(&outbox), 1);
        }
        assert_eq!(waiting(&outbox), 0, "a dropped admission stops holding pumps back");
        let admit = outbox.admit(small);
        tokio::pin!(admit);
        assert_eq!((&mut admit).now_or_never(), None);
        outbox.close();
        assert_eq!(admit.now_or_never(), Some(false), "closing ends a waiting admission");
        assert_eq!(waiting(&outbox), 0);
        let stats = outbox.stats();
        assert_eq!((stats.pending_bytes, stats.pending_envelopes, stats.unacked_bytes), (0, 0, 0));
    }
}
