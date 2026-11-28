//! Core errors and their translation to boundary C (ARCHITECTURE.md section 9).

use std::path::PathBuf;

use noli_ui_api::{ErrorClass, Retry, UiError};

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("database error: {0}")]
    Storage(#[from] rusqlite::Error),
    #[error("database migration failed: {0}")]
    Migration(#[from] rusqlite_migration::Error),
    #[error("database schema version {found} is newer than this build supports ({supported})")]
    SchemaTooNew { found: u32, supported: u32 },
    #[error("could not back up the database to {} before migrating: {source}", backup.display())]
    Backup {
        backup: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not start the database checkpoint thread: {0}")]
    Checkpointer(#[source] std::io::Error),
    #[error("could not encode or decode a stored record: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("stored data violates an invariant: {0}")]
    Corrupt(String),
    #[error("unknown thread {0}")]
    UnknownThread(String),
    #[error("unknown project {0}")]
    UnknownProject(String),
    #[error("unknown operation {0}")]
    UnknownOperation(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("{message}")]
    Conflict { code: &'static str, message: String },
}

impl CoreError {
    pub(crate) fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::Conflict {
            code,
            message: message.into(),
        }
    }

    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Storage(_)
            | Self::Migration(_)
            | Self::SchemaTooNew { .. }
            | Self::Backup { .. }
            | Self::Checkpointer(_) => ErrorClass::Storage,
            Self::Serialization(_) | Self::Corrupt(_) => ErrorClass::Internal,
            Self::UnknownThread(_)
            | Self::UnknownProject(_)
            | Self::UnknownOperation(_)
            | Self::InvalidInput(_) => ErrorClass::Input,
            Self::Conflict { .. } => ErrorClass::Conflict,
        }
    }

    /// Stable, machine-readable code within the class.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Storage(_) => "database_error",
            Self::Migration(_) => "migration_failed",
            Self::SchemaTooNew { .. } => "schema_too_new",
            Self::Backup { .. } => "backup_failed",
            Self::Checkpointer(_) => "checkpointer_failed",
            Self::Serialization(_) => "serialization_failed",
            Self::Corrupt(_) => "invariant_violated",
            Self::UnknownThread(_) => "unknown_thread",
            Self::UnknownProject(_) => "unknown_project",
            Self::UnknownOperation(_) => "unknown_operation",
            Self::InvalidInput(_) => "invalid_input",
            Self::Conflict { code, .. } => code,
        }
    }

    /// Translates the error for the UI. Storage and internal errors get a fixed
    /// message: raw SQLite or serde text is logged, never shown.
    pub fn to_ui(&self, correlation_id: &str) -> UiError {
        let class = self.class();
        let message = match class {
            ErrorClass::Storage => {
                if let Some(suppressed) = should_log(class, self) {
                    tracing::error!(correlation_id, error = %self, suppressed, "storage error");
                }
                match self {
                    Self::SchemaTooNew { .. } => {
                        "The database was created by a newer version of Noli. Update Noli to open it.".to_owned()
                    }
                    Self::Migration(_) | Self::Backup { .. } => {
                        "The database could not be upgraded. The previous database was left unchanged.".to_owned()
                    }
                    _ => "The database could not be read or written.".to_owned(),
                }
            }
            ErrorClass::Internal => {
                if let Some(suppressed) = should_log(class, self) {
                    tracing::error!(correlation_id, error = %self, suppressed, "internal error");
                }
                "Something went wrong inside Noli. Details were written to the log.".to_owned()
            }
            _ => self.to_string(),
        };
        UiError {
            class,
            code: self.code().to_owned(),
            message,
            correlation_id: correlation_id.to_owned(),
            retry: self.retry(),
        }
    }

    /// Whether retrying can help: only when SQLite was busy or locked.
    pub fn retry(&self) -> Retry {
        match self {
            Self::Storage(rusqlite::Error::SqliteFailure(e, _))
                if matches!(
                    e.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) =>
            {
                Retry::Now
            }
            _ => Retry::Never,
        }
    }
}

/// The last logged storage/internal error, when it was logged, and how many
/// identical repeats were suppressed since (PERFORMANCE.md section 10).
#[derive(Default)]
struct Repeats {
    last: Option<(ErrorClass, String, std::time::Instant)>,
    suppressed: u64,
}
static REPEATS: parking_lot::Mutex<Repeats> = parking_lot::Mutex::new(Repeats { last: None, suppressed: 0 });
const REPEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3600);

impl Repeats {
    /// `Some(suppressed repeats)` when this error should be logged at `now`:
    /// a new or different error at once, an identical repeat at most hourly.
    fn admit(&mut self, class: ErrorClass, text: String, now: std::time::Instant) -> Option<u64> {
        let repeat = self.last.as_ref().is_some_and(|(last_class, last_text, at)| {
            *last_class == class && *last_text == text && now.duration_since(*at) < REPEAT_INTERVAL
        });
        if repeat {
            self.suppressed += 1;
            return None;
        }
        self.last = Some((class, text, now));
        Some(std::mem::take(&mut self.suppressed))
    }
}

/// A failing database otherwise writes one line per request.
fn should_log(class: ErrorClass, error: &CoreError) -> Option<u64> {
    REPEATS.lock().admit(class, error.to_string(), std::time::Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_errors_log_once_then_hourly_and_changes_log_at_once() {
        let mut repeats = Repeats::default();
        let start = std::time::Instant::now();
        let at = |seconds: u64| start + std::time::Duration::from_secs(seconds);
        assert_eq!(repeats.admit(ErrorClass::Storage, "disk I/O".into(), at(0)), Some(0));
        for second in 1..100 {
            assert_eq!(repeats.admit(ErrorClass::Storage, "disk I/O".into(), at(second)), None);
        }
        assert_eq!(repeats.admit(ErrorClass::Storage, "disk I/O".into(), at(3600)), Some(99), "hourly, with the suppressed count");
        assert_eq!(repeats.admit(ErrorClass::Storage, "disk I/O".into(), at(3601)), None);
        assert_eq!(repeats.admit(ErrorClass::Storage, "locked".into(), at(3602)), Some(1), "a changed error logs at once");
        assert_eq!(repeats.admit(ErrorClass::Internal, "locked".into(), at(3603)), Some(0), "so does a changed class");
    }
}
