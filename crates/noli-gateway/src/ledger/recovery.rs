//! Startup finalization before any new upstream work is admitted.

use rusqlite::Connection;

use super::RecoveryReport;
use super::store::database;
use crate::store::StoreError;

pub(super) fn recover(conn: &mut Connection, now_ms: i64) -> Result<RecoveryReport, StoreError> {
    let tx = conn.transaction().map_err(database)?;
    let interrupted_requests = {
        let mut statement = tx
            .prepare("SELECT id FROM requests WHERE status='open'")
            .map_err(database)?;
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(database)?
    };
    let interrupted = {
        let mut statement = tx
            .prepare("SELECT id FROM attempts WHERE status='open'")
            .map_err(database)?;
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(database)?
    };
    let attempts = tx
        .execute(
            "UPDATE attempts SET status = 'interrupted', finished_ms = ?1, failure_json = ?2 WHERE status = 'open'",
            rusqlite::params![now_ms, serde_json::to_string(&super::AttemptFailure::Interrupted).map_err(database)?],
        )
        .map_err(database)?;
    // Also includes a request that crashed after admission but before its first
    // attempt, or after its last attempt but before request finalization.
    let requests = tx
        .execute(
            "UPDATE requests SET status = 'interrupted', finished_ms = ?1 WHERE status = 'open'",
            [now_ms],
        )
        .map_err(database)?;
    for id in interrupted {
        crate::replica::usage::enqueue(&tx, &id)?;
    }
    for id in interrupted_requests {
        crate::replica::usage::enqueue_request(&tx, &id)?;
        super::aggregate::refresh_caller_request(&tx, &id)?;
    }
    tx.commit().map_err(database)?;
    Ok(RecoveryReport {
        requests_interrupted: requests as u64,
        attempts_interrupted: attempts as u64,
    })
}
