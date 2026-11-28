//! Receipts of client mutations, keyed by the client's command id. The
//! receipt (id, fingerprint, whether and how it finished) is kept forever so
//! a command id never runs twice, however late a retry arrives; only the
//! stored outcome expires.

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::CoreError;
use crate::store::Core;

/// What [`Core::receipt_begin`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptBegin {
    /// New: the caller runs the command, then calls [`Core::receipt_finish`].
    Started,
    /// Same command, still running.
    Running,
    /// Same command, already finished. `outcome` is `None` once expired.
    Finished {
        succeeded: bool,
        outcome: Option<String>,
    },
    /// The id was used for a different command.
    Mismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub fingerprint: String,
    pub finished: bool,
    pub succeeded: bool,
    /// `None` while running and once expired.
    pub outcome: Option<String>,
}

impl Core {
    /// Records a new receipt, or reports the existing one, atomically.
    pub fn receipt_begin(
        &self,
        command_id: &str,
        fingerprint: &str,
        now_ms: i64,
    ) -> Result<ReceiptBegin, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT INTO rpc_receipts (command_id, fingerprint, created_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT (command_id) DO NOTHING",
            params![command_id, fingerprint, now_ms],
        )?;
        let begin = if inserted == 1 {
            ReceiptBegin::Started
        } else {
            let receipt = load(&tx, command_id)?
                .ok_or_else(|| CoreError::Corrupt(format!("receipt {command_id} vanished")))?;
            if receipt.fingerprint != fingerprint {
                ReceiptBegin::Mismatch
            } else if receipt.finished {
                ReceiptBegin::Finished {
                    succeeded: receipt.succeeded,
                    outcome: receipt.outcome,
                }
            } else {
                ReceiptBegin::Running
            }
        };
        tx.commit()?;
        Ok(begin)
    }

    /// Finishes a running receipt. `outcome` must be JSON.
    pub fn receipt_finish(
        &self,
        command_id: &str,
        succeeded: bool,
        outcome: &str,
        now_ms: i64,
    ) -> Result<(), CoreError> {
        let changed = self.conn().execute(
            "UPDATE rpc_receipts SET finished = 1, succeeded = ?2, outcome = ?3, finished_ms = ?4
             WHERE command_id = ?1 AND finished = 0",
            params![command_id, succeeded, outcome, now_ms],
        )?;
        if changed == 0 {
            return Err(CoreError::conflict(
                "receipt_not_running",
                format!("command {command_id} has no running receipt"),
            ));
        }
        Ok(())
    }

    pub fn receipt(&self, command_id: &str) -> Result<Option<Receipt>, CoreError> {
        load(&*self.read()?, command_id)
    }

    /// At startup: no command survives a restart, so every running receipt
    /// finishes as failed with `outcome`. Returns how many.
    pub fn finish_running_receipts(&self, outcome: &str, now_ms: i64) -> Result<u64, CoreError> {
        let changed = self.conn().execute(
            "UPDATE rpc_receipts SET finished = 1, succeeded = 0, outcome = ?1, finished_ms = ?2
             WHERE finished = 0",
            params![outcome, now_ms],
        )?;
        Ok(changed as u64)
    }

    /// Drops the outcome of receipts finished before `older_than_ms`. The
    /// receipts themselves are kept. Returns how many outcomes were dropped.
    pub fn expire_receipt_results(&self, older_than_ms: i64) -> Result<u64, CoreError> {
        let changed = self.conn().execute(
            "UPDATE rpc_receipts SET outcome = NULL
             WHERE outcome IS NOT NULL AND finished_ms < ?1",
            [older_than_ms],
        )?;
        Ok(changed as u64)
    }
}

fn load(conn: &rusqlite::Connection, command_id: &str) -> Result<Option<Receipt>, CoreError> {
    Ok(conn
        .query_row(
            "SELECT fingerprint, finished, succeeded, outcome FROM rpc_receipts WHERE command_id = ?1",
            [command_id],
            |r| {
                Ok(Receipt {
                    fingerprint: r.get(0)?,
                    finished: r.get(1)?,
                    succeeded: r.get(2)?,
                    outcome: r.get(3)?,
                })
            },
        )
        .optional()?)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_command_id_runs_once_and_is_never_reused() {
        let core = Core::open_in_memory().unwrap();
        assert_eq!(
            core.receipt_begin("c", "f", 1).unwrap(),
            ReceiptBegin::Started
        );
        assert_eq!(
            core.receipt_begin("c", "f", 2).unwrap(),
            ReceiptBegin::Running
        );
        assert_eq!(
            core.receipt_begin("c", "g", 2).unwrap(),
            ReceiptBegin::Mismatch
        );
        core.receipt_finish("c", true, r#"{"ok":1}"#, 10).unwrap();
        assert!(
            core.receipt_finish("c", true, "{}", 11).is_err(),
            "finishes once"
        );
        assert_eq!(
            core.receipt_begin("c", "f", 12).unwrap(),
            ReceiptBegin::Finished {
                succeeded: true,
                outcome: Some(r#"{"ok":1}"#.into())
            }
        );

        // Expiry drops only the outcome: the id stays taken.
        assert_eq!(core.expire_receipt_results(10).unwrap(), 0, "not older");
        assert_eq!(core.expire_receipt_results(11).unwrap(), 1);
        assert_eq!(
            core.receipt_begin("c", "f", 13).unwrap(),
            ReceiptBegin::Finished {
                succeeded: true,
                outcome: None
            }
        );
        assert_eq!(
            core.receipt_begin("c", "g", 13).unwrap(),
            ReceiptBegin::Mismatch
        );
    }

    #[test]
    fn restart_fails_running_receipts_only() {
        let core = Core::open_in_memory().unwrap();
        core.receipt_begin("done", "f", 1).unwrap();
        core.receipt_finish("done", true, "1", 2).unwrap();
        core.receipt_begin("running", "f", 1).unwrap();
        assert_eq!(core.finish_running_receipts("\"lost\"", 3).unwrap(), 1);
        let running = core.receipt("running").unwrap().unwrap();
        assert_eq!(
            (
                running.finished,
                running.succeeded,
                running.outcome.as_deref()
            ),
            (true, false, Some("\"lost\""))
        );
        assert!(core.receipt("done").unwrap().unwrap().succeeded);
        assert_eq!(core.receipt("never").unwrap(), None);
    }
}
