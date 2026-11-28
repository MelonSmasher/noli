//! Server-owned follow-up queue projection. Event order is start order. A hold
//! also covers accepted prompts stopped before their native turn starts.

use noli_ui_api::MessageQueue;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{CoreError, DecidedEvent, ThreadId};

pub(crate) fn load(conn: &Connection, thread: &ThreadId) -> Result<MessageQueue, CoreError> {
    let state: Option<String> = conn.query_row(
        "SELECT state FROM message_queues WHERE thread_id = ?1",
        [thread.as_str()],
        |row| row.get(0),
    ).optional()?;
    Ok(state.map(|state| serde_json::from_str(&state)).transpose()?.unwrap_or_default())
}

/// Most server-owned queued messages one thread may hold. New admissions check it
/// inside their decision transaction so concurrent admissions cannot exceed it.
/// Replay never applies it: history accepted before the cap must rebuild intact.
pub(crate) const MAX_QUEUED_MESSAGES: usize = 100;

/// Admission policy for a new decision, after its predecessors in the same
/// transaction have projected. A reused identity keeps the projection's
/// `queued.exists` error, and a rejected command rolls back, so its identity
/// stays reusable.
pub(crate) fn validate_admission(conn: &Connection, thread: &ThreadId, event: &DecidedEvent) -> Result<(), CoreError> {
    let DecidedEvent::QueuedMessageAdded { message } = event else { return Ok(()) };
    let full: bool = conn.prepare_cached(
        "SELECT COALESCE((SELECT json_array_length(state, '$.items') FROM message_queues WHERE thread_id = ?1), 0) >= ?3
            AND NOT EXISTS(SELECT 1 FROM queued_message_identities WHERE id = ?2)",
    )?.query_row(params![thread.as_str(), message.id, MAX_QUEUED_MESSAGES as i64], |row| row.get(0))?;
    if full {
        return Err(CoreError::conflict("queued.full", "The queue holds 100 messages. Send, remove or wait for one to start before queuing more."));
    }
    Ok(())
}

fn gone() -> CoreError {
    CoreError::conflict("queued.gone", "The queued message has already started or was removed.")
}

/// Returns whether the queue changed. Content validation belongs to the same
/// runtime path that validates turns.send, not to event replay.
pub(crate) fn project(
    conn: &Connection,
    thread: &ThreadId,
    seq: i64,
    now: i64,
    event: &DecidedEvent,
) -> Result<bool, CoreError> {
    let mut queue = load(conn, thread)?;
    match event {
        DecidedEvent::MessageQueueRevisionChecked { expected_revision } => {
            if queue.revision != *expected_revision {
                return Err(CoreError::conflict("queued.changed", "The queue changed in another window. Refresh before editing."));
            }
            return Ok(false);
        }
        DecidedEvent::QueuedMessageAdded { message } => {
            let inserted = conn.execute("INSERT OR IGNORE INTO queued_message_identities(id,thread_id,accepted_seq) VALUES (?1,?2,?3)", params![message.id, thread.as_str(), seq])?;
            if inserted != 1 {
                return Err(CoreError::conflict("queued.exists", "This queued message identity was already accepted."));
            }
            // Admission caps new adds; replay keeps every accepted add.
            queue.items.push(message.clone());
            // Queuing is user-authored work even before native admission.
            conn.execute("UPDATE threads SET state = 'active' WHERE id = ?1 AND state = 'draft'", [thread.as_str()])?;
        }
        DecidedEvent::QueuedMessageEdited { id, text, context_source, images } => {
            let message = queue.items.iter_mut().find(|item| item.id == *id).ok_or_else(gone)?;
            message.text.clone_from(text);
            message.context_source.clone_from(context_source);
            message.images.clone_from(images);
            message.updated_ms = now;
        }
        DecidedEvent::QueuedMessageMoved { id, before_id } => {
            let from = queue.items.iter().position(|item| item.id == *id).ok_or_else(gone)?;
            let before = before_id.as_ref().map(|before_id| {
                queue.items.iter().position(|item| item.id == *before_id).ok_or_else(gone)
            }).transpose()?;
            if before == Some(from) {
                return Ok(false);
            }
            // Compute the destination before removing, then account for the
            // left shift when the moving item preceded its destination.
            let to = before.unwrap_or(queue.items.len());
            let to = if to > from { to - 1 } else { to };
            if from == to {
                return Ok(false);
            }
            let message = queue.items.remove(from);
            queue.items.insert(to, message);
        }
        DecidedEvent::QueuedMessageRemoved { id } | DecidedEvent::QueuedMessageStarted { id, .. } => {
            let index = queue.items.iter().position(|item| item.id == *id).ok_or_else(gone)?;
            queue.items.remove(index);
        }
        DecidedEvent::MessageQueueHeld { reason } => {
            let accepted_held: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND held=1) OR EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND state='pending' AND held=1)", [thread.as_str()], |row| row.get(0))?;
            if (queue.items.is_empty() && !accepted_held) || queue.held == Some(*reason) {
                return Ok(false);
            }
            queue.held = Some(*reason);
        }
        DecidedEvent::MessageQueueResumed => {
            if queue.held.take().is_none() {
                return Ok(false);
            }
        }
        _ => return Err(CoreError::Corrupt("non-queue event sent to queue projection".into())),
    }
    if queue.items.is_empty() {
        let accepted_held: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND held=1) OR EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND state='pending' AND held=1)", [thread.as_str()], |row| row.get(0))?;
        if !accepted_held { queue.held = None; }
    }
    queue.revision = queue.revision.checked_add(1)
        .ok_or_else(|| CoreError::conflict("queued.revision_exhausted", "The queue revision is exhausted."))?;
    // Keep the empty projection: deleting it would reset revision and allow ABA.
    conn.execute(
        "INSERT INTO message_queues (thread_id, state) VALUES (?1, ?2)
         ON CONFLICT(thread_id) DO UPDATE SET state = excluded.state",
        params![thread.as_str(), serde_json::to_string(&queue)?],
    )?;
    Ok(true)
}
