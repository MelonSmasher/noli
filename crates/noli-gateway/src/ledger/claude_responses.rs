//! Durable `msg_` → `req_` map for `cc_prev_req` across server restarts.
//!
//! Native `claude --resume` reads `requestId` back from the transcript's
//! assistant message. Noli keeps the pair per root conversation (the
//! deterministic managed conversation id), so the first request after a
//! restart or resume still resolves `previousMessageId` to its request id.
use super::store::{GatewayStore, database};
use crate::store::StoreError;
use rusqlite::{OptionalExtension, params};

/// Native transcript retention (`cleanupPeriodDays` default 30).
pub const RETENTION_MS: i64 = 30 * 86_400_000;
/// Newest pairs kept per conversation; a resumed turn needs only the last one.
pub const PER_CONVERSATION: i64 = 64;

fn valid(conversation: &str, message_id: &str, request_id: &str) -> bool {
    conversation.len() == 36
        && message_id.starts_with("msg_") && message_id.len() <= 256
        && request_id.starts_with("req_") && request_id.len() <= 36
}

impl GatewayStore {
    /// Records one received response and prunes the conversation's overflow
    /// and every expired pair in the same transaction. Invalid ids are ignored.
    pub async fn record_claude_response(&self, conversation: String, message_id: String, request_id: String, now_ms: i64) -> Result<(), StoreError> {
        if !valid(&conversation, &message_id, &request_id) { return Ok(()); }
        self.write(move |conn| {
            let tx = conn.transaction().map_err(database)?;
            tx.execute(
                "INSERT INTO claude_response_ids(message_id,request_id,conversation,created_ms) VALUES (?1,?2,?3,?4) \
                 ON CONFLICT(message_id) DO NOTHING",
                params![message_id, request_id, conversation, now_ms],
            ).map_err(database)?;
            tx.execute(
                "DELETE FROM claude_response_ids WHERE conversation=?1 AND message_id NOT IN \
                 (SELECT message_id FROM claude_response_ids WHERE conversation=?1 ORDER BY created_ms DESC, message_id DESC LIMIT ?2)",
                params![conversation, PER_CONVERSATION],
            ).map_err(database)?;
            tx.execute("DELETE FROM claude_response_ids WHERE created_ms < ?1", [now_ms.saturating_sub(RETENTION_MS)]).map_err(database)?;
            tx.commit().map_err(database)
        }).await
    }

    /// On-demand lookup on the calling (blocking) thread: the unexpired `req_`
    /// recorded for `message_id` in this conversation only.
    pub fn claude_request_for(&self, conversation: &str, message_id: &str, now_ms: i64) -> Result<Option<String>, StoreError> {
        self.read_blocking(|conn| conn.query_row(
            "SELECT request_id FROM claude_response_ids WHERE message_id=?1 AND conversation=?2 AND created_ms >= ?3",
            params![message_id, conversation, now_ms.saturating_sub(RETENTION_MS)],
            |row| row.get(0),
        ).optional().map_err(database))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const CONVERSATION: &str = "00000000-0000-4000-8000-000000000001";
    const OTHER: &str = "00000000-0000-4000-8000-000000000002";

    #[tokio::test]
    async fn pairs_survive_reopen_and_are_scoped_bounded_and_expiring() {
        let dir = tempfile::tempdir().unwrap();
        let now = 10 * RETENTION_MS;
        {
            let store = GatewayStore::open(dir.path()).unwrap();
            store.record_claude_response(CONVERSATION.into(), "msg_first".into(), "req_first".into(), now).await.unwrap();
            // A second record of the same message keeps the first pair.
            store.record_claude_response(CONVERSATION.into(), "msg_first".into(), "req_other".into(), now).await.unwrap();
            store.record_claude_response(CONVERSATION.into(), "not-a-message".into(), "req_x".into(), now).await.unwrap();
        }
        // A restarted server resolves the pair from disk.
        let store = GatewayStore::open(dir.path()).unwrap();
        assert_eq!(store.claude_request_for(CONVERSATION, "msg_first", now).unwrap().as_deref(), Some("req_first"));
        assert_eq!(store.claude_request_for(OTHER, "msg_first", now).unwrap(), None, "conversation scoped");
        assert_eq!(store.claude_request_for(CONVERSATION, "not-a-message", now).unwrap(), None);
        assert_eq!(store.claude_request_for(CONVERSATION, "msg_first", now + RETENTION_MS + 1).unwrap(), None, "expired");
        // Per-conversation bound keeps only the newest pairs.
        for index in 0..PER_CONVERSATION {
            store.record_claude_response(CONVERSATION.into(), format!("msg_{index}"), format!("req_{index}"), now + 1 + index).await.unwrap();
        }
        assert_eq!(store.claude_request_for(CONVERSATION, "msg_first", now).unwrap(), None, "oldest evicted");
        assert_eq!(store.claude_request_for(CONVERSATION, "msg_0", now).unwrap().as_deref(), Some("req_0"));
        // Expired pairs are deleted on the next write.
        store.record_claude_response(OTHER.into(), "msg_late".into(), "req_late".into(), now + 2 * RETENTION_MS).await.unwrap();
        let rows: i64 = store.read_blocking(|conn| conn.query_row("SELECT count(*) FROM claude_response_ids", [], |row| row.get(0)).map_err(database)).unwrap();
        assert_eq!(rows, 1);
    }
}
