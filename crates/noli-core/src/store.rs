//! The core: event log, projections, the journal, command transactions and
//! the outbox (ARCHITECTURE.md section 2).
//!
//! Every write is one SQLite transaction on the writer connection. It appends
//! a journal entry per changed entity in that transaction, calls the journal
//! hook once it has committed, and returns the [`Changes`] it made. Methods
//! hold the writer's lock only while they run, never across an `.await`.
//!
//! Pure reads never take the writer's lock: [`Core::read`] runs them on a
//! pooled read-only WAL connection, in one deferred transaction. WAL
//! checkpoints, with their WAL and database fsyncs, run on a dedicated
//! connection and thread (`noli_sqlite::Checkpointer`) instead of inside the
//! commit that crossed SQLite's automatic threshold, under the writer's lock (#275).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, MutexGuard, RwLock};

use noli_protocol::{
    AgentError, AgentEvent, NativeEntryId, NativeRequestId, NativeSessionId, ResumeHandle,
};
use noli_ui_api::{
    Cursor, DatabaseStatus, MAX_HISTORY_PAGE, MAX_TURN_MARKS, Project, Settlement, TURN_MARK_PREVIEW_CHARS,
    ThreadActivity, ThreadSettings, ThreadState, ThreadSummary, TimelineItem, TurnMark, Workspace,
};
use noli_sqlite::{Checkpointer, Checkpoints, ReadLease, ReadPool};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::CoreError;
use crate::events::{
    AttentionReason, DecidedEvent, EVENT_VERSION, EventBody, ObservedEvent, StoredEvent,
};
use crate::forge;
use crate::ids::{BindingId, CommandId, OperationId, ProjectId, ThreadId};
use crate::journal::{self, JournalEntry, JournalFilter};
use crate::migrate;
use crate::outbox::{
    Claim, NewOperation, OperationRecord, OperationState, PendingOperation, RecoveryReport,
};
use crate::projection::{
    Collector, RawTimelineItem, load_item, project_decided, project_observed, require_binding_of,
};

/// One timeline item as of a commit.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineChange {
    pub thread_id: ThreadId,
    /// The journal entry of this change.
    pub position: Cursor,
    pub item: TimelineItem,
}

/// What a write changed, as of its commit. `threads` carry
/// [`ThreadActivity::Idle`]; the runtime owns activity.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    pub timeline: Vec<TimelineChange>,
    /// Archived threads included.
    pub threads: Vec<ThreadSummary>,
    pub projects: Vec<Project>,
    /// Each with the position of its removal.
    pub removed_projects: Vec<(ProjectId, Cursor)>,
    /// The position of the settings change, when they changed.
    pub settings: Option<Cursor>,
}

impl Changes {
    /// Merges a later write's changes: the later state of an entity wins.
    pub fn extend(&mut self, other: Changes) {
        for change in other.timeline {
            match self
                .timeline
                .iter_mut()
                .find(|c| c.thread_id == change.thread_id && c.item.id == change.item.id)
            {
                Some(slot) => *slot = change,
                None => self.timeline.push(change),
            }
        }
        for thread in other.threads {
            match self.threads.iter_mut().find(|t| t.id == thread.id) {
                Some(slot) => *slot = thread,
                None => self.threads.push(thread),
            }
        }
        for (id, position) in other.removed_projects {
            self.projects.retain(|p| p.id != id.as_str());
            self.removed_projects.push((id, position));
        }
        for project in other.projects {
            self.removed_projects
                .retain(|(id, _)| id.as_str() != project.id);
            match self.projects.iter_mut().find(|p| p.id == project.id) {
                Some(slot) => *slot = project,
                None => self.projects.push(project),
            }
        }
        if other.settings.is_some() {
            self.settings = other.settings;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.timeline.is_empty()
            && self.threads.is_empty()
            && self.projects.is_empty()
            && self.removed_projects.is_empty()
            && self.settings.is_none()
    }
}

/// What a command committed.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutcome {
    pub changes: Changes,
    /// The operations the command recorded, all initially `pending`.
    pub operations: Vec<OperationId>,
    /// True when `command_id` had already been applied: nothing was written.
    pub replayed: bool,
}

/// Storage cleanup's unpaginated view, including archived and tombstoned owners.
/// Activity is work activity, not inbox recency or source-control refreshes.
#[derive(Debug, Clone, PartialEq)]
pub struct WorktreeCleanupCandidate {
    pub id: String,
    pub project_id: Option<String>,
    pub workspace: Workspace,
    pub deleted_ms: Option<i64>,
    pub activity_ms: i64,
    pub pending_work: bool,
}

/// A thread's session binding.
#[derive(Debug, Clone, PartialEq)]
pub struct BindingRecord {
    pub id: BindingId,
    pub thread_id: ThreadId,
    pub session: NativeSessionId,
    pub handle: ResumeHandle,
    pub state: BindingState,
    /// The binding this one was branched from, at its native user entry
    /// `branched_from`.
    pub parent: Option<BindingId>,
    pub branched_from: Option<NativeEntryId>,
    /// Milliseconds since the Unix epoch.
    pub created_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingState {
    Active,
    Superseded,
    Lost,
}

/// One native history entry of a binding, as recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct EntryRecord {
    pub id: NativeEntryId,
    pub parent: Option<NativeEntryId>,
    /// `user_message`, `assistant_message`, `tool_result`, ...
    pub kind: String,
    /// A user message's text.
    pub text: Option<String>,
    /// On the binding's active branch.
    pub on_path: bool,
}

/// One live input request, for deciding whether it can be answered.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveInput {
    pub binding_id: BindingId,
    pub request_id: NativeRequestId,
    pub generation: Option<i64>,
    pub prompt_json: String,
}

/// Called after every commit that appended journal entries, with them in
/// position order, while the connection lock is still held: calls are
/// globally ordered. It must not call back into the [`Core`].
pub type JournalHook = Arc<dyn Fn(&[JournalEntry]) + Send + Sync>;

pub struct Core {
    /// `None` for an in-memory database, which no other connection can open.
    /// Shared with the checkpointer, which closes it to reclaim the WAL.
    reads: Option<Arc<ReadPool>>,
    /// `None` for an in-memory database, which has no WAL.
    checkpoints: Option<Checkpointer>,
    hook: RwLock<Option<JournalHook>>,
    /// Declared last so it closes last: once no other connection is open,
    /// closing it checkpoints and removes the WAL, as before.
    conn: Mutex<Connection>,
}

/// Core's errors for a checkpointer that did not start.
fn checkpointer_error(error: noli_sqlite::StartError) -> CoreError {
    match error {
        noli_sqlite::StartError::Open(error) => CoreError::Storage(error),
        noli_sqlite::StartError::Spawn(error) => CoreError::Checkpointer(error),
    }
}

/// Most read-only connections open at once. Reads are short; more would only
/// multiply page-cache memory.
const MAX_READERS: usize = 4;

/// Opens one of Core's read-only WAL connections for pure reads
/// (PERFORMANCE.md section 5).
fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "query_only", true)?;
    conn.set_prepared_statement_cache_capacity(64);
    #[cfg(feature = "snapshot-profile")]
    crate::snapshot_profile::install(&conn);
    Ok(conn)
}

#[cfg(not(feature = "snapshot-profile"))]
type LockedWriter<'a> = MutexGuard<'a, Connection>;
#[cfg(feature = "snapshot-profile")]
type LockedWriter<'a> = ProfileGuard<'a>;

/// The writer connection ([`Core::conn`]). While a thread holds it, that
/// writer's commits on the thread report WAL growth to its checkpointer.
pub(crate) struct WriterGuard<'a> {
    conn: LockedWriter<'a>,
    previous: Option<Arc<Checkpoints>>,
}

impl std::ops::Deref for WriterGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection { &self.conn }
}

impl std::ops::DerefMut for WriterGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection { &mut self.conn }
}

impl Drop for WriterGuard<'_> {
    /// Runs before the lock is released.
    fn drop(&mut self) {
        noli_sqlite::bind_writer(self.previous.take());
    }
}

/// One pure read ([`Core::read`]).
pub(crate) struct ReadGuard<'a> {
    source: ReadSource<'a>,
    #[cfg(feature = "snapshot-profile")]
    profile: Option<(f64, std::time::Instant, crate::snapshot_profile::Operation)>,
}

enum ReadSource<'a> {
    /// A pooled reader inside a deferred transaction; its snapshot ends on
    /// drop, before the lease returns it.
    Pooled(ReadLease<'a>),
    /// An in-memory database's only connection, the writer's, with its
    /// change count when the read began. Toggling `query_only` instead would
    /// expire every prepared statement on each read.
    Writer(WriterGuard<'a>, u64),
}

impl std::ops::Deref for ReadGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        match &self.source {
            ReadSource::Pooled(lease) => lease,
            ReadSource::Writer(conn, _) => conn,
        }
    }
}

impl Drop for ReadGuard<'_> {
    fn drop(&mut self) {
        match &mut self.source {
            // A reader whose snapshot cannot end is closed by its lease, never
            // handed to another read.
            ReadSource::Pooled(lease) => {
                let _ = lease.execute_batch("COMMIT");
            }
            ReadSource::Writer(conn, changes) => debug_assert!(
                std::thread::panicking() || conn.total_changes() == *changes,
                "a Core read changed rows"
            ),
        }
        #[cfg(feature = "snapshot-profile")]
        if let Some((wait_us, start, operation)) = self.profile {
            crate::snapshot_profile::lock(operation, wait_us, start);
        }
    }
}

#[cfg(feature = "snapshot-profile")]
pub(crate) struct ProfileGuard<'a> {
    guard: MutexGuard<'a, Connection>,
    wait_us: f64,
    start: std::time::Instant,
    operation: crate::snapshot_profile::Operation,
}
#[cfg(feature = "snapshot-profile")]
impl std::ops::Deref for ProfileGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection { &self.guard }
}
#[cfg(feature = "snapshot-profile")]
impl std::ops::DerefMut for ProfileGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection { &mut self.guard }
}
#[cfg(feature = "snapshot-profile")]
impl Drop for ProfileGuard<'_> {
    fn drop(&mut self) { crate::snapshot_profile::lock(self.operation, self.wait_us, self.start); }
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core").finish_non_exhaustive()
    }
}

impl Core {
    /// Opens (creating if needed) and migrates the database at `db_path`.
    pub fn open(db_path: &Path) -> Result<Core, CoreError> {
        let mut conn = Connection::open(db_path)?;
        migrate::configure(&conn)?;
        migrate::migrate(&mut conn, Some(db_path), &migrate::migrations())?;
        // Checkpoints move to their own connection; durability is unchanged.
        noli_sqlite::configure_writer(&mut conn)?;
        // Readers open lazily; an absolute path survives a later directory change.
        let path = std::path::absolute(db_path).unwrap_or_else(|_| db_path.to_path_buf());
        let reads = ReadPool::new(path.clone(), MAX_READERS, Box::new(connect));
        let checkpoints = Checkpointer::start(&path, "core-checkpoint", Some(Arc::clone(&reads))).map_err(checkpointer_error)?;
        Ok(Core::new(conn, Some(reads), Some(checkpoints)))
    }

    /// Whether opening `db_path` will run migrations. Best effort and read-only:
    /// it only labels startup progress, so any failure reports `false`.
    pub fn needs_migration(db_path: &Path) -> bool {
        db_path.exists()
            && Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .ok()
                .and_then(|conn| migrate::migrations().pending_migrations(&conn).ok())
                .is_some_and(|pending| pending > 0)
    }

    pub fn open_in_memory() -> Result<Core, CoreError> {
        let mut conn = Connection::open_in_memory()?;
        migrate::configure(&conn)?;
        migrate::migrate(&mut conn, None, &migrate::migrations())?;
        Ok(Core::new(conn, None, None))
    }

    fn new(conn: Connection, reads: Option<Arc<ReadPool>>, checkpoints: Option<Checkpointer>) -> Core {
        // Summary, queue and outbox statements interleave on one Core connection.
        // The default 16 slots cannot retain their hot set; entries grow lazily.
        conn.set_prepared_statement_cache_capacity(64);
        #[cfg(feature = "snapshot-profile")]
        crate::snapshot_profile::install(&conn);
        Core {
            reads,
            checkpoints,
            hook: RwLock::new(None),
            conn: Mutex::new(conn),
        }
    }

    /// The writer connection, for writes and the reads a write depends on.
    pub(crate) fn conn(&self) -> WriterGuard<'_> {
        let conn = self.lock_writer();
        let previous = noli_sqlite::bind_writer(self.checkpoints.as_ref().map(|c| Arc::clone(c.checkpoints())));
        WriterGuard { conn, previous }
    }

    #[cfg(not(feature = "snapshot-profile"))]
    fn lock_writer(&self) -> LockedWriter<'_> {
        self.conn.lock()
    }

    #[cfg(feature = "snapshot-profile")]
    fn lock_writer(&self) -> LockedWriter<'_> {
        let start = std::time::Instant::now();
        let guard = self.conn.lock();
        crate::snapshot_profile::acquired();
        ProfileGuard { guard, wait_us: crate::snapshot_profile::elapsed(start), start: std::time::Instant::now(), operation: crate::snapshot_profile::operation() }
    }

    /// This Core's checkpoint requests, for tests; `None` in memory.
    #[cfg(test)]
    pub(crate) fn checkpoints(&self) -> Option<&Checkpoints> {
        self.checkpoints.as_ref().map(|c| &**c.checkpoints())
    }

    /// This Core's pool of read connections, which the checkpointer closes
    /// to reclaim the WAL: test support. `None` in memory.
    #[doc(hidden)]
    pub fn reads_for_test(&self) -> Option<&ReadPool> {
        self.reads.as_deref()
    }

    /// Runs `work` with its pooled reads preempting: they never wait for
    /// WAL reclamation (PERFORMANCE.md section 5). Only for the few short
    /// reads that preemption and acceptance depend on, such as Stop and
    /// Send acceptance; everything else waits like any other read.
    pub fn preempting<R>(&self, work: impl FnOnce() -> R) -> R {
        noli_sqlite::preempting(work)
    }

    /// A pure read: one deferred transaction on a pooled read-only WAL
    /// connection, so a consistent snapshot of the latest commit that never
    /// waits for the writer's lock or its commit. Writes through it fail.
    /// Its lease admits it until the guard drops: keep the guard short and
    /// synchronous, SQLite only (no other I/O, no awaiting, no waiting on
    /// other locks), because the checkpointer closes the pool to reclaim an
    /// oversized WAL and waits for leased reads. An in-memory database has no
    /// second connection, so its reads use the writer's; debug builds check
    /// they change no rows.
    pub(crate) fn read(&self) -> Result<ReadGuard<'_>, CoreError> {
        let Some(pool) = &self.reads else {
            let conn = self.conn();
            let changes = conn.total_changes();
            return Ok(ReadGuard {
                source: ReadSource::Writer(conn, changes),
                #[cfg(feature = "snapshot-profile")]
                profile: None,
            });
        };
        #[cfg(feature = "snapshot-profile")]
        let start = std::time::Instant::now();
        let lease = pool.acquire()?;
        #[cfg(feature = "snapshot-profile")]
        crate::snapshot_profile::acquired();
        // Owned by the guard first, so a failed BEGIN still releases it.
        let guard = ReadGuard {
            source: ReadSource::Pooled(lease),
            #[cfg(feature = "snapshot-profile")]
            profile: Some((crate::snapshot_profile::elapsed(start), std::time::Instant::now(), crate::snapshot_profile::operation())),
        };
        guard.execute_batch("BEGIN")?;
        Ok(guard)
    }

    /// Replaces the journal hook.
    pub fn set_journal_hook(&self, hook: JournalHook) {
        // Taken under the connection lock so no commit straddles the swap.
        let _conn = self.conn();
        *self.hook.write() = Some(hook);
    }

    /// Journals `out`, commits `tx` and calls the hook. Call with the
    /// connection lock held (it is, through `tx`).
    pub(crate) fn commit(
        &self,
        tx: Transaction<'_>,
        out: Collector,
        now: i64,
    ) -> Result<(Changes, Vec<JournalEntry>), CoreError> {
        let (changes, entries) = out.finish(&tx, now)?;
        tx.commit()?;
        self.publish(&entries);
        Ok((changes, entries))
    }

    fn publish(&self, entries: &[JournalEntry]) {
        if entries.is_empty() {
            return;
        }
        if let Some(hook) = self.hook.read().as_ref() {
            hook(entries);
        }
    }

    pub fn status(&self) -> Result<DatabaseStatus, CoreError> {
        let conn = self.read()?;
        Ok(DatabaseStatus {
            schema_version: migrate::user_version(&conn)?,
            head: journal::head(&conn)?,
        })
    }

    // -- Journal ------------------------------------------------------------

    /// The highest position ever assigned; 0 before the first change. Never
    /// decreases, also across pruning and restarts.
    pub fn head(&self) -> Result<Cursor, CoreError> {
        journal::head(&*self.read()?)
    }

    /// Revalidates observation ownership without materializing summaries.
    /// Decisions affecting checkout/link ownership bump these revisions; cache
    /// snapshots intentionally do not. The returned head still fences commits.
    pub fn observation_head(&self, thread: &ThreadId, revision: Cursor, project: Option<(&ProjectId, Cursor)>) -> Result<Option<Cursor>, CoreError> {
        let conn = self.read()?;
        let head = journal::head(&conn)?;
        if journal::revision(&conn, &journal::thread_key(thread.as_str()))? != revision { return Ok(None); }
        if let Some((project, revision)) = project
            && journal::revision(&conn, &journal::project_key(project.as_str()))? != revision { return Ok(None); }
        Ok(Some(head))
    }

    /// Every entry after this position is still in the journal.
    pub fn journal_floor(&self) -> Result<Cursor, CoreError> {
        journal::floor(&*self.read()?)
    }

    /// Entries after `after` matching `filter`, oldest first, at most `limit`.
    pub fn journal_after(
        &self,
        after: Cursor,
        filter: JournalFilter<'_>,
        limit: usize,
    ) -> Result<Vec<JournalEntry>, CoreError> {
        journal::after(&*self.read()?, after, filter, limit)
    }

    pub fn count_after(&self, after: Cursor, filter: JournalFilter<'_>) -> Result<u64, CoreError> {
        journal::count_after(&*self.read()?, after, filter)
    }

    /// Deletes entries at or before `up_to` and raises the floor to it.
    pub fn prune_journal(&self, up_to: Cursor) -> Result<(), CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        journal::prune(&tx, up_to)?;
        tx.commit()?;
        Ok(())
    }

    /// Retention: prunes entries created before `older_than_ms`, but never
    /// the newest `keep` positions. Returns the floor afterwards.
    pub fn prune_journal_older_than(
        &self,
        older_than_ms: i64,
        keep: u64,
    ) -> Result<Cursor, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let head = journal::head(&tx)?;
        let old: Option<i64> = tx.query_row(
            "SELECT max(position) FROM journal WHERE created_ms < ?1",
            [older_than_ms],
            |r| r.get(0),
        )?;
        let kept_from = Cursor(head.0.saturating_sub(keep));
        if let Some(old) = old {
            let up_to = journal::to_cursor(old)?.min(kept_from);
            if up_to > journal::floor(&tx)? {
                journal::prune(&tx, up_to)?;
            }
        }
        let floor = journal::floor(&tx)?;
        tx.commit()?;
        Ok(floor)
    }

    /// Journals a change to the thread that isn't stored (the runtime's
    /// activity or live child counts): a `Thread` entry, without moving its revision.
    pub fn touch_thread(&self, thread: &ThreadId) -> Result<Cursor, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_thread(&tx, thread)?;
        let mut out = Collector::keeping_revisions();
        out.touch_thread(thread);
        let (_, entries) = self.commit(tx, out, now_ms())?;
        last_position(&entries)
    }

    /// Journals that a clone finished and created `thread`, the project's
    /// first thread.
    pub fn record_clone_finished(
        &self,
        project: &ProjectId,
        thread: &ThreadId,
    ) -> Result<Cursor, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let position = journal::append(
            &tx,
            "clone_finished",
            Some(thread),
            Some(project),
            None,
            now_ms(),
        )?;
        tx.commit()?;
        self.publish(&[JournalEntry::CloneFinished {
            position,
            project_id: project.clone(),
            thread_id: thread.clone(),
        }]);
        Ok(position)
    }

    // -- Queries ------------------------------------------------------------

    pub fn list_projects(&self) -> Result<Vec<Project>, CoreError> {
        let conn = self.read()?;
        let ids: Vec<String> = {
            let mut stmt = conn.prepare("SELECT id FROM projects ORDER BY name, id")?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        ids.into_iter()
            .map(|id| {
                let id = ProjectId::new(id);
                load_project(&conn, &id)?.ok_or(CoreError::UnknownProject(id.to_string()))
            })
            .collect()
    }

    pub fn project(&self, id: &ProjectId) -> Result<Project, CoreError> {
        load_project(&*self.read()?, id)?.ok_or_else(|| CoreError::UnknownProject(id.to_string()))
    }

    /// The project at `path`; paths are unique.
    pub fn project_by_path(&self, path: &str) -> Result<Option<Project>, CoreError> {
        let conn = self.read()?;
        let id: Option<String> = conn
            .query_row("SELECT id FROM projects WHERE path = ?1", [path], |r| {
                r.get(0)
            })
            .optional()?;
        match id {
            Some(id) => load_project(&conn, &ProjectId::new(id)),
            None => Ok(None),
        }
    }


    /// Reads every workspace owner and its durable cleanup blockers in one
    /// read snapshot. Deleted rows retain their branch/path for safe cleanup;
    /// they remain unavailable through the normal thread/history APIs.
    /// Activity is the newest work event of each kind: one `events_thread_kind`
    /// seek per kind, never a scan of the thread's log.
    pub fn worktree_cleanup_candidates(&self) -> Result<Vec<WorktreeCleanupCandidate>, CoreError> {
        let conn = self.read()?;
        let mut stmt = conn.prepare_cached(WORKTREE_CLEANUP_CANDIDATES)?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, String>(2)?,
                row.get::<_, String>(3)?, row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?, row.get::<_, Option<i64>>(6)?,
                row.get::<_, i64>(7)?, row.get::<_, bool>(8)?))
        })?.collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(|(id, project_id, kind, path, branch, base, deleted_ms, activity_ms, pending_work)| {
            Ok(WorktreeCleanupCandidate {
                id, project_id, workspace: Workspace { kind: enum_parse(kind)?, path, branch, base },
                deleted_ms, activity_ms, pending_work,
            })
        }).collect()
    }

    /// The inbox (settled threads included, archived ones not), newest
    /// creation or user-message submission first.
    pub fn list_threads(&self) -> Result<Vec<ThreadSummary>, CoreError> {
        let conn = self.read()?;
        let ids: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT id FROM threads WHERE state <> 'archived' AND deleted_ms IS NULL
                 ORDER BY last_activity_ms DESC, id",
            )?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        summaries(&conn, ids)
    }

    /// Used by journal replay to render removals without reading retained data.
    pub fn thread_deleted(&self, id: &ThreadId) -> Result<bool, CoreError> {
        let conn = self.read()?;
        Ok(conn.prepare_cached(
            "SELECT deleted_ms IS NOT NULL FROM threads WHERE id = ?1",
        )?.query_row([id.as_str()], |r| r.get(0)).optional()?.unwrap_or(false))
    }
    /// Bounded lifecycle validation without loading retained presentation/history.
    pub fn thread_archived(&self, id: &ThreadId) -> Result<bool, CoreError> {
        self.read()?.prepare_cached(
            "SELECT state = 'archived' FROM threads WHERE id = ?1 AND deleted_ms IS NULL",
        )?.query_row([id.as_str()], |row| row.get(0)).optional()?
            .ok_or_else(|| CoreError::UnknownThread(id.to_string()))
    }

    pub fn thread(&self, id: &ThreadId) -> Result<ThreadSummary, CoreError> {
        load_summary(&*self.read()?, id)?.ok_or_else(|| CoreError::UnknownThread(id.to_string()))
    }

    /// The server-owned follow-up queue, in start order, independent of bindings.
    pub fn message_queue(&self, id: &ThreadId) -> Result<noli_ui_api::MessageQueue, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, id)?;
        crate::message_queue::load(&conn, id)
    }

    /// A queued or in-flight prompt delivery blocks starting another queue item.
    pub fn has_pending_prompt_operation(&self, id: &ThreadId) -> Result<bool, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, id)?;
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operations WHERE thread_id = ?1
             AND kind = 'send' AND state IN ('pending', 'dispatch_started'))",
            [id.as_str()], |row| row.get(0),
        )?)
    }

    pub fn timeline_item(
        &self,
        thread: &ThreadId,
        item_id: &str,
    ) -> Result<Option<TimelineItem>, CoreError> {
        let conn = self.read()?;
        if !thread_exists(&conn, thread)? {
            return Ok(None);
        }
        load_item(&conn, thread, item_id)
    }

    /// The thread, the newest [`MAX_HISTORY_PAGE`] items of its transcript
    /// (oldest first), the `before` token for older items (`None` when these
    /// are all of them) and the journal head. Summary, raw rows and head are
    /// captured in one read snapshot; body decoding happens after it ends.
    /// Later commits cannot change that captured boundary. The transcript is the
    /// current binding's active path.
    #[allow(clippy::type_complexity)]
    pub fn snapshot(
        &self,
        id: &ThreadId,
    ) -> Result<(ThreadSummary, Vec<TimelineItem>, Option<String>, Cursor), CoreError> {
        #[cfg(feature = "snapshot-profile")]
        let _scope = crate::snapshot_profile::scope(crate::snapshot_profile::Operation::Snapshot);
        let (summary, page, head) = {
            let conn = self.read()?;
            let summary =
                load_summary(&conn, id)?.ok_or_else(|| CoreError::UnknownThread(id.to_string()))?;
            let page = history_page(&conn, id, summary.binding_id.as_deref(), None, MAX_HISTORY_PAGE, true)?;
            (summary, page, journal::head(&conn)?)
        };
        let (items, before) = page.decode()?;
        Ok((summary, items, before, head))
    }

    /// The transcript items before the `before` token from a snapshot or an
    /// earlier page, oldest first, and the token for the page before them.
    /// `limit` 0 means, and larger values are capped at, [`MAX_HISTORY_PAGE`].
    /// Pages also stop at 30 MiB of serialized items, preserving full pictures
    /// and a cursor to the remaining history.
    pub fn history(
        &self,
        thread: &ThreadId,
        before: &str,
        limit: u32,
    ) -> Result<(Vec<TimelineItem>, Option<String>), CoreError> {
        #[cfg(feature = "snapshot-profile")]
        let _scope = crate::snapshot_profile::scope(crate::snapshot_profile::Operation::History);
        let before = parse_before(before)?;
        let page = {
            let conn = self.read()?;
            let summary = load_summary(&conn, thread)?
                .ok_or_else(|| CoreError::UnknownThread(thread.to_string()))?;
            history_page(&conn, thread, summary.binding_id.as_deref(), Some(before), limit, true)?
        };
        page.decode()
    }

    /// The user prompts of `binding`'s transcript before the `before` token
    /// of a snapshot, oldest first: the newest [`MAX_TURN_MARKS`] of them,
    /// each with the start of its text. The same items `history` pages bring,
    /// so a client can mark turns it has not loaded yet. One seek of
    /// `timeline_prompts`; only prompt bodies are read. Prompts Noli started
    /// itself (a watch wake) are not the human's turns.
    pub fn turn_marks(
        &self,
        thread: &ThreadId,
        binding: Option<&str>,
        before: &str,
    ) -> Result<Vec<TurnMark>, CoreError> {
        let (ord, id) = parse_before(before)?;
        let mut marks = {
            let conn = self.read()?;
            let mut stmt = conn.prepare(
                "SELECT item_id, substr(json_extract(body, '$.text'), 1, ?6) FROM timeline
                 WHERE thread_id = ?1 AND json_extract(body, '$.kind') = 'prompt' AND json_extract(body, '$.origin') IS NULL AND on_path = 1
                   AND (binding_id = ?2 OR (binding_id = '' AND json_extract(body, '$.state') IS NOT 'cancelled'))
                   AND (ord < ?3 OR (ord = ?3 AND item_id < ?4))
                 ORDER BY ord DESC, item_id DESC
                 LIMIT ?5",
            )?;
            stmt.query_map(
                params![thread.as_str(), binding, ord, id, MAX_TURN_MARKS, TURN_MARK_PREVIEW_CHARS],
                |row| Ok(TurnMark { item_id: row.get(0)?, preview: row.get::<_, Option<String>>(1)?.unwrap_or_default() }),
            )?
            .collect::<Result<Vec<_>, _>>()?
        };
        marks.reverse();
        Ok(marks)
    }

    /// One binding's conversation (its active path): the newest page when
    /// `before` is `None`, else the page before that token. For read-only
    /// browsing of superseded bindings.
    pub fn binding_history(
        &self,
        thread: &ThreadId,
        binding: &BindingId,
        before: Option<&str>,
        limit: u32,
    ) -> Result<(Vec<TimelineItem>, Option<String>), CoreError> {
        #[cfg(feature = "snapshot-profile")]
        let _scope = crate::snapshot_profile::scope(crate::snapshot_profile::Operation::History);
        let before = before.map(parse_before).transpose()?;
        let page = {
            let conn = self.read()?;
            require_binding_of(&conn, thread, binding)?;
            history_page(&conn, thread, Some(binding.as_str()), before, limit, false)?
        };
        page.decode()
    }

    /// Every binding of the thread, oldest first.
    pub fn bindings(&self, thread: &ThreadId) -> Result<Vec<BindingRecord>, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        load_bindings(&conn, "thread_id = ?1 ORDER BY rowid", thread.as_str())
    }

    /// The binding's recorded native entries, in append order.
    pub fn entries(
        &self,
        thread: &ThreadId,
        binding: &BindingId,
    ) -> Result<Vec<EntryRecord>, CoreError> {
        let conn = self.read()?;
        require_binding_of(&conn, thread, binding)?;
        let mut stmt = conn.prepare(
            "SELECT entry_id, parent_id, kind, text, on_path FROM entries
             WHERE binding_id = ?1 ORDER BY ord",
        )?;
        let rows = stmt.query_map([binding.as_str()], |r| {
            Ok(EntryRecord {
                id: NativeEntryId::new(r.get::<_, String>(0)?),
                parent: r.get::<_, Option<String>>(1)?.map(NativeEntryId::new),
                kind: r.get(2)?,
                text: r.get(3)?,
                on_path: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The binding's `limit` most recently recorded native entries, oldest
    /// first; the last is the newest.
    pub fn recent_entries(
        &self,
        thread: &ThreadId,
        binding: &BindingId,
        limit: u32,
    ) -> Result<Vec<NativeEntryId>, CoreError> {
        let conn = self.read()?;
        require_binding_of(&conn, thread, binding)?;
        let mut entries = conn
            .prepare_cached("SELECT entry_id FROM entries WHERE binding_id = ?1 ORDER BY ord DESC LIMIT ?2")?
            .query_map(rusqlite::params![binding.as_str(), limit], |r| r.get::<_, String>(0))?
            .map(|entry| entry.map(NativeEntryId::new))
            .collect::<Result<Vec<_>, _>>()?;
        entries.reverse();
        Ok(entries)
    }

    /// Archived threads, most recently archived first, after the `before`
    /// token of an earlier page, and the token for the next page. `limit` as
    /// for [`Core::history`].
    pub fn list_archived_threads(
        &self,
        before: Option<&str>,
        limit: u32,
    ) -> Result<(Vec<ThreadSummary>, Option<String>), CoreError> {
        let limit = page_limit(limit);
        let before = before
            .map(|token| {
                let (archived, id) = parse_token(token)?;
                Ok::<_, CoreError>((archived.parse::<i64>().map_err(|_| bad_token())?, id))
            })
            .transpose()?;
        let conn = self.read()?;
        let rows: Vec<(String, i64)> = {
            let mut stmt = conn.prepare(
                "SELECT t.id, coalesce(f.archived_ms, 0) AS archived
                 FROM threads t LEFT JOIN thread_forge f ON f.thread_id = t.id
                 WHERE t.state = 'archived' AND t.deleted_ms IS NULL
                   AND (?1 IS NULL OR archived < ?1 OR (archived = ?1 AND t.id > ?2))
                 ORDER BY archived DESC, t.id
                 LIMIT ?3",
            )?;
            let (archived, id) = before.unzip();
            stmt.query_map(params![archived, id, limit + 1], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?
        };
        let more = rows.len() > limit as usize;
        let page = &rows[..rows.len().min(limit as usize)];
        let next = match page.last() {
            Some((id, archived)) if more => Some(token(&archived.to_string(), id)),
            _ => None,
        };
        let threads = summaries(&conn, page.iter().map(|(id, _)| id.clone()).collect())?;
        Ok((threads, next))
    }

    pub fn active_binding(&self, thread: &ThreadId) -> Result<Option<BindingRecord>, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        Ok(load_bindings(
            &conn,
            "thread_id = ?1 AND state = 'active'",
            thread.as_str(),
        )?
        .pop())
    }

    /// The thread's most recent binding in any state.
    pub fn latest_binding(&self, thread: &ThreadId) -> Result<Option<BindingRecord>, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        Ok(load_bindings(
            &conn,
            "thread_id = ?1 ORDER BY rowid DESC LIMIT 1",
            thread.as_str(),
        )?
        .pop())
    }

    /// Monotonically increasing across app restarts, so a recovered operation
    /// can never target a newly started process with a reused generation.
    pub fn last_generation(&self, thread: &ThreadId) -> Result<i64, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        Ok(conn.query_row(
            "SELECT coalesce(max(process_generation), 0) FROM events WHERE thread_id = ?1",
            [thread.as_str()],
            |r| r.get(0),
        )?)
    }

    pub fn live_input(
        &self,
        thread: &ThreadId,
        request: &NativeRequestId,
    ) -> Result<Option<LiveInput>, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        Ok(conn.query_row(
                "SELECT binding_id, process_generation, prompt FROM input_requests
                 WHERE thread_id = ?1 AND request_id = ?2 AND state = 'live'",
                params![thread.as_str(), request.as_str()],
                |r| {
                    Ok(LiveInput {
                        binding_id: BindingId::new(r.get::<_, String>(0)?),
                        request_id: request.clone(),
                        generation: r.get(1)?,
                        prompt_json: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn has_live_inputs(&self, thread: &ThreadId) -> Result<bool, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        Ok(conn.prepare_cached(
                "SELECT 1 FROM input_requests WHERE thread_id = ?1 AND state = 'live' LIMIT 1",
            )?.query_row([thread.as_str()], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Whether the thread's latest prompt turn failed.
    pub fn last_turn_failed(&self, thread: &ThreadId) -> Result<bool, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        // Decode directly to a bool without allocating the stored state string.
        // Row::get retains the same SQL type and UTF-8 error mapping as String.
        struct Failed(bool);
        impl rusqlite::types::FromSql for Failed {
            fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                value.as_str().map(|state| Self(state == "failed"))
            }
        }
        let state: Option<Failed> = conn.prepare_cached(
                "SELECT state FROM turns WHERE thread_id = ?1 AND delivery = 'prompt'
                 ORDER BY created_ms DESC, rowid DESC LIMIT 1",
            )?.query_row([thread.as_str()], |r| r.get(0)).optional()?;
        Ok(state.is_some_and(|state| state.0))
    }

    /// Whether any prompt was ever submitted on the thread.
    pub fn has_turns(&self, thread: &ThreadId) -> Result<bool, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        Ok(conn.query_row(
                "SELECT 1 FROM turns WHERE thread_id = ?1 LIMIT 1",
                [thread.as_str()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Prompt turns that reached the agent and haven't ended.
    pub fn open_turns(&self, thread: &ThreadId) -> Result<Vec<noli_protocol::TurnId>, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        let mut stmt = conn.prepare(
            "SELECT id FROM turns WHERE thread_id = ?1 AND delivery = 'prompt' AND state = 'sent'
             ORDER BY created_ms, rowid",
        )?;
        let ids = stmt
            .query_map([thread.as_str()], |r| {
                r.get::<_, String>(0).map(noli_protocol::TurnId::new)
            })?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    pub fn has_accepted_prompt(&self, thread: &ThreadId) -> Result<bool, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND is_prompt=1)", [thread.as_str()], |r| r.get(0))?)
    }

    /// Accepted user input is active work unless its FIFO is durably paused.
    pub fn has_dispatchable_accepted_prompt(&self, thread: &ThreadId) -> Result<bool, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        Ok(conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND is_prompt=1 AND held=0)
             AND NOT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND held=1)
             AND NOT EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND state='pending' AND held=1)",
        )?.query_row([thread.as_str()], |row| row.get(0))?)
    }

    /// Reads just the FIFO head; draining a burst must not repeatedly decode
    /// every later prompt and attachment.
    pub fn next_accepted_effect(&self, thread: &ThreadId) -> Result<Option<(String, serde_json::Value)>, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        let row = conn.query_row("SELECT id,payload FROM accepted_effects WHERE thread_id=?1 AND NOT EXISTS(SELECT 1 FROM accepted_effects h WHERE h.thread_id=?1 AND h.held=1) AND NOT EXISTS(SELECT 1 FROM operations o WHERE o.thread_id=?1 AND o.state='pending' AND o.held=1) ORDER BY created_ms,rowid LIMIT 1", [thread.as_str()], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
        row.map(|(id,payload)| Ok((id,serde_json::from_str(&payload)?))).transpose()
    }

    /// Stop can hold a command while its executor is waiting for native admission.
    pub fn accepted_effect_held(&self, thread: &ThreadId, id: &str) -> Result<bool, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND id=?2 AND held=1)", [thread.as_str(), id], |row| row.get(0))?)
    }

    /// Serializes with the TurnSubmitted/outbox transaction. No adapter call or
    /// text matching is safe evidence that a native queued message was removed.
    pub fn cancel_pending_turn(&self, thread: &ThreadId, turn: &noli_protocol::TurnId) -> Result<noli_ui_api::TurnCancelResult, CoreError> {
        use noli_ui_api::{PromptState, TimelineBody, TurnCancelResult, TurnCancelStatus};
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_thread(&tx, thread)?;
        let item = load_item(&tx, thread, &format!("turn:{turn}"))?;
        let accepted: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND id=?2 AND is_prompt=1)", params![thread.as_str(), turn.as_str()], |row| row.get(0))?;
        if accepted {
            let now = now_ms();
            let mut out = Collector::default();
            append_decided(&tx, &mut out, Some(thread), None, now, &DecidedEvent::TurnCancelled { turn_id: turn.clone() })?;
            let held: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND held=1) OR EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND state='pending' AND held=1)", [thread.as_str()], |row| row.get(0))?;
            let queue = crate::message_queue::load(&tx, thread)?;
            if !held && queue.items.is_empty() && queue.held.is_some() {
                append_decided(&tx, &mut out, Some(thread), None, now, &DecidedEvent::MessageQueueResumed)?;
            }
            self.commit(tx, out, now)?;
            return Ok(TurnCancelResult { status: TurnCancelStatus::Cancelled });
        }
        // A lost receipt stays unknown until native history or a turn event
        // shows the agent received the input.
        let delivered: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND turn_id=?2 AND state='succeeded')
            OR EXISTS(SELECT 1 FROM turns WHERE thread_id=?1 AND id=?2 AND reached_agent=1)", params![thread.as_str(), turn.as_str()], |row| row.get(0))?;
        let status = match item {
            Some(item) if matches!(item.body, TimelineBody::Prompt { state: PromptState::Cancelled, .. }) => TurnCancelStatus::Cancelled,
            Some(_) if delivered => TurnCancelStatus::Delivered,
            _ => TurnCancelStatus::Unknown,
        };
        Ok(TurnCancelResult { status })
    }

    /// Of `turns`, those native evidence (history or a turn event) has shown
    /// reached the agent. Primary-key lookups; callers pass only fenced turns.
    pub fn turns_reached_agent(&self, thread: &ThreadId, turns: &[noli_protocol::TurnId]) -> Result<Vec<noli_protocol::TurnId>, CoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached("SELECT 1 FROM turns WHERE id = ?1 AND thread_id = ?2 AND reached_agent = 1")?;
        let mut reached = Vec::new();
        for turn in turns {
            if stmt.exists(params![turn.as_str(), thread.as_str()])? { reached.push(turn.clone()); }
        }
        Ok(reached)
    }

    /// Accepted commands survive connection loss and retain their FIFO order.
    pub fn accepted_effects(&self, thread: &ThreadId) -> Result<Vec<(String, serde_json::Value)>, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        let mut stmt = conn.prepare("SELECT id,payload FROM accepted_effects WHERE thread_id=?1 ORDER BY created_ms,rowid")?;
        let rows = stmt.query_map([thread.as_str()], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<Result<Vec<_>,_>>()?;
        rows.into_iter().map(|(id,payload)| Ok((id,serde_json::from_str(&payload)?))).collect()
    }

    /// `pending` operations for `thread`, oldest first.
    pub fn pending_operations(&self, thread: &ThreadId) -> Result<Vec<OperationId>, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread)?;
        let mut stmt = conn.prepare(
            "SELECT id FROM operations WHERE thread_id = ?1 AND state = 'pending' AND held=0
             ORDER BY created_ms, rowid",
        )?;
        let ids = stmt
            .query_map([thread.as_str()], |r| {
                r.get::<_, String>(0).map(OperationId::new)
            })?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    pub fn operation(&self, id: &OperationId) -> Result<OperationRecord, CoreError> {
        load_operation(&*self.read()?, id)
    }

    /// The thread's events in log order.
    pub fn thread_events(&self, thread_id: &ThreadId) -> Result<Vec<StoredEvent>, CoreError> {
        let conn = self.read()?;
        require_thread(&conn, thread_id)?;
        query_events(&conn, "WHERE thread_id = ?1", [thread_id.as_str()])
    }

    // -- Writes -------------------------------------------------------------

    /// Applies one command: appends `decided_events`, updates the projections,
    /// records the receipt and records `operations` as `pending`, all in one
    /// transaction. A `command_id` that was already applied changes nothing.
    ///
    /// `thread_id` is `None` only for commands that touch no thread (adding a
    /// project). Callers serialize commands per thread so each decides
    /// against its predecessor's committed state.
    pub fn apply(
        &self,
        thread_id: Option<&ThreadId>,
        command_id: &CommandId,
        decided_events: Vec<DecidedEvent>,
        operations: Vec<NewOperation>,
    ) -> Result<CommandOutcome, CoreError> {
        self.apply_at_head(thread_id, command_id, decided_events, operations, None)
    }

    /// Applies only if no observation or decision changed since the caller's read.
    pub fn apply_at_head(
        &self,
        thread_id: Option<&ThreadId>,
        command_id: &CommandId,
        decided_events: Vec<DecidedEvent>,
        operations: Vec<NewOperation>,
        expected_head: Option<Cursor>,
    ) -> Result<CommandOutcome, CoreError> {
        #[cfg(feature = "snapshot-profile")]
        let _scope = crate::snapshot_profile::scope(crate::snapshot_profile::Operation::Write);
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected_head
            && journal::head(&tx)? != expected
        {
            return Err(CoreError::conflict("observation_changed", "State changed during the decision; refresh before trying again."));
        }
        if let Some(thread) = thread_id
            && tx.query_row("SELECT deleted_ms IS NOT NULL FROM threads WHERE id = ?1", [thread.as_str()], |r| r.get::<_, bool>(0)).optional()?.unwrap_or(false)
        {
            return Err(CoreError::UnknownThread(thread.to_string()));
        }

        let receipt: Option<Option<String>> = tx
            .query_row(
                "SELECT thread_id FROM command_receipts WHERE command_id = ?1",
                [command_id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(original_thread) = receipt {
            if original_thread.as_deref() != thread_id.map(ThreadId::as_str) {
                return Err(CoreError::conflict(
                    "command_id_reused",
                    format!("command {command_id} was already applied to another thread"),
                ));
            }
            let mut stmt =
                tx.prepare("SELECT id FROM operations WHERE command_id = ?1 ORDER BY rowid")?;
            let operations = stmt
                .query_map([command_id.as_str()], |r| {
                    r.get::<_, String>(0).map(OperationId::new)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(CommandOutcome {
                changes: Changes::default(),
                operations,
                replayed: true,
            });
        }

        for event in &decided_events {
            if let DecidedEvent::QueuedMessageStarted { turn_id, .. } = event
                && !decided_events.iter().any(|event| matches!(event,
                    DecidedEvent::TurnSubmitted { turn_id: submitted, .. } if submitted == turn_id
                ))
            {
                return Err(CoreError::InvalidInput(
                    "A queued message must start in the transaction that submits its turn.".into(),
                ));
            }
        }

        let now = now_ms();
        let mut out = Collector::default();
        // Validate each new decision after its predecessors have projected.
        // Rebuild replays accepted events directly and must not apply new policy.
        for event in &decided_events {
            if let Some(thread) = thread_id {
                validate_new_decision(&tx, thread, event)?;
            }
            append_decided(&tx, &mut out, thread_id, Some(command_id), now, event)?;
        }
        tx.execute(
            "INSERT INTO command_receipts (command_id, thread_id, created_ms) VALUES (?1, ?2, ?3)",
            params![command_id.as_str(), thread_id.map(ThreadId::as_str), now],
        )?;
        let mut operation_ids = Vec::with_capacity(operations.len());
        for op in operations {
            let Some(thread_id) = thread_id else {
                return Err(CoreError::InvalidInput(
                    "operations need a thread".to_owned(),
                ));
            };
            require_binding_of(&tx, thread_id, &op.binding_id)?;
            let payload = serde_json::to_value(&op.operation)?;
            let kind = tag(&payload, "op")?;
            tx.execute(
                "INSERT INTO operations
                 (id, thread_id, binding_id, process_generation, turn_id, command_id, kind, payload,
                  idempotent, state, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10, ?10)",
                params![
                    op.id.as_str(),
                    thread_id.as_str(),
                    op.binding_id.as_str(),
                    op.process_generation,
                    op.turn_id.as_ref().map(noli_protocol::TurnId::as_str),
                    command_id.as_str(),
                    kind,
                    payload.to_string(),
                    op.operation.is_idempotent(),
                    now,
                ],
            )?;
            operation_ids.push(op.id);
        }
        let (changes, _) = self.commit(tx, out, now)?;
        Ok(CommandOutcome {
            changes,
            operations: operation_ids,
            replayed: false,
        })
    }

    /// Appends decided events that aren't a user command (runtime decisions
    /// such as expiring requests or raising attention).
    pub fn decide(
        &self,
        thread_id: &ThreadId,
        events: &[DecidedEvent],
    ) -> Result<Changes, CoreError> {
        #[cfg(feature = "snapshot-profile")]
        let _scope = crate::snapshot_profile::scope(crate::snapshot_profile::Operation::Write);
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Collector::default();
        let now = now_ms();
        for event in events {
            validate_new_decision(&tx, thread_id, event)?;
            append_decided(&tx, &mut out, Some(thread_id), None, now, event)?;
        }
        let (changes, _) = self.commit(tx, out, now)?;
        Ok(changes)
    }

    /// Returns this mutation's queue revision before another writer can change it.
    pub fn decide_queue_state(&self, thread: &ThreadId, events: &[DecidedEvent]) -> Result<noli_ui_api::MessageQueue, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_thread(&tx, thread)?;
        let mut out = Collector::default();
        let now = now_ms();
        for event in events {
            validate_new_decision(&tx, thread, event)?;
            append_decided(&tx, &mut out, Some(thread), None, now, event)?;
        }
        let queue = crate::message_queue::load(&tx, thread)?;
        self.commit(tx, out, now)?;
        Ok(queue)
    }

    /// Commits an Auto Inference selection for the accepted send that asked for
    /// it, in one transaction. `requested` is the settings that send read. A
    /// later saved selector choice survives, except that a still-Auto choice
    /// adopts the selected model and thinking.
    pub fn record_auto_model_selection(
        &self,
        thread: &ThreadId,
        requested: &ThreadSettings,
        decision: &noli_ui_api::AutoModelDecision,
    ) -> Result<(), CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut latest = load_summary(&tx, thread)?
            .ok_or_else(|| CoreError::UnknownThread(thread.to_string()))?.settings;
        let newer = latest != *requested;
        let mut events = Vec::with_capacity(if newer { 3 } else { 1 });
        if newer { events.push(DecidedEvent::ThreadSettingsChanged { settings: requested.clone() }); }
        events.push(DecidedEvent::ThreadAutoModelSelected { decision: decision.clone() });
        if newer {
            if latest.model.as_deref() == Some("auto") {
                latest.model = Some(decision.model.clone());
                latest.thinking = Some(decision.thinking.clone());
            }
            events.push(DecidedEvent::ThreadSettingsChanged { settings: latest });
        }
        let mut out = Collector::default();
        let now = now_ms();
        for event in &events {
            validate_new_decision(&tx, thread, event)?;
            append_decided(&tx, &mut out, Some(thread), None, now, event)?;
        }
        self.commit(tx, out, now)?;
        Ok(())
    }

    /// Saves `settings` only while the thread still has `expected`, so a stale
    /// writer never overwrites a newer choice. Unchanged settings write nothing.
    pub fn decide_thread_settings_if_current(
        &self,
        thread: &ThreadId,
        expected: &ThreadSettings,
        settings: &ThreadSettings,
    ) -> Result<(), CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = load_summary(&tx, thread)?
            .ok_or_else(|| CoreError::UnknownThread(thread.to_string()))?.settings;
        if current != *expected || current == *settings {
            return Ok(());
        }
        let event = DecidedEvent::ThreadSettingsChanged { settings: settings.clone() };
        let mut out = Collector::default();
        let now = now_ms();
        validate_new_decision(&tx, thread, &event)?;
        append_decided(&tx, &mut out, Some(thread), None, now, &event)?;
        self.commit(tx, out, now)?;
        Ok(())
    }

    /// A manual rename admitted before this transaction always wins, even if
    /// it leaves the title text unchanged. `allowed` must be a cheap local read.
    pub fn rename_generated_thread_title(&self, thread: &ThreadId, expected: &str, title: String, allowed: impl FnOnce() -> bool) -> Result<(), CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = load_summary(&tx, thread)?.ok_or_else(|| CoreError::UnknownThread(thread.to_string()))?;
        if current.title != expected || current.state == noli_ui_api::ThreadState::Archived || !allowed() { return Ok(()); }
        let event = DecidedEvent::ThreadRenamed { title };
        let mut out = Collector::default();
        let now = now_ms();
        validate_new_decision(&tx, thread, &event)?;
        append_decided(&tx, &mut out, Some(thread), None, now, &event)?;
        self.commit(tx, out, now)?;
        Ok(())
    }

    /// UUIDs belong to callers and need not sort in acceptance order.
    pub fn has_queued_input_after_effect(&self, thread: &ThreadId, effect: &str) -> Result<bool, CoreError> {
        let conn = self.read()?;
        Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM queued_message_identities q JOIN message_queues m ON m.thread_id=q.thread_id WHERE q.thread_id=?1 AND q.accepted_seq > (SELECT seq FROM events WHERE kind='effect.accepted' AND json_extract(payload,'$.id')=?2 LIMIT 1) AND EXISTS(SELECT 1 FROM json_each(m.state,'$.items') item WHERE json_extract(item.value,'$.id')=q.id))", params![thread.as_str(), effect], |row| row.get(0))?)
    }

    /// Latest original UI submission, never native history or expanded references.
    pub fn latest_user_directive(&self, thread: &ThreadId, binding: &BindingId) -> Result<Option<(String, String)>, CoreError> {
        let conn = self.read()?;
        Ok(conn.query_row("SELECT id,coalesce(context_source,text) FROM turns WHERE rowid=(SELECT max(rowid) FROM turns WHERE thread_id=?1 AND binding_id=?2) AND delivery!='follow_up' AND reached_agent=1 AND state!='failed'", params![thread.as_str(),binding.as_str()], |r| Ok((r.get(0)?,r.get(1)?))).optional()?)
    }

    pub fn thread_open_request(&self, thread: &ThreadId, request: &str) -> Result<Option<(noli_ui_api::PendingThreadOpen, String, Option<String>)>, CoreError> {
        let conn = self.read()?;
        let row: Option<(String,String,Option<String>)> = conn.query_row("SELECT pending_json,state,created_thread_id FROM thread_open WHERE thread_id=?1 AND request_id=?2", params![thread.as_str(),request], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        row.map(|(pending,state,created)| Ok((serde_json::from_str(&pending)?,state,created))).transpose()
    }

    /// Child publication and proposal consumption share one SQLite commit.
    /// A crash can never leave an approved request capable of creating a second child.
    pub fn create_thread_from_request(&self, source: &ThreadId, request: &str) -> Result<ThreadId, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (encoded,state,created): (String,String,Option<String>) = tx.query_row("SELECT pending_json,state,created_thread_id FROM thread_open WHERE thread_id=?1 AND request_id=?2", params![source.as_str(),request], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        if let Some(created) = created { return Ok(ThreadId::new(created)); }
        if state != "pending" { return Err(CoreError::conflict("thread_open_resolved", "This request was dismissed.")); }
        let pending: noli_ui_api::PendingThreadOpen = serde_json::from_str(&encoded)?;
        let summary = load_summary(&tx, source)?.ok_or_else(|| CoreError::UnknownThread(source.to_string()))?;
        if summary.state != ThreadState::Active || summary.binding_id.as_deref() != Some(&pending.binding_id) {
            return Err(CoreError::conflict("thread_open_stale", "The source thread changed."));
        }
        let id = ThreadId::generate();
        let now = now_ms();
        let mut out = Collector::default();
        append_decided(&tx, &mut out, Some(&id), None, now, &DecidedEvent::ThreadCreated {
            project_id: summary.project_id.map(ProjectId::new), title: pending.title,
            workspace: summary.workspace, settings: summary.settings,
        })?;
        append_decided(&tx, &mut out, Some(source), None, now, &DecidedEvent::ThreadOpenResolved { request_id: request.into(), created_thread_id: Some(id.to_string()) })?;
        self.commit(tx, out, now)?;
        Ok(id)
    }

    /// Approved children whose first prompt has not yet been published.
    pub fn thread_open_initials(&self) -> Result<Vec<(String,String)>, CoreError> {
        let conn = self.read()?;
        let mut stmt = conn.prepare("SELECT o.created_thread_id,json_extract(o.pending_json,'$.problem') FROM thread_open o JOIN threads t ON t.id=o.created_thread_id WHERE o.state='created' AND t.deleted_ms IS NULL AND t.state IN ('draft','active') AND NOT EXISTS(SELECT 1 FROM turns WHERE thread_id=o.created_thread_id)")?;
        Ok(stmt.query_map([],|r| Ok((r.get(0)?,r.get(1)?)))?.collect::<Result<_,_>>()?)
    }

    /// Records durable events the agent reported. Events whose
    /// `(binding_id, native_id)` is already recorded are skipped. Live
    /// events are never saved.
    pub fn record_observed(
        &self,
        thread_id: &ThreadId,
        events: &[ObservedEvent],
    ) -> Result<Changes, CoreError> {
        #[cfg(feature = "snapshot-profile")]
        let _scope = crate::snapshot_profile::scope(crate::snapshot_profile::Operation::Write);
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Collector::default();
        let now = now_ms();
        for event in events {
            if !event.event.is_durable() {
                continue;
            }
            append_observed(&tx, &mut out, thread_id, now, event)?;
        }
        let (changes, _) = self.commit(tx, out, now)?;
        Ok(changes)
    }

    /// Commits `dispatch_started` for a `pending` operation. Only after this
    /// returns [`Claim::Started`] may the operation be sent. An operation
    /// whose binding is no longer active, or that targets a process
    /// generation other than `live_generation`, is abandoned instead.
    pub fn mark_dispatch_started(
        &self,
        id: &OperationId,
        live_generation: Option<i64>,
    ) -> Result<Claim, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = load_operation(&tx, id)?;
        if record.state != OperationState::Pending {
            return Err(CoreError::conflict(
                "operation_not_pending",
                format!("operation {id} is {}, not pending", record.state.as_str()),
            ));
        }
        let held: bool = tx.query_row("SELECT held FROM operations WHERE id=?1", [id.as_str()], |row| row.get(0))?;
        if held {
            return Err(CoreError::conflict("effect.held", "This send is held until Resume."));
        }
        let now = now_ms();
        let op = &record.operation;
        let stale_generation = op
            .process_generation
            .is_some_and(|g| Some(g) != live_generation);
        if stale_generation || !binding_is_active(&tx, &op.binding_id)? {
            let mut out = Collector::default();
            abandon(&tx, &mut out, op, now)?;
            let (changes, _) = self.commit(tx, out, now)?;
            return Ok(Claim::Abandoned(changes));
        }
        set_state(&tx, id, OperationState::DispatchStarted, None, now)?;
        tx.commit()?;
        Ok(Claim::Started(record.operation))
    }

    /// Records the response to a dispatched operation. A turn's operation
    /// also records `turn.dispatched` or `turn.failed`. `then` are decided
    /// events the result implies (a branch's new binding), committed in the
    /// same transaction so the operation can't be recorded as done without
    /// them.
    pub fn complete(
        &self,
        id: &OperationId,
        result: Result<(), &AgentError>,
    ) -> Result<Changes, CoreError> {
        self.complete_with(id, result, &[])
    }

    pub fn complete_with(
        &self,
        id: &OperationId,
        result: Result<(), &AgentError>,
        then: &[DecidedEvent],
    ) -> Result<Changes, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = load_operation(&tx, id)?;
        if record.state != OperationState::DispatchStarted {
            return Err(CoreError::conflict(
                "operation_not_in_flight",
                format!(
                    "operation {id} is {}, not dispatch_started",
                    record.state.as_str()
                ),
            ));
        }
        let now = now_ms();
        let op = &record.operation;
        let mut out = Collector::default();
        match result {
            Ok(()) => {
                set_state(&tx, id, OperationState::Succeeded, None, now)?;
                if let Some(turn_id) = &op.turn_id {
                    let event = DecidedEvent::TurnDispatched {
                        turn_id: turn_id.clone(),
                    };
                    append_decided(&tx, &mut out, Some(&op.thread_id), None, now, &event)?;
                }
            }
            Err(error) => {
                set_state(
                    &tx,
                    id,
                    OperationState::Failed,
                    Some(&serde_json::to_string(error)?),
                    now,
                )?;
                if let Some(turn_id) = &op.turn_id {
                    let event = DecidedEvent::TurnFailed {
                        turn_id: turn_id.clone(),
                        error: agent_error_text(error),
                    };
                    append_decided(&tx, &mut out, Some(&op.thread_id), None, now, &event)?;
                }
            }
        }
        for event in then {
            append_decided(&tx, &mut out, Some(&op.thread_id), None, now, event)?;
        }
        let (changes, _) = self.commit(tx, out, now)?;
        Ok(changes)
    }

    /// Marks a dispatched operation `outcome_unknown`: it may or may not have
    /// taken effect, and is never re-sent. A turn shows this on its prompt,
    /// and native history or a late turn event later resolves it; it is not a
    /// thread error. Other operations raise attention with `detail`.
    pub fn outcome_unknown(&self, id: &OperationId, detail: &str) -> Result<Changes, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = load_operation(&tx, id)?;
        let now = now_ms();
        set_state(&tx, id, OperationState::OutcomeUnknown, None, now)?;
        let mut out = Collector::default();
        let event = match &record.operation.turn_id {
            Some(turn_id) => DecidedEvent::TurnOutcomeUnknown { turn_id: turn_id.clone() },
            None => DecidedEvent::AttentionRaised {
                reason: AttentionReason::OperationOutcomeUnknown,
                operation_id: Some(id.clone()),
                detail: Some(detail.to_owned()),
            },
        };
        append_decided(&tx, &mut out, Some(&record.operation.thread_id), None, now, &event)?;
        let (changes, _) = self.commit(tx, out, now)?;
        Ok(changes)
    }

    /// Resolves what a previous run left unfinished (ARCHITECTURE.md
    /// section 2, recovery table). Run once at startup, before anything else.
    ///
    /// - `pending`: dispatchable if its binding is active, otherwise `abandoned`.
    ///   An undispatched prompt or follow-up on an active binding keeps its
    ///   identity, text and pictures: it is unbound from the dead process
    ///   generation and held until Resume delivers it to the new process. A
    ///   steer targets a turn that ended with the process, so it is abandoned.
    /// - `dispatch_started`, idempotent: back to `pending`, dispatchable.
    /// - `dispatch_started`, not idempotent: `outcome_unknown`, never re-sent;
    ///   its turn becomes unknown and the thread needs attention.
    /// - Turns that were running: outcome unknown, thread needs attention.
    /// - Input requests: no process from the previous run survives, so every
    ///   live one expires.
    /// - Pending finishes: cancelled durably because their process is gone.
    /// - Nonempty, unheld message queues: held durably until the user resumes.
    pub fn recover(&self) -> Result<RecoveryReport, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let open: Vec<OperationId> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM operations WHERE state IN ('pending', 'dispatch_started') ORDER BY created_ms, rowid",
            )?;
            stmt.query_map([], |r| r.get::<_, String>(0).map(OperationId::new))?
                .collect::<Result<_, _>>()?
        };
        let now = now_ms();
        let mut out = Collector::default();
        let mut report = RecoveryReport::default();
        // Accepted prompts have no native side effect yet, but restart must not
        // resume them automatically. Hold before publishing the recovered queue.
        let accepted_threads: Vec<String> = {
            let mut stmt = tx.prepare("SELECT DISTINCT thread_id FROM accepted_effects WHERE is_prompt=1 AND held=0")?;
            stmt.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?
        };
        for thread in accepted_threads {
            let thread = ThreadId::new(thread);
            append_decided(&tx, &mut out, Some(&thread), None, now, &DecidedEvent::EffectsHeld)?;
            append_decided(&tx, &mut out, Some(&thread), None, now, &DecidedEvent::MessageQueueHeld { reason: noli_ui_api::QueueHold::Restarted })?;
        }
        let restart_queues: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT q.thread_id FROM message_queues q JOIN threads t ON t.id = q.thread_id
                 WHERE t.deleted_ms IS NULL AND json_array_length(q.state, '$.items') > 0
                 AND json_extract(q.state, '$.held') IS NULL ORDER BY q.thread_id",
            )?;
            stmt.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?
        };
        for thread in restart_queues {
            append_decided(
                &tx, &mut out, Some(&ThreadId::new(thread)), None, now,
                &DecidedEvent::MessageQueueHeld { reason: noli_ui_api::QueueHold::Restarted },
            )?;
        }
        let pending_finishes: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT thread_id, request_id FROM thread_finish ORDER BY thread_id")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (thread, request_id) in pending_finishes {
            append_decided(
                &tx, &mut out, Some(&ThreadId::new(thread)), None, now,
                &DecidedEvent::ThreadFinishCancelled { request_id },
            )?;
        }
        let pending_opens: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT thread_id,request_id FROM thread_open WHERE state='pending'")?;
            stmt.query_map([], |r| Ok((r.get(0)?,r.get(1)?)))?.collect::<Result<_,_>>()?
        };
        for (thread,request_id) in pending_opens {
            append_decided(&tx,&mut out,Some(&ThreadId::new(thread)),None,now,&DecidedEvent::ThreadOpenResolved { request_id, created_thread_id: None })?;
        }
        for id in open {
            let record = load_operation(&tx, &id)?;
            let op = &record.operation;
            // No process generation or running turn outlives a restart.
            let generation_gone = op.process_generation.is_some();
            // Prompt intent has no native side effect before its claim. Rebind
            // it to whichever process owns the binding after Resume, exactly
            // like an accepted prompt that never reached the outbox.
            let resumable_prompt = op.turn_id.is_some() && matches!(op.operation,
                noli_protocol::Operation::Send { .. } | noli_protocol::Operation::FollowUp { .. });
            match record.state {
                OperationState::Pending
                    if resumable_prompt && binding_is_active(&tx, &op.binding_id)? =>
                {
                    if generation_gone {
                        tx.execute("UPDATE operations SET process_generation=NULL, updated_ms=?2 WHERE id=?1", params![id.as_str(), now])?;
                    }
                    let held: bool = tx.query_row("SELECT held FROM operations WHERE id=?1", [id.as_str()], |row| row.get(0))?;
                    if !held {
                        append_decided(&tx, &mut out, Some(&op.thread_id), None, now, &DecidedEvent::EffectsHeld)?;
                        append_decided(&tx, &mut out, Some(&op.thread_id), None, now, &DecidedEvent::MessageQueueHeld { reason: noli_ui_api::QueueHold::Restarted })?;
                    }
                }
                OperationState::Pending
                    if op.turn_id.is_none() && !generation_gone && binding_is_active(&tx, &op.binding_id)? =>
                {
                    report.dispatchable.push(id);
                }
                OperationState::Pending => {
                    abandon(&tx, &mut out, op, now)?;
                    report.abandoned.push(id);
                }
                OperationState::DispatchStarted
                    if op.idempotent
                        && !generation_gone
                        && binding_is_active(&tx, &op.binding_id)? =>
                {
                    set_state(&tx, &id, OperationState::Pending, None, now)?;
                    report.dispatchable.push(id);
                }
                OperationState::DispatchStarted if op.idempotent => {
                    abandon(&tx, &mut out, op, now)?;
                    report.abandoned.push(id);
                }
                OperationState::DispatchStarted => {
                    set_state(&tx, &id, OperationState::OutcomeUnknown, None, now)?;
                    if let Some(turn_id) = &op.turn_id {
                        let event = DecidedEvent::TurnOutcomeUnknown {
                            turn_id: turn_id.clone(),
                        };
                        append_decided(&tx, &mut out, Some(&op.thread_id), None, now, &event)?;
                    }
                    let event = DecidedEvent::AttentionRaised {
                        reason: AttentionReason::OperationOutcomeUnknown,
                        operation_id: Some(id.clone()),
                        detail: None,
                    };
                    append_decided(&tx, &mut out, Some(&op.thread_id), None, now, &event)?;
                    tracing::warn!(operation = %id, "non-idempotent operation interrupted; outcome unknown");
                    report.outcome_unknown.push(id);
                }
                _ => {}
            }
        }

        let running: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT thread_id, id FROM turns WHERE state = 'sent' AND (delivery = 'prompt' OR user_entry_id IS NULL)
                 AND EXISTS (SELECT 1 FROM threads WHERE threads.id = turns.thread_id AND deleted_ms IS NULL)
                 ORDER BY created_ms, rowid",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (thread, turn) in running {
            let thread = ThreadId::new(thread);
            let events = [
                DecidedEvent::TurnOutcomeUnknown {
                    turn_id: noli_protocol::TurnId::new(turn),
                },
                DecidedEvent::AttentionRaised {
                    reason: AttentionReason::TurnInterrupted,
                    operation_id: None,
                    detail: Some("Noli quit while a turn was running.".to_owned()),
                },
            ];
            for event in &events {
                append_decided(&tx, &mut out, Some(&thread), None, now, event)?;
            }
        }

        let live_inputs: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT thread_id, binding_id FROM input_requests WHERE state = 'live'",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (thread, binding) in live_inputs {
            let event = DecidedEvent::InputExpired {
                binding_id: BindingId::new(binding),
                generation: None,
            };
            append_decided(
                &tx,
                &mut out,
                Some(&ThreadId::new(thread)),
                None,
                now,
                &event,
            )?;
        }

        report.changes = self.commit(tx, out, now)?.0;
        Ok(report)
    }

    /// Discards and rebuilds every projection from the event log. The
    /// journal and revisions are not projections and are left as they are;
    /// nothing is journaled, since nothing a client saw changed.
    pub fn rebuild_projections(&self) -> Result<(), CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "DELETE FROM accepted_effects; DELETE FROM queued_message_identities; DELETE FROM message_queues; DELETE FROM thread_presentation; DELETE FROM projects; DELETE FROM threads; DELETE FROM bindings; DELETE FROM turns;
             DELETE FROM input_requests; DELETE FROM timeline; DELETE FROM tool_calls;
             DELETE FROM entries; DELETE FROM app_settings; DELETE FROM project_forge;
             DELETE FROM thread_forge; DELETE FROM change_links; DELETE FROM thread_finish; DELETE FROM thread_open;
             DELETE FROM task_snapshot_pending;",
        )?;
        let events = query_events(&tx, "", ())?;
        // Collected only to satisfy the projection functions; discarded.
        let mut out = Collector::keeping_revisions();
        for event in &events {
            match &event.body {
                EventBody::Decided(decided) => project_decided(
                    &tx,
                    &mut out,
                    event.thread_id.as_ref(),
                    event.seq,
                    event.created_ms,
                    decided,
                )?,
                EventBody::Observed(observed) => {
                    let Some(thread) = &event.thread_id else {
                        return Err(CoreError::Corrupt(format!(
                            "observed event {} has no thread",
                            event.seq
                        )));
                    };
                    project_observed(&tx, &mut out, thread, event.seq, event.created_ms, observed)?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

/// Why a submitted message shows "Delivery unknown": the native receipt was
/// lost after dispatch. Older releases also raised it as thread attention.
pub const LOST_RECEIPT_DETAIL: &str = "The native delivery receipt was lost. Delivery is uncertain and will not be replayed.";

/// Text for an agent error, for display.
pub fn agent_error_text(error: &AgentError) -> String {
    match error {
        AgentError::Input { message }
        | AgentError::Child { message, .. }
        | AgentError::Capability { message }
        | AgentError::Conflict { message }
        | AgentError::Agent { message }
        | AgentError::Transport { message }
        | AgentError::Internal { message } => message.clone(),
    }
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The serde tag of an internally tagged enum value.
fn tag(value: &serde_json::Value, field: &str) -> Result<String, CoreError> {
    value
        .get(field)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| CoreError::Corrupt(format!("serialized value has no `{field}` tag")))
}

/// A unit enum's serde name, for storing in a TEXT column.
pub(crate) fn enum_str<T: Serialize>(value: &T) -> Result<String, CoreError> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(s) => Ok(s),
        other => Err(CoreError::Corrupt(format!("{other} is not a unit enum"))),
    }
}

fn enum_parse<T: DeserializeOwned>(text: String) -> Result<T, CoreError> {
    Ok(serde_json::from_value(serde_json::Value::String(text))?)
}

/// The project with its revision and source-control state.
pub(crate) fn load_project(
    conn: &Connection,
    id: &ProjectId,
) -> Result<Option<Project>, CoreError> {
    let project = conn
        .query_row(
            "SELECT name, path, is_git, default_branch FROM projects WHERE id = ?1",
            [id.as_str()],
            |r| {
                Ok(Project {
                    id: id.to_string(),
                    revision: Cursor(0),
                    name: r.get(0)?,
                    path: r.get(1)?,
                    is_git: r.get(2)?,
                    default_branch: r.get(3)?,
                    // Filled from the forge tables by `forge::fill_project`.
                    repository: None,
                    clone: None,
                })
            },
        )
        .optional()?;
    let Some(mut project) = project else {
        return Ok(None);
    };
    project.revision = journal::revision(conn, &journal::project_key(id.as_str()))?;
    forge::fill_project(conn, &mut project)?;
    Ok(Some(project))
}

/// Activity counts every work event kind; each kind is one `max()` seek on
/// `events_thread_kind (thread_id, kind, created_ms)`.
pub(crate) const WORKTREE_CLEANUP_CANDIDATES: &str =
    "SELECT t.id, t.project_id, t.workspace_kind, t.workspace_path,
            t.workspace_branch, t.workspace_base, t.deleted_ms,
            max(t.created_ms, coalesce((SELECT max((SELECT max(e.created_ms) FROM events e
                WHERE e.thread_id = t.id AND e.kind = k.column1))
                FROM (VALUES ('effect.accepted'), ('turn.submitted'), ('turn.dispatched'), ('turn.started'),
                    ('turn.ended'), ('turn.failed'), ('turn.outcome_unknown'), ('tool.completed'),
                    ('history.appended')) k), 0)),
            t.deleted_ms IS NULL AND (EXISTS(SELECT 1 FROM operations o WHERE o.thread_id = t.id
                AND o.state IN ('pending', 'dispatch_started', 'outcome_unknown'))
            OR EXISTS(SELECT 1 FROM accepted_effects a WHERE a.thread_id = t.id)
            OR EXISTS(SELECT 1 FROM turns r WHERE r.thread_id = t.id
                AND r.state IN ('pending', 'sent', 'unknown'))
            OR EXISTS(SELECT 1 FROM input_requests i WHERE i.thread_id = t.id AND i.state = 'live')
            OR EXISTS(SELECT 1 FROM thread_finish f WHERE f.thread_id = t.id))
     FROM threads t ORDER BY t.id";

/// The batched form of [`load_summary`]: one row per selected, undeleted
/// thread. Columns 0-20 are `threads`, then revision, current binding,
/// presentation, pending finish (24-29), pending open, draft preview problem,
/// and the forge columns read by [`forge::fill_batched_summary`] (32-40).
const BATCHED_SUMMARIES: &str =
    "SELECT t.id, t.project_id, t.title, t.state, t.workspace_kind, t.workspace_path, t.workspace_branch,
            t.approval, t.model, t.thinking, t.created_ms, t.last_activity_ms, t.unread,
            t.needs_attention, t.attention_reason, t.preview, t.workspace_base, t.profile,
            t.auto_compaction, t.prewalk, t.extended_context,
            (SELECT r.position FROM revisions r WHERE r.aggregate = 'thread:' || t.id),
            coalesce((SELECT b.id FROM bindings b WHERE b.thread_id = t.id AND b.state = 'active'),
                     (SELECT b.id FROM bindings b WHERE b.thread_id = t.id ORDER BY b.rowid DESC LIMIT 1)),
            (SELECT p.state FROM thread_presentation p WHERE p.thread_id = t.id),
            fin.request_id, fin.action, fin.binding_id, fin.session_id, fin.generation, fin.requested_ms,
            (SELECT o.pending_json FROM thread_open o WHERE o.thread_id = t.id AND o.state = 'pending'),
            CASE WHEN t.state = 'draft' AND t.preview IS NULL THEN
                (SELECT json_extract(o.pending_json, '$.problem') FROM thread_open o
                 WHERE o.state = 'created' AND o.created_thread_id = t.id) END,
            tf.thread_id IS NOT NULL, tf.settled, tf.settled_ms, tf.reason, tf.kept_active,
            tf.auto_settle_disabled, tf.archived_ms, tf.snoozed_until_ms,
            (SELECT g.status FROM thread_git g WHERE g.thread_id = t.id)
     FROM threads t
     LEFT JOIN thread_finish fin ON fin.thread_id = t.id
     LEFT JOIN thread_forge tf ON tf.thread_id = t.id
     WHERE t.id IN (SELECT value FROM json_each(?1)) AND t.deleted_ms IS NULL";

/// Summaries of `ids`, in that order, with a fixed number of statements for
/// any number of threads (inbox reads run per provider observation). Equal to
/// [`load_summary`] per id; `batched_summaries_equal_per_thread_loads` keeps
/// the two in step.
fn summaries(conn: &Connection, ids: Vec<String>) -> Result<Vec<ThreadSummary>, CoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let selected = serde_json::to_string(&ids)?;
    let mut found = std::collections::HashMap::with_capacity(ids.len());
    {
        let mut stmt = conn.prepare_cached(BATCHED_SUMMARIES)?;
        let mut rows = stmt.query([&selected])?;
        while let Some(r) = rows.next()? {
            let summary = batched_summary(r)?;
            found.insert(summary.id.clone(), summary);
        }
    }
    forge::fill_batched_changes(conn, &selected, &mut found)?;
    ids.into_iter()
        .map(|id| found.remove(&id).ok_or(CoreError::UnknownThread(id)))
        .collect()
}

fn batched_summary(r: &rusqlite::Row<'_>) -> Result<ThreadSummary, CoreError> {
    let state: ThreadState = enum_parse(r.get::<_, String>(3)?)?;
    let preview: Option<String> = r.get(15)?;
    let draft_problem: Option<String> = r.get(31)?;
    let pending_finish = match r.get::<_, Option<String>>(24)? {
        Some(request_id) => Some(noli_ui_api::PendingThreadFinish {
            request_id,
            action: enum_parse(r.get::<_, String>(25)?)?,
            binding_id: r.get(26)?,
            session_id: r.get(27)?,
            generation: r.get(28)?,
            requested_ms: r.get(29)?,
        }),
        None => None,
    };
    let mut summary = ThreadSummary {
        id: r.get(0)?,
        revision: journal::to_cursor(r.get::<_, Option<i64>>(21)?.unwrap_or(0))?,
        project_id: r.get(1)?,
        title: r.get(2)?,
        state,
        activity: ThreadActivity::Idle,
        active_agent_count: 0,
        waiting_agent_count: 0,
        unread: r.get(12)?,
        needs_attention: r.get(13)?,
        attention_reason: r.get(14)?,
        last_activity_ms: r.get(11)?,
        created_ms: r.get(10)?,
        workspace: Workspace {
            kind: enum_parse(r.get::<_, String>(4)?)?,
            path: r.get(5)?,
            branch: r.get(6)?,
            base: r.get(16)?,
        },
        settings: ThreadSettings {
            approval: enum_parse(r.get::<_, String>(7)?)?,
            model: r.get(8)?,
            thinking: r.get(9)?,
            profile: r.get(17)?,
            auto_compaction: r.get(18)?,
            extended_context: r.get(20)?,
            prewalk: r.get::<_, Option<String>>(19)?.map(|value| serde_json::from_str(&value)).transpose()?,
        },
        preview: match (preview, draft_problem) {
            (None, Some(problem)) => Some(format!("Queued: {}", problem.chars().take(140).collect::<String>())),
            (preview, _) => preview,
        },
        settlement: Settlement {
            settled: false,
            settled_ms: None,
            reason: None,
            kept_active: false,
            auto_settle_disabled: false,
        },
        snoozed_until_ms: None,
        changes: Vec::new(),
        git: None,
        archived_ms: None,
        binding_id: r.get(22)?,
        presentation: r.get::<_, Option<String>>(23)?
            .map(|state| serde_json::from_str(&state))
            .transpose()?
            .unwrap_or_default(),
        pending_finish,
        pending_thread_open: r.get::<_, Option<String>>(30)?
            .map(|encoded| serde_json::from_str(&encoded))
            .transpose()?,
    };
    forge::fill_batched_summary(r, 32, &mut summary)?;
    Ok(summary)
}

pub(crate) fn load_summary(
    conn: &Connection,
    id: &ThreadId,
) -> Result<Option<ThreadSummary>, CoreError> {
    type Row = (
        Option<String>,
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        i64,
        i64,
        bool,
        bool,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<bool>,
        Option<String>,
        Option<bool>,
    );
    let row: Option<Row> = conn
        .prepare_cached(
            "SELECT project_id, title, state, workspace_kind, workspace_path, workspace_branch,
                    approval, model, thinking, created_ms, last_activity_ms, unread,
                    needs_attention, attention_reason, preview, workspace_base, profile, auto_compaction, prewalk, extended_context
             FROM threads WHERE id = ?1 AND deleted_ms IS NULL",
        )?.query_row(
            [id.as_str()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                    r.get(15)?,
                    r.get(16)?,
                    r.get(17)?,
                    r.get(18)?,
                    r.get(19)?,
                ))
            },
        )
        .optional()?;
    let Some((
        project_id,
        title,
        state,
        kind,
        path,
        branch,
        approval,
        model,
        thinking,
        created_ms,
        last_activity_ms,
        unread,
        needs_attention,
        attention_reason,
        preview,
        base,
        profile,
        auto_compaction,
        prewalk,
        extended_context,
    )) = row
    else {
        return Ok(None);
    };
    let state: ThreadState = enum_parse(state)?;
    let mut summary = ThreadSummary {
        id: id.to_string(),
        revision: journal::revision(conn, &journal::thread_key(id.as_str()))?,
        project_id,
        title,
        state,
        activity: ThreadActivity::Idle,
        active_agent_count: 0,
        waiting_agent_count: 0,
        unread,
        needs_attention,
        attention_reason,
        last_activity_ms,
        created_ms,
        workspace: Workspace {
            kind: enum_parse(kind)?,
            path,
            branch,
            base,
        },
        settings: ThreadSettings {
            approval: enum_parse(approval)?,
            model,
            thinking,
            profile,
            auto_compaction,
            extended_context,
            prewalk: prewalk.map(|value| serde_json::from_str(&value)).transpose()?,
        },
        preview,
        // Filled from the forge tables by `forge::fill_summary` below.
        settlement: Settlement {
            settled: false,
            settled_ms: None,
            reason: None,
            kept_active: false,
            auto_settle_disabled: false,
        },
        snoozed_until_ms: None,
        changes: Vec::new(),
        git: None,
        archived_ms: None,
        binding_id: current_binding(conn, id)?,
        presentation: load_presentation(conn, id)?,
        pending_finish: conn.prepare_cached(
            "SELECT request_id, action, binding_id, session_id, generation, requested_ms FROM thread_finish WHERE thread_id = ?1",
        )?.query_row(
            [id.as_str()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?)),
        ).optional()?.map(|(request_id, action, binding_id, session_id, generation, requested_ms)| {
            Ok::<_, CoreError>(noli_ui_api::PendingThreadFinish {
                request_id, action: enum_parse(action)?, binding_id, session_id, generation, requested_ms,
            })
        }).transpose()?,
        pending_thread_open: conn.prepare_cached("SELECT pending_json FROM thread_open WHERE thread_id=?1 AND state='pending'")?.query_row([id.as_str()], |r| r.get::<_,String>(0)).optional()?.map(|encoded| serde_json::from_str(&encoded)).transpose()?,
    };
    if summary.state == ThreadState::Draft && summary.preview.is_none() {
        summary.preview = conn.prepare_cached("SELECT json_extract(pending_json,'$.problem') FROM thread_open WHERE state='created' AND created_thread_id=?1")?.query_row([id.as_str()],|r| r.get::<_,String>(0)).optional()?.map(|problem| format!("Queued: {}",problem.chars().take(140).collect::<String>()));
    }
    forge::fill_summary(conn, &mut summary)?;
    Ok(Some(summary))
}
pub(crate) fn load_presentation(
    conn: &Connection,
    id: &ThreadId,
) -> Result<noli_ui_api::ThreadPresentationState, CoreError> {
    let state: Option<String> = conn.prepare_cached(
        "SELECT state FROM thread_presentation WHERE thread_id = ?1",
    )?.query_row(
        [id.as_str()],
        |row| row.get(0),
    ).optional()?;
    Ok(state.map(|state| serde_json::from_str(&state)).transpose()?.unwrap_or_default())
}

// Existence guards must not load forge, binding or presentation summaries.
// Validate under the caller's connection/transaction lock before its own read.
fn thread_exists(conn: &Connection, id: &ThreadId) -> Result<bool, CoreError> {
    Ok(conn.prepare_cached(
        "SELECT 1 FROM threads WHERE id = ?1 AND deleted_ms IS NULL",
    )?.query_row([id.as_str()], |_| Ok(())).optional()?.is_some())
}

fn require_thread(conn: &Connection, id: &ThreadId) -> Result<(), CoreError> {
    if !thread_exists(conn, id)? {
        return Err(CoreError::UnknownThread(id.to_string()));
    }
    Ok(())
}


fn page_limit(limit: u32) -> u32 {
    match limit {
        0 => MAX_HISTORY_PAGE,
        n => n.min(MAX_HISTORY_PAGE),
    }
}

/// A page token: an opaque pair of sort keys.
fn token(first: &str, id: &str) -> String {
    format!("{first}:{id}")
}

fn parse_token(token: &str) -> Result<(String, String), CoreError> {
    token
        .split_once(':')
        .filter(|(first, id)| !first.is_empty() && !id.is_empty())
        .map(|(first, id)| (first.to_owned(), id.to_owned()))
        .ok_or_else(bad_token)
}

fn bad_token() -> CoreError {
    CoreError::InvalidInput("invalid page token".to_owned())
}

fn parse_before(before: &str) -> Result<(i64, String), CoreError> {
    let (ord, id) = parse_token(before)?;
    Ok((ord.parse::<i64>().map_err(|_| bad_token())?, id))
}

/// The binding whose conversation is the thread's transcript: the active
/// one, else (lost or archived) the most recent. NULL before the first. One
/// seek of `bindings_one_active`, else a reverse `bindings_thread` seek: no
/// sort of the thread's bindings.
pub(crate) const CURRENT_BINDING: &str =
    "SELECT coalesce((SELECT id FROM bindings WHERE thread_id = ?1 AND state = 'active'),
                     (SELECT id FROM bindings WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1))";

fn current_binding(conn: &Connection, thread: &ThreadId) -> Result<Option<String>, CoreError> {
    Ok(conn
        .prepare_cached(CURRENT_BINDING)?
        .query_row([thread.as_str()], |r| r.get(0))?)
}

struct RawHistoryPage {
    items: Vec<RawTimelineItem>,
    before: Option<String>,
}

impl RawHistoryPage {
    fn decode(self) -> Result<(Vec<TimelineItem>, Option<String>), CoreError> {
        let items = self.items.into_iter().map(RawTimelineItem::into_item).collect::<Result<_, _>>()?;
        Ok((items, self.before))
    }
}

/// Up to `limit` on-path items of `binding` before `before` (the newest
/// when `None`), oldest first, and the token for the items before them.
/// The current transcript also includes accepted prompts without native
/// placement, except cancelled ones: they never reached the agent and are not
/// part of the conversation (only accepted prompts can be cancelled, and a
/// cancelled prompt is never placed).
fn history_page(
    conn: &Connection,
    thread: &ThreadId,
    binding: Option<&str>,
    before: Option<(i64, String)>,
    limit: u32,
    include_accepted: bool,
) -> Result<RawHistoryPage, CoreError> {
    let limit = page_limit(limit);
    let mut stmt = conn.prepare(
        "SELECT item_id, created_ms, turn_id, body, binding_id, entry_id, on_path, effort, ord FROM timeline
         WHERE thread_id = ?1 AND on_path = 1
           AND (binding_id = ?5 OR (?6 AND binding_id = '' AND json_extract(body, '$.state') IS NOT 'cancelled'))
           AND (?2 IS NULL OR ord < ?2 OR (ord = ?2 AND item_id < ?3))
         ORDER BY ord DESC, item_id DESC
         LIMIT ?4",
    )?;
    let (ord, id) = before.unzip();
    let mut rows = stmt.query(params![thread.as_str(), ord, id, limit + 1, binding, include_accepted])?;
    // Preserve the existing UTF-8 body budget and oversized-first-item rule.
    // Inspect borrowed body bytes before copying; lookahead and over-budget
    // rows must not be decoded or allocated as owned transcript items.
    const HISTORY_BYTES: usize = 30 << 20;
    let mut bytes = 0usize;
    let mut items = Vec::with_capacity(limit as usize);
    let mut oldest = None;
    let mut more = false;
    while let Some(row) = rows.next()? {
        if items.len() == limit as usize {
            more = true;
            break;
        }
        let body = row.get_ref(3)?;
        let size = body.as_bytes().map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(3, body.data_type(), Box::new(error))
        })?.len();
        let cost = size.saturating_add(1024);
        if !items.is_empty() && bytes.saturating_add(cost) > HISTORY_BYTES {
            more = true;
            break;
        }
        let item = RawTimelineItem::from_row(row)?;
        let ord: i64 = row.get(8)?;
        oldest = Some(ord);
        bytes = bytes.saturating_add(cost);
        items.push(item);
    }
    let before = if more {
        oldest.zip(items.last()).map(|(ord, item)| token(&ord.to_string(), item.id()))
    } else {
        None
    };
    items.reverse();
    Ok(RawHistoryPage { items, before })
}

fn last_position(entries: &[JournalEntry]) -> Result<Cursor, CoreError> {
    entries
        .last()
        .map(JournalEntry::position)
        .ok_or_else(|| CoreError::Corrupt("a commit appended no journal entry".into()))
}

fn load_bindings(
    conn: &Connection,
    filter: &str,
    key: &str,
) -> Result<Vec<BindingRecord>, CoreError> {
    let sql = format!(
        "SELECT id, thread_id, native_session_id, resume_handle, state, parent_binding_id,
                branched_from_entry, created_ms
         FROM bindings WHERE {filter}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<_> = stmt
        .query_map([key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    rows.into_iter()
        .map(
            |(id, thread, session, handle, state, parent, branched_from, created_ms)| {
                let state = match state.as_str() {
                    "active" => BindingState::Active,
                    "superseded" => BindingState::Superseded,
                    "lost" => BindingState::Lost,
                    other => {
                        return Err(CoreError::Corrupt(format!(
                            "binding {id} has state {other}"
                        )));
                    }
                };
                Ok(BindingRecord {
                    id: BindingId::new(id),
                    thread_id: ThreadId::new(thread),
                    session: NativeSessionId::new(session),
                    handle: serde_json::from_str(&handle)?,
                    state,
                    parent: parent.map(BindingId::new),
                    branched_from: branched_from.map(NativeEntryId::new),
                    created_ms,
                })
            },
        )
        .collect()
}

fn binding_is_active(conn: &Connection, binding_id: &BindingId) -> Result<bool, CoreError> {
    let state: Option<String> = conn
        .query_row(
            "SELECT state FROM bindings WHERE id = ?1",
            [binding_id.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(state.as_deref() == Some("active"))
}

/// Policy for a new decision, checked after its predecessors in the same
/// transaction have projected. Rebuild replays accepted history without it.
fn validate_new_decision(conn: &Connection, thread: &ThreadId, event: &DecidedEvent) -> Result<(), CoreError> {
    forge::validate_decision(conn, thread, event)?;
    crate::message_queue::validate_admission(conn, thread, event)
}

pub(crate) fn append_decided(
    tx: &Transaction<'_>,
    out: &mut Collector,
    thread_id: Option<&ThreadId>,
    command_id: Option<&CommandId>,
    now: i64,
    event: &DecidedEvent,
) -> Result<i64, CoreError> {
    let payload = serde_json::to_string(event)?;
    let seq: i64 = tx.query_row(
        "INSERT INTO events (thread_id, kind, event_version, payload, decided_or_observed, command_id, created_ms)
         VALUES (?1, ?2, ?3, ?4, 'decided', ?5, ?6) RETURNING seq",
        params![
            thread_id.map(ThreadId::as_str),
            event.kind(),
            EVENT_VERSION,
            payload,
            command_id.map(CommandId::as_str),
            now
        ],
        |r| r.get(0),
    )?;
    project_decided(tx, out, thread_id, seq, now, event)?;
    Ok(seq)
}

/// Skips the event when its native ID is already recorded for its binding.
fn append_observed(
    tx: &Transaction<'_>,
    out: &mut Collector,
    thread_id: &ThreadId,
    now: i64,
    event: &ObservedEvent,
) -> Result<(), CoreError> {
    let payload = serde_json::to_value(&event.event)?;
    let kind = tag(&payload, "event")?;
    let seq: Option<i64> = tx
        .query_row(
            "INSERT INTO events
             (thread_id, kind, event_version, payload, decided_or_observed, binding_id,
              process_generation, native_id, created_ms)
             VALUES (?1, ?2, ?3, ?4, 'observed', ?5, ?6, ?7, ?8)
             ON CONFLICT (binding_id, native_id) WHERE native_id IS NOT NULL DO NOTHING
             RETURNING seq",
            params![
                thread_id.as_str(),
                kind,
                EVENT_VERSION,
                payload.to_string(),
                event.binding_id.as_str(),
                event.generation,
                event.event.native_id(),
                now
            ],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(seq) = seq {
        project_observed(tx, out, thread_id, seq, now, event)?;
    }
    Ok(())
}

fn abandon(
    conn: &Connection,
    out: &mut Collector,
    op: &PendingOperation,
    now: i64,
) -> Result<(), CoreError> {
    set_state(conn, &op.id, OperationState::Abandoned, None, now)?;
    tracing::warn!(operation = %op.id, binding = %op.binding_id, "operation abandoned: target no longer live");
    let tx_conn = conn;
    let payload_event = DecidedEvent::AttentionRaised {
        reason: AttentionReason::OperationAbandoned,
        operation_id: Some(op.id.clone()),
        detail: None,
    };
    let mut events = Vec::with_capacity(2);
    if let Some(turn_id) = &op.turn_id {
        events.push(DecidedEvent::TurnFailed {
            turn_id: turn_id.clone(),
            error: "Not sent: the agent session had ended.".to_owned(),
        });
    }
    events.push(payload_event);
    for event in &events {
        let payload = serde_json::to_string(event)?;
        let seq: i64 = tx_conn.query_row(
            "INSERT INTO events (thread_id, kind, event_version, payload, decided_or_observed, created_ms)
             VALUES (?1, ?2, ?3, ?4, 'decided', ?5) RETURNING seq",
            params![op.thread_id.as_str(), event.kind(), EVENT_VERSION, payload, now],
            |r| r.get(0),
        )?;
        project_decided(tx_conn, out, Some(&op.thread_id), seq, now, event)?;
    }
    Ok(())
}

fn set_state(
    conn: &Connection,
    id: &OperationId,
    state: OperationState,
    error: Option<&str>,
    now: i64,
) -> Result<(), CoreError> {
    conn.execute(
        "UPDATE operations SET state = ?2, error = ?3, updated_ms = ?4 WHERE id = ?1",
        params![id.as_str(), state.as_str(), error, now],
    )?;
    Ok(())
}

fn load_operation(conn: &Connection, id: &OperationId) -> Result<OperationRecord, CoreError> {
    type Row = (
        String,
        String,
        Option<i64>,
        Option<String>,
        String,
        bool,
        String,
        Option<String>,
    );
    let row: Option<Row> = conn
        .query_row(
            "SELECT thread_id, binding_id, process_generation, turn_id, payload, idempotent, state, error
             FROM operations WHERE id = ?1",
            [id.as_str()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .optional()?;
    let Some((
        thread_id,
        binding_id,
        process_generation,
        turn_id,
        payload,
        idempotent,
        state,
        error,
    )) = row
    else {
        return Err(CoreError::UnknownOperation(id.to_string()));
    };
    let state = OperationState::parse(&state)
        .ok_or_else(|| CoreError::Corrupt(format!("operation {id} has state {state}")))?;
    let error = error
        .as_deref()
        .map(serde_json::from_str::<AgentError>)
        .transpose()?;
    Ok(OperationRecord {
        operation: PendingOperation {
            id: id.clone(),
            thread_id: ThreadId::new(thread_id),
            binding_id: BindingId::new(binding_id),
            process_generation,
            turn_id: turn_id.map(noli_protocol::TurnId::new),
            operation: serde_json::from_str(&payload)?,
            idempotent,
        },
        state,
        error,
    })
}

fn query_events(
    conn: &Connection,
    filter: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<StoredEvent>, CoreError> {
    let sql = format!(
        "SELECT seq, thread_id, event_version, payload, decided_or_observed, binding_id,
                process_generation, command_id, created_ms
         FROM events {filter} ORDER BY seq"
    );
    let mut stmt = conn.prepare(&sql)?;
    type Row = (
        i64,
        Option<String>,
        u32,
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        i64,
    );
    let rows = stmt.query_map(params, |r| -> rusqlite::Result<Row> {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
        ))
    })?;
    rows.map(|row| {
        let (
            seq,
            thread_id,
            version,
            payload,
            origin,
            binding_id,
            generation,
            command_id,
            created_ms,
        ) = row?;
        // Unsupported event versions cannot be decoded.
        if version != EVENT_VERSION {
            return Err(CoreError::Corrupt(format!(
                "event {seq} has unsupported version {version}"
            )));
        }
        let body = match (origin.as_str(), binding_id) {
            ("decided", _) => EventBody::Decided(serde_json::from_str(&payload)?),
            ("observed", Some(binding_id)) => EventBody::Observed(ObservedEvent {
                binding_id: BindingId::new(binding_id),
                generation,
                event: serde_json::from_str::<AgentEvent>(&payload)?,
            }),
            _ => {
                return Err(CoreError::Corrupt(format!(
                    "event {seq} has origin {origin} without a binding"
                )));
            }
        };
        Ok(StoredEvent {
            seq,
            thread_id: thread_id.map(ThreadId::new),
            command_id: command_id.map(CommandId::new),
            created_ms,
            body,
        })
    })
    .collect()
}

#[cfg(test)]
#[path = "activity_tests.rs"]
mod activity_tests;

#[cfg(test)]
mod recency_tests {
    use super::*;
    use noli_protocol::{
        AgentEvent, ContentBlock, EntryContent, HistoryEntry, NativeEntryId, NativeSessionId,
        ResumeHandle, TurnId,
    };
    use noli_ui_api::{ApprovalMode, PromptDelivery, ThreadSettings, Workspace, WorkspaceKind};

    fn decide(core: &Core, thread: Option<&ThreadId>, at: i64, event: DecidedEvent) {
        let mut conn = core.conn();
        let tx = conn.transaction().unwrap();
        let mut out = Collector::default();
        append_decided(&tx, &mut out, thread, None, at, &event).unwrap();
        core.commit(tx, out, at).unwrap();
    }

    fn order(core: &Core) -> Vec<String> {
        core.list_threads()
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect()
    }

    #[test]
    fn accepted_effects_survive_rebuild_in_fifo_order_without_native_binding() {
        let core = Core::open_in_memory().unwrap();
        let thread = ThreadId::new("accepted");
        decide(&core, Some(&thread), 1, DecidedEvent::ThreadCreated {
            project_id: None, title: "Accepted".into(),
            workspace: Workspace { kind: WorkspaceKind::Temporary, path: "/tmp/accepted".into(), branch: None, base: None },
            settings: ThreadSettings { approval: ApprovalMode::Never, model: None, thinking: None, profile: None, auto_compaction: None, extended_context: None, prewalk: None },
        });
        for id in ["one", "two", "three"] {
            decide(&core, Some(&thread), 2, DecidedEvent::EffectAccepted {
                id: id.into(), payload: serde_json::json!({"text": id}),
                prompt: Some(crate::AcceptedPrompt { text: id.into(), images: vec![], delivery: PromptDelivery::FollowUp }),
            });
        }
        let pending = core.accepted_effects(&thread).unwrap();
        assert_eq!(pending.iter().map(|(id,_)| id.as_str()).collect::<Vec<_>>(), ["one", "two", "three"]);
        assert_eq!(core.snapshot(&thread).unwrap().1.len(), 3);
        assert!(core.has_accepted_prompt(&thread).unwrap());
        assert_eq!(core.next_accepted_effect(&thread).unwrap(), pending.first().cloned());
        assert!(core.worktree_cleanup_candidates().unwrap()[0].pending_work);
        let conn = core.conn();
        let item = load_item(&conn, &thread, "turn:one").unwrap().unwrap();
        assert_eq!(item.turn_id.as_deref(), Some("one"));
        drop(conn);
        core.rebuild_projections().unwrap();
        assert_eq!(core.accepted_effects(&thread).unwrap(), pending);
        decide(&core, Some(&thread), 3, DecidedEvent::EffectsHeld);
        assert!(core.next_accepted_effect(&thread).unwrap().is_none());
        assert!(core.accepted_effect_held(&thread, "one").unwrap());
        decide(&core, Some(&thread), 3, DecidedEvent::EffectAccepted { id: "later".into(), payload: serde_json::json!({"text": "later"}), prompt: None });
        assert!(core.next_accepted_effect(&thread).unwrap().is_none(), "new commands cannot overtake held work");
        core.rebuild_projections().unwrap();
        assert!(core.next_accepted_effect(&thread).unwrap().is_none());
        decide(&core, Some(&thread), 3, DecidedEvent::EffectsResumed);
        assert_eq!(core.next_accepted_effect(&thread).unwrap(), pending.first().cloned());
        decide(&core, Some(&thread), 3, DecidedEvent::EffectCompleted { id: "one".into(), failed: false });
        core.rebuild_projections().unwrap();
        assert_eq!(core.accepted_effects(&thread).unwrap().len(), 3);
    }

    #[test]
    fn user_message_recency_ignores_background_and_read_events() {
        let core = Core::open_in_memory().unwrap();
        let project = ProjectId::new("p");
        decide(
            &core,
            None,
            1,
            DecidedEvent::ProjectAdded {
                project_id: project.clone(),
                name: "p".into(),
                path: "/tmp/p".into(),
                is_git: false,
                default_branch: None,
            },
        );
        let old = ThreadId::new("old");
        let new = ThreadId::new("new");
        for (thread, at) in [(&old, 10), (&new, 20)] {
            decide(
                &core,
                Some(thread),
                at,
                DecidedEvent::ThreadCreated {
                    project_id: Some(project.clone()),
                    title: thread.to_string(),
                    workspace: Workspace {
                        kind: WorkspaceKind::Checkout,
                        path: "/tmp/p".into(),
                        branch: None,
                        base: None,
                    },
                    settings: ThreadSettings { approval: ApprovalMode::AgentDefault,
                    model: None,
                    thinking: None,
                    profile: None, auto_compaction: None, extended_context: None, prewalk: None, },
                },
            );
        }
        assert_eq!(order(&core), ["new", "old"]);
        let binding = BindingId::new("b");
        decide(
            &core,
            Some(&old),
            30,
            DecidedEvent::BindingActivated {
                binding_id: binding.clone(),
                session: NativeSessionId::new("s"),
                handle: ResumeHandle(serde_json::json!({})),
                parent: None,
                branched_from: None,
            },
        );
        assert_eq!(
            order(&core),
            ["new", "old"],
            "starting an agent must not reorder"
        );
        decide(
            &core,
            Some(&old),
            40,
            DecidedEvent::TurnSubmitted {
                turn_id: TurnId::new("turn"),
                binding_id: binding.clone(),
                text: "hello".into(),
                images: Vec::new(),
                delivery: PromptDelivery::Prompt,
                context_source: None,
                origin: None,
            },
        );
        assert_eq!(order(&core), ["old", "new"]);
        let mut conn = core.conn();
        let tx = conn.transaction().unwrap();
        let mut out = Collector::default();
        append_observed(
            &tx,
            &mut out,
            &old,
            50,
            &ObservedEvent {
                binding_id: binding,
                generation: None,
                event: AgentEvent::HistoryAppended {
                    entry: HistoryEntry {
                        id: NativeEntryId::new("reply"),
                        parent: None,
                        timestamp_ms: Some(50),
                        content: EntryContent::AssistantMessage {
                            blocks: vec![ContentBlock::Text {
                                text: "response".into(),
                            }],
                            model: None,
                            response_id: None,
                            stop: None,
                            error: None,
                            usage: None,
                        },
                    },
                },
            },
        )
        .unwrap();
        core.commit(tx, out, 50).unwrap();
        drop(conn);
        assert_eq!(core.thread(&old).unwrap().last_activity_ms, 40);
        assert_eq!(
            core.thread(&old).unwrap().preview.as_deref(),
            Some("response")
        );
        assert!(core.thread(&old).unwrap().unread);
        decide(&core, Some(&old), 60, DecidedEvent::ThreadRead);
        decide(
            &core,
            Some(&old),
            70,
            DecidedEvent::TurnDispatched {
                turn_id: TurnId::new("turn"),
            },
        );
        assert_eq!(core.thread(&old).unwrap().last_activity_ms, 40);
        core.rebuild_projections().unwrap();
        assert_eq!(order(&core), ["old", "new"]);
        assert_eq!(core.thread(&old).unwrap().last_activity_ms, 40);
    }

    #[test]
    fn storage_candidates_include_archive_and_tombstone_and_completed_work_not_pr_refresh() {
        let core = Core::open_in_memory().unwrap();
        let project = ProjectId::new("storage-project");
        decide(&core, None, 1, DecidedEvent::ProjectAdded {
            project_id: project.clone(), name: "storage".into(), path: "/tmp/storage".into(), is_git: true, default_branch: Some("main".into()),
        });
        let thread = ThreadId::new("storage-thread");
        decide(&core, Some(&thread), 10, DecidedEvent::ThreadCreated {
            project_id: Some(project.clone()), title: "storage".into(), workspace: Workspace {
                kind: WorkspaceKind::Worktree, path: "/tmp/worktrees/storage/012345abcdef".into(), branch: Some("noli/012345abcdef".into()), base: Some("main".into()),
            }, settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None },
        });
        let binding = BindingId::new("storage-binding");
        decide(&core, Some(&thread), 20, DecidedEvent::BindingActivated {
            binding_id: binding.clone(), session: NativeSessionId::new("storage-session"), handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
        });
        decide(&core, Some(&thread), 30, DecidedEvent::TurnSubmitted {
            turn_id: TurnId::new("storage-turn"), binding_id: binding.clone(), text: "work".into(), images: vec![], delivery: PromptDelivery::Prompt, context_source: None, origin: None,
        });
        assert!(core.worktree_cleanup_candidates().unwrap()[0].pending_work);
        decide(&core, Some(&thread), 40, DecidedEvent::TurnDispatched { turn_id: TurnId::new("storage-turn") });
        let mut conn = core.conn();
        let tx = conn.transaction().unwrap();
        let mut out = Collector::default();
        append_observed(&tx, &mut out, &thread, 100, &ObservedEvent {
            binding_id: binding, generation: None, event: AgentEvent::TurnEnded {
                turn: Some(TurnId::new("storage-turn")), end: noli_protocol::TurnEnd::Completed, error: None,
            },
        }).unwrap();
        core.commit(tx, out, 100).unwrap();
        drop(conn);
        decide(&core, None, 500, DecidedEvent::ProjectRepositorySet { project_id: project, repository: None });
        decide(&core, Some(&thread), 600, DecidedEvent::ThreadRead);
        decide(&core, Some(&thread), 700, DecidedEvent::ThreadArchived);
        let archived = core.worktree_cleanup_candidates().unwrap().pop().unwrap();
        assert_eq!(archived.activity_ms, 100);
        assert!(!archived.pending_work);
        assert!(archived.deleted_ms.is_none());
        assert!(core.list_threads().unwrap().is_empty());
        decide(&core, Some(&thread), 750, DecidedEvent::TurnSubmitted {
            turn_id: TurnId::new("abandoned-storage-turn"), binding_id: BindingId::new("storage-binding"),
            text: "queued work".into(), images: vec![], delivery: PromptDelivery::Prompt, context_source: None, origin: None,
        });
        assert!(core.worktree_cleanup_candidates().unwrap()[0].pending_work);
        decide(&core, Some(&thread), 800, DecidedEvent::ThreadDeleted);
        let deleted = core.worktree_cleanup_candidates().unwrap().pop().unwrap();
        assert_eq!(deleted.deleted_ms, Some(800));
        assert_eq!(deleted.activity_ms, 750);
        assert!(!deleted.pending_work, "deleted threads cannot resume unresolved durable work");
        assert_eq!(deleted.workspace, archived.workspace);
        assert!(core.thread(&thread).is_err());
    }
}
