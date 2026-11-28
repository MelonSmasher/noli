//! The journal: one entry per entity a commit changed, at a position that
//! persists across restarts and is never reused (the client-visible
//! [`Cursor`]). Entries are appended in the transaction that made the change.
//! An aggregate's revision is the position of its last data change; entries
//! for caches and runtime activity don't move it, so they never make a
//! client's `expected` revision stale.

use noli_ui_api::Cursor;
use rusqlite::{Connection, OptionalExtension, params};

use crate::CoreError;
use crate::ids::{ProjectId, ThreadId};

/// One journal entry: which entity changed, not how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalEntry {
    Project {
        position: Cursor,
        project_id: ProjectId,
    },
    ProjectRemoved {
        position: Cursor,
        project_id: ProjectId,
    },
    /// The thread's summary changed (archived threads included).
    Thread {
        position: Cursor,
        thread_id: ThreadId,
    },
    /// A timeline item was inserted or replaced.
    Timeline {
        position: Cursor,
        thread_id: ThreadId,
        item_id: String,
    },
    /// Full replacement of the server-owned queue as of this commit.
    Queued {
        position: Cursor,
        thread_id: ThreadId,
        queue: noli_ui_api::MessageQueue,
    },
    Settings {
        position: Cursor,
    },
    /// A clone finished and created the project's first thread.
    CloneFinished {
        position: Cursor,
        project_id: ProjectId,
        thread_id: ThreadId,
    },
}

impl JournalEntry {
    pub fn position(&self) -> Cursor {
        match self {
            Self::Project { position, .. }
            | Self::ProjectRemoved { position, .. }
            | Self::Thread { position, .. }
            | Self::Timeline { position, .. }
            | Self::Queued { position, .. }
            | Self::Settings { position }
            | Self::CloneFinished { position, .. } => *position,
        }
    }

    /// The thread of a thread summary, timeline or queue entry.
    pub fn thread_id(&self) -> Option<&ThreadId> {
        match self {
            Self::Thread { thread_id, .. }
            | Self::Timeline { thread_id, .. }
            | Self::Queued { thread_id, .. } => Some(thread_id),
            _ => None,
        }
    }
}

/// Which entries a journal read returns.
#[derive(Debug, Clone, Copy)]
pub enum JournalFilter<'a> {
    All,
    /// `Project`, `ProjectRemoved`, `Thread` and `CloneFinished`.
    Shell,
    /// `Thread`, `Timeline` and `Queued` entries of one thread.
    Thread(&'a ThreadId),
    Settings,
}

pub(crate) const SETTINGS: &str = "settings";

pub(crate) fn project_key(id: &str) -> String {
    format!("project:{id}")
}

pub(crate) fn thread_key(id: &str) -> String {
    format!("thread:{id}")
}

pub(crate) fn to_cursor(position: i64) -> Result<Cursor, CoreError> {
    u64::try_from(position)
        .map(Cursor)
        .map_err(|_| CoreError::Corrupt(format!("negative journal position {position}")))
}

fn from_cursor(cursor: Cursor) -> Result<i64, CoreError> {
    i64::try_from(cursor.0)
        .map_err(|_| CoreError::InvalidInput(format!("position {} out of range", cursor.0)))
}

pub(crate) fn append(
    conn: &Connection,
    kind: &'static str,
    thread: Option<&ThreadId>,
    project: Option<&ProjectId>,
    item: Option<&str>,
    now: i64,
) -> Result<Cursor, CoreError> {
    let position: i64 = conn.query_row(
        "INSERT INTO journal (kind, thread_id, project_id, item_id, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5) RETURNING position",
        params![
            kind,
            thread.map(ThreadId::as_str),
            project.map(ProjectId::as_str),
            item,
            now
        ],
        |r| r.get(0),
    )?;
    to_cursor(position)
}

pub(crate) fn append_queue(
    conn: &Connection,
    thread: &ThreadId,
    queue: &noli_ui_api::MessageQueue,
    now: i64,
) -> Result<Cursor, CoreError> {
    let position = append(conn, "queued", Some(thread), None, None, now)?;
    conn.execute(
        "UPDATE journal SET queue_json = ?2 WHERE position = ?1",
        params![from_cursor(position)?, serde_json::to_string(queue)?],
    )?;
    Ok(position)
}

pub(crate) fn bump(conn: &Connection, aggregate: &str, position: Cursor) -> Result<(), CoreError> {
    conn.execute(
        "INSERT INTO revisions (aggregate, position) VALUES (?1, ?2)
         ON CONFLICT (aggregate) DO UPDATE SET position = excluded.position",
        params![aggregate, from_cursor(position)?],
    )?;
    Ok(())
}

pub(crate) fn forget(conn: &Connection, aggregate: &str) -> Result<(), CoreError> {
    conn.execute("DELETE FROM revisions WHERE aggregate = ?1", [aggregate])?;
    Ok(())
}

/// The aggregate's revision; 0 when it never changed.
pub(crate) fn revision(conn: &Connection, aggregate: &str) -> Result<Cursor, CoreError> {
    let position: Option<i64> = conn
        .prepare_cached("SELECT position FROM revisions WHERE aggregate = ?1")?.query_row(
            [aggregate],
            |r| r.get(0),
        )
        .optional()?;
    to_cursor(position.unwrap_or(0))
}

/// The highest position ever assigned. AUTOINCREMENT keeps it in
/// `sqlite_sequence`, so it never decreases, even once the entry is pruned.
pub(crate) fn head(conn: &Connection) -> Result<Cursor, CoreError> {
    let seq: Option<i64> = conn
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'journal'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    to_cursor(seq.unwrap_or(0))
}

pub(crate) fn floor(conn: &Connection) -> Result<Cursor, CoreError> {
    let floor: i64 = conn.query_row("SELECT floor FROM journal_meta WHERE id = 1", [], |r| {
        r.get(0)
    })?;
    to_cursor(floor)
}

/// Deletes entries up to `up_to` (never past the head) and raises the floor.
pub(crate) fn prune(conn: &Connection, up_to: Cursor) -> Result<(), CoreError> {
    let up_to = from_cursor(up_to.min(head(conn)?))?;
    conn.execute("DELETE FROM journal WHERE position <= ?1", [up_to])?;
    conn.execute(
        "UPDATE journal_meta SET floor = max(floor, ?1) WHERE id = 1",
        [up_to],
    )?;
    Ok(())
}

fn filter_sql(filter: JournalFilter<'_>) -> (&'static str, Option<&str>) {
    match filter {
        JournalFilter::All => ("position > ?1", None),
        JournalFilter::Shell => (
            "kind IN ('project', 'project_removed', 'thread', 'clone_finished') AND position > ?1",
            None,
        ),
        JournalFilter::Thread(thread) => (
            "thread_id = ?2 AND kind IN ('thread', 'timeline', 'queued') AND position > ?1",
            Some(thread.as_str()),
        ),
        JournalFilter::Settings => ("kind = 'settings' AND position > ?1", None),
    }
}

/// Entries after `after` matching `filter`, oldest first, at most `limit`.
pub(crate) fn after(
    conn: &Connection,
    after: Cursor,
    filter: JournalFilter<'_>,
    limit: usize,
) -> Result<Vec<JournalEntry>, CoreError> {
    let (clause, thread) = filter_sql(filter);
    let sql = format!(
        "SELECT position, kind, thread_id, project_id, item_id, queue_json FROM journal
         WHERE {clause} ORDER BY position LIMIT {}",
        i64::try_from(limit).unwrap_or(i64::MAX)
    );
    let mut stmt = conn.prepare(&sql)?;
    let after = from_cursor(after)?;
    let map = |r: &rusqlite::Row<'_>| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    };
    let rows: Vec<_> = match thread {
        Some(thread) => stmt
            .query_map(params![after, thread], map)?
            .collect::<Result<_, _>>()?,
        None => stmt.query_map([after], map)?.collect::<Result<_, _>>()?,
    };
    rows.into_iter()
        .map(|(position, kind, thread, project, item, queue)| {
            let position = to_cursor(position)?;
            let missing =
                || CoreError::Corrupt(format!("journal entry {position:?} is incomplete"));
            let thread = || thread.clone().map(ThreadId::new).ok_or_else(missing);
            let project = || project.clone().map(ProjectId::new).ok_or_else(missing);
            Ok(match kind.as_str() {
                "project" => JournalEntry::Project {
                    position,
                    project_id: project()?,
                },
                "project_removed" => JournalEntry::ProjectRemoved {
                    position,
                    project_id: project()?,
                },
                "thread" => JournalEntry::Thread {
                    position,
                    thread_id: thread()?,
                },
                "timeline" => JournalEntry::Timeline {
                    position,
                    thread_id: thread()?,
                    item_id: item.clone().ok_or_else(missing)?,
                },
                "queued" => JournalEntry::Queued {
                    position,
                    thread_id: thread()?,
                    queue: serde_json::from_str(queue.as_deref().ok_or_else(missing)?)?,
                },
                "settings" => JournalEntry::Settings { position },
                "clone_finished" => JournalEntry::CloneFinished {
                    position,
                    project_id: project()?,
                    thread_id: thread()?,
                },
                other => {
                    return Err(CoreError::Corrupt(format!(
                        "journal entry {position:?} has kind {other}"
                    )));
                }
            })
        })
        .collect()
}

pub(crate) fn count_after(
    conn: &Connection,
    after: Cursor,
    filter: JournalFilter<'_>,
) -> Result<u64, CoreError> {
    let (clause, thread) = filter_sql(filter);
    let sql = format!("SELECT count(*) FROM journal WHERE {clause}");
    let after = from_cursor(after)?;
    let count: i64 = match thread {
        Some(thread) => conn.query_row(&sql, params![after, thread], |r| r.get(0))?,
        None => conn.query_row(&sql, [after], |r| r.get(0))?,
    };
    u64::try_from(count).map_err(|_| CoreError::Corrupt("negative journal count".into()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use parking_lot::Mutex;

    use noli_protocol::{
        AgentEvent, EntryContent, HistoryEntry, NativeEntryId, NativeSessionId, ResumeHandle,
    };
    use noli_ui_api::{ApprovalMode, ThreadSettings, Workspace, WorkspaceKind};

    use super::*;
    use crate::events::{DecidedEvent, ObservedEvent};
    use crate::ids::{BindingId, CommandId};
    use crate::store::Core;

    fn added(core: &Core, project: &str, thread: &str) -> crate::CommandOutcome {
        let project = ProjectId::new(project);
        core.apply(
            Some(&ThreadId::new(thread)),
            &CommandId::generate(),
            vec![
                DecidedEvent::ProjectAdded {
                    project_id: project.clone(),
                    name: "p".into(),
                    path: format!("/tmp/{project}"),
                    is_git: false,
                    default_branch: None,
                },
                DecidedEvent::ThreadCreated {
                    project_id: Some(project),
                    title: "t".into(),
                    workspace: Workspace {
                        kind: WorkspaceKind::Checkout,
                        path: "/tmp".into(),
                        branch: None,
                        base: None,
                    },
                    settings: ThreadSettings {
                        approval: ApprovalMode::AgentDefault,
                        model: None,
                        thinking: None,
                        profile: None,
                        auto_compaction: None,
                        extended_context: None,
                        prewalk: None,
                    },
                },
                DecidedEvent::ThreadRenamed { title: "u".into() },
            ],
            Vec::new(),
        )
        .unwrap()
    }

    fn decide(core: &Core, thread: &ThreadId, events: Vec<DecidedEvent>) -> crate::Changes {
        core.apply(Some(thread), &CommandId::generate(), events, Vec::new())
            .unwrap()
            .changes
    }

    #[test]
    fn one_entry_per_entity_per_commit_project_first_and_hook_sees_them() {
        let core = Core::open_in_memory().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        core.set_journal_hook(Arc::new(move |e: &[JournalEntry]| {
            sink.lock().extend_from_slice(e);
        }));
        // Three events touching one thread and one project: two entries.
        let outcome = added(&core, "p", "t");
        let t = ThreadId::new("t");
        let all = core
            .journal_after(Cursor(0), JournalFilter::All, 100)
            .unwrap();
        assert_eq!(
            all,
            vec![
                JournalEntry::Project {
                    position: Cursor(1),
                    project_id: ProjectId::new("p")
                },
                JournalEntry::Thread {
                    position: Cursor(2),
                    thread_id: t.clone()
                },
            ]
        );
        assert_eq!(*seen.lock(), all);
        assert_eq!(outcome.changes.projects[0].revision, Cursor(1));
        assert_eq!(outcome.changes.threads[0].revision, Cursor(2));
        assert_eq!(core.thread(&t).unwrap().revision, Cursor(2));

        // A failed command journals nothing.
        let rejected = core.apply(
            Some(&t),
            &CommandId::generate(),
            vec![DecidedEvent::ThreadUnarchived],
            Vec::new(),
        );
        assert!(rejected.is_err());
        assert_eq!(core.head().unwrap(), Cursor(2));
        assert_eq!(seen.lock().len(), 2);
    }

    #[test]
    fn filters_split_shell_thread_and_settings_entries() {
        let core = Core::open_in_memory().unwrap();
        added(&core, "p", "a");
        added(&core, "q", "b");
        let a = ThreadId::new("a");
        let binding = BindingId::new("b1");
        decide(
            &core,
            &a,
            vec![DecidedEvent::BindingActivated {
                binding_id: binding.clone(),
                session: NativeSessionId::new("s"),
                handle: ResumeHandle(serde_json::json!({})),
                parent: None,
                branched_from: None,
            }],
        );
        let changes = core
            .record_observed(
                &a,
                &[ObservedEvent {
                    binding_id: binding,
                    generation: None,
                    event: AgentEvent::HistoryAppended {
                        entry: HistoryEntry {
                            id: NativeEntryId::new("e1"),
                            parent: None,
                            timestamp_ms: None,
                            content: EntryContent::BashExecution {
                                command: "ls".into(),
                                output: String::new(),
                                cancelled: false,
                                exit_code: Some(0),
                            },
                        },
                    },
                }],
            )
            .unwrap();
        let timeline = changes.timeline[0].position;
        core.apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::SettingsChanged {
                settings: crate::ServerSettings::default(),
            }],
            Vec::new(),
        )
        .unwrap();

        let thread_a = core
            .journal_after(Cursor(0), JournalFilter::Thread(&a), 100)
            .unwrap();
        assert!(thread_a.iter().all(|e| e.thread_id() == Some(&a)));
        assert!(thread_a.iter().any(|e| e.position() == timeline));
        let shell = core
            .journal_after(Cursor(0), JournalFilter::Shell, 100)
            .unwrap();
        assert!(shell.iter().all(|e| !matches!(
            e,
            JournalEntry::Timeline { .. } | JournalEntry::Settings { .. }
        )));
        let settings = core
            .journal_after(Cursor(0), JournalFilter::Settings, 100)
            .unwrap();
        assert!(matches!(settings[..], [JournalEntry::Settings { .. }]));
        let total = core.count_after(Cursor(0), JournalFilter::All).unwrap();
        assert_eq!(
            core.count_after(Cursor(0), JournalFilter::Thread(&a))
                .unwrap(),
            thread_a.len() as u64
        );
        assert_eq!(
            core.count_after(timeline, JournalFilter::Settings).unwrap(),
            1
        );
        // `after` and `limit` page through in order.
        let first = core
            .journal_after(Cursor(0), JournalFilter::All, 2)
            .unwrap();
        let rest = core
            .journal_after(first[1].position(), JournalFilter::All, 100)
            .unwrap();
        assert_eq!((first.len() + rest.len()) as u64, total);
        assert!(rest[0].position() > first[1].position());
    }

    #[test]
    fn caches_and_touches_journal_without_moving_revisions() {
        let core = Core::open_in_memory().unwrap();
        added(&core, "p", "t");
        let t = ThreadId::new("t");
        let revision = core.thread(&t).unwrap().revision;
        let touched = core.touch_thread(&t).unwrap();
        assert!(touched > revision);
        assert_eq!(core.thread(&t).unwrap().revision, revision);
        assert!(core.touch_thread(&ThreadId::new("nope")).is_err());

        let p = ProjectId::new("p");
        let project_rev = core.project(&p).unwrap().revision;
        core.record_clone_progress(&p, Some("x"), Some(1)).unwrap();
        let head = core.head().unwrap();
        assert!(head > touched, "progress is journaled");
        core.record_clone_progress(&p, Some("x"), Some(1)).unwrap();
        assert_eq!(core.head().unwrap(), head, "unchanged progress is not");
        assert_eq!(core.project(&p).unwrap().revision, project_rev);

        // A data change does move it.
        decide(
            &core,
            &t,
            vec![DecidedEvent::ThreadRenamed { title: "v".into() }],
        );
        assert!(core.thread(&t).unwrap().revision > head);
    }

    #[test]
    fn prune_raises_the_floor_and_head_never_goes_back() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("noli.db");
        let core = Core::open(&db).unwrap();
        added(&core, "p", "t");
        let head = core.head().unwrap();
        core.prune_journal(head).unwrap();
        assert_eq!(core.journal_floor().unwrap(), head);
        assert!(
            core.journal_after(Cursor(0), JournalFilter::All, 10)
                .unwrap()
                .is_empty()
        );
        // Pruning below the floor never lowers it; pruning past the head
        // never claims positions that weren't assigned yet.
        core.prune_journal(Cursor(1)).unwrap();
        core.prune_journal(Cursor(1000)).unwrap();
        assert_eq!(core.journal_floor().unwrap(), head);
        drop(core);

        let core = Core::open(&db).unwrap();
        assert_eq!(core.head().unwrap(), head, "head survives an empty journal");
        let next = core.touch_thread(&ThreadId::new("t")).unwrap();
        assert_eq!(next, Cursor(head.0 + 1), "positions are never reused");
        assert_eq!(core.status().unwrap().head, next);
    }
}
