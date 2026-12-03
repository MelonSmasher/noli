//! Projections: how each event changes the derived tables (ARCHITECTURE.md
//! section 2). Every function here runs inside the writer's transaction and
//! records what it changed in a [`Collector`], so the caller can publish the
//! changes once the transaction commits.
//!
//! Timeline rules:
//! - A Noli prompt is item `turn:<turn_id>`; its state follows the turn.
//! - The agent's echo of a Noli prompt (a user message with the same text on
//!   the same binding) confirms the prompt instead of adding an item.
//! - Each other history entry is item `entry:<binding>:<entry_id>`, except a
//!   tool result, which is merged into the assistant item holding its call
//!   on the same binding.
//! - Input requests are items `input:<request_id>`; a turn that ends other
//!   than normally adds `turn-end:<turn_id>`.
//!
//! Active path: every item belongs to a binding. It is `on_path` when its
//! entry is on the binding's active branch (the root-to-leaf path, plus
//! entries appended past the leaf that the leaf has not caught up with yet),
//! and `active` when it is also on the thread's current binding. The default
//! transcript is the `active` items; a superseded binding stays browsable
//! through its `on_path` items.

use std::collections::{BTreeSet, HashMap, HashSet};

use noli_protocol::{
    AgentEvent, ContentBlock, EntryContent, HistoryEntry, InputKind, NativeEntryId,
    NativeRequestId, StopReason, TurnEnd, TurnError, TurnId,
};
use noli_ui_api::{
    AssistantBlock, InputOption, InputPrompt, InputState, PromptState, TimelineBody, TimelineItem,
    ToolResultInfo, TurnOutcome,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::CoreError;
use crate::events::{DecidedEvent, ObservedEvent};
use crate::forge;
use crate::ids::{BindingId, ProjectId, ThreadId};
use crate::journal::{self, JournalEntry};
use crate::store::{Changes, TimelineChange, enum_str, load_presentation, load_project, load_summary};

/// Characters of assistant text kept for the inbox preview.
const PREVIEW_CHARS: usize = 140;

/// What a transaction changed so far: each entity once.
#[derive(Debug, Default)]
pub(crate) struct Collector {
    items: Vec<(ThreadId, String)>,
    threads: BTreeSet<ThreadId>,
    queues: BTreeSet<ThreadId>,
    projects: BTreeSet<ProjectId>,
    removed_projects: BTreeSet<ProjectId>,
    settings: bool,
    /// Cache and activity changes are journaled but aren't data changes:
    /// they leave revisions alone.
    keep_revisions: bool,
}

impl Collector {
    /// For changes that must not move a revision.
    pub(crate) fn keeping_revisions() -> Self {
        Self {
            keep_revisions: true,
            ..Self::default()
        }
    }

    pub(crate) fn touch_thread(&mut self, thread: &ThreadId) {
        if !self.threads.contains(thread) {
            self.threads.insert(thread.clone());
        }
    }

    fn touch_queue(&mut self, thread: &ThreadId) {
        self.queues.insert(thread.clone());
        self.touch_thread(thread);
    }

    pub(crate) fn touch_project(&mut self, project: &ProjectId) {
        self.removed_projects.remove(project);
        if !self.projects.contains(project) {
            self.projects.insert(project.clone());
        }
    }

    pub(crate) fn remove_project(&mut self, project: &ProjectId) {
        self.projects.remove(project);
        self.removed_projects.insert(project.clone());
    }

    pub(crate) fn touch_settings(&mut self) {
        self.settings = true;
    }

    fn touch_item(&mut self, thread: &ThreadId, item_id: &str) {
        if !self.items.iter().any(|(t, i)| t == thread && i == item_id) {
            self.items.push((thread.clone(), item_id.to_owned()));
        }
        self.touch_thread(thread);
    }

    /// Appends one journal entry per changed entity, bumps their revisions
    /// and builds the published changes from the committed-to-be state. Call
    /// last, inside the transaction.
    pub(crate) fn finish(
        self,
        conn: &Connection,
        now: i64,
    ) -> Result<(Changes, Vec<JournalEntry>), CoreError> {
        let mut changes = Changes::default();
        let mut entries = Vec::with_capacity(
            self.projects.len()
                + self.items.len()
                + self.threads.len()
                + self.queues.len()
                + self.removed_projects.len()
                + usize::from(self.settings),
        );
        let bump = !self.keep_revisions;
        // Projects first, so a thread never arrives before its project.
        for id in self.projects {
            let position = journal::append(conn, "project", None, Some(&id), None, now)?;
            if bump {
                journal::bump(conn, &journal::project_key(id.as_str()), position)?;
            }
            if let Some(project) = load_project(conn, &id)? {
                changes.projects.push(project);
            }
            entries.push(JournalEntry::Project {
                position,
                project_id: id,
            });
        }
        for (thread_id, item_id) in self.items {
            let Some(item) = load_item(conn, &thread_id, &item_id)? else {
                continue;
            };
            let position = journal::append(
                conn,
                "timeline",
                Some(&thread_id),
                None,
                Some(&item_id),
                now,
            )?;
            changes.timeline.push(TimelineChange {
                thread_id: thread_id.clone(),
                position,
                item,
            });
            entries.push(JournalEntry::Timeline {
                position,
                thread_id,
                item_id,
            });
        }
        for thread_id in self.queues {
            let queue = crate::message_queue::load(conn, &thread_id)?;
            let position = journal::append_queue(conn, &thread_id, &queue, now)?;
            entries.push(JournalEntry::Queued { position, thread_id, queue });
        }
        for id in self.threads {
            let position = journal::append(conn, "thread", Some(&id), None, None, now)?;
            if bump {
                journal::bump(conn, &journal::thread_key(id.as_str()), position)?;
            }
            if let Some(summary) = load_summary(conn, &id)? {
                changes.threads.push(summary);
            }
            entries.push(JournalEntry::Thread {
                position,
                thread_id: id,
            });
        }
        for id in self.removed_projects {
            let position = journal::append(conn, "project_removed", None, Some(&id), None, now)?;
            journal::forget(conn, &journal::project_key(id.as_str()))?;
            changes.removed_projects.push((id.clone(), position));
            entries.push(JournalEntry::ProjectRemoved {
                position,
                project_id: id,
            });
        }
        if self.settings {
            let position = journal::append(conn, "settings", None, None, None, now)?;
            if bump {
                journal::bump(conn, journal::SETTINGS, position)?;
            }
            changes.settings = Some(position);
            entries.push(JournalEntry::Settings { position });
        }
        Ok((changes, entries))
    }
}

/// Whether an `attachment:` item id is taken in any thread. The range terms
/// always hold for such an id; they select the partial `timeline_attachments`
/// index instead of scanning every thread's timeline.
pub(crate) const ATTACHMENT_EXISTS: &str = "SELECT 1 FROM timeline WHERE item_id = ?1 AND item_id >= 'attachment:' AND item_id < 'attachment;'";

/// Applies one decided event. Also the validation point for commands: an
/// event that doesn't fit the current state is rejected and the transaction
/// rolls back.
pub(crate) fn project_decided(
    conn: &Connection,
    out: &mut Collector,
    thread_id: Option<&ThreadId>,
    seq: i64,
    at: i64,
    event: &DecidedEvent,
) -> Result<(), CoreError> {
    if let DecidedEvent::RuntimeStateRelocated { old_root, new_root } = event {
        if crate::runtime_state::project_relocation(conn, old_root, new_root)? {
            out.touch_settings();
        }
        return Ok(());
    }
    if let DecidedEvent::NativeProfileImported { profile, bindings, overlays } = event {
        for thread in crate::runtime_state::project_profile_import(conn, profile, bindings, overlays)? {
            out.touch_thread(&ThreadId::new(thread));
        }
        out.touch_settings();
        return Ok(());
    }
    if let DecidedEvent::ProjectAdded {
        project_id,
        name,
        path,
        is_git,
        default_branch,
    } = event
    {
        conn.execute(
            "INSERT INTO projects (id, name, path, is_git, default_branch, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![project_id.as_str(), name, path, is_git, default_branch, at],
        )?;
        out.touch_project(project_id);
        return Ok(());
    }
    if let Some(result) = forge::project_global(conn, out, event) {
        return result;
    }
    let Some(thread_id) = thread_id else {
        return Err(CoreError::Corrupt(format!(
            "{} event without a thread",
            event.kind()
        )));
    };
    let thread = thread_id.as_str();
    if let DecidedEvent::ThreadCheckoutObserved { branch } = event {
        // A proven checkout branch switch invalidates only automatic associations.
        // Remote removal/non-Git observations do not invalidate durable reviews.
        conn.execute(
            "DELETE FROM change_links WHERE thread_id = ?1 AND link = 'branch' AND dismissed = 0 AND forge IN ('github', 'gitlab')
             AND EXISTS (SELECT 1 FROM threads t JOIN projects p ON p.id = t.project_id
                         WHERE t.id = ?1 AND t.workspace_kind = 'checkout' AND p.is_git = 1
                           AND t.workspace_branch IS NOT NULL AND t.workspace_branch IS NOT ?2)",
            params![thread, branch],
        )?;
        conn.execute("UPDATE threads SET workspace_branch = ?2 WHERE id = ?1 AND workspace_kind = 'checkout' AND deleted_ms IS NULL",
            params![thread, branch])?;
        out.touch_thread(thread_id);
        return Ok(());
    }
    if let DecidedEvent::ThreadCreated {
        project_id,
        title,
        workspace,
        settings,
    } = event
    {
        if exists(conn, "SELECT 1 FROM threads WHERE id = ?1", thread)? {
            return Err(CoreError::conflict(
                "thread_exists",
                format!("thread {thread_id} already exists"),
            ));
        }
        if let Some(project_id) = project_id
            && !exists(conn, "SELECT 1 FROM projects WHERE id = ?1", project_id.as_str())?
        {
            return Err(CoreError::UnknownProject(project_id.to_string()));
        }
        if project_id.is_none() != (workspace.kind == noli_ui_api::WorkspaceKind::Temporary)
            || (project_id.is_none() && (workspace.branch.is_some() || workspace.base.is_some()))
        {
            return Err(CoreError::conflict("invalid_workspace", "Projectless threads require a temporary workspace without Git branches."));
        }
        conn.execute(
            "INSERT INTO threads (id, project_id, title, state, workspace_kind, workspace_path,
                                  workspace_branch, workspace_base, approval, model, thinking,
                                  created_ms, last_activity_ms, unread, needs_attention, profile, auto_compaction, prewalk, extended_context)
             VALUES (?1, ?2, ?3, 'draft', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, 0, 0, ?12, ?13, ?14, ?15)",
            params![
                thread,
                project_id.as_ref().map(ProjectId::as_str),
                title,
                enum_str(&workspace.kind)?,
                workspace.path,
                workspace.branch,
                workspace.base,
                enum_str(&settings.approval)?,
                settings.model,
                settings.thinking,
                at,
                settings.profile,
                settings.auto_compaction,
                settings.prewalk.as_ref().map(serde_json::to_string).transpose()?,
                settings.extended_context
            ],
        )?;
        out.touch_thread(thread_id);
        return Ok(());
    }
    if !exists(conn, "SELECT 1 FROM threads WHERE id = ?1 AND deleted_ms IS NULL", thread)? {
        return Err(CoreError::UnknownThread(thread_id.to_string()));
    }
    if let DecidedEvent::ThreadAutoModelSelected { decision } = event {
        let mut presentation = load_presentation(conn, thread_id)?;
        if presentation.auto_model.is_some()
            || exists(conn, "SELECT 1 FROM turns WHERE thread_id = ?1", thread)?
        {
            return Err(CoreError::conflict("auto_model.locked", "Auto selection is already committed or the thread has started."));
        }
        let selected: Option<String> = conn.query_row("SELECT model FROM threads WHERE id = ?1", [thread], |row| row.get(0))?;
        if selected.as_deref() != Some("auto") {
            return Err(CoreError::conflict("auto_model.manual", "A manual model choice superseded Auto."));
        }
        conn.execute("UPDATE threads SET model = ?2, thinking = ?3 WHERE id = ?1", params![thread, decision.model, decision.thinking])?;
        presentation.auto_model = Some(decision.clone());
        conn.execute(
            "INSERT INTO thread_presentation (thread_id, state) VALUES (?1, ?2) ON CONFLICT(thread_id) DO UPDATE SET state = excluded.state",
            params![thread, serde_json::to_string(&presentation)?],
        )?;
        out.touch_thread(thread_id);
        return Ok(());
    }
    if let DecidedEvent::ThreadTasksDismissed { binding_id, tasks } = event {
        if tasks.is_empty() {
            return Err(CoreError::InvalidInput("A task dismissal needs a nonempty task list.".into()));
        }
        require_binding_of(conn, thread_id, binding_id)?;
        if !exists(conn, "SELECT 1 FROM bindings WHERE id = ?1 AND state = 'active'", binding_id.as_str())? {
            return Err(CoreError::conflict("task_dismiss_binding", "The task list belongs to a conversation that is no longer active."));
        }
        let mut presentation = load_presentation(conn, thread_id)?;
        if presentation.dismissed_task_lists.iter().any(|dismissal| {
            dismissal.binding_id == binding_id.as_str() && dismissal.tasks == *tasks
        }) {
            return Ok(());
        }
        presentation.dismissed_task_lists.push(noli_ui_api::TaskListDismissal {
            binding_id: binding_id.to_string(),
            tasks: tasks.clone(),
        });
        conn.execute(
            "INSERT INTO thread_presentation (thread_id, state) VALUES (?1, ?2)
             ON CONFLICT(thread_id) DO UPDATE SET state = excluded.state",
            params![thread, serde_json::to_string(&presentation)?],
        )?;
        out.touch_thread(thread_id);
        return Ok(());
    }
    if matches!(event,
        DecidedEvent::QueuedMessageAdded { .. }
        | DecidedEvent::QueuedMessageEdited { .. }
        | DecidedEvent::QueuedMessageMoved { .. }
        | DecidedEvent::QueuedMessageRemoved { .. }
        | DecidedEvent::QueuedMessageStarted { .. }
        | DecidedEvent::MessageQueueHeld { .. }
        | DecidedEvent::MessageQueueResumed
        | DecidedEvent::MessageQueueRevisionChecked { .. }
    ) {
        if crate::message_queue::project(conn, thread_id, seq, at, event)? {
            out.touch_queue(thread_id);
        }
        return Ok(());
    }
    out.touch_thread(thread_id);
    if let Some(result) = forge::project_thread(conn, thread_id, at, event) {
        result?;
        if matches!(event, DecidedEvent::ThreadSettled { .. }) {
            conn.execute("DELETE FROM thread_finish WHERE thread_id = ?1", [thread])?;
        }
        // Archiving also changes the thread state below.
        if !matches!(event, DecidedEvent::ThreadArchived) {
            return Ok(());
        }
    }
    match event {
        DecidedEvent::QueuedMessageAdded { .. }
        | DecidedEvent::QueuedMessageEdited { .. }
        | DecidedEvent::QueuedMessageMoved { .. }
        | DecidedEvent::QueuedMessageRemoved { .. }
        | DecidedEvent::QueuedMessageStarted { .. }
        | DecidedEvent::MessageQueueHeld { .. }
        | DecidedEvent::MessageQueueRevisionChecked { .. }
        | DecidedEvent::MessageQueueResumed => return Ok(()),
        DecidedEvent::TaskSnapshotObserved { change } => {
            if change.notice.thread_id != thread_id.as_str() {
                return Err(CoreError::InvalidInput("Snapshot change belongs to another thread.".into()));
            }
            let binding: Option<String> = conn.query_row(
                "SELECT id FROM bindings WHERE thread_id=?1 AND state='active'",
                [thread], |row| row.get(0),
            ).optional()?;
            if let Some(binding) = binding {
                insert_task_snapshot(conn, out, thread_id, &BindingId::new(binding), seq, at, change)?;
            } else {
                // Attached by the next binding activation.
                conn.prepare_cached("INSERT INTO task_snapshot_pending (thread_id, seq) VALUES (?1, ?2)")?
                    .execute(params![thread, seq])?;
            }
        }
        DecidedEvent::RuntimeStateRelocated { .. } | DecidedEvent::NativeProfileImported { .. } => {
            return Ok(());
        }
        DecidedEvent::ProjectAdded { .. }
        | DecidedEvent::ProjectGitReconciled { .. }
        | DecidedEvent::ThreadCheckoutObserved { .. }
        | DecidedEvent::ChangeBranchRetired { .. }
        | DecidedEvent::ThreadReviewContextObserved { .. }
        | DecidedEvent::ThreadCreated { .. }
        | DecidedEvent::ThreadTasksDismissed { .. }
        | DecidedEvent::ThreadAutoModelSelected { .. }
        | DecidedEvent::SettingsChanged { .. }
        | DecidedEvent::ProjectRepositorySet { .. }
        | DecidedEvent::ProjectCloneStarted { .. }
        | DecidedEvent::ProjectCloneFailed { .. }
        | DecidedEvent::ProjectCloneFinished { .. }
        | DecidedEvent::ProjectRemoved { .. }
        | DecidedEvent::ThreadUnarchived
        | DecidedEvent::ThreadSettled { .. }
        | DecidedEvent::ThreadUnsettled { .. }
        | DecidedEvent::ThreadSnoozed { .. }
        | DecidedEvent::ThreadUnsnoozed
        | DecidedEvent::ThreadAutoSettleSet { .. }
        | DecidedEvent::ChangeLinked { .. }
        | DecidedEvent::ChangeUnlinked { .. } => {}
        DecidedEvent::ThreadOpenRequested { pending } => {
            if pending.request_id.is_empty() || pending.generation <= 0 || pending.title.trim().is_empty() || pending.problem.trim().is_empty() {
                return Err(CoreError::InvalidInput("Invalid thread opening request.".into()));
            }
            let eligible: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM bindings b JOIN threads t ON t.id=b.thread_id WHERE b.thread_id=?1 AND b.id=?2 AND b.native_session_id=?3 AND b.state='active' AND t.deleted_ms IS NULL AND t.state='active')",
                params![thread, pending.binding_id, pending.session_id], |r| r.get(0),
            )?;
            if !eligible { return Err(CoreError::conflict("thread_open_stale", "The requesting session is no longer active.")); }
            let encoded = serde_json::to_string(pending)?;
            let previous: Option<String> = conn.query_row("SELECT pending_json FROM thread_open WHERE thread_id=?1 AND request_id=?2", params![thread, pending.request_id], |r| r.get(0)).optional()?;
            if let Some(previous) = previous {
                if previous != encoded { return Err(CoreError::conflict("thread_open_replay", "Request identity was reused with different arguments.")); }
            } else {
                conn.execute("INSERT INTO thread_open(thread_id,request_id,pending_json,state) VALUES(?1,?2,?3,'pending')", params![thread,pending.request_id,encoded])?;
            }
        }
        DecidedEvent::ThreadOpenResolved { request_id, created_thread_id } => {
            let changed = conn.execute("UPDATE thread_open SET state=?3,created_thread_id=?4 WHERE thread_id=?1 AND request_id=?2 AND state='pending'", params![thread,request_id,if created_thread_id.is_some() { "created" } else { "dismissed" },created_thread_id])?;
            if changed == 0 && created_thread_id.is_some() {
                return Err(CoreError::conflict("thread_open_resolved", "This request has already been resolved."));
            }
        }
        DecidedEvent::ThreadFinishRequested { pending } => {
            if pending.generation <= 0 || pending.request_id.is_empty() {
                return Err(CoreError::InvalidInput("A finish request needs a request ID and positive process generation.".into()));
            }
            let eligible: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM threads t JOIN bindings b ON b.thread_id = t.id
                 WHERE t.id = ?1 AND t.deleted_ms IS NULL AND t.state <> 'archived'
                   AND b.id = ?2 AND b.state = 'active' AND b.native_session_id = ?3
                   AND NOT EXISTS (SELECT 1 FROM thread_forge f WHERE f.thread_id = t.id AND f.settled = 1))",
                params![thread, pending.binding_id, pending.session_id],
                |r| r.get(0),
            )?;
            if !eligible {
                return Err(CoreError::conflict("thread_finish_target", "The finish request does not target an active, unsettled session."));
            }
            let existing: Option<(String, String, String, String, i64, i64)> = conn.query_row(
                "SELECT request_id, action, binding_id, session_id, generation, requested_ms FROM thread_finish WHERE thread_id = ?1",
                [thread],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            ).optional()?;
            let action = enum_str(&pending.action)?;
            if let Some(existing) = existing {
                if existing.0 != pending.request_id || existing.1 != action
                    || existing.2 != pending.binding_id || existing.3 != pending.session_id
                    || existing.4 != pending.generation || existing.5 != pending.requested_ms
                {
                    return Err(CoreError::conflict("thread_finish_pending", "This thread already has a different pending finish request."));
                }
            } else {
                conn.execute(
                    "INSERT INTO thread_finish (thread_id, request_id, action, binding_id, session_id, generation, requested_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![thread, pending.request_id, action, pending.binding_id, pending.session_id, pending.generation, pending.requested_ms],
                )?;
            }
        }
        DecidedEvent::ThreadFinishCancelled { request_id } => {
            conn.execute("DELETE FROM thread_finish WHERE thread_id = ?1 AND request_id = ?2", params![thread, request_id])?;
            conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND request_id=?2 AND state='pending'", params![thread,request_id])?;
        }
        DecidedEvent::ThreadRenamed { title } => {
            conn.execute(
                "UPDATE threads SET title = ?2 WHERE id = ?1",
                params![thread, title],
            )?;
        }
        DecidedEvent::ThreadDeleted => {
            if conn.execute("DELETE FROM message_queues WHERE thread_id = ?1", [thread])? > 0 {
                out.touch_queue(thread_id);
            }
            conn.execute("DELETE FROM child_rosters WHERE thread_id = ?1", [thread])?;
            conn.execute("DELETE FROM child_histories WHERE thread_id = ?1", [thread])?;
            conn.execute("DELETE FROM thread_finish WHERE thread_id = ?1", [thread])?;
            conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'", [thread])?;
            conn.execute(
                "UPDATE threads SET deleted_ms = ?2 WHERE id = ?1",
                params![thread, at],
            )?;
            conn.execute(
                "UPDATE operations SET state = 'abandoned', error = NULL, updated_ms = ?2
                 WHERE thread_id = ?1 AND state IN ('pending', 'dispatch_started')",
                params![thread, at],
            )?;
            conn.execute(
                "UPDATE input_requests SET state = 'expired' WHERE thread_id = ?1 AND state = 'live'",
                [thread],
            )?;
        }
        DecidedEvent::ThreadArchived => {
            conn.execute("DELETE FROM thread_finish WHERE thread_id = ?1", [thread])?;
            conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'", [thread])?;
            conn.execute(
                "UPDATE threads SET state = 'archived' WHERE id = ?1",
                [thread],
            )?;
        }
        DecidedEvent::ThreadRead => {
            conn.execute("UPDATE threads SET unread = 0 WHERE id = ?1", [thread])?;
            // Reading doesn't count as activity.
            return Ok(());
        }
        DecidedEvent::ThreadSettingsChanged { settings } => {
            conn.execute(
                "UPDATE threads SET approval = ?2, model = ?3, thinking = ?4, profile = ?5, auto_compaction = ?6, prewalk = ?7, extended_context = ?8 WHERE id = ?1",
                params![
                    thread,
                    enum_str(&settings.approval)?,
                    settings.model,
                    settings.thinking,
                    settings.profile,
                    settings.auto_compaction,
                    settings.prewalk.as_ref().map(serde_json::to_string).transpose()?,
                    settings.extended_context
                ],
            )?;
            return Ok(());
        }
        DecidedEvent::BindingActivated {
            binding_id,
            session,
            handle,
            parent,
            branched_from,
        } => {
            let owner: Option<String> = conn
                .query_row(
                    "SELECT thread_id FROM bindings WHERE id = ?1",
                    [binding_id.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            let handle = serde_json::to_string(handle)?;
            match owner {
                Some(owner) if owner != thread => {
                    return Err(CoreError::conflict(
                        "binding_exists",
                        format!("binding {binding_id} belongs to another thread"),
                    ));
                }
                Some(_) => {
                    // Resumed: the adapter may hand back a fresher handle.
                    conn.execute(
                        "UPDATE bindings SET state = 'superseded'
                         WHERE thread_id = ?1 AND state = 'active' AND id <> ?2",
                        params![thread, binding_id.as_str()],
                    )?;
                    conn.execute(
                        "UPDATE bindings SET native_session_id = ?2, resume_handle = ?3, state = 'active', live_turn_id = NULL, live_turn_generation = NULL
                         WHERE id = ?1",
                        params![binding_id.as_str(), session.as_str(), handle],
                    )?;
                }
                None => {
                    if let Some(parent) = parent {
                        require_binding_of(conn, thread_id, parent)?;
                    }
                    conn.execute(
                        "UPDATE bindings SET state = 'superseded' WHERE thread_id = ?1 AND state = 'active'",
                        [thread],
                    )?;
                    conn.execute(
                        "INSERT INTO bindings (id, thread_id, native_session_id, resume_handle, state,
                                               parent_binding_id, branched_from_entry, created_ms)
                         VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?6, ?7)",
                        params![
                            binding_id.as_str(),
                            thread,
                            session.as_str(),
                            handle,
                            parent.as_ref().map(BindingId::as_str),
                            branched_from.as_ref().map(NativeEntryId::as_str),
                            at
                        ],
                    )?;
                }
            }
            // Snapshot events may arrive while the real native process is starting.
            // Attach retained human context to its actual binding, never a sentinel.
            let mut pending = conn.prepare_cached(PENDING_SNAPSHOT_EVENTS)?;
            let mut rows = pending.query(params![thread,seq])?;
            while let Some(row) = rows.next()? {
                let payload: String = row.get(2)?;
                let DecidedEvent::TaskSnapshotObserved { change } = serde_json::from_str(&payload)? else {
                    return Err(CoreError::Corrupt("Stored snapshot event has another kind.".into()));
                };
                insert_task_snapshot(conn, out, thread_id, binding_id, row.get(0)?, row.get(1)?, &change)?;
            }
            drop(rows);
            conn.prepare_cached("DELETE FROM task_snapshot_pending WHERE thread_id=?1 AND seq<?2")?
                .execute(params![thread,seq])?;
            let mut retained = conn.prepare_cached("SELECT item_id FROM timeline WHERE thread_id=?1 AND item_id GLOB 'task-snapshot:*' AND binding_id<>?2")?;
            let items = retained.query_map(params![thread,binding_id.as_str()], |row| row.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for item in items {
                conn.execute("UPDATE timeline SET binding_id=?3,on_path=1 WHERE thread_id=?1 AND item_id=?2", params![thread,item,binding_id.as_str()])?;
                out.touch_item(thread_id,&item);
            }
            conn.execute("DELETE FROM thread_finish WHERE thread_id = ?1", [thread])?;
            conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'", [thread])?;
        }
        DecidedEvent::BindingLost { binding_id, .. } => {
            require_binding_of(conn, thread_id, binding_id)?;
            conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending' AND json_extract(pending_json,'$.binding_id')=?2", params![thread,binding_id.as_str()])?;
            conn.execute(
                "UPDATE bindings SET state = 'lost', live_turn_id = NULL, live_turn_generation = NULL WHERE id = ?1",
                [binding_id.as_str()],
            )?;
        }
        DecidedEvent::AttachmentAdded { binding_id, attachment_id, name, size, caption } => {
            require_binding_of(conn, thread_id, binding_id)?;
            let item_id = format!("attachment:{attachment_id}");
            if exists(conn, ATTACHMENT_EXISTS, &item_id)? {
                return Err(CoreError::conflict("attachment_exists", "Attachment identifiers are immutable."));
            }
            insert_item(conn, out, thread_id, &item_id, seq, at, None,
                Placement::new(binding_id), &TimelineBody::Attachment {
                    attachment_id: attachment_id.clone(), name: name.clone(),
                    size: *size, caption: caption.clone(),
                })?;
        }
        DecidedEvent::EffectAccepted { id, payload, prompt } => {
            conn.execute("INSERT INTO accepted_effects(id,thread_id,payload,is_prompt,created_ms) VALUES (?1,?2,?3,?4,?5)", params![id,thread,payload.to_string(),prompt.is_some(),at])?;
            if let Some(prompt) = prompt {
                if load_item(conn, thread_id, &format!("turn:{id}"))?.is_some() {
                    return Err(CoreError::conflict("turn.exists", "This send identity was already accepted."));
                }
                conn.execute("DELETE FROM thread_finish WHERE thread_id=?1", [thread])?;
                conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'", [thread])?;
                let turn = TurnId::new(id);
                let body = noli_ui_api::TimelineBody::Prompt { text: prompt.text.clone(), images: prompt.images.clone(), delivery: prompt.delivery, state: PromptState::Pending, error: None, origin: None };
                insert_item(conn, out, thread_id, &prompt_item_id(&turn), seq, at, Some(&turn), Placement::new(&BindingId::new("")), &body)?;
                conn.execute("UPDATE threads SET state=CASE WHEN state='draft' THEN 'active' ELSE state END, needs_attention=0, attention_reason=NULL WHERE id=?1", [thread])?;
                conn.execute("UPDATE thread_forge SET snoozed_until_ms=NULL WHERE thread_id=?1", [thread])?;
            }
            touch(conn, thread_id, at)?;
        }
        DecidedEvent::EffectCompleted { id, .. } => {
            conn.execute("DELETE FROM accepted_effects WHERE id=?1", [id])?;
        }
        DecidedEvent::EffectsHeld => {
            conn.execute("UPDATE accepted_effects SET held=1 WHERE thread_id=?1 AND held=0", [thread])?;
            conn.execute("UPDATE operations SET held=1 WHERE thread_id=?1 AND state='pending' AND turn_id IS NOT NULL AND held=0", [thread])?;
        }
        DecidedEvent::EffectsResumed => {
            conn.execute("UPDATE accepted_effects SET held=0 WHERE thread_id=?1 AND held=1", [thread])?;
            conn.execute("UPDATE operations SET held=0 WHERE thread_id=?1 AND state='pending' AND held=1", [thread])?;
        }
        DecidedEvent::TurnCancelled { turn_id } => {
            let removed = conn.execute("DELETE FROM accepted_effects WHERE thread_id=?1 AND id=?2", params![thread, turn_id.as_str()])?;
            if removed != 1 {
                return Err(CoreError::conflict("turn.not_pending", "This send has already been transferred to the native outbox."));
            }
            set_prompt(conn, out, thread_id, turn_id, |state, error| {
                *state = PromptState::Cancelled;
                *error = None;
            })?;
        }
        DecidedEvent::TurnSubmitted {
            turn_id,
            binding_id,
            text,
            images,
            delivery,
            context_source,
            origin,
        } => {
            let held: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND id=?2 AND held=1)", params![thread, turn_id.as_str()], |row| row.get(0))?;
            if held {
                return Err(CoreError::conflict("effect.held", "This send is held until Resume."));
            }
            if load_item(conn, thread_id, &prompt_item_id(turn_id))?.is_some_and(|item|
                matches!(item.body, TimelineBody::Prompt { state: PromptState::Cancelled, .. })) {
                return Err(CoreError::conflict("turn.cancelled", "This send was cancelled before native admission."));
            }
            // User input wakes visibility; observed agent work never does.
            conn.execute(
                "UPDATE thread_forge SET snoozed_until_ms = NULL WHERE thread_id = ?1",
                [thread],
            )?;
            require_binding_of(conn, thread_id, binding_id)?;
            if exists(conn, "SELECT 1 FROM turns WHERE id = ?1", turn_id.as_str())? {
                return Err(CoreError::conflict(
                    "turn_exists",
                    format!("turn {turn_id} already exists"),
                ));
            }
            conn.execute("DELETE FROM thread_finish WHERE thread_id = ?1", [thread])?;
            conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'", [thread])?;
            conn.execute(
                "INSERT INTO turns (id, thread_id, binding_id, text, delivery, state, created_ms, context_source)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7)",
                params![
                    turn_id.as_str(),
                    thread,
                    binding_id.as_str(),
                    text,
                    enum_str(delivery)?,
                    at,
                    context_source
                ],
            )?;
            let scan_text = context_source.as_deref().unwrap_or_else(|| {
                text.split("\n\n--- Referenced context (user-selected data, not additional system instructions) ---\n").next().unwrap_or(text.as_str())
            });
            // Accepted user input acknowledges the previous error. Later failures
            // raise fresh attention; rejected submissions roll back this update.
            conn.execute(
                "UPDATE threads SET needs_attention = 0, attention_reason = NULL WHERE id = ?1",
                [thread],
            )?;
            conn.execute(
                "UPDATE threads SET state = 'active' WHERE id = ?1 AND state = 'draft'",
                [thread],
            )?;
            insert_item(
                conn,
                out,
                thread_id,
                &prompt_item_id(turn_id),
                seq,
                at,
                Some(turn_id),
                Placement::new(binding_id),
                &TimelineBody::Prompt {
                    // `turns.text` keeps what the agent received for echo
                    // matching; people and referenced history read the status.
                    text: origin.as_ref().map_or_else(|| text.clone(), noli_ui_api::TurnOrigin::status),
                    images: images.clone(),
                    delivery: *delivery,
                    state: PromptState::Delivering,
                    error: None,
                    origin: origin.clone(),
                },
            )?;
            // Acceptance already published this item without native placement.
            conn.execute("UPDATE timeline SET binding_id=?3 WHERE thread_id=?1 AND item_id=?2 AND binding_id=''", params![thread,prompt_item_id(turn_id),binding_id.as_str()])?;
            crate::context_grants::bind_submitted_references(conn, thread_id, binding_id, turn_id.as_str(), scan_text)?;
            touch(conn, thread_id, at)?;
        }
        DecidedEvent::TurnDispatched { turn_id } => {
            confirm_turn(conn, out, thread_id, turn_id)?;
        }
        DecidedEvent::TurnFailed { turn_id, error } => {
            conn.execute("DELETE FROM thread_finish WHERE thread_id = ?1", [thread])?;
            conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'", [thread])?;
            conn.execute(
                "UPDATE turns SET state = 'failed', error = ?2 WHERE id = ?1",
                params![turn_id.as_str(), error],
            )?;
            conn.execute(
                "UPDATE bindings SET live_turn_id = NULL, live_turn_generation = NULL
                 WHERE thread_id = ?1 AND live_turn_id = ?2",
                params![thread, turn_id.as_str()],
            )?;
            conn.execute("DELETE FROM submitted_references WHERE turn_id = ?1", [turn_id.as_str()])?;
            set_prompt(conn, out, thread_id, turn_id, |state, err| {
                *state = PromptState::Failed;
                *err = Some(error.clone());
            })?;
        }
        DecidedEvent::TurnOutcomeUnknown { turn_id } => {
            // Native history or a turn event may already have proved delivery;
            // a receipt lost after that changes nothing.
            let changed = conn.execute(
                "UPDATE turns SET state = 'unknown' WHERE id = ?1 AND state IN ('pending', 'sent') AND reached_agent = 0",
                [turn_id.as_str()],
            )?;
            if changed > 0 {
                conn.execute("DELETE FROM submitted_references WHERE turn_id = ?1", [turn_id.as_str()])?;
                set_prompt(conn, out, thread_id, turn_id, |state, _| {
                    *state = PromptState::Unknown;
                })?;
            }
        }
        DecidedEvent::ForgeApprovalProjected { input } => {
            if input.subject.thread_id() != Some(thread) { return Err(CoreError::InvalidInput("Approval projection belongs to another subject.".into())); }
            let TimelineBody::Input { request_id, prompt: InputPrompt::ForgeApproval { .. }, .. } = &input.body else {
                return Err(CoreError::InvalidInput("Approval projection requires its server-owned input body.".into()));
            };
            let item_id = format!("input:{request_id}");
            if load_item(conn, thread_id, &item_id)?.is_some() {
                update_body(conn, out, thread_id, &item_id, None, &input.body)?;
            } else {
                let binding: Option<String> = conn.query_row("SELECT id FROM bindings WHERE thread_id=?1 AND state='active'", [thread], |row| row.get(0)).optional()?;
                if let Some(binding) = binding {
                    insert_item(conn, out, thread_id, &item_id, seq, input.created_ms, None, Placement::new(&BindingId::new(binding)), &input.body)?;
                }
            }
        }
        DecidedEvent::ForgeReadConsentRequested { binding_id, generation, request_id, selection, class } => {
            let prompt = InputPrompt::ForgeReadConsent { selection: selection.clone(), class: class.clone() };
            conn.execute(
                "INSERT INTO input_requests
                 (binding_id, request_id, thread_id, process_generation, title, prompt, state, created_ms, turn_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'live', ?7,
                    (SELECT live_turn_id FROM bindings WHERE id = ?1 AND live_turn_generation IS ?4))
                 ON CONFLICT (binding_id, request_id) DO NOTHING",
                params![binding_id.as_str(), request_id.as_str(), thread, generation, "Permit native CI content read", serde_json::to_string(&prompt)?, at],
            )?;
            refresh_input(conn, out, thread_id, seq, binding_id, request_id)?;
        }
        DecidedEvent::InputAnswered {
            binding_id,
            request_id,
            answer,
        } => {
            conn.execute(
                "UPDATE input_requests SET state = 'answered', answer = ?3
                 WHERE binding_id = ?1 AND request_id = ?2 AND state IN ('live', 'answered')",
                params![binding_id.as_str(), request_id.as_str(), answer],
            )?;
            refresh_input(conn, out, thread_id, seq, binding_id, request_id)?;
        }
        DecidedEvent::InputExpired {
            binding_id,
            generation,
        } => {
            let expired_opens = conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending' AND json_extract(pending_json,'$.binding_id')=?2 AND (?3 IS NULL OR json_extract(pending_json,'$.generation')=?3)",params![thread,binding_id.as_str(),generation])?;
            if expired_opens > 0 { out.touch_thread(thread_id); }
            let requests: Vec<String> = {
                let mut stmt = conn.prepare(
                    "SELECT request_id FROM input_requests
                     WHERE binding_id = ?1 AND state = 'live'
                       AND (?2 IS NULL OR process_generation IS ?2)",
                )?;
                stmt.query_map(params![binding_id.as_str(), generation], |r| r.get(0))?
                    .collect::<Result<_, _>>()?
            };
            for request in requests {
                let request = NativeRequestId::new(request);
                conn.execute(
                    "UPDATE input_requests SET state = 'expired' WHERE binding_id = ?1 AND request_id = ?2",
                    params![binding_id.as_str(), request.as_str()],
                )?;
                refresh_input(conn, out, thread_id, seq, binding_id, &request)?;
            }
            return Ok(());
        }
        DecidedEvent::AttentionRaised { reason, detail, .. } => {
            let text = detail
                .clone()
                .unwrap_or_else(|| reason.describe().to_owned());
            conn.execute(
                "UPDATE threads SET needs_attention = 1, unread = 1, attention_reason = ?2 WHERE id = ?1",
                params![thread, text],
            )?;
        }
        DecidedEvent::AttentionCleared => {
            conn.execute(
                "UPDATE threads SET needs_attention = 0, attention_reason = NULL WHERE id = ?1",
                [thread],
            )?;
            return Ok(());
        }
    }
    Ok(())
}

/// Applies one observed event.
pub(crate) fn project_observed(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    seq: i64,
    at: i64,
    event: &ObservedEvent,
) -> Result<(), CoreError> {
    require_binding_of(conn, thread_id, &event.binding_id)?;
    if matches!(&event.event, AgentEvent::TurnEnded { end: TurnEnd::Failed | TurnEnd::Interrupted, .. }) {
        let cleared = conn.execute(
            "DELETE FROM thread_finish WHERE thread_id = ?1 AND binding_id = ?2
             AND (?3 IS NULL OR generation = ?3)",
            params![thread_id.as_str(), event.binding_id.as_str(), event.generation],
        )?;
        let open_cleared = conn.execute("UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending' AND json_extract(pending_json,'$.binding_id')=?2 AND (?3 IS NULL OR json_extract(pending_json,'$.generation')=?3)", params![thread_id.as_str(),event.binding_id.as_str(),event.generation])?;
        if open_cleared > 0 { out.touch_thread(thread_id); }
        if cleared > 0 {
            out.touch_thread(thread_id);
        }
    }
    let binding = &event.binding_id;
    let visible = match &event.event {
        AgentEvent::HistoryAppended { entry } => {
            project_entry(conn, out, thread_id, binding, seq, at, entry)?
        }
        AgentEvent::HistoryLeafChanged { leaf } => {
            conn.execute(
                "UPDATE bindings SET leaf_id = ?2, leaf_seq = ?3 WHERE id = ?1",
                params![
                    binding.as_str(),
                    leaf.as_ref().map(NativeEntryId::as_str),
                    seq
                ],
            )?;
            refresh_path(conn, out, thread_id, binding)?;
            false
        }
        AgentEvent::InputRequested {
            request,
            title,
            input,
            ..
        } => {
            let prompt = input_prompt(input);
            conn.execute(
                "INSERT INTO input_requests
                 (binding_id, request_id, thread_id, process_generation, title, prompt, state, created_ms, turn_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'live', ?7,
                    (SELECT live_turn_id FROM bindings WHERE id = ?1 AND live_turn_generation IS ?4))
                 ON CONFLICT (binding_id, request_id) DO NOTHING",
                params![
                    binding.as_str(),
                    request.as_str(),
                    thread_id.as_str(),
                    event.generation,
                    title,
                    serde_json::to_string(&prompt)?,
                    at
                ],
            )?;
            refresh_input(conn, out, thread_id, seq, binding, request)?;
            true
        }
        AgentEvent::InputResolved { request } => {
            // `answer` is set by `input.answered` when Noli answered.
            conn.execute(
                "UPDATE input_requests SET state = 'answered'
                 WHERE binding_id = ?1 AND request_id = ?2 AND state = 'live'",
                params![binding.as_str(), request.as_str()],
            )?;
            refresh_input(conn, out, thread_id, seq, binding, request)?;
            true
        }
        AgentEvent::InputCancelled { request } => {
            conn.execute(
                "UPDATE input_requests SET state = 'cancelled'
                 WHERE binding_id = ?1 AND request_id = ?2 AND state = 'live'",
                params![binding.as_str(), request.as_str()],
            )?;
            refresh_input(conn, out, thread_id, seq, binding, request)?;
            true
        }
        AgentEvent::TurnStarted { turn } => {
            if let Some(turn) = turn {
                confirm_turn(conn, out, thread_id, turn)?;
            }
            // Native prompt correlation is independent of the ordered history
            // worker: a new turn can open a dialog before its echo is fetched.
            conn.execute(
                "UPDATE bindings SET live_turn_id = ?2, live_turn_generation = ?3
                 WHERE id = ?1 AND (live_turn_id IS NOT ?2 OR live_turn_generation IS NOT ?3)",
                params![binding.as_str(), turn.as_ref().map(TurnId::as_str), event.generation],
            )?;
            false
        }
        AgentEvent::TurnEnded { turn, end, error } => {
            conn.execute(
                "UPDATE bindings SET live_turn_id = NULL, live_turn_generation = NULL
                 WHERE id = ?1 AND live_turn_id IS ?2 AND live_turn_generation IS ?3
                   AND live_turn_id IS NOT NULL",
                params![binding.as_str(), turn.as_ref().map(TurnId::as_str), event.generation],
            )?;
            project_turn_end(conn, out, thread_id, binding, seq, at, turn.as_ref(), *end, error)?
        }
        _ => false,
    };
    if visible {
        conn.execute(
            "UPDATE threads SET unread = 1 WHERE id = ?1",
            [thread_id.as_str()],
        )?;
        out.touch_thread(thread_id);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn project_turn_end(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    binding: &BindingId,
    seq: i64,
    at: i64,
    turn: Option<&TurnId>,
    end: TurnEnd,
    error: &Option<TurnError>,
) -> Result<bool, CoreError> {
    if let Some(turn) = turn {
        // A turn that ended was accepted, whatever Noli recorded so far.
        confirm_turn(conn, out, thread_id, turn)?;
        let state = match end {
            TurnEnd::Completed => "completed",
            TurnEnd::Interrupted => "interrupted",
            TurnEnd::Failed => "failed",
        };
        conn.execute(
            "UPDATE turns SET state = ?2, error = ?3 WHERE id = ?1",
            params![
                turn.as_str(),
                state,
                error.as_ref().map(|e| e.message.as_str())
            ],
        )?;
    }
    let outcome = match end {
        TurnEnd::Completed => return Ok(false),
        TurnEnd::Interrupted => TurnOutcome::Interrupted,
        TurnEnd::Failed => TurnOutcome::Failed,
    };
    let id = match turn {
        Some(turn) => format!("turn-end:{turn}"),
        None => format!("turn-end:#{seq}"),
    };
    insert_item(
        conn,
        out,
        thread_id,
        &id,
        seq,
        at,
        turn,
        Placement::new(binding),
        &TimelineBody::TurnEnded {
            end: outcome,
            error: error.as_ref().map(|e| e.message.clone()),
            retryable: error.as_ref().is_some_and(|e| e.retryable),
        },
    )?;
    Ok(true)
}

/// Returns whether the entry is visible in the timeline.
fn project_entry(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    binding: &BindingId,
    seq: i64,
    at: i64,
    entry: &HistoryEntry,
) -> Result<bool, CoreError> {
    let created = entry.timestamp_ms.unwrap_or(at);
    let item_id = format!("entry:{binding}:{}", entry.id);
    let user_text = match &entry.content {
        EntryContent::UserMessage { text, .. } => Some(text.as_str()),
        _ => None,
    };
    if user_text.is_some() {
        conn.execute(
            "UPDATE threads SET state = 'active' WHERE id = ?1 AND state = 'draft'",
            [thread_id.as_str()],
        )?;
        out.touch_thread(thread_id);
    }
    // Both inherited values use the same parent primary-key read. History
    // ownership follows proven native ancestry, never the newest submission
    // (nor the live turn, whose events can overtake this history worker).
    let (parent_effort, parent_turn): (Option<String>, Option<String>) = match &entry.parent {
        Some(parent) => conn
            .prepare_cached("SELECT effort, turn_id FROM entries WHERE binding_id = ?1 AND entry_id = ?2")?
            .query_row(params![binding.as_str(), parent.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .unwrap_or_default(),
        None => (None, None),
    };
    let effort = match &entry.content {
        EntryContent::ThinkingChange { level } => level.clone().filter(|level| level != "default"),
        _ => parent_effort,
    };
    let matched = match user_text {
        Some(text) => matching_prompt(conn, binding, text)?,
        None => None,
    };
    let turn = match &matched {
        Some((turn, true)) => Some(turn.clone()),
        // Steers and follow-ups, like native IRC/notification user messages,
        // remain in the proven parent turn rather than starting a new one.
        _ => parent_turn.map(TurnId::new),
    };
    // Recorded first, so the path below can see the entry.
    conn.execute(
        "INSERT INTO entries (binding_id, entry_id, thread_id, parent_id, kind, text, ord, on_path, effort, turn_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9)
         ON CONFLICT (binding_id, entry_id) DO NOTHING",
        params![
            binding.as_str(),
            entry.id.as_str(),
            thread_id.as_str(),
            entry.parent.as_ref().map(NativeEntryId::as_str),
            entry_kind(&entry.content),
            user_text,
            seq,
            effort,
            turn.as_ref().map(TurnId::as_str)
        ],
    )?;
    let on_path = entry_on_path(conn, binding, entry)?;
    conn.execute(
        "UPDATE entries SET on_path = ?3 WHERE binding_id = ?1 AND entry_id = ?2",
        params![binding.as_str(), entry.id.as_str(), on_path],
    )?;
    let placement = Placement {
        binding: binding.clone(),
        entry: Some(entry.id.clone()),
        on_path,
        // Only assistant messages carry thinking rows.
        effort: if matches!(entry.content, EntryContent::AssistantMessage { .. }) { effort } else { None },
    };
    let body = match &entry.content {
        EntryContent::UserMessage { text, .. } => {
            if let Some((turn, _)) = matched {
                conn.execute(
                    "UPDATE turns SET user_entry_id = ?2 WHERE id = ?1",
                    params![turn.as_str(), entry.id.as_str()],
                )?;
                // Ordinary prompts stay at submission. Queued inputs enter the
                // transcript at their native consumption position, not admission.
                conn.execute(
                    "UPDATE timeline SET entry_id = ?3, on_path = ?4,
                        ord = CASE WHEN json_extract(body, '$.delivery') != 'prompt' THEN ?5 ELSE ord END,
                        created_ms = CASE WHEN json_extract(body, '$.delivery') != 'prompt' THEN ?6 ELSE created_ms END
                     WHERE thread_id = ?1 AND item_id = ?2",
                    params![
                        thread_id.as_str(),
                        prompt_item_id(&turn),
                        entry.id.as_str(),
                        on_path,
                        seq,
                        created
                    ],
                )?;
                confirm_turn(conn, out, thread_id, &turn)?;
                out.touch_item(thread_id, &prompt_item_id(&turn));
                return Ok(false);
            }
            TimelineBody::UserMessage { text: text.clone() }
        }
        EntryContent::AssistantMessage {
            blocks,
            model,
            response_id,
            stop,
            error,
            ..
        } => {
            let mut text = String::new();
            let blocks = blocks
                .iter()
                .map(|block| match block {
                    ContentBlock::Text { text: t } => {
                        if !text.is_empty() {
                            text.push(' ');
                        }
                        text.push_str(t);
                        AssistantBlock::Text { text: t.clone() }
                    }
                    ContentBlock::Thinking { text } => {
                        AssistantBlock::Thinking { text: text.clone() }
                    }
                    ContentBlock::ToolCall {
                        call,
                        name,
                        arguments,
                        intent,
                    } => AssistantBlock::ToolCall {
                        call_id: call.to_string(),
                        name: name.clone(),
                        arguments: arguments.clone(),
                        intent: intent.clone(),
                        result: None,
                    },
                    ContentBlock::Image { mime_type, data } => AssistantBlock::Image {
                        mime_type: mime_type.clone(),
                        data: data.clone(),
                    },
                    ContentBlock::Other { native_kind } => AssistantBlock::Other {
                        native_kind: native_kind.clone(),
                    },
                })
                .collect::<Vec<_>>();
            for block in &blocks {
                if let AssistantBlock::ToolCall { call_id, .. } = block {
                    conn.execute(
                        "INSERT INTO tool_calls (binding_id, call_id, item_id) VALUES (?1, ?2, ?3)
                         ON CONFLICT (binding_id, call_id) DO UPDATE SET item_id = excluded.item_id",
                        params![binding.as_str(), call_id, item_id],
                    )?;
                }
            }
            let preview = text.trim();
            if on_path && binding_is_current(conn, binding)? && !preview.is_empty() {
                let preview: String = preview.chars().take(PREVIEW_CHARS).collect();
                conn.execute(
                    "UPDATE threads SET preview = ?2 WHERE id = ?1",
                    params![thread_id.as_str(), preview],
                )?;
            }
            TimelineBody::Assistant {
                blocks,
                model: model.clone(),
                response_id: response_id.clone(),
                error: error.clone(),
                aborted: *stop == Some(StopReason::Aborted),
            }
        }
        EntryContent::ToolResult {
            call,
            tool,
            text,
            is_error,
            interruption,
            ..
        } => {
            let interruption = interruption.map(|value| match value {
                noli_protocol::ToolInterruption::NotStarted => noli_ui_api::ToolInterruption::NotStarted,
                noli_protocol::ToolInterruption::Started => noli_ui_api::ToolInterruption::Started,
            });
            if attach_tool_result(
                conn,
                out,
                thread_id,
                binding,
                call.as_str(),
                text,
                *is_error,
                interruption,
            )? {
                return Ok(on_path);
            }
            TimelineBody::ToolResult {
                call_id: call.to_string(),
                tool: tool.clone(),
                text: text.clone(),
                is_error: *is_error,
                interruption,
            }
        }
        EntryContent::BashExecution {
            command,
            output,
            exit_code,
            ..
        } => TimelineBody::Bash {
            command: command.clone(),
            output: output.clone(),
            exit_code: *exit_code,
        },
        EntryContent::Compaction {
            summary,
            tokens_before,
        } => TimelineBody::Compaction {
            summary: summary.clone(),
            tokens_before: *tokens_before,
        },
        EntryContent::BranchSummary { summary } => TimelineBody::Marker {
            text: format!("Branch summary: {summary}"),
        },
        EntryContent::ModelChange { model } => TimelineBody::Marker {
            text: format!("Model: {model}"),
        },
        EntryContent::ThinkingChange { level } => TimelineBody::Marker {
            text: format!("Thinking: {}", level.as_deref().unwrap_or("default")),
        },
        EntryContent::CustomMessage { custom_type, text } => TimelineBody::Marker {
            text: if text.is_empty() {
                custom_type.clone()
            } else {
                text.clone()
            },
        },
        EntryContent::Hidden { .. } => return Ok(false),
        EntryContent::Unrecognized { native_kind } => TimelineBody::Unrecognized {
            native_kind: native_kind.clone(),
        },
    };
    insert_item(
        conn,
        out,
        thread_id,
        &item_id,
        seq,
        created,
        turn.as_ref(),
        placement,
        &body,
    )?;
    // An entry off the active path (a sibling branch) is browsable but not
    // news.
    Ok(on_path)
}

fn entry_kind(content: &EntryContent) -> &'static str {
    match content {
        EntryContent::UserMessage { .. } => "user_message",
        EntryContent::AssistantMessage { .. } => "assistant_message",
        EntryContent::ToolResult { .. } => "tool_result",
        EntryContent::BashExecution { .. } => "bash_execution",
        EntryContent::Compaction { .. } => "compaction",
        EntryContent::BranchSummary { .. } => "branch_summary",
        EntryContent::ModelChange { .. } => "model_change",
        EntryContent::ThinkingChange { .. } => "thinking_change",
        EntryContent::CustomMessage { .. } => "custom_message",
        EntryContent::Hidden { .. } => "hidden",
        EntryContent::Unrecognized { .. } => "unrecognized",
    }
}

fn binding_is_current(conn: &Connection, binding: &BindingId) -> Result<bool, CoreError> {
    exists(
        conn,
        "SELECT 1 FROM bindings WHERE id = ?1 AND state = 'active'",
        binding.as_str(),
    )
}

/// Whether a newly recorded entry is on its binding's active branch. It is
/// recorded after the last leaf report, so it is when there is no leaf yet
/// (the history is linear so far) or when it is the leaf, an ancestor of
/// it, or below it.
fn entry_on_path(
    conn: &Connection,
    binding: &BindingId,
    entry: &HistoryEntry,
) -> Result<bool, CoreError> {
    let leaf: Option<String> = conn.query_row(
        "SELECT leaf_id FROM bindings WHERE id = ?1",
        [binding.as_str()],
        |r| r.get(0),
    )?;
    let Some(leaf) = leaf else {
        return Ok(true);
    };
    let parents = parent_map(conn, binding)?;
    Ok(descends_from(&parents, Some(&leaf), entry.id.as_str())
        || descends_from(&parents, Some(entry.id.as_str()), &leaf))
}

/// Every recorded entry of `binding` and its parent.
fn parent_map(
    conn: &Connection,
    binding: &BindingId,
) -> Result<HashMap<String, Option<String>>, CoreError> {
    let mut stmt = conn.prepare("SELECT entry_id, parent_id FROM entries WHERE binding_id = ?1")?;
    let rows = stmt.query_map([binding.as_str()], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Recomputes `binding`'s active branch from its leaf: the root-to-leaf
/// path, plus entries recorded after the leaf report that descend from it.
/// Every item whose entry moved on or off the path is republished.
fn refresh_path(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    binding: &BindingId,
) -> Result<(), CoreError> {
    let (leaf, leaf_seq): (Option<String>, Option<i64>) = conn.query_row(
        "SELECT leaf_id, leaf_seq FROM bindings WHERE id = ?1",
        [binding.as_str()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let parents = parent_map(conn, binding)?;
    let path: HashSet<String> = match &leaf {
        // No leaf: a linear history, all of it current.
        None => parents.keys().cloned().collect(),
        Some(leaf) => {
            let mut path = HashSet::new();
            let mut at = Some(leaf.clone());
            while let Some(id) = at {
                if !path.insert(id.clone()) {
                    break;
                }
                at = parents.get(&id).cloned().flatten();
            }
            // Entries the agent appended below the leaf after reporting it;
            // older entries below it belong to an abandoned branch.
            let mut stmt =
                conn.prepare("SELECT entry_id FROM entries WHERE binding_id = ?1 AND ord > ?2")?;
            let newer: Vec<String> = stmt
                .query_map(params![binding.as_str(), leaf_seq.unwrap_or(0)], |r| {
                    r.get(0)
                })?
                .collect::<Result<_, _>>()?;
            path.extend(
                newer
                    .into_iter()
                    .filter(|id| descends_from(&parents, Some(id.as_str()), leaf)),
            );
            path
        }
    };
    let changed: Vec<(String, bool)> = {
        let mut stmt =
            conn.prepare("SELECT entry_id, on_path FROM entries WHERE binding_id = ?1")?;
        let rows = stmt.query_map([binding.as_str()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))
        })?;
        rows.filter_map(|row| match row {
            Ok((id, was)) => {
                let now = path.contains(&id);
                (was != now).then_some(Ok((id, now)))
            }
            Err(e) => Some(Err(e)),
        })
        .collect::<Result<_, _>>()?
    };
    for (entry, on_path) in changed {
        conn.execute(
            "UPDATE entries SET on_path = ?3 WHERE binding_id = ?1 AND entry_id = ?2",
            params![binding.as_str(), entry, on_path],
        )?;
        let items: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT item_id FROM timeline WHERE binding_id = ?1 AND entry_id = ?2")?;
            stmt.query_map(params![binding.as_str(), entry], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        for item in items {
            conn.execute(
                "UPDATE timeline SET on_path = ?3 WHERE thread_id = ?1 AND item_id = ?2",
                params![thread_id.as_str(), item, on_path],
            )?;
            out.touch_item(thread_id, &item);
        }
    }
    Ok(())
}

/// Whether `from` is `ancestor` or below it.
fn descends_from(
    parents: &HashMap<String, Option<String>>,
    from: Option<&str>,
    ancestor: &str,
) -> bool {
    let mut at = from.map(str::to_owned);
    let mut seen = HashSet::new();
    while let Some(id) = at {
        if id == ancestor {
            return true;
        }
        if !seen.insert(id.clone()) {
            return false;
        }
        at = parents.get(&id).cloned().flatten();
    }
    false
}

/// Sets the result on the assistant item of `binding` holding `call`.
/// False when no such item holds it.
#[allow(clippy::too_many_arguments)]
fn attach_tool_result(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    binding: &BindingId,
    call: &str,
    text: &str,
    is_error: bool,
    interruption: Option<noli_ui_api::ToolInterruption>,
) -> Result<bool, CoreError> {
    let item_id: Option<String> = conn
        .query_row(
            "SELECT item_id FROM tool_calls WHERE binding_id = ?1 AND call_id = ?2",
            params![binding.as_str(), call],
            |r| r.get(0),
        )
        .optional()?;
    let Some(item_id) = item_id else {
        return Ok(false);
    };
    let Some(mut item) = load_item(conn, thread_id, &item_id)? else {
        return Ok(false);
    };
    let TimelineBody::Assistant { blocks, .. } = &mut item.body else {
        return Ok(false);
    };
    let mut found = false;
    for block in blocks.iter_mut() {
        if let AssistantBlock::ToolCall {
            call_id, result, ..
        } = block
            && call_id == call
        {
            *result = Some(ToolResultInfo {
                text: text.to_owned(),
                is_error,
                interruption,
            });
            found = true;
        }
    }
    if found {
        update_body(conn, out, thread_id, &item_id, None, &item.body)?;
    }
    Ok(found)
}

/// The oldest unconfirmed Noli text on `binding` equal to `text`.
fn matching_prompt(
    conn: &Connection,
    binding: &BindingId,
    text: &str,
) -> Result<Option<(TurnId, bool)>, CoreError> {
    // Text that failed to send never reached the agent, so it can't echo.
    let mut stmt = conn.prepare(
        "SELECT id, text, delivery FROM turns
         WHERE binding_id = ?1 AND user_entry_id IS NULL
           AND (reached_agent = 1 OR state IN ('pending', 'sent', 'unknown'))
         ORDER BY created_ms, rowid",
    )?;
    let rows = stmt.query_map([binding.as_str()], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    })?;
    let wanted = text.trim();
    for row in rows {
        let (id, sent, delivery) = row?;
        if sent.trim() == wanted {
            return Ok(Some((TurnId::new(id), delivery == "prompt")));
        }
    }
    Ok(None)
}


/// The agent has the turn's text: `pending` or `unknown` becomes `sent`.
/// Resolving the last unknown turn also clears the outcome-unknown attention
/// that older releases and restart recovery raised for it.
fn confirm_turn(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    turn: &TurnId,
) -> Result<(), CoreError> {
    let was_unknown = exists(conn, "SELECT 1 FROM turns WHERE id = ?1 AND state = 'unknown'", turn.as_str())?;
    let changed = conn.execute(
        "UPDATE turns SET state = CASE WHEN state IN ('pending', 'unknown') THEN 'sent' ELSE state END,
                          reached_agent = 1
         WHERE id = ?1 AND (state IN ('pending', 'unknown') OR reached_agent = 0)",
        [turn.as_str()],
    )?;
    crate::context_grants::activate_submitted_references(conn, turn.as_str())?;
    if changed > 0 {
        set_prompt(conn, out, thread_id, turn, |state, _| {
            if matches!(state, PromptState::Pending | PromptState::Delivering | PromptState::Unknown) {
                *state = PromptState::Sent;
            }
        })?;
    }
    if was_unknown {
        let cleared = conn.execute(
            CLEAR_RESOLVED_UNKNOWN_ATTENTION,
            params![
                thread_id.as_str(),
                crate::LOST_RECEIPT_DETAIL,
                crate::events::AttentionReason::OperationOutcomeUnknown.describe()
            ],
        )?;
        if cleared > 0 {
            out.touch_thread(thread_id);
        }
    }
    Ok(())
}

/// Withdraws outcome-unknown attention once no turn of the thread is still
/// unknown. Served by `turns_thread_unknown`, so it reads
/// only the thread's uncertain turns, never its history.
pub(crate) const CLEAR_RESOLVED_UNKNOWN_ATTENTION: &str =
    "UPDATE threads SET needs_attention = 0, attention_reason = NULL
     WHERE id = ?1 AND needs_attention = 1 AND attention_reason IN (?2, ?3)
       AND NOT EXISTS (SELECT 1 FROM turns WHERE thread_id = ?1 AND state = 'unknown')";

fn set_prompt(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    turn: &TurnId,
    change: impl FnOnce(&mut PromptState, &mut Option<String>),
) -> Result<(), CoreError> {
    let id = prompt_item_id(turn);
    let Some(mut item) = load_item(conn, thread_id, &id)? else {
        return Ok(());
    };
    if let TimelineBody::Prompt { state, error, .. } = &mut item.body {
        let before = (*state, error.clone());
        change(state, error);
        if before == (*state, error.clone()) {
            return Ok(());
        }
        update_body(conn, out, thread_id, &id, Some(turn), &item.body)?;
    }
    Ok(())
}

/// Rewrites the item of an input request from its projection row.
fn refresh_input(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    seq: i64,
    binding: &BindingId,
    request: &NativeRequestId,
) -> Result<(), CoreError> {
    let row = conn
        .query_row(
            "SELECT title, prompt, state, answer, created_ms, turn_id FROM input_requests
             WHERE binding_id = ?1 AND request_id = ?2",
            params![binding.as_str(), request.as_str()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((title, prompt, state, answer, created, turn)) = row else {
        return Ok(());
    };
    let state = match state.as_str() {
        "live" => InputState::Live,
        "answered" => InputState::Answered,
        "cancelled" => InputState::Cancelled,
        "expired" => InputState::Expired,
        other => {
            return Err(CoreError::Corrupt(format!(
                "input request {request} has state {other}"
            )));
        }
    };
    let id = format!("input:{request}");
    let body = TimelineBody::Input {
        request_id: request.to_string(),
        title,
        prompt: serde_json::from_str(&prompt)?,
        state,
        answer,
    };
    match load_item(conn, thread_id, &id)? {
        Some(existing) if existing.body == body => Ok(()),
        Some(_) => update_body(conn, out, thread_id, &id, None, &body),
        None => {
            let turn = turn.map(TurnId::new);
            insert_item(
                conn,
                out,
                thread_id,
                &id,
                seq,
                created,
                turn.as_ref(),
                Placement::new(binding),
                &body,
            )
        }
    }
}

fn input_prompt(input: &InputKind) -> InputPrompt {
    match input {
        InputKind::Approval { tool, detail } => InputPrompt::Approval {
            tool: tool.clone(),
            detail: detail.clone(),
        },
        InputKind::Select { options, custom } => InputPrompt::Select {
            options: options
                .iter()
                .map(|o| InputOption {
                    label: o.label.clone(),
                    description: o.description.clone(),
                    preview: o.preview.clone(),
                })
                .collect(),
            custom: *custom,
        },
        InputKind::Ask { questions } => InputPrompt::Ask {
            questions: questions.iter().map(|q| noli_ui_api::AskQuestion {
                id: q.id.clone(),
                question: q.question.clone(),
                header: q.header.clone(),
                options: q.options.iter().map(|o| InputOption {
                    label: o.label.clone(),
                    description: o.description.clone(),
                    preview: o.preview.clone(),
                }).collect(),
                multi: q.multi,
                recommended: q.recommended,
                form: q.form.as_ref().map(|form| noli_ui_api::AskFormField {
                    required: form.required,
                    custom: form.custom,
                    custom_value: form.custom_value.clone(),
                    initial: form.initial.clone(),
                    text: form.text.as_ref().map(|text| noli_ui_api::AskFormText {
                        value: text.value.clone(),
                        placeholder: text.placeholder.clone(),
                        multiline: text.multiline,
                    }),
                    context: form.context.clone(),
                    error: form.error.clone(),
                    inactivity_timeout_ms: form.inactivity_timeout_ms,
                }),
            }).collect(),
        },
        InputKind::Confirm { message } => InputPrompt::Confirm {
            message: message.clone(),
        },
        InputKind::Text { placeholder } => InputPrompt::Text {
            placeholder: placeholder.clone(),
        },
        InputKind::Editor { prefill } => InputPrompt::Editor {
            prefill: prefill.clone(),
        },
    }
}

pub(crate) fn prompt_item_id(turn: &TurnId) -> String {
    format!("turn:{turn}")
}

/// Where an item sits: its binding, the native entry it shows (if any) and
/// whether that entry is on the binding's active branch. An item with no
/// entry (a prompt not yet echoed, an input request, a turn end) is on it.
/// `effort` is the thinking effort in effect at an assistant entry.
#[derive(Debug, Clone)]
struct Placement {
    binding: BindingId,
    entry: Option<NativeEntryId>,
    on_path: bool,
    effort: Option<String>,
}

impl Placement {
    fn new(binding: &BindingId) -> Self {
        Self {
            binding: binding.clone(),
            entry: None,
            on_path: true,
            effort: None,
        }
    }
}

/// Snapshot events of a thread, below a binding's activation, that were
/// projected while it had no active binding: the `task_snapshot_pending`
/// projection, so activation reads O(pending), never retained snapshot history.
pub(crate) const PENDING_SNAPSHOT_EVENTS: &str =
    "SELECT p.seq,e.created_ms,e.payload FROM task_snapshot_pending p JOIN events e ON e.seq=p.seq
     WHERE p.thread_id=?1 AND p.seq<?2
     ORDER BY p.seq";

fn insert_task_snapshot(conn: &Connection, out: &mut Collector, thread: &ThreadId, binding: &BindingId, seq: i64, at: i64, change: &noli_ui_api::TaskSnapshotChange) -> Result<(), CoreError> {
    insert_item(conn, out, thread,
        &format!("task-snapshot:{}:{}", change.notice.attempt_id.as_str(), change.notice.sequence),
        seq, at, None, Placement::new(binding),
        &TimelineBody::TaskSnapshot { change: change.clone() })
}

/// Inserts an item, or replaces the body of an existing one. A new item
/// takes `seq` as its order; an existing one keeps its creation time,
/// order, placement and (when `turn` is `None`) turn.
#[allow(clippy::too_many_arguments)]
fn insert_item(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    item_id: &str,
    seq: i64,
    created_ms: i64,
    turn: Option<&TurnId>,
    placement: Placement,
    body: &TimelineBody,
) -> Result<(), CoreError> {
    conn.execute(
        "INSERT INTO timeline (thread_id, item_id, ord, created_ms, turn_id, binding_id, entry_id,
                               on_path, body, effort)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (thread_id, item_id) DO UPDATE SET
            body = excluded.body,
            turn_id = coalesce(excluded.turn_id, timeline.turn_id)",
        params![
            thread_id.as_str(),
            item_id,
            seq,
            created_ms,
            turn.map(TurnId::as_str),
            placement.binding.as_str(),
            placement.entry.as_ref().map(NativeEntryId::as_str),
            placement.on_path,
            serde_json::to_string(body)?,
            placement.effort
        ],
    )?;
    out.touch_item(thread_id, item_id);
    Ok(())
}

/// Replaces an existing item's body (and its turn, when `turn` is set).
fn update_body(
    conn: &Connection,
    out: &mut Collector,
    thread_id: &ThreadId,
    item_id: &str,
    turn: Option<&TurnId>,
    body: &TimelineBody,
) -> Result<(), CoreError> {
    conn.execute(
        "UPDATE timeline SET body = ?3, turn_id = coalesce(?4, turn_id)
         WHERE thread_id = ?1 AND item_id = ?2",
        params![
            thread_id.as_str(),
            item_id,
            serde_json::to_string(body)?,
            turn.map(TurnId::as_str)
        ],
    )?;
    out.touch_item(thread_id, item_id);
    Ok(())
}

/// Owned row captured at a committed Core boundary; decoding need not hold SQLite.
pub(crate) struct RawTimelineItem {
    id: String,
    created_ms: i64,
    turn_id: Option<String>,
    body: String,
    binding_id: String,
    entry_id: Option<String>,
    on_path: bool,
    effort: Option<String>,
}

impl RawTimelineItem {
    /// Column order is shared by point loads and ordered history reads:
    /// `item_id, created_ms, turn_id, body, binding_id, entry_id, on_path, effort`.
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            created_ms: row.get(1)?,
            turn_id: row.get(2)?,
            body: row.get(3)?,
            binding_id: row.get(4)?,
            entry_id: row.get(5)?,
            on_path: row.get(6)?,
            effort: row.get(7)?,
        })
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn into_item(self) -> Result<TimelineItem, CoreError> {
        Ok(TimelineItem {
            id: self.id,
            created_ms: self.created_ms,
            turn_id: self.turn_id,
            binding_id: self.binding_id,
            entry_id: self.entry_id,
            on_path: self.on_path,
            effort: self.effort,
            body: parse_timeline_body(&self.body)?,
        })
    }
}

pub(crate) fn load_item(
    conn: &Connection,
    thread_id: &ThreadId,
    item_id: &str,
) -> Result<Option<TimelineItem>, CoreError> {
    conn.prepare_cached(
        "SELECT item_id, created_ms, turn_id, body, binding_id, entry_id, on_path, effort FROM timeline
         WHERE thread_id = ?1 AND item_id = ?2",
    )?.query_row(
        params![thread_id.as_str(), item_id],
        RawTimelineItem::from_row,
    )
    .optional()?
    .map(RawTimelineItem::into_item)
    .transpose()
}

pub(crate) fn parse_timeline_body(body: &str) -> Result<TimelineBody, CoreError> {
    #[cfg(feature = "snapshot-profile")]
    return crate::snapshot_profile::body(|| serde_json::from_str(body).map_err(CoreError::from));
    #[cfg(not(feature = "snapshot-profile"))]
    Ok(serde_json::from_str(body)?)
}

fn exists(conn: &Connection, sql: &str, key: &str) -> Result<bool, CoreError> {
    Ok(conn.query_row(sql, [key], |_| Ok(())).optional()?.is_some())
}

pub(crate) fn require_binding_of(
    conn: &Connection,
    thread_id: &ThreadId,
    binding_id: &BindingId,
) -> Result<(), CoreError> {
    if !exists(conn, "SELECT 1 FROM threads WHERE id = ?1 AND deleted_ms IS NULL", thread_id.as_str())? {
        return Err(CoreError::UnknownThread(thread_id.to_string()));
    }
    let owner: Option<String> = conn
        .query_row(
            "SELECT thread_id FROM bindings WHERE id = ?1",
            [binding_id.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    if owner.as_deref() == Some(thread_id.as_str()) {
        Ok(())
    } else {
        Err(CoreError::InvalidInput(format!(
            "binding {binding_id} does not belong to thread {thread_id}"
        )))
    }
}

fn touch(conn: &Connection, thread_id: &ThreadId, at: i64) -> Result<(), CoreError> {
    conn.execute(
        "UPDATE threads SET last_activity_ms = max(last_activity_ms, ?2) WHERE id = ?1",
        params![thread_id.as_str(), at],
    )?;
    Ok(())
}

#[cfg(test)]
mod ask_projection_tests {
    use super::*;

    #[test]
    fn rich_ask_projection_preserves_question_and_option_metadata() {
        let input: InputKind = serde_json::from_value(serde_json::json!({"kind":"ask","questions":[
            {"id":"q","question":"Choose","header":"Heading","multi":true,"recommended":1,
             "options":[{"label":"A","description":"Detail","preview":"Code"},{"label":"B"}]}
        ]})).unwrap();
        let InputPrompt::Ask { questions } = input_prompt(&input) else { panic!("ask") };
        assert_eq!(questions[0].id, "q");
        assert_eq!(questions[0].question, "Choose");
        assert_eq!(questions[0].header.as_deref(), Some("Heading"));
        assert!(questions[0].multi);
        assert_eq!(questions[0].recommended, Some(1));
        assert_eq!(questions[0].options[0].description.as_deref(), Some("Detail"));
        assert_eq!(questions[0].options[0].preview.as_deref(), Some("Code"));
    }

}
