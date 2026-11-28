//! Schema versioning (ARCHITECTURE.md section 11).
//!
//! The schema version is SQLite's `user_version`. Migrations are ordered and
//! run in one transaction at open. Before an existing database file is
//! migrated, a consistent copy is written next to it as
//! `<db>.pre-migration-v<N>`, where `N` is the version being migrated from.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};

use crate::CoreError;

const MIGRATIONS: &[M<'static>] = &[M::up(include_str!("../migrations/0001_schema.sql"))];

/// The schema version this build migrates to.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

pub(crate) fn migrations() -> Migrations<'static> {
    Migrations::from_slice(MIGRATIONS)
}

pub(crate) fn configure(conn: &Connection) -> Result<(), CoreError> {
    conn.pragma_update(None, "foreign_keys", true)?;
    // In-memory databases report `memory` and ignore the request.
    conn.pragma_update_and_check(None, "journal_mode", "wal", |_| Ok(()))?;
    conn.pragma_update(None, "synchronous", "normal")?;
    // Overwrite replaced/deleted SQLite cell content rather than leaving
    // sensitive input in database freelist pages.
    conn.pragma_update(None, "secure_delete", true)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(())
}

pub(crate) fn user_version(conn: &Connection) -> Result<u32, CoreError> {
    Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

/// Brings `conn` to the latest version of `migrations`. `file` is the
/// database's path, or `None` for an in-memory database (never backed up).
pub(crate) fn migrate(
    conn: &mut Connection,
    file: Option<&Path>,
    migrations: &Migrations<'_>,
) -> Result<(), CoreError> {
    let current = user_version(conn)?;
    let pending = migrations.pending_migrations(conn)?;
    let latest = current.checked_add_signed(pending).ok_or_else(|| {
        CoreError::Corrupt(format!(
            "schema version {current} with {pending} pending migrations"
        ))
    })?;
    if current > latest {
        return Err(CoreError::SchemaTooNew {
            found: current,
            supported: latest,
        });
    }
    if current == latest {
        return Ok(());
    }
    let backed_up = if let Some(path) = file
        && has_content(conn)?
    {
        backup(conn, &backup_path(path, current))?;
        Some(path)
    } else {
        None
    };
    migrations.to_latest(conn)?;
    if let Some(path) = backed_up {
        noli_sqlite::prune_migration_backups(path, &backup_path(path, current));
    }
    tracing::info!(from = current, to = latest, "database migrated");
    Ok(())
}
/// The backup written before migrating `db` from version `from`.
pub fn backup_path(db: &Path, from: u32) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(format!(".pre-migration-v{from}"));
    PathBuf::from(name)
}

fn has_content(conn: &Connection) -> Result<bool, CoreError> {
    let objects: i64 =
        conn.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
    Ok(objects > 0)
}

/// Writes a transactionally consistent copy (including anything still in the
/// WAL) to a temporary file, then renames it into place so a crash never
/// leaves a half-written backup under the final name.
fn backup(conn: &Connection, target: &Path) -> Result<(), CoreError> {
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let io_err = |source| CoreError::Backup {
        backup: target.to_path_buf(),
        source,
    };
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_err(e)),
    }
    let tmp_str = tmp.to_str().ok_or_else(|| {
        io_err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "backup path is not valid UTF-8",
        ))
    })?;
    conn.execute("VACUUM INTO ?1", [tmp_str])?;
    std::fs::rename(&tmp, target).map_err(io_err)?;
    tracing::info!(backup = %target.display(), "database backed up before migration");
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn failing_migrations() -> Migrations<'static> {
        Migrations::new(vec![
            // Valid first statement, then a failing one: the whole migration
            // must roll back, including the first statement.
            M::up("CREATE TABLE half_done (x INTEGER); INSERT INTO no_such_table VALUES (1);"),
        ])
    }

    fn seed_unversioned(path: &Path) {
        let conn = Connection::open(path).expect("open");
        configure(&conn).expect("configure");
        conn.execute_batch(include_str!("../migrations/0001_schema.sql"))
            .expect("unversioned schema");
        conn.execute(
            "INSERT INTO command_receipts (command_id, thread_id, created_ms) VALUES ('c1', 't1', 1)",
            [],
        )
        .expect("seed");
    }

    #[test]
    fn failed_migration_leaves_database_and_backup_at_previous_version() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("noli.db");
        seed_unversioned(&db);

        let mut conn = Connection::open(&db).expect("reopen");
        configure(&conn).expect("configure");
        let err = migrate(&mut conn, Some(&db), &failing_migrations())
            .expect_err("bad migration must fail");
        assert!(matches!(err, CoreError::Migration(_)), "{err:?}");

        // The live database is untouched: still unversioned, data intact, no partial table.
        assert_eq!(user_version(&conn).expect("version"), 0);
        let receipts: i64 = conn
            .query_row("SELECT count(*) FROM command_receipts", [], |r| r.get(0))
            .expect("count");
        assert_eq!(receipts, 1);
        let half: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = 'half_done'",
                [],
                |r| r.get(0),
            )
            .expect("schema");
        assert_eq!(half, 0);
        drop(conn);

        // The backup holds the pre-migration content.
        let backup = backup_path(&db, 0);
        let copy = Connection::open(&backup).expect("open backup");
        assert_eq!(user_version(&copy).expect("version"), 0);
        let receipt: String = copy
            .query_row("SELECT command_id FROM command_receipts", [], |r| r.get(0))
            .expect("row");
        assert_eq!(receipt, "c1");
    }

    #[test]
    fn successful_migration_of_existing_file_writes_backup_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("noli.db");
        seed_unversioned(&db);

        let good = Migrations::new(vec![M::up(
            "ALTER TABLE command_receipts ADD COLUMN note TEXT;",
        )]);
        let mut conn = Connection::open(&db).expect("reopen");
        configure(&conn).expect("configure");
        migrate(&mut conn, Some(&db), &good).expect("migration");
        assert_eq!(user_version(&conn).expect("version"), 1);

        let copy = Connection::open(backup_path(&db, 0)).expect("open backup");
        assert_eq!(user_version(&copy).expect("version"), 0);
        let has_note: i64 = copy
            .query_row(
                "SELECT count(*) FROM pragma_table_info('command_receipts') WHERE name = 'note'",
                [],
                |r| r.get(0),
            )
            .expect("columns");
        assert_eq!(has_note, 0, "backup must be the pre-migration schema");
    }

    #[test]
    fn new_file_is_not_backed_up() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("noli.db");
        let mut conn = Connection::open(&db).expect("open");
        configure(&conn).expect("configure");
        migrate(&mut conn, Some(&db), &migrations()).expect("baseline");
        assert!(!backup_path(&db, 0).exists());
    }
}
