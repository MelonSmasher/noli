//! Source-control state: settings, project repository and clone state,
//! settling, archiving and linked change requests.
//!
//! Decisions (settling, links, settings, clone lifecycle) are decided
//! events projected into `app_settings`, `project_forge`, `thread_forge` and
//! `change_links`. Provider observations (change-request snapshots, Git
//! remote status, clone progress) are a cache, not events: they are re-read
//! from the provider on every refresh, so the log would only fill with
//! copies. They are written only when they change and survive restarts so
//! badges show at once.

use std::collections::{BTreeMap, BTreeSet};

use noli_ui_api::{
    ChangeLinkSource, ChangeRequest, ChangeRequestState, CloneProgress, Cursor, ForgeKind,
    GitRemoteStatus, Project, SettleReason, Settlement, ThreadSettings, ThreadSummary,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::events::DecidedEvent;
use crate::ids::{ProjectId, ThreadId};
use crate::journal;
use crate::projection::Collector;
use crate::store::{Core, enum_str, load_summary, now_ms};

/// The server's own settings, as decided events record them. Secrets and
/// machine facts are not settings: they live with the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerSettings {
    #[serde(default)]
    pub chat_width: noli_ui_api::ChatWidth,
    #[serde(default)]
    pub storage_cleanup: noli_ui_api::StorageCleanup,
    #[serde(default)]
    pub remote_branch_preferences: BTreeMap<String, noli_ui_api::RemoteBranchPreference>,
    #[serde(default)]
    pub task_dismissal: Option<noli_ui_api::TaskDismissalPreference>,
    /// Human-configured nonsecret CI input choices, scoped to one native repository and actor.
    #[serde(default)]
    pub ci_input_policies: Vec<noli_ui_api::ForgeCiPolicyBinding>,
    #[serde(default = "noli_ui_api::default_workspace")]
    pub default_workspace: noli_ui_api::WorkspaceKind,
    #[serde(default)]
    pub submodule_policy: noli_ui_api::SubmodulePolicy,
    /// Automatically review new advisor feedback on this execution machine.
    #[serde(default)]
    pub auto_respond_to_advisor: bool,
    pub auto_settle_on_merge: bool,
    pub auto_settle_on_close: bool,
    pub auto_settle_after_days: Option<u32>,
    pub refresh_interval_secs: u32,
    pub project_base_dir: Option<String>,
    /// Private OMP profiles and Noli-only model effort preferences.
    #[serde(default)]
    pub omp: noli_ui_api::OmpSettings,
}


impl Default for ServerSettings {
    /// What a new installation starts with.
    fn default() -> Self {
        Self {
            chat_width: noli_ui_api::ChatWidth::default(),
            storage_cleanup: noli_ui_api::StorageCleanup::default(),
            remote_branch_preferences: BTreeMap::new(),
            task_dismissal: None,
            ci_input_policies: Vec::new(),
            default_workspace: noli_ui_api::default_workspace(),
            submodule_policy: noli_ui_api::SubmodulePolicy::default(),
            auto_respond_to_advisor: false,
            auto_settle_on_merge: true,
            auto_settle_on_close: true,
            auto_settle_after_days: None,
            refresh_interval_secs: 60,
            project_base_dir: None,
            omp: noli_ui_api::OmpSettings::default(),
        }
    }
}

/// A linked change request as recorded, without its provider snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeLinkRecord {
    pub forge: ForgeKind,
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub link: ChangeLinkSource,
    /// A branch link the user removed; discovery must not add it again.
    pub dismissed: bool,
}

/// How a project's clone was started, for retrying it.
#[derive(Debug, Clone, PartialEq)]
pub struct CloneSpec {
    pub url: String,
    pub settings: ThreadSettings,
    pub failed: bool,
}

fn number_i64(number: u64) -> Result<i64, CoreError> {
    i64::try_from(number)
        .map_err(|_| CoreError::InvalidInput(format!("change number {number} is too large")))
}

fn parse_enum<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, CoreError> {
    Ok(serde_json::from_value(serde_json::Value::String(
        text.to_owned(),
    ))?)
}

/// Applies events that belong to no thread. `None` for any other event.
pub(crate) fn project_global(
    conn: &Connection,
    out: &mut Collector,
    event: &DecidedEvent,
) -> Option<Result<(), CoreError>> {
    let result = match event {
        DecidedEvent::SettingsChanged { settings } => (|| {
            // An identical save changes no row. The settings revision still
            // moves (via `touch_settings`): consumers treat every accepted
            // settings decision as an authoritative re-confirmation.
            conn.execute(
                "INSERT INTO app_settings (id, settings) VALUES (1, ?1)
                 ON CONFLICT (id) DO UPDATE SET settings = excluded.settings
                 WHERE app_settings.settings IS NOT excluded.settings",
                [serde_json::to_string(settings)?],
            )?;
            out.touch_settings();
            Ok(())
        })(),
        DecidedEvent::ProjectGitReconciled { project_id, is_git, default_branch } => (|| {
            require_project(conn, project_id)?;
            conn.execute("UPDATE projects SET is_git = ?2, default_branch = ?3 WHERE id = ?1",
                params![project_id.as_str(), is_git, default_branch])?;
            out.touch_project(project_id);
            Ok(())
        })(),
        DecidedEvent::ProjectRepositorySet {
            project_id,
            repository,
        } => (|| {
            require_project(conn, project_id)?;
            let repository = repository.as_ref().map(serde_json::to_string).transpose()?;
            // An identical identity changes no row and moves no project revision.
            let changed = conn.execute(
                "INSERT INTO project_forge (project_id, repository) VALUES (?1, ?2)
                 ON CONFLICT (project_id) DO UPDATE SET repository = excluded.repository
                 WHERE project_forge.repository IS NOT excluded.repository",
                params![project_id.as_str(), repository],
            )?;
            if changed != 0 {
                out.touch_project(project_id);
            }
            Ok(())
        })(),
        DecidedEvent::ProjectCloneStarted {
            project_id,
            url,
            settings,
        } => (|| {
            require_project(conn, project_id)?;
            conn.execute(
                "INSERT INTO project_forge (project_id, clone_state, clone_url, clone_settings)
                 VALUES (?1, 'running', ?2, ?3)
                 ON CONFLICT (project_id) DO UPDATE SET clone_state = 'running', clone_error = NULL,
                     clone_url = excluded.clone_url, clone_settings = excluded.clone_settings",
                params![project_id.as_str(), url, serde_json::to_string(settings)?],
            )?;
            conn.execute(
                "DELETE FROM project_clone_progress WHERE project_id = ?1",
                [project_id.as_str()],
            )?;
            out.touch_project(project_id);
            Ok(())
        })(),
        DecidedEvent::ProjectCloneFailed { project_id, error } => (|| {
            require_clone(conn, project_id)?;
            conn.execute(
                "UPDATE project_forge SET clone_state = 'failed', clone_error = ?2 WHERE project_id = ?1",
                params![project_id.as_str(), error],
            )?;
            out.touch_project(project_id);
            Ok(())
        })(),
        DecidedEvent::ProjectCloneFinished {
            project_id,
            is_git,
            default_branch,
        } => (|| {
            require_clone(conn, project_id)?;
            conn.execute(
                "UPDATE project_forge SET clone_state = NULL, clone_error = NULL, clone_settings = NULL
                 WHERE project_id = ?1",
                [project_id.as_str()],
            )?;
            conn.execute(
                "DELETE FROM project_clone_progress WHERE project_id = ?1",
                [project_id.as_str()],
            )?;
            conn.execute(
                "UPDATE projects SET is_git = ?2, default_branch = ?3 WHERE id = ?1",
                params![project_id.as_str(), is_git, default_branch],
            )?;
            out.touch_project(project_id);
            Ok(())
        })(),
        DecidedEvent::ProjectRemoved { project_id } => (|| {
            require_project(conn, project_id)?;
            // Tombstones are not owners: they keep their project id only as
            // history, and no API serves them.
            let threads: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM threads WHERE project_id = ?1 AND deleted_ms IS NULL)",
                [project_id.as_str()],
                |r| r.get(0),
            )?;
            if threads {
                return Err(CoreError::conflict(
                    "project_has_threads",
                    "This project still has threads.",
                ));
            }
            for sql in [
                // References `projects`; first.
                "DELETE FROM task_watch_allowlist WHERE project_id = ?1",
                "DELETE FROM projects WHERE id = ?1",
                "DELETE FROM project_forge WHERE project_id = ?1",
                "DELETE FROM project_clone_progress WHERE project_id = ?1",
            ] {
                conn.execute(sql, [project_id.as_str()])?;
            }
            out.remove_project(project_id);
            Ok(())
        })(),
        _ => return None,
    };
    Some(result)
}

fn require_project(conn: &Connection, id: &ProjectId) -> Result<(), CoreError> {
    conn.query_row(
        "SELECT 1 FROM projects WHERE id = ?1",
        [id.as_str()],
        |_| Ok(()),
    )
    .optional()?
    .ok_or_else(|| CoreError::UnknownProject(id.to_string()))
}

fn require_clone(conn: &Connection, id: &ProjectId) -> Result<(), CoreError> {
    let state: Option<Option<String>> = conn
        .query_row(
            "SELECT clone_state FROM project_forge WHERE project_id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    match state.flatten() {
        Some(_) => Ok(()),
        None => Err(CoreError::conflict(
            "no_clone",
            format!("project {id} has no clone"),
        )),
    }
}

fn ensure_thread_row(conn: &Connection, thread: &str) -> Result<(), CoreError> {
    conn.execute(
        "INSERT INTO thread_forge (thread_id) VALUES (?1) ON CONFLICT (thread_id) DO NOTHING",
        [thread],
    )?;
    Ok(())
}

fn settled(conn: &Connection, thread: &str) -> Result<bool, CoreError> {
    Ok(conn
        .query_row(
            "SELECT settled FROM thread_forge WHERE thread_id = ?1",
            [thread],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// A prompt still being sent or running, or a request waiting for the user.
fn is_busy(conn: &Connection, thread: &str) -> Result<bool, CoreError> {
    Ok(conn
        .query_row(
            "SELECT 1 WHERE EXISTS (SELECT 1 FROM turns WHERE thread_id = ?1 AND delivery = 'prompt'
                                    AND state IN ('pending', 'sent', 'unknown'))
                         OR EXISTS (SELECT 1 FROM input_requests WHERE thread_id = ?1 AND state = 'live')
                         OR EXISTS (SELECT 1 FROM operations WHERE thread_id = ?1 AND state IN ('pending', 'dispatch_started', 'outcome_unknown'))
                         OR EXISTS (SELECT 1 FROM thread_finish WHERE thread_id = ?1)",
            [thread],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Validate new decisions against current state, not accepted historical events.
pub(crate) fn validate_decision(
    conn: &Connection,
    thread: &ThreadId,
    event: &DecidedEvent,
) -> Result<(), CoreError> {
    if matches!(event, DecidedEvent::ThreadSnoozed { .. } | DecidedEvent::ThreadUnsnoozed) {
        let state: String = conn.query_row(
            "SELECT state FROM threads WHERE id = ?1 AND deleted_ms IS NULL",
            [thread.as_str()],
            |r| r.get(0),
        ).optional()?.ok_or_else(|| CoreError::UnknownThread(thread.to_string()))?;
        if state == "archived" {
            return Err(CoreError::conflict("thread_archived", "This thread is archived."));
        }
        if let DecidedEvent::ThreadSnoozed { until_ms } = event
            && (*until_ms <= now_ms() || *until_ms > 8_640_000_000_000_000)
        {
            return Err(CoreError::InvalidInput("Choose a future snooze time within the JavaScript Date range.".into()));
        }
    }
    if let DecidedEvent::ThreadSettled { reason } = event
        && *reason != SettleReason::Manual
    {
        let state: String = conn.query_row(
            "SELECT state FROM threads WHERE id = ?1 AND deleted_ms IS NULL",
            [thread.as_str()],
            |r| r.get(0),
        ).optional()?.ok_or_else(|| CoreError::UnknownThread(thread.to_string()))?;
        if state == "draft" {
            return Err(CoreError::conflict("thread_draft", "Draft threads cannot settle automatically."));
        }
        let until: Option<i64> = conn.query_row(
            "SELECT snoozed_until_ms FROM thread_forge WHERE thread_id = ?1",
            [thread.as_str()],
            |r| r.get(0),
        ).optional()?.flatten();
        if until.is_some_and(|until| until > now_ms()) {
            return Err(CoreError::conflict("thread_snoozed", "This thread is snoozed."));
        }
        let summary = crate::store::load_summary(conn, thread)?
            .ok_or_else(|| CoreError::UnknownThread(thread.to_string()))?;
        let settings: Option<String> = conn.query_row("SELECT settings FROM app_settings WHERE id = 1", [], |r| r.get(0)).optional()?;
        let settings: ServerSettings = settings.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
        let now = now_ms();
        let latest: i64 = conn.query_row(
            "SELECT max(t.created_ms, coalesce((SELECT max(created_ms) FROM turns WHERE thread_id = t.id), 0)) FROM threads t WHERE t.id = ?1",
            [thread.as_str()], |r| r.get(0))?;
        let freshness = i64::from(settings.refresh_interval_secs.max(1)).saturating_mul(2_000).max(60_000);
        let blocked = state != "active" || summary.settlement.settled
            || summary.settlement.kept_active || summary.settlement.auto_settle_disabled
            || is_busy(conn, thread.as_str())?
            || summary.changes.iter().any(|c| c.state == ChangeRequestState::Open
                || c.synced_ms <= 0 || c.synced_ms > now || now.saturating_sub(c.synced_ms) > freshness);
        let eligible = match reason {
            SettleReason::ChangeMerged => settings.auto_settle_on_merge && summary.changes.iter().any(|c|
                c.state == ChangeRequestState::Merged && c.merged_ms.is_some_and(|t| t > 0 && t >= latest && t <= now)),
            SettleReason::ChangeClosed => settings.auto_settle_on_close && summary.changes.iter().any(|c|
                c.state == ChangeRequestState::Closed && c.closed_ms.is_some_and(|t| t > 0 && t >= latest && t <= now)),
            SettleReason::Inactive => settings.auto_settle_after_days.is_some_and(|days|
                days > 0 && latest > 0 && latest <= now && now - latest > i64::from(days).saturating_mul(86_400_000)),
            SettleReason::Manual => false,
        };
        if blocked || !eligible {
            return Err(CoreError::conflict("settlement_changed", "The current activity, links or settings no longer permit automatic settlement."));
        }
    }
    Ok(())
}

/// Applies a per-thread source-control event. None of them counts as
/// activity. `None` for any other event.
pub(crate) fn project_thread(
    conn: &Connection,
    thread: &ThreadId,
    at: i64,
    event: &DecidedEvent,
) -> Option<Result<(), CoreError>> {
    if !matches!(
        event,
        DecidedEvent::ThreadArchived
            | DecidedEvent::ThreadUnarchived
            | DecidedEvent::ThreadSettled { .. }
            | DecidedEvent::ThreadUnsettled { .. }
            | DecidedEvent::ThreadSnoozed { .. }
            | DecidedEvent::ThreadUnsnoozed
            | DecidedEvent::ThreadAutoSettleSet { .. }
            | DecidedEvent::ChangeBranchRetired { .. }
            | DecidedEvent::ThreadReviewContextObserved { .. }
            | DecidedEvent::ChangeLinked { .. }
            | DecidedEvent::ChangeUnlinked { .. }
    ) {
        return None;
    }
    let id = thread.as_str();
    Some((|| match event {
        DecidedEvent::ThreadReviewContextObserved { target_key, head_key, branch } => {
            ensure_thread_row(conn, id)?;
            let context = serde_json::to_string(&(target_key, head_key, branch))?;
            conn.execute("DELETE FROM change_links WHERE thread_id = ?1 AND link = 'branch' AND dismissed = 0
                AND EXISTS(SELECT 1 FROM thread_forge WHERE thread_id = ?1 AND review_context IS NOT ?2)",
                params![id, context])?;
            conn.execute("UPDATE thread_forge SET review_context = ?2 WHERE thread_id = ?1", params![id, context])?;
            Ok(())
        }
        DecidedEvent::ThreadArchived => {
            ensure_thread_row(conn, id)?;
            conn.execute(
                "UPDATE thread_forge SET archived_ms = ?2, snoozed_until_ms = NULL WHERE thread_id = ?1",
                params![id, at],
            )?;
            Ok(())
        }
        DecidedEvent::ThreadUnarchived => {
            let state: String =
                conn.query_row("SELECT state FROM threads WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?;
            if state != "archived" {
                return Err(CoreError::conflict(
                    "not_archived",
                    "This thread isn't archived.",
                ));
            }
            conn.execute(
                "UPDATE threads SET state = CASE WHEN EXISTS
                     (SELECT 1 FROM turns WHERE thread_id = ?1)
                     OR EXISTS (SELECT 1 FROM entries JOIN bindings ON bindings.id = entries.binding_id
                                WHERE bindings.thread_id = ?1 AND entries.kind = 'user_message')
                     THEN 'active' ELSE 'draft' END
                 WHERE id = ?1",
                [id],
            )?;
            conn.execute(
                "UPDATE thread_forge SET archived_ms = NULL WHERE thread_id = ?1",
                [id],
            )?;
            Ok(())
        }
        DecidedEvent::ThreadSettled { reason } => {
            ensure_thread_row(conn, id)?;
            if settled(conn, id)? {
                return Err(CoreError::conflict(
                    "already_settled",
                    "This thread is already settled.",
                ));
            }
            conn.execute(
                "UPDATE thread_forge SET settled = 1, settled_ms = ?2, reason = ?3, kept_active = 0, snoozed_until_ms = NULL
                 WHERE thread_id = ?1",
                params![id, at, enum_str(reason)?],
            )?;
            Ok(())
        }
        DecidedEvent::ThreadUnsettled { by_user } => {
            ensure_thread_row(conn, id)?;
            if *by_user && !settled(conn, id)? {
                return Err(CoreError::conflict(
                    "not_settled",
                    "This thread isn't settled.",
                ));
            }
            conn.execute(
                "UPDATE thread_forge SET settled = 0, settled_ms = NULL, reason = NULL, kept_active = ?2
                 WHERE thread_id = ?1",
                params![id, by_user],
            )?;
            Ok(())
        }
        DecidedEvent::ThreadSnoozed { until_ms } => {
            ensure_thread_row(conn, id)?;
            // Wake into the active list after expiry, even when an old change
            // is merged or inactivity would otherwise immediately settle it.
            conn.execute(
                "UPDATE thread_forge SET snoozed_until_ms = ?2, settled = 0,
                 settled_ms = NULL, reason = NULL, kept_active = 1 WHERE thread_id = ?1",
                params![id, until_ms],
            )?;
            Ok(())
        }
        DecidedEvent::ThreadUnsnoozed => {
            ensure_thread_row(conn, id)?;
            conn.execute(
                "UPDATE thread_forge SET snoozed_until_ms = NULL WHERE thread_id = ?1",
                [id],
            )?;
            Ok(())
        }
        DecidedEvent::ThreadAutoSettleSet { enabled } => {
            ensure_thread_row(conn, id)?;
            conn.execute(
                "UPDATE thread_forge SET auto_settle_disabled = ?2 WHERE thread_id = ?1",
                params![id, !enabled],
            )?;
            Ok(())
        }
        DecidedEvent::ChangeLinked {
            forge,
            host,
            repository,
            number,
            link,
            url,
        } => {
            let n = number_i64(*number)?;
            let forge = enum_str(forge)?;
            let link = enum_str(link)?;
            conn.execute(
                "INSERT INTO change_links (thread_id, forge, host, repo_key, repository, number, link, dismissed, linked_ms, url)
                 VALUES (?1, ?2, lower(?3), lower(?4), ?4, ?5, ?6, 0, ?7, ?8)
                 ON CONFLICT (thread_id, forge, host, repo_key, number) DO UPDATE SET
                     link = CASE WHEN change_links.dismissed = 1 OR excluded.link = 'manual'
                                 THEN excluded.link ELSE change_links.link END,
                     dismissed = 0, url = coalesce(excluded.url, change_links.url)",
                params![id, forge, host, repository, n, link, at, url],
            )?;
            Ok(())
        }
        DecidedEvent::ChangeBranchRetired { forge, host, repository, number } => {
            conn.execute("DELETE FROM change_links WHERE thread_id = ?1 AND forge = ?2 AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5 AND link = 'branch' AND dismissed = 0",
                params![id, enum_str(forge)?, host, repository, number_i64(*number)?])?;
            Ok(())
        }
        DecidedEvent::ChangeUnlinked {
            forge,
            host,
            repository,
            number,
        } => {
            let key = params![id, enum_str(forge)?, host, repository, number_i64(*number)?];
            let link: Option<String> = conn
                .query_row(
                    "SELECT link FROM change_links WHERE thread_id = ?1 AND forge = ?2
                     AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5 AND dismissed = 0",
                    key,
                    |r| r.get(0),
                )
                .optional()?;
            match link.as_deref() {
                None => Err(CoreError::conflict(
                    "not_linked",
                    "That change isn't linked to this thread.",
                )),
                // Discovery would find a branch link again: keep it, hidden.
                Some("branch") => {
                    conn.execute(
                        "UPDATE change_links SET dismissed = 1 WHERE thread_id = ?1 AND forge = ?2
                         AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5",
                        key,
                    )?;
                    Ok(())
                }
                Some(_) => {
                    conn.execute(
                        "DELETE FROM change_links WHERE thread_id = ?1 AND forge = ?2
                         AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5",
                        key,
                    )?;
                    Ok(())
                }
            }
        }
        _ => Err(CoreError::Corrupt("not a source-control event".into())),
    })())
}

/// Fills in the source-control parts of a project row.
pub(crate) fn fill_project(conn: &Connection, project: &mut Project) -> Result<(), CoreError> {
    type Row = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
    );
    let row: Option<Row> = conn
        .query_row(
            "SELECT f.repository, f.clone_state, f.clone_error, p.detail, p.percent
             FROM project_forge f LEFT JOIN project_clone_progress p ON p.project_id = f.project_id
             WHERE f.project_id = ?1",
            [&project.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((repository, state, error, detail, percent)) = row else {
        return Ok(());
    };
    if let Some(repository) = repository {
        let mut identity: noli_ui_api::RepositoryIdentity = serde_json::from_str(&repository)?;
        // Stored locators are not native authority. Enrich only this exact association.
        identity.stable = None;
        crate::forge_identity::enrich_forge_identity_on(conn, &project.id, &mut identity)?;
        project.repository = Some(identity);
    }
    project.clone = match state.as_deref() {
        Some("running") => Some(CloneProgress::Running {
            detail,
            percent: percent.and_then(|p| u8::try_from(p).ok()),
        }),
        Some("failed") => Some(CloneProgress::Failed {
            error: error.unwrap_or_default(),
        }),
        _ => None,
    };
    Ok(())
}

/// Fills in settling, archiving, linked changes and Git status.
pub(crate) fn fill_summary(
    conn: &Connection,
    summary: &mut ThreadSummary,
) -> Result<(), CoreError> {
    let id = summary.id.as_str();
    type Row = (bool, Option<i64>, Option<String>, bool, bool, Option<i64>, Option<i64>);
    let row: Option<Row> = conn
        .prepare_cached(
            "SELECT settled, settled_ms, reason, kept_active, auto_settle_disabled, archived_ms, snoozed_until_ms
             FROM thread_forge WHERE thread_id = ?1",
        )?.query_row(
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    if let Some((settled, settled_ms, reason, kept_active, auto_settle_disabled, archived_ms, snoozed_until_ms)) = row
    {
        summary.settlement = Settlement {
            settled,
            settled_ms,
            reason: reason
                .as_deref()
                .map(parse_enum::<SettleReason>)
                .transpose()?,
            kept_active,
            auto_settle_disabled,
        };
        summary.archived_ms = archived_ms;
        summary.snoozed_until_ms = snoozed_until_ms;
    }
    summary.changes = load_changes(conn, id)?;
    summary.git = conn
        .prepare_cached("SELECT status FROM thread_git WHERE thread_id = ?1")?.query_row(
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    Ok(())
}

/// One linked change: `forge, host, repository, number, link, snapshot, url`.
type ChangeRow = (String, String, String, i64, String, Option<String>, Option<String>);

fn change_row(r: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<ChangeRow> {
    Ok((r.get(first)?, r.get(first + 1)?, r.get(first + 2)?, r.get(first + 3)?,
        r.get(first + 4)?, r.get(first + 5)?, r.get(first + 6)?))
}

fn load_changes(conn: &Connection, thread: &str) -> Result<Vec<ChangeRequest>, CoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT l.forge, l.host, l.repository, l.number, l.link, s.snapshot, l.url
         FROM change_links l LEFT JOIN change_snapshots s
           ON s.thread_id = l.thread_id AND s.forge = l.forge AND s.host = l.host
          AND s.repo_key = l.repo_key AND s.number = l.number
         WHERE l.thread_id = ?1 AND l.dismissed = 0
         ORDER BY l.linked_ms DESC, l.number DESC",
    )?;
    let rows = stmt.query_map([thread], |r| change_row(r, 0))?;
    rows.map(|row| change(row?)).collect()
}

fn change((forge, host, repository, number, link, snapshot, url): ChangeRow) -> Result<ChangeRequest, CoreError> {
    let link: ChangeLinkSource = parse_enum(&link)?;
    let mut change = match snapshot {
        Some(snapshot) => serde_json::from_str::<ChangeRequest>(&snapshot)?,
        // Linked but never read: shown (and treated by settling) as open.
        None => ChangeRequest {
            forge: parse_enum(&forge)?,
            host,
            repository,
            number: u64::try_from(number).unwrap_or(0),
            url: url.unwrap_or_default(),
            title: String::new(),
            state: ChangeRequestState::Open,
            draft: false,
            head_branch: String::new(),
            base_branch: String::new(),
            checks: None,
            link,
            merged_ms: None,
            closed_ms: None,
            synced_ms: 0,
        },
    };
    change.link = link;
    Ok(change)
}

/// The batched form of [`fill_summary`]: settling, archiving and Git status
/// from the columns starting at `first`, in this order: `tf.thread_id IS NOT
/// NULL, tf.settled, tf.settled_ms, tf.reason, tf.kept_active,
/// tf.auto_settle_disabled, tf.archived_ms, tf.snoozed_until_ms, git status`
/// (`tf` is a `LEFT JOIN thread_forge`). Changes come from [`fill_batched_changes`].
pub(crate) fn fill_batched_summary(
    r: &rusqlite::Row<'_>,
    first: usize,
    summary: &mut ThreadSummary,
) -> Result<(), CoreError> {
    if r.get::<_, bool>(first)? {
        summary.settlement = Settlement {
            settled: r.get(first + 1)?,
            settled_ms: r.get(first + 2)?,
            reason: r.get::<_, Option<String>>(first + 3)?
                .as_deref()
                .map(parse_enum::<SettleReason>)
                .transpose()?,
            kept_active: r.get(first + 4)?,
            auto_settle_disabled: r.get(first + 5)?,
        };
        summary.archived_ms = r.get(first + 6)?;
        summary.snoozed_until_ms = r.get(first + 7)?;
    }
    summary.git = r.get::<_, Option<String>>(first + 8)?
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    Ok(())
}

/// Linked changes and historical links of every summary whose id is in the
/// JSON array `selected`: two statements for any number of threads.
pub(crate) fn fill_batched_changes(
    conn: &Connection,
    selected: &str,
    summaries: &mut std::collections::HashMap<String, ThreadSummary>,
) -> Result<(), CoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT l.thread_id, l.forge, l.host, l.repository, l.number, l.link, s.snapshot, l.url
         FROM change_links l LEFT JOIN change_snapshots s
           ON s.thread_id = l.thread_id AND s.forge = l.forge AND s.host = l.host
          AND s.repo_key = l.repo_key AND s.number = l.number
         WHERE l.thread_id IN (SELECT value FROM json_each(?1)) AND l.dismissed = 0
         ORDER BY l.thread_id, l.linked_ms DESC, l.number DESC",
    )?;
    let mut rows = stmt.query([selected])?;
    while let Some(r) = rows.next()? {
        let thread: String = r.get(0)?;
        let change = change(change_row(r, 1)?)?;
        if let Some(summary) = summaries.get_mut(&thread) {
            summary.changes.push(change);
        }
    }
    Ok(())
}

impl Core {
    pub fn review_context_matches(&self, thread: &ThreadId, target: &str, head: &str, branch: &str) -> Result<bool, CoreError> {
        let expected = serde_json::to_string(&(target, head, branch))?;
        let stored: Option<String> = self.read()?.query_row("SELECT review_context FROM thread_forge WHERE thread_id = ?1",
            [thread.as_str()], |row| row.get(0)).optional()?.flatten();
        Ok(stored.as_deref() == Some(expected.as_str()))
    }

    /// Persisted settings without default expansion, for one-time preference import.
    pub fn persisted_settings(&self) -> Result<Option<serde_json::Value>, CoreError> {
        let stored: Option<String> = self.read()?.query_row(
            "SELECT settings FROM app_settings WHERE id = 1", [], |row| row.get(0),
        ).optional()?;
        stored.map(|text| serde_json::from_str(&text).map_err(CoreError::from)).transpose()
    }

    /// The settings (defaults until first changed) and their revision.
    pub fn settings(&self) -> Result<(ServerSettings, Cursor), CoreError> {
        let conn = self.read()?;
        let stored: Option<String> = conn
            .query_row("SELECT settings FROM app_settings WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()?;
        let settings = match stored {
            Some(text) => serde_json::from_str(&text)?,
            None => ServerSettings::default(),
        };
        Ok((settings, journal::revision(&conn, journal::SETTINGS)?))
    }

    /// Profiles referenced by any thread, including archived threads.
    /// Threads created before profiles reference OMP's default state.
    pub fn referenced_profiles(&self) -> Result<BTreeSet<String>, CoreError> {
        let conn = self.read()?;
        let mut stmt = conn.prepare("SELECT DISTINCT profile FROM threads")?;
        let rows = stmt.query_map([], |row| row.get::<_, Option<String>>(0))?;
        rows.map(|row| {
            row.map(|profile| {
                profile.unwrap_or_else(|| noli_ui_api::DEFAULT_OMP_PROFILE.to_owned())
            })
            .map_err(CoreError::from)
        })
        .collect()
    }

    /// The thread's latest user activity for settling: its newest submitted
    /// text, or its creation.
    pub fn latest_user_activity_ms(&self, thread: &ThreadId) -> Result<i64, CoreError> {
        Ok(self.read()?.query_row(
            "SELECT max(t.created_ms, coalesce((SELECT max(created_ms) FROM turns WHERE thread_id = t.id), 0))
             FROM threads t WHERE t.id = ?1 AND t.deleted_ms IS NULL",
            [thread.as_str()],
            |r| r.get(0),
        )?)
    }

    /// Every link of the thread, dismissed ones included.
    pub fn change_links(&self, thread: &ThreadId) -> Result<Vec<ChangeLinkRecord>, CoreError> {
        let conn = self.read()?;
        if load_summary(&conn, thread)?.is_none() {
            return Err(CoreError::UnknownThread(thread.to_string()));
        }
        let mut stmt = conn.prepare(
            "SELECT forge, host, repository, number, link, dismissed FROM change_links
             WHERE thread_id = ?1 ORDER BY linked_ms, number",
        )?;
        let rows = stmt.query_map([thread.as_str()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, bool>(5)?,
            ))
        })?;
        let mut links = Vec::new();
        for row in rows {
            let (forge, host, repository, number, link, dismissed) = row?;
            links.push(ChangeLinkRecord {
                forge: parse_enum(&forge)?,
                host,
                repository,
                number: u64::try_from(number).unwrap_or(0),
                link: parse_enum(&link)?,
                dismissed,
            });
        }
        Ok(links)
    }

    /// Saves the provider's view of a linked change. Returns whether anything
    /// but the sync time changed; only then is the thread journaled (without
    /// moving its revision). Snapshots of changes no longer linked are
    /// ignored.
    pub fn record_change_snapshot(
        &self,
        thread: &ThreadId,
        change: &ChangeRequest,
    ) -> Result<bool, CoreError> {
        let mut conn = self.conn();
        let conn = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if load_summary(&conn, thread)?.is_none() {
            return Err(CoreError::UnknownThread(thread.to_string()));
        }
        let forge = enum_str(&change.forge)?;
        let number = number_i64(change.number)?;
        let key = params![
            thread.as_str(),
            forge,
            change.host,
            change.repository,
            number
        ];
        let linked = conn
            .query_row(
                "SELECT 1 FROM change_links WHERE thread_id = ?1 AND forge = ?2 AND host = lower(?3)
                 AND repo_key = lower(?4) AND number = ?5",
                key,
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !linked {
            return Ok(false);
        }
        let previous: Option<String> = conn
            .query_row(
                "SELECT snapshot FROM change_snapshots WHERE thread_id = ?1 AND forge = ?2
                 AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5",
                key,
                |r| r.get(0),
            )
            .optional()?;
        let changed = match previous
            .as_deref()
            .map(serde_json::from_str::<ChangeRequest>)
        {
            Some(Ok(mut old)) => {
                old.synced_ms = change.synced_ms;
                old.link = change.link;
                old != *change
            }
            _ => true,
        };
        conn.execute(
            "INSERT INTO change_snapshots (thread_id, forge, host, repo_key, number, snapshot)
             VALUES (?1, ?2, lower(?3), lower(?4), ?5, ?6)
             ON CONFLICT (thread_id, forge, host, repo_key, number) DO UPDATE SET snapshot = excluded.snapshot",
            params![thread.as_str(), forge, change.host, change.repository, number, serde_json::to_string(change)?],
        )?;
        if changed {
            let mut out = Collector::keeping_revisions();
            out.touch_thread(thread);
            self.commit(conn, out, now_ms())?;
        } else {
            conn.commit()?;
        }
        Ok(changed)
    }

    /// Saves the thread's Git remote status. Returns whether anything but the
    /// fetch time changed; only then is the thread journaled (without moving
    /// its revision).
    pub fn record_git_status(
        &self,
        thread: &ThreadId,
        status: &GitRemoteStatus,
    ) -> Result<bool, CoreError> {
        let mut conn = self.conn();
        let conn = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if load_summary(&conn, thread)?.is_none() {
            return Err(CoreError::UnknownThread(thread.to_string()));
        }
        let previous: Option<String> = conn
            .query_row(
                "SELECT status FROM thread_git WHERE thread_id = ?1",
                [thread.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        let old = previous
            .as_deref()
            .map(serde_json::from_str::<GitRemoteStatus>)
            .transpose()
            .ok()
            .flatten();
        if old.as_ref() == Some(status) {
            return Ok(false);
        }
        let changed = old.is_none_or(|mut old| {
            old.fetched_ms = status.fetched_ms;
            old != *status
        });
        conn.execute(
            "INSERT INTO thread_git (thread_id, status) VALUES (?1, ?2)
             ON CONFLICT (thread_id) DO UPDATE SET status = excluded.status",
            params![thread.as_str(), serde_json::to_string(status)?],
        )?;
        if changed {
            let mut out = Collector::keeping_revisions();
            out.touch_thread(thread);
            self.commit(conn, out, now_ms())?;
        } else {
            conn.commit()?;
        }
        Ok(changed)
    }

    /// Records live clone progress for a running clone. A change is
    /// journaled as a project change that doesn't move its revision.
    pub fn record_clone_progress(
        &self,
        project: &ProjectId,
        detail: Option<&str>,
        percent: Option<u8>,
    ) -> Result<(), CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "INSERT INTO project_clone_progress (project_id, detail, percent) VALUES (?1, ?2, ?3)
             ON CONFLICT (project_id) DO UPDATE SET detail = excluded.detail, percent = excluded.percent
             WHERE detail IS NOT excluded.detail OR percent IS NOT excluded.percent",
            params![project.as_str(), detail, percent],
        )?;
        if changed > 0 {
            let mut out = Collector::keeping_revisions();
            out.touch_project(project);
            self.commit(tx, out, now_ms())?;
        } else {
            tx.commit()?;
        }
        Ok(())
    }

    /// The clone a project was created by, while it is running or failed.
    pub fn clone_spec(&self, project: &ProjectId) -> Result<Option<CloneSpec>, CoreError> {
        let row: Option<(Option<String>, Option<String>, Option<String>)> = self
            .read()?
            .query_row(
                "SELECT clone_state, clone_url, clone_settings FROM project_forge WHERE project_id = ?1",
                [project.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((Some(state), Some(url), Some(settings))) = row else {
            return Ok(None);
        };
        Ok(Some(CloneSpec {
            url,
            settings: serde_json::from_str(&settings)?,
            failed: state == "failed",
        }))
    }

    /// Projects whose clone was running when Noli last stopped.
    pub fn interrupted_clones(&self) -> Result<Vec<ProjectId>, CoreError> {
        let conn = self.read()?;
        let mut stmt =
            conn.prepare("SELECT project_id FROM project_forge WHERE clone_state = 'running'")?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0).map(ProjectId::new))?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    /// Every thread of a project that is not deleted, archived ones included.
    pub fn project_threads(&self, project: &ProjectId) -> Result<Vec<ThreadId>, CoreError> {
        let conn = self.read()?;
        let mut stmt = conn.prepare("SELECT id FROM threads WHERE project_id = ?1 AND deleted_ms IS NULL")?;
        let ids = stmt
            .query_map([project.as_str()], |r| r.get::<_, String>(0).map(ThreadId::new))?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use noli_ui_api::{ApprovalMode, Workspace, WorkspaceKind};

    use super::*;
    use crate::ids::CommandId;

    fn setup() -> (Core, ThreadId) {
        let core = Core::open_in_memory().expect("core");
        let thread = seed(&core);
        (core, thread)
    }

    fn seed(core: &Core) -> ThreadId {
        let project = ProjectId::new("p1");
        let thread = ThreadId::new("t1");
        core.apply(
            Some(&thread),
            &CommandId::generate(),
            vec![
                DecidedEvent::ProjectAdded {
                    project_id: project.clone(),
                    name: "p".into(),
                    path: "/tmp/p".into(),
                    is_git: true,
                    default_branch: Some("main".into()),
                },
                DecidedEvent::ThreadCreated {
                    project_id: Some(project),
                    title: "t".into(),
                    workspace: Workspace {
                        kind: WorkspaceKind::Checkout,
                        path: "/tmp/p".into(),
                        branch: Some("feature".into()),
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
            ],
            Vec::new(),
        )
        .expect("seed");
        thread
    }

    fn decide(core: &Core, thread: &ThreadId, events: Vec<DecidedEvent>) -> Result<(), CoreError> {
        core.apply(Some(thread), &CommandId::generate(), events, Vec::new())
            .map(|_| ())
    }

    fn activate(core: &Core, thread: &ThreadId) -> crate::BindingId {
        let binding = crate::BindingId::new("b");
        decide(core, thread, vec![DecidedEvent::BindingActivated {
            binding_id: binding.clone(), session: noli_protocol::NativeSessionId::new("s"),
            handle: noli_protocol::ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
        }]).unwrap();
        binding
    }

    fn submit(core: &Core, thread: &ThreadId, binding: &crate::BindingId) {
        decide(core, thread, vec![DecidedEvent::TurnSubmitted {
            turn_id: noli_protocol::TurnId::new("turn"), binding_id: binding.clone(),
            text: "hello".into(), images: vec![], delivery: noli_ui_api::PromptDelivery::Prompt,
            context_source: None, origin: None,
        }]).unwrap();
    }

    fn thread_finish_pending(request_id: &str) -> noli_ui_api::PendingThreadFinish {
        noli_ui_api::PendingThreadFinish {
            request_id: request_id.into(),
            action: noli_protocol::ThreadFinishAction::Settle,
            binding_id: "b".into(),
            session_id: "s".into(),
            generation: 1,
            requested_ms: 123,
        }
    }

    fn thread_finish_request(core: &Core, thread: &ThreadId, request_id: &str) {
        core.decide(thread, &[DecidedEvent::ThreadFinishRequested {
            pending: thread_finish_pending(request_id),
        }]).unwrap();
    }

    fn open_request(core: &Core, thread: &ThreadId, request: &str) {
        core.decide(thread, &[DecidedEvent::ThreadOpenRequested { pending: noli_ui_api::PendingThreadOpen {
            request_id: request.into(), title: "Child".into(), problem: "Fix the screenshot bug".into(),
            binding_id: "b".into(), session_id: "s".into(), generation: 1,
            source_turn_id: Some("turn".into()), requested_ms: 123,
            authorized_request: false,
        }}]).unwrap();
    }

    #[test]
    fn thread_open_proposal_dismissal_and_exactly_once_creation() {
        let (core,thread) = setup();
        let binding = activate(&core,&thread);
        submit(&core,&thread,&binding);
        open_request(&core,&thread,"dismiss");
        assert_eq!(core.list_threads().unwrap().len(),1);
        core.decide(&thread,&[DecidedEvent::ThreadOpenResolved { request_id: "dismiss".into(), created_thread_id: None }]).unwrap();
        assert!(core.create_thread_from_request(&thread,"dismiss").is_err());
        assert_eq!(core.list_threads().unwrap().len(),1);
        open_request(&core,&thread,"approve");
        let child = core.create_thread_from_request(&thread,"approve").unwrap();
        assert_eq!(core.create_thread_from_request(&thread,"approve").unwrap(),child);
        assert_eq!(core.list_threads().unwrap().len(),2);
        let source = core.thread(&thread).unwrap();
        let created = core.thread(&child).unwrap();
        assert_eq!(created.workspace,source.workspace);
        assert_eq!(created.settings,source.settings);
        assert!(source.pending_thread_open.is_none());
        assert_eq!(core.thread_open_initials().unwrap(),vec![(child.to_string(),"Fix the screenshot bug".into())]);
        core.rebuild_projections().unwrap();
        assert_eq!(core.create_thread_from_request(&thread,"approve").unwrap(),child);
    }

    #[test]
    fn thread_open_pending_survives_replay_but_not_process_recovery() {
        let dir = tempfile::tempdir().unwrap(); let path = dir.path().join("open.db");
        let core = Core::open(&path).unwrap(); let thread = seed(&core);
        let binding = activate(&core,&thread); submit(&core,&thread,&binding);
        open_request(&core,&thread,"pending"); drop(core);
        let core = Core::open(&path).unwrap();
        assert!(core.thread(&thread).unwrap().pending_thread_open.is_some());
        core.rebuild_projections().unwrap();
        assert!(core.thread(&thread).unwrap().pending_thread_open.is_some());
        core.recover().unwrap();
        assert!(core.thread(&thread).unwrap().pending_thread_open.is_none());
        assert!(core.create_thread_from_request(&thread,"pending").is_err());
        core.rebuild_projections().unwrap();
        assert!(core.thread(&thread).unwrap().pending_thread_open.is_none());
    }

    #[test]
    fn thread_open_approved_initial_survives_restart_without_duplicate_child() {
        let dir = tempfile::tempdir().unwrap(); let path = dir.path().join("approved-open.db");
        let core = Core::open(&path).unwrap(); let thread = seed(&core);
        let binding = activate(&core,&thread); submit(&core,&thread,&binding);
        open_request(&core,&thread,"approve"); let child = core.create_thread_from_request(&thread,"approve").unwrap();
        drop(core); let core = Core::open(&path).unwrap(); core.recover().unwrap();
        assert_eq!(core.create_thread_from_request(&thread,"approve").unwrap(),child);
        assert_eq!(core.thread_open_initials().unwrap(),vec![(child.to_string(),"Fix the screenshot bug".into())]);
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread_open_initials().unwrap(),vec![(child.to_string(),"Fix the screenshot bug".into())]);
    }

    #[test]
    fn thread_open_new_input_invalidates_proposal() {
        let (core,thread) = setup(); let binding = activate(&core,&thread);
        submit(&core,&thread,&binding);
        open_request(&core,&thread,"pending");
        core.decide(&thread,&[DecidedEvent::TurnSubmitted { turn_id:noli_protocol::TurnId::new("next-turn"),binding_id:binding,text:"new user input".into(),images:vec![],delivery:noli_ui_api::PromptDelivery::Steer,context_source:None,origin:None }]).unwrap();
        assert!(core.thread(&thread).unwrap().pending_thread_open.is_none());
        assert!(core.create_thread_from_request(&thread,"pending").is_err());
    }

    #[test]
    fn thread_open_process_expiry_dismisses_only_matching_generation() {
        let (core,thread) = setup(); let binding = activate(&core,&thread);
        submit(&core,&thread,&binding); open_request(&core,&thread,"pending");
        core.decide(&thread,&[DecidedEvent::InputExpired { binding_id:binding.clone(),generation:Some(2) }]).unwrap();
        assert!(core.thread(&thread).unwrap().pending_thread_open.is_some());
        core.decide(&thread,&[DecidedEvent::InputExpired { binding_id:binding,generation:Some(1) }]).unwrap();
        assert!(core.thread(&thread).unwrap().pending_thread_open.is_none());
        assert!(core.create_thread_from_request(&thread,"pending").is_err());
        core.rebuild_projections().unwrap();
        assert!(core.thread(&thread).unwrap().pending_thread_open.is_none());
    }

    #[test]
    fn thread_finish_persistent_reload_and_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("finish.db");
        let core = Core::open(&path).unwrap();
        let thread = seed(&core);
        let binding = activate(&core, &thread);
        submit(&core, &thread, &binding);
        thread_finish_request(&core, &thread, "finish");
        drop(core);
        let core = Core::open(&path).unwrap();
        assert_eq!(core.thread(&thread).unwrap().pending_finish, Some(thread_finish_pending("finish")));
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap().pending_finish, Some(thread_finish_pending("finish")));
        core.decide(&thread, &[DecidedEvent::ThreadFinishCancelled { request_id: "finish".into() }]).unwrap();
        core.rebuild_projections().unwrap();
        assert!(core.thread(&thread).unwrap().pending_finish.is_none());
    }

    #[test]
    fn thread_finish_stale_cancellation_cannot_cancel_replacement() {
        let (core, thread) = setup();
        activate(&core, &thread);
        thread_finish_request(&core, &thread, "old");
        thread_finish_request(&core, &thread, "old");
        assert!(core.decide(&thread, &[DecidedEvent::ThreadFinishRequested {
            pending: thread_finish_pending("replacement"),
        }]).is_err());
        let mut altered = thread_finish_pending("old");
        altered.action = noli_protocol::ThreadFinishAction::Archive;
        assert!(core.decide(&thread, &[DecidedEvent::ThreadFinishRequested { pending: altered }]).is_err());
        assert_eq!(core.thread(&thread).unwrap().pending_finish, Some(thread_finish_pending("old")));
        core.decide(&thread, &[DecidedEvent::ThreadFinishCancelled { request_id: "old".into() }]).unwrap();
        thread_finish_request(&core, &thread, "replacement");
        core.decide(&thread, &[DecidedEvent::ThreadFinishCancelled { request_id: "old".into() }]).unwrap();
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap().pending_finish, Some(thread_finish_pending("replacement")));
    }

    #[test]
    fn thread_finish_mismatched_binding_session_and_generation_rejected() {
        let (core, thread) = setup();
        activate(&core, &thread);
        for invalid in 0..4 {
            let mut pending = thread_finish_pending("finish");
            match invalid {
                0 => pending.binding_id = "other".into(),
                1 => pending.session_id = "other".into(),
                2 => pending.generation = 0,
                _ => pending.generation = -1,
            }
            assert!(core.decide(&thread, &[DecidedEvent::ThreadFinishRequested { pending }]).is_err());
            assert!(core.thread(&thread).unwrap().pending_finish.is_none());
        }
        core.decide(&thread, &[DecidedEvent::BindingLost { binding_id: crate::BindingId::new("b"), detail: None }]).unwrap();
        assert!(core.decide(&thread, &[DecidedEvent::ThreadFinishRequested { pending: thread_finish_pending("finish") }]).is_err());
    }

    #[test]
    fn thread_finish_new_input_and_binding_activation_invalidate() {
        let (core, thread) = setup();
        let binding = activate(&core, &thread);
        thread_finish_request(&core, &thread, "input");
        // Rejected input must leave the pending request untouched.
        assert!(core.decide(&thread, &[DecidedEvent::TurnSubmitted {
            turn_id: noli_protocol::TurnId::new("invalid"), binding_id: crate::BindingId::new("missing"),
            text: "continue".into(), images: vec![], delivery: noli_ui_api::PromptDelivery::Prompt,
            context_source: None, origin: None,
        }]).is_err());
        assert!(core.thread(&thread).unwrap().pending_finish.is_some());
        submit(&core, &thread, &binding);
        assert!(core.thread(&thread).unwrap().pending_finish.is_none());
        thread_finish_request(&core, &thread, "resume");
        activate(&core, &thread);
        assert!(core.thread(&thread).unwrap().pending_finish.is_none());
        thread_finish_request(&core, &thread, "new-binding");
        core.decide(&thread, &[DecidedEvent::BindingActivated {
            binding_id: crate::BindingId::new("new"), session: noli_protocol::NativeSessionId::new("new-session"),
            handle: noli_protocol::ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
        }]).unwrap();
        core.rebuild_projections().unwrap();
        assert!(core.thread(&thread).unwrap().pending_finish.is_none());
    }

    #[test]
    fn thread_finish_failure_interruption_and_completion() {
        for end in [noli_protocol::TurnEnd::Failed, noli_protocol::TurnEnd::Interrupted, noli_protocol::TurnEnd::Completed] {
            let (core, thread) = setup();
            let binding = activate(&core, &thread);
            submit(&core, &thread, &binding);
            thread_finish_request(&core, &thread, "finish");
            core.record_observed(&thread, &[crate::ObservedEvent {
                binding_id: binding, generation: Some(1),
                event: noli_protocol::AgentEvent::TurnEnded { turn: Some(noli_protocol::TurnId::new("turn")), end, error: None },
            }]).unwrap();
            core.rebuild_projections().unwrap();
            assert_eq!(core.thread(&thread).unwrap().pending_finish.is_some(), end == noli_protocol::TurnEnd::Completed);
        }
        let (core, thread) = setup();
        let binding = activate(&core, &thread);
        submit(&core, &thread, &binding);
        thread_finish_request(&core, &thread, "failed-delivery");
        core.decide(&thread, &[DecidedEvent::TurnFailed { turn_id: noli_protocol::TurnId::new("turn"), error: "delivery failed".into() }]).unwrap();
        assert!(core.thread(&thread).unwrap().pending_finish.is_none());
    }

    #[test]
    fn thread_finish_stale_generation_failure_cannot_clear_current_request() {
        let (core, thread) = setup();
        let binding = activate(&core, &thread);
        thread_finish_request(&core, &thread, "current");
        core.record_observed(&thread, &[crate::ObservedEvent {
            binding_id: binding.clone(), generation: Some(2),
            event: noli_protocol::AgentEvent::TurnEnded { turn: None, end: noli_protocol::TurnEnd::Failed, error: None },
        }]).unwrap();
        assert_eq!(core.thread(&thread).unwrap().pending_finish, Some(thread_finish_pending("current")));
        core.record_observed(&thread, &[crate::ObservedEvent {
            binding_id: binding, generation: Some(1),
            event: noli_protocol::AgentEvent::TurnEnded { turn: None, end: noli_protocol::TurnEnd::Interrupted, error: None },
        }]).unwrap();
        assert!(core.thread(&thread).unwrap().pending_finish.is_none());
    }

    #[test]
    fn thread_finish_restart_invalidation_is_durable_and_published() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart.db");
        let core = Core::open(&path).unwrap();
        let thread = seed(&core);
        activate(&core, &thread);
        thread_finish_request(&core, &thread, "finish");
        drop(core);
        let core = Core::open(&path).unwrap();
        let report = core.recover().unwrap();
        assert!(report.changes.threads.iter().any(|t| t.id == thread.as_str() && t.pending_finish.is_none()));
        assert!(core.thread(&thread).unwrap().pending_finish.is_none());
        core.rebuild_projections().unwrap();
        assert!(core.thread(&thread).unwrap().pending_finish.is_none());
        assert!(core.recover().unwrap().changes.is_empty());
        drop(core);
        assert!(Core::open(&path).unwrap().thread(&thread).unwrap().pending_finish.is_none());
    }

    #[test]
    fn thread_finish_archive_settle_and_delete_clear_requests() {
        for event in [DecidedEvent::ThreadArchived, DecidedEvent::ThreadSettled { reason: SettleReason::Manual }, DecidedEvent::ThreadDeleted] {
            let (core, thread) = setup();
            activate(&core, &thread);
            thread_finish_request(&core, &thread, "finish");
            core.decide(&thread, std::slice::from_ref(&event)).unwrap();
            if matches!(event, DecidedEvent::ThreadDeleted) {
                assert!(core.thread(&thread).is_err());
            } else {
                assert!(core.thread(&thread).unwrap().pending_finish.is_none());
                assert!(core.decide(&thread, &[DecidedEvent::ThreadFinishRequested { pending: thread_finish_pending("again") }]).is_err());
            }
            core.rebuild_projections().unwrap();
            let pending: i64 = core.conn().query_row("SELECT count(*) FROM thread_finish", [], |r| r.get(0)).unwrap();
            assert_eq!(pending, 0);
        }
    }
    #[test]
    fn snooze_persists_reschedules_and_unsnooze_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snooze.db");
        let core = Core::open(&path).unwrap();
        let thread = seed(&core);
        let until = now_ms() + 3_600_000;
        let before = core.head().unwrap();
        let outcome = core.apply(Some(&thread), &CommandId::generate(),
            vec![DecidedEvent::ThreadSnoozed { until_ms: until }], vec![]).unwrap();
        assert_eq!(outcome.changes.threads[0].snoozed_until_ms, Some(until));
        assert!(core.journal_after(before, crate::JournalFilter::Shell, 100).unwrap().iter()
            .any(|entry| matches!(entry, crate::JournalEntry::Thread { thread_id, .. } if thread_id == &thread)));
        let later = until + 7_200_000;
        decide(&core, &thread, vec![DecidedEvent::ThreadSnoozed { until_ms: later }]).unwrap();
        let expected = core.thread(&thread).unwrap();
        assert_eq!(expected.snoozed_until_ms, Some(later));
        assert_eq!(expected.state, noli_ui_api::ThreadState::Draft);
        drop(core);
        let core = Core::open(&path).unwrap();
        assert_eq!(core.thread(&thread).unwrap(), expected);
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap(), expected);
        for _ in 0..2 {
            decide(&core, &thread, vec![DecidedEvent::ThreadUnsnoozed]).unwrap();
            assert_eq!(core.thread(&thread).unwrap().snoozed_until_ms, None);
        }
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap().snoozed_until_ms, None);
    }

    #[test]
    fn snooze_rejects_invalid_archived_and_deleted_decisions_without_journaling() {
        let (core, thread) = setup();
        let before = core.head().unwrap();
        for until in [i64::MIN, 0, now_ms() - 1, 8_640_000_000_000_001, i64::MAX] {
            assert!(matches!(decide(&core, &thread, vec![DecidedEvent::ThreadSnoozed { until_ms: until }]),
                Err(CoreError::InvalidInput(_))));
            assert_eq!(core.head().unwrap(), before);
        }
        decide(&core, &thread, vec![DecidedEvent::ThreadSnoozed { until_ms: 8_640_000_000_000_000 }]).unwrap();
        decide(&core, &thread, vec![DecidedEvent::ThreadArchived]).unwrap();
        assert_eq!(core.thread(&thread).unwrap().snoozed_until_ms, None);
        let before = core.head().unwrap();
        for event in [DecidedEvent::ThreadSnoozed { until_ms: now_ms() + 60_000 }, DecidedEvent::ThreadUnsnoozed] {
            assert!(matches!(decide(&core, &thread, vec![event]), Err(CoreError::Conflict { code: "thread_archived", .. })));
            assert_eq!(core.head().unwrap(), before);
        }
        decide(&core, &thread, vec![DecidedEvent::ThreadDeleted]).unwrap();
        assert!(matches!(decide(&core, &thread, vec![DecidedEvent::ThreadSnoozed { until_ms: now_ms() + 60_000 }]),
            Err(CoreError::UnknownThread(_))));
        assert!(matches!(decide(&core, &thread, vec![DecidedEvent::ThreadUnsnoozed]), Err(CoreError::UnknownThread(_))));
    }

    #[test]
    fn read_and_agent_completion_preserve_snooze_but_new_input_clears_it() {
        let (core, thread) = setup();
        let binding = activate(&core, &thread);
        submit(&core, &thread, &binding);
        let until = now_ms() + 3_600_000;
        decide(&core, &thread, vec![DecidedEvent::ThreadSnoozed { until_ms: until }]).unwrap();
        decide(&core, &thread, vec![DecidedEvent::ThreadRead]).unwrap();
        core.record_observed(&thread, &[crate::ObservedEvent {
            binding_id: binding.clone(), generation: None,
            event: noli_protocol::AgentEvent::TurnEnded {
                turn: Some(noli_protocol::TurnId::new("turn")), end: noli_protocol::TurnEnd::Completed, error: None,
            },
        }]).unwrap();
        assert_eq!(core.snapshot(&thread).unwrap().0.snoozed_until_ms, Some(until));
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap().snoozed_until_ms, Some(until));
        decide(&core, &thread, vec![DecidedEvent::TurnSubmitted {
            turn_id: noli_protocol::TurnId::new("new-input"), binding_id: binding,
            text: "continue".into(), images: vec![], delivery: noli_ui_api::PromptDelivery::FollowUp,
            context_source: None, origin: None,
        }]).unwrap();
        assert_eq!(core.thread(&thread).unwrap().snoozed_until_ms, None);
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap().snoozed_until_ms, None);
    }

    #[test]
    fn snooze_wakes_settlement_blocks_auto_settle_and_manual_settle_clears_it() {
        let (core, thread) = setup();
        let binding = activate(&core, &thread);
        submit(&core, &thread, &binding);
        decide(&core, &thread, vec![DecidedEvent::ThreadSettled { reason: SettleReason::Manual }]).unwrap();
        let until = now_ms() + 3_600_000;
        decide(&core, &thread, vec![DecidedEvent::ThreadSnoozed { until_ms: until }]).unwrap();
        let summary = core.thread(&thread).unwrap();
        assert!(!summary.settlement.settled);
        assert_eq!(summary.settlement.settled_ms, None);
        assert_eq!(summary.settlement.reason, None);
        assert!(summary.settlement.kept_active);
        assert!(matches!(decide(&core, &thread, vec![DecidedEvent::ThreadSettled { reason: SettleReason::ChangeMerged }]),
            Err(CoreError::Conflict { code: "thread_snoozed", .. })));
        decide(&core, &thread, vec![DecidedEvent::ThreadSettled { reason: SettleReason::Manual }]).unwrap();
        assert_eq!(core.thread(&thread).unwrap().snoozed_until_ms, None);
        assert!(core.thread(&thread).unwrap().settlement.settled);
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap().snoozed_until_ms, None);
        assert!(core.thread(&thread).unwrap().settlement.settled);
    }


    #[test]
    fn binding_is_draft_until_submission_and_unarchive_uses_turns() {
        let (core, t) = setup();
        let binding = activate(&core, &t);
        assert_eq!(core.thread(&t).unwrap().state, noli_ui_api::ThreadState::Draft);
        assert!(decide(&core, &t, vec![DecidedEvent::ThreadSettled { reason: SettleReason::Inactive }]).is_err());
        decide(&core, &t, vec![DecidedEvent::ThreadArchived, DecidedEvent::ThreadUnarchived]).unwrap();
        assert_eq!(core.thread(&t).unwrap().state, noli_ui_api::ThreadState::Draft);
        submit(&core, &t, &binding);
        assert_eq!(core.thread(&t).unwrap().state, noli_ui_api::ThreadState::Active);
        decide(&core, &t, vec![DecidedEvent::ThreadArchived, DecidedEvent::ThreadUnarchived]).unwrap();
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&t).unwrap().state, noli_ui_api::ThreadState::Active);
    }

    #[test]
    fn deletion_survives_restart_and_rebuild_without_removing_history() {
        for state in ["draft", "active", "archived"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("noli.db");
            let core = Core::open(&path).unwrap();
            let t = seed(&core);
            let binding = activate(&core, &t);
            if state != "draft" { submit(&core, &t, &binding); }
            if state == "archived" { decide(&core, &t, vec![DecidedEvent::ThreadArchived]).unwrap(); }
            let before = core.head().unwrap();
            decide(&core, &t, vec![DecidedEvent::ThreadDeleted]).unwrap();
            assert!(!core.journal_after(before, crate::JournalFilter::Shell, 100).unwrap().is_empty());
            let retained: i64 = core.conn().query_row("SELECT count(*) FROM events WHERE thread_id = ?1", [t.as_str()], |r| r.get(0)).unwrap();
            drop(core);
            let core = Core::open(&path).unwrap();
            core.recover().unwrap();
            core.rebuild_projections().unwrap();
            assert!(core.thread_deleted(&t).unwrap());
            assert!(core.thread(&t).is_err());
            assert!(core.snapshot(&t).is_err());
            assert!(core.bindings(&t).is_err());
            assert!(core.binding_history(&t, &binding, None, 0).is_err());
            assert!(core.entries(&t, &binding).is_err());
            assert!(core.thread_events(&t).is_err());
            assert!(core.list_threads().unwrap().is_empty());
            assert!(core.list_archived_threads(None, 1).unwrap().0.is_empty());
            assert!(decide(&core, &t, vec![DecidedEvent::ThreadUnarchived]).is_err());
            assert!(decide(&core, &t, vec![DecidedEvent::BindingActivated {
                binding_id: binding.clone(), session: noli_protocol::NativeSessionId::new("s"),
                handle: noli_protocol::ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
            }]).is_err());
            let after: i64 = core.conn().query_row("SELECT count(*) FROM events WHERE thread_id = ?1", [t.as_str()], |r| r.get(0)).unwrap();
            assert_eq!(retained, after);
        }
    }

    #[test]
    fn a_project_is_removable_once_its_threads_are_deleted() {
        let (core, thread) = setup();
        let project = ProjectId::new("p1");
        let remove = || core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRemoved { project_id: project.clone() }], Vec::new());
        core.task_watch_set_allowlist("p1", &["42".into()]).unwrap();
        assert!(matches!(remove(), Err(CoreError::Conflict { code: "project_has_threads", .. })));
        assert_eq!(core.list_projects().unwrap().len(), 1);
        decide(&core, &thread, vec![DecidedEvent::ThreadDeleted]).unwrap();
        remove().unwrap();
        assert!(core.list_projects().unwrap().is_empty());
        assert!(core.task_watch_allowlist("p1").unwrap().is_empty());
        // The replay removes the project past its tombstoned thread too.
        core.rebuild_projections().unwrap();
        assert!(core.list_projects().unwrap().is_empty());
        assert!(core.thread_deleted(&thread).unwrap());
    }

    #[test]
    fn archive_keeps_settled_state_and_unarchive_restores_it() {
        let (core, t) = setup();
        decide(
            &core,
            &t,
            vec![DecidedEvent::ThreadSettled {
                reason: SettleReason::Manual,
            }],
        )
        .unwrap();
        decide(&core, &t, vec![DecidedEvent::ThreadArchived]).unwrap();
        assert!(core.list_threads().unwrap().is_empty());
        let (archived, next) = core.list_archived_threads(None, 0).unwrap();
        assert_eq!((archived.len(), next), (1, None));
        assert!(archived[0].archived_ms.is_some());
        assert!(archived[0].settlement.settled);

        decide(&core, &t, vec![DecidedEvent::ThreadUnarchived]).unwrap();
        let s = core.thread(&t).unwrap();
        assert_eq!(s.archived_ms, None);
        assert_eq!(s.state, noli_ui_api::ThreadState::Draft);
        assert_eq!(s.settlement.reason, Some(SettleReason::Manual));
        assert!(decide(&core, &t, vec![DecidedEvent::ThreadUnarchived]).is_err());

        // A rebuild from the log lands in the same state.
        core.rebuild_projections().unwrap();
        assert!(core.thread(&t).unwrap().settlement.settled);
    }

    #[test]
    fn manual_unsettle_keeps_active_until_activity() {
        let (core, t) = setup();
        decide(
            &core,
            &t,
            vec![DecidedEvent::ThreadSettled {
                reason: SettleReason::Manual,
            }],
        )
        .unwrap();
        assert!(
            decide(
                &core,
                &t,
                vec![DecidedEvent::ThreadSettled {
                    reason: SettleReason::Manual
                }]
            )
            .is_err()
        );
        decide(
            &core,
            &t,
            vec![DecidedEvent::ThreadUnsettled { by_user: true }],
        )
        .unwrap();
        let s = core.thread(&t).unwrap().settlement;
        assert!(!s.settled && s.kept_active && s.settled_ms.is_none());
        decide(
            &core,
            &t,
            vec![DecidedEvent::ThreadUnsettled { by_user: false }],
        )
        .unwrap();
        assert!(!core.thread(&t).unwrap().settlement.kept_active);
        decide(
            &core,
            &t,
            vec![DecidedEvent::ThreadAutoSettleSet { enabled: false }],
        )
        .unwrap();
        assert!(core.thread(&t).unwrap().settlement.auto_settle_disabled);
    }

    fn snapshot(state: ChangeRequestState, title: &str, synced_ms: i64) -> ChangeRequest {
        ChangeRequest {
            forge: ForgeKind::Github,
            host: "github.com".into(),
            repository: "Owner/Repo".into(),
            number: 1,
            url: "u".into(),
            title: title.into(),
            state,
            draft: false,
            head_branch: "feature".into(),
            base_branch: "main".into(),
            checks: None,
            link: ChangeLinkSource::Branch,
            merged_ms: None,
            closed_ms: None,
            synced_ms,
        }
    }

    fn link(link: ChangeLinkSource) -> DecidedEvent {
        DecidedEvent::ChangeLinked {
            forge: ForgeKind::Github,
            host: "GitHub.com".into(),
            repository: "Owner/Repo".into(),
            number: 1,
            link,
            url: None,
        }
    }

    fn unlink() -> DecidedEvent {
        DecidedEvent::ChangeUnlinked {
            forge: ForgeKind::Github,
            host: "github.com".into(),
            repository: "owner/repo".into(),
            number: 1,
        }
    }

    #[test]
    fn snapshots_only_report_real_changes_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("noli.db");
        let core = Core::open(&db).unwrap();
        let t = seed(&core);
        let s = snapshot(ChangeRequestState::Open, "a", 1);
        assert!(
            !core.record_change_snapshot(&t, &s).unwrap(),
            "unlinked snapshot is ignored"
        );
        decide(&core, &t, vec![link(ChangeLinkSource::Branch)]).unwrap();
        assert_eq!(
            core.thread(&t).unwrap().changes[0].synced_ms,
            0,
            "never read yet"
        );
        assert!(core.record_change_snapshot(&t, &s).unwrap());
        assert!(
            !core
                .record_change_snapshot(&t, &snapshot(ChangeRequestState::Open, "a", 99))
                .unwrap()
        );
        assert_eq!(core.thread(&t).unwrap().changes[0].synced_ms, 99);
        assert!(
            core.record_change_snapshot(&t, &snapshot(ChangeRequestState::Merged, "a", 100))
                .unwrap()
        );
        drop(core);
        let core = Core::open(&db).unwrap();
        let changes = core.thread(&t).unwrap().changes;
        assert_eq!(
            (changes[0].state, changes[0].repository.as_str()),
            (ChangeRequestState::Merged, "Owner/Repo")
        );
    }

    #[test]
    fn unlinking_a_branch_link_dismisses_it_and_manual_relink_restores_it() {
        let (core, t) = setup();
        decide(&core, &t, vec![link(ChangeLinkSource::Branch)]).unwrap();
        decide(&core, &t, vec![unlink()]).unwrap();
        assert!(core.thread(&t).unwrap().changes.is_empty());
        assert!(core.change_links(&t).unwrap()[0].dismissed);
        assert!(decide(&core, &t, vec![unlink()]).is_err());
        decide(&core, &t, vec![link(ChangeLinkSource::Manual)]).unwrap();
        let links = core.change_links(&t).unwrap();
        assert_eq!(
            (links.len(), links[0].dismissed, links[0].link),
            (1, false, ChangeLinkSource::Manual)
        );
        // A later branch discovery doesn't downgrade a manual link.
        decide(&core, &t, vec![link(ChangeLinkSource::Branch)]).unwrap();
        assert_eq!(
            core.change_links(&t).unwrap()[0].link,
            ChangeLinkSource::Manual
        );
        decide(&core, &t, vec![unlink()]).unwrap();
        assert!(core.change_links(&t).unwrap().is_empty());
    }

    #[test]
    fn git_status_change_ignores_fetch_time() {
        let (core, t) = setup();
        let mut status = GitRemoteStatus {
            branch: Some("feature".into()),
            upstream: Some("origin/feature".into()),
            ahead: 1,
            behind: 0,
            ahead_of_default: 1,
            dirty: false,
            fetched_ms: Some(1),
            fetch_error: None,
        };
        assert!(core.record_git_status(&t, &status).unwrap());
        status.fetched_ms = Some(2);
        assert!(!core.record_git_status(&t, &status).unwrap());
        assert_eq!(core.thread(&t).unwrap().git.unwrap().fetched_ms, Some(2));
        status.behind = 3;
        assert!(core.record_git_status(&t, &status).unwrap());
    }

    #[test]
    fn settings_default_and_replace() {
        let core = Core::open_in_memory().unwrap();
        assert_eq!(
            core.settings().unwrap(),
            (ServerSettings::default(), Cursor(0))
        );
        assert!(!core.settings().unwrap().0.auto_respond_to_advisor);
        let s = ServerSettings {
            auto_respond_to_advisor: true,
            refresh_interval_secs: 0,
            default_workspace: noli_ui_api::WorkspaceKind::Checkout,
            submodule_policy: noli_ui_api::SubmodulePolicy::Recursive,
            ..ServerSettings::default()
        };
        let outcome = core
            .apply(
                None,
                &CommandId::generate(),
                vec![DecidedEvent::SettingsChanged {
                    settings: s.clone(),
                }],
                Vec::new(),
            )
            .unwrap();
        let revision = outcome.changes.settings.unwrap();
        assert_eq!(core.settings().unwrap(), (s, revision));
    }

    #[test]
    fn chat_width_defaults_for_legacy_settings_and_rejects_unknown_values() {
        let legacy: ServerSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.chat_width, noli_ui_api::ChatWidth::Comfortable);
        for (name, width) in [("comfortable", noli_ui_api::ChatWidth::Comfortable), ("wide", noli_ui_api::ChatWidth::Wide), ("full", noli_ui_api::ChatWidth::Full)] {
            let settings: ServerSettings = serde_json::from_value(serde_json::json!({ "chat_width": name })).unwrap();
            assert_eq!(settings.chat_width, width);
            assert_eq!(serde_json::to_value(settings).unwrap()["chat_width"], name);
        }
        assert!(serde_json::from_value::<ServerSettings>(serde_json::json!({ "chat_width": "narrow" })).is_err());
    }

    #[test]
    fn remote_branch_preferences_survive_restart_and_projection_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("preferences.db");
        let core = Core::open(&db).unwrap();
        let settings = ServerSettings {
            remote_branch_preferences: BTreeMap::from([
                ("github.com/team/one".into(), noli_ui_api::RemoteBranchPreference {
                    reference: "refs/remotes/origin/feature/topic".into(),
                }),
                ("gitlab.com/team/two".into(), noli_ui_api::RemoteBranchPreference {
                    reference: "refs/remotes/upstream/main".into(),
                }),
            ]),
            ..Default::default()
        };
        let outcome = core.apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::SettingsChanged { settings: settings.clone() }],
            Vec::new(),
        ).unwrap();
        let revision = outcome.changes.settings.unwrap();
        drop(core);
        let core = Core::open(&db).unwrap();
        assert_eq!(core.settings().unwrap(), (settings.clone(), revision));
        core.rebuild_projections().unwrap();
        assert_eq!(core.settings().unwrap().0, settings);
    }

    #[test]
    fn omp_settings_survive_restart_and_projection_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("noli.db");
        let core = Core::open(&db).unwrap();
        let mut settings = ServerSettings {
            default_workspace: noli_ui_api::WorkspaceKind::Checkout,
            submodule_policy: noli_ui_api::SubmodulePolicy::TopLevel,
            auto_respond_to_advisor: true,
            ..Default::default()
        };
        settings.omp.profiles.push(noli_ui_api::OmpProfile {
            id: "work".into(),
            name: "Work".into(),
            source: noli_ui_api::OmpProfileSource::Named { name: "work".into() },
            config_files: vec!["~/omp/work.yml".into()],
            enabled: true,
        });
        settings.omp.default_profile = "work".into();
        settings.omp.model_thinking.insert("openai/gpt-5".into(), "medium".into());
        let outcome = core.apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::SettingsChanged { settings: settings.clone() }],
            Vec::new(),
        ).unwrap();
        let revision = outcome.changes.settings.unwrap();
        drop(core);
        let core = Core::open(&db).unwrap();
        assert_eq!(core.settings().unwrap(), (settings.clone(), revision));
        core.rebuild_projections().unwrap();
        assert_eq!(core.settings().unwrap().0, settings);
    }
    #[test]
    fn runtime_relocation_publishes_overlay_settings_once() {
        let core = Core::open_in_memory().unwrap();
        let mut settings = ServerSettings::default();
        settings.omp.profiles[0].config_files = vec!["/managed/old/profiles/default/agent/overlay.yml".into()];
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], Vec::new()).unwrap();
        let before = core.settings().unwrap().1;
        let outcome = core.apply(None, &CommandId::generate(), vec![DecidedEvent::RuntimeStateRelocated {
            old_root: "/managed/old".into(), new_root: "/managed/new".into(),
        }], Vec::new()).unwrap();
        let (settings, revision) = core.settings().unwrap();
        assert_eq!(settings.omp.profiles[0].config_files, ["/managed/new/profiles/default/agent/overlay.yml"]);
        assert!(revision > before);
        assert_eq!(outcome.changes.settings, Some(revision));
        core.remap_resume_paths(std::path::Path::new("/managed/old"), std::path::Path::new("/managed/new")).unwrap();
        assert_eq!(core.settings().unwrap().1, revision);
        core.rebuild_projections().unwrap();
        assert_eq!(core.settings().unwrap().0, settings);
    }


    #[test]
    fn thread_profiles_survive_updates_archive_restart_and_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("noli.db");
        let core = Core::open(&db).unwrap();
        assert!(core.referenced_profiles().unwrap().is_empty());
        let legacy = seed(&core);
        let thread = ThreadId::new("profiled");
        let mut settings = ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AlwaysAsk, model: Some("anthropic/sonnet".into()),
        thinking: Some("high".into()),
        profile: Some("work".into()), };
        decide(&core, &thread, vec![DecidedEvent::ThreadCreated {
            project_id: Some(ProjectId::new("p1")),
            title: "Profiled".into(),
            workspace: Workspace {
                kind: WorkspaceKind::Checkout,
                path: "/tmp/p".into(),
                branch: None,
                base: None,
            },
            settings: settings.clone(),
        }]).unwrap();
        assert_eq!(core.thread(&thread).unwrap().settings, settings);
        assert_eq!(core.referenced_profiles().unwrap(), BTreeSet::from([
            "default".into(), "work".into(),
        ]));
        settings.profile = Some("personal".into());
        decide(&core, &thread, vec![DecidedEvent::ThreadSettingsChanged {
            settings: settings.clone(),
        }, DecidedEvent::ThreadArchived]).unwrap();
        drop(core);
        let core = Core::open(&db).unwrap();
        assert_eq!(core.thread(&thread).unwrap().settings, settings);
        assert_eq!(core.thread(&legacy).unwrap().settings.profile, None);
        assert_eq!(core.referenced_profiles().unwrap(), BTreeSet::from([
            "default".into(), "personal".into(),
        ]));
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap().settings, settings);
        assert_eq!(core.thread(&legacy).unwrap().settings.profile, None);
        assert_eq!(core.referenced_profiles().unwrap(), BTreeSet::from([
            "default".into(), "personal".into(),
        ]));
    }

    #[test]
    fn legacy_submodule_default_and_saved_choices_survive_restart_and_rebuild() {
        use noli_ui_api::SubmodulePolicy;

        for (saved, policy) in [
            (r#"{}"#, SubmodulePolicy::Recursive),
            (r#"{"submodule_policy":"skip"}"#, SubmodulePolicy::Skip),
            (r#"{"submodule_policy":"top_level"}"#, SubmodulePolicy::TopLevel),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("noli.db");
            let core = Core::open(&db).unwrap();
            core.conn().execute(
                "INSERT INTO app_settings (id, settings) VALUES (1, ?1)",
                [saved],
            ).unwrap();
            assert_eq!(core.settings().unwrap().0.submodule_policy, policy);
            drop(core);

            let core = Core::open(&db).unwrap();
            let settings = core.settings().unwrap().0;
            assert_eq!(settings.submodule_policy, policy);
            core.apply(
                None,
                &CommandId::generate(),
                vec![DecidedEvent::SettingsChanged { settings }],
                Vec::new(),
            ).unwrap();
            drop(core);

            let core = Core::open(&db).unwrap();
            assert_eq!(core.settings().unwrap().0.submodule_policy, policy);
            core.rebuild_projections().unwrap();
            assert_eq!(core.settings().unwrap().0.submodule_policy, policy);
        }
    }

    #[test]
    fn clone_lifecycle() {
        let core = Core::open_in_memory().unwrap();
        let p = ProjectId::new("p");
        let settings = ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None,
        thinking: None,
        profile: None, };
        let apply = |e: Vec<DecidedEvent>| {
            core.apply(None, &CommandId::generate(), e, Vec::new())
                .map(|_| ())
        };
        apply(vec![
            DecidedEvent::ProjectAdded {
                project_id: p.clone(),
                name: "r".into(),
                path: "/tmp/r".into(),
                is_git: false,
                default_branch: None,
            },
            DecidedEvent::ProjectCloneStarted {
                project_id: p.clone(),
                url: "git@h:o/r.git".into(),
                settings,
            },
        ])
        .unwrap();
        core.record_clone_progress(&p, Some("Receiving objects: 5%"), Some(4))
            .unwrap();
        assert_eq!(
            core.project(&p).unwrap().clone,
            Some(CloneProgress::Running {
                detail: Some("Receiving objects: 5%".into()),
                percent: Some(4)
            })
        );
        assert_eq!(core.interrupted_clones().unwrap(), std::slice::from_ref(&p));
        apply(vec![DecidedEvent::ProjectCloneFailed {
            project_id: p.clone(),
            error: "boom".into(),
        }])
        .unwrap();
        assert!(core.clone_spec(&p).unwrap().unwrap().failed);
        apply(vec![DecidedEvent::ProjectCloneFinished {
            project_id: p.clone(),
            is_git: true,
            default_branch: Some("main".into()),
        }])
        .unwrap();
        let project = core.project(&p).unwrap();
        assert_eq!((project.clone, project.is_git), (None, true));
        assert!(
            apply(vec![DecidedEvent::ProjectCloneFailed {
                project_id: p.clone(),
                error: "x".into()
            }])
            .is_err()
        );
        apply(vec![DecidedEvent::ProjectRemoved {
            project_id: p.clone(),
        }])
        .unwrap();
        assert!(core.list_projects().unwrap().is_empty());
    }

    #[test]
    fn latest_user_activity_is_creation_without_turns() {
        let (core, t) = setup();
        let created = core.thread(&t).unwrap().created_ms;
        assert_eq!(core.latest_user_activity_ms(&t).unwrap(), created);
    }
    #[test]
    fn late_git_metadata_preserves_thread_and_worktree_ownership() {
        let (core, thread) = setup();
        let before = core.thread(&thread).unwrap();
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectGitReconciled {
            project_id: ProjectId::new("p1"), is_git: true, default_branch: None,
        }], Vec::new()).unwrap();
        decide(&core, &thread, vec![DecidedEvent::ThreadCheckoutObserved { branch: Some("late-feature".into()) }]).unwrap();
        let after = core.thread(&thread).unwrap();
        assert_eq!(after.workspace.path, before.workspace.path);
        assert_eq!(after.workspace.branch.as_deref(), Some("late-feature"));
        assert_eq!(after.created_ms, before.created_ms);
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap().workspace, after.workspace);
        assert_eq!(core.project(&ProjectId::new("p1")).unwrap().default_branch, None);
        let owned = ThreadId::new("owned");
        let workspace = Workspace { kind: WorkspaceKind::Worktree, path: "/tmp/owned".into(), branch: Some("noli/owned".into()), base: Some("main".into()) };
        decide(&core, &owned, vec![DecidedEvent::ThreadCreated { project_id: Some(ProjectId::new("p1")),
            title: "owned".into(), workspace: workspace.clone(), settings: before.settings }]).unwrap();
        decide(&core, &owned, vec![DecidedEvent::ThreadCheckoutObserved { branch: Some("external".into()) }]).unwrap();
        assert_eq!(core.thread(&owned).unwrap().workspace, workspace);
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&owned).unwrap().workspace, workspace);
    }

    #[test]
    fn branch_retirement_preserves_manual_and_dismissed_history() {
        for source in [ChangeLinkSource::Branch, ChangeLinkSource::Manual] {
            for dismissed in [false, true] {
                let (core, thread) = setup();
                decide(&core, &thread, vec![link(source)]).unwrap();
                if dismissed && source == ChangeLinkSource::Branch { decide(&core, &thread, vec![unlink()]).unwrap(); }
                decide(&core, &thread, vec![DecidedEvent::ChangeBranchRetired {
                    forge: ForgeKind::Github, host: "github.com".into(), repository: "Owner/Repo".into(), number: 1,
                }]).unwrap();
                let retained = source == ChangeLinkSource::Manual || dismissed;
                assert_eq!(!core.change_links(&thread).unwrap().is_empty(), retained);
                core.rebuild_projections().unwrap();
                assert_eq!(!core.change_links(&thread).unwrap().is_empty(), retained);
            }
        }
    }

    fn merged_idle() -> (Core, ThreadId) {
        let (core, thread) = setup();
        let binding = activate(&core, &thread);
        submit(&core, &thread, &binding);
        decide(&core, &thread, vec![DecidedEvent::TurnFailed { turn_id: noli_protocol::TurnId::new("turn"), error: "isolated terminal turn".into() }, link(ChangeLinkSource::Manual)]).unwrap();
        let now = now_ms();
        let mut change = snapshot(ChangeRequestState::Merged, "merged", now);
        change.merged_ms = Some(now);
        core.record_change_snapshot(&thread, &change).unwrap();
        (core, thread)
    }

    #[test]
    fn automatic_settlement_rechecks_policy_overrides_and_all_links() {
        for case in ["positive", "policy", "override", "unknown", "open", "stale", "busy", "kept", "snooze", "new_activity"] {
            let (core, thread) = merged_idle();
            match case {
                "policy" => { let mut settings = core.settings().unwrap().0; settings.auto_settle_on_merge = false;
                    core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], Vec::new()).unwrap(); }
                "override" => decide(&core, &thread, vec![DecidedEvent::ThreadAutoSettleSet { enabled: false }]).unwrap(),
                "unknown" | "open" => { let mut event = link(ChangeLinkSource::Manual);
                    if let DecidedEvent::ChangeLinked { number, .. } = &mut event { *number = 2; }
                    decide(&core, &thread, vec![event]).unwrap();
                    if case == "open" { let mut change = snapshot(ChangeRequestState::Open, "open", now_ms()); change.number = 2;
                        core.record_change_snapshot(&thread, &change).unwrap(); } }
                "stale" => { let mut change = snapshot(ChangeRequestState::Merged, "stale", 1); change.merged_ms = Some(now_ms());
                    core.record_change_snapshot(&thread, &change).unwrap(); }
                "busy" => { let binding = crate::BindingId::new("b"); decide(&core, &thread, vec![DecidedEvent::TurnSubmitted {
                    turn_id: noli_protocol::TurnId::new("new-turn"), binding_id: binding, text: "new work".into(), images: vec![], delivery: noli_ui_api::PromptDelivery::Prompt, context_source: None, origin: None }]).unwrap(); }
                "new_activity" => { let mut change = snapshot(ChangeRequestState::Merged, "old merge", now_ms());
                    change.merged_ms = Some(core.latest_user_activity_ms(&thread).unwrap() - 1);
                    core.record_change_snapshot(&thread, &change).unwrap(); }
                "kept" => decide(&core, &thread, vec![DecidedEvent::ThreadSettled { reason: SettleReason::Manual }, DecidedEvent::ThreadUnsettled { by_user: true }]).unwrap(),
                "snooze" => decide(&core, &thread, vec![DecidedEvent::ThreadSnoozed { until_ms: now_ms() + 60_000 }]).unwrap(),
                _ => {}
            }
            let result = decide(&core, &thread, vec![DecidedEvent::ThreadSettled { reason: SettleReason::ChangeMerged }]);
            assert_eq!(result.is_ok(), case == "positive", "{case}: {result:?}");
            assert_eq!(core.thread(&thread).unwrap().settlement.settled, case == "positive");
        }
    }

    #[test]
    fn automatic_settlement_rejects_revision_change_at_commit_boundary() {
        let (core, thread) = merged_idle();
        let head = core.head().unwrap();
        decide(&core, &thread, vec![DecidedEvent::ThreadRenamed { title: "new revision".into() }]).unwrap();
        let result = core.apply_at_head(Some(&thread), &CommandId::generate(),
            vec![DecidedEvent::ThreadSettled { reason: SettleReason::ChangeMerged }], Vec::new(), Some(head));
        assert!(matches!(result, Err(CoreError::Conflict { code: "observation_changed", .. })));
        assert!(!core.thread(&thread).unwrap().settlement.settled);
    }

    #[test]
    fn observation_head_rejects_project_remote_changes_without_materializing_thread() {
        let (core, thread) = setup();
        let summary = core.thread(&thread).unwrap();
        let project_id = ProjectId::new(summary.project_id.as_ref().unwrap());
        let project = core.project(&project_id).unwrap();
        assert!(core.observation_head(&thread, summary.revision, Some((&project_id, project.revision))).unwrap().is_some());
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRepositorySet {
            project_id: project_id.clone(), repository: Some(noli_ui_api::RepositoryIdentity {
                origin: None, stable: None,
                forge: Some(ForgeKind::Github), host: "github.com".into(), path: "example/new".into(), remote: "origin".into(), key: "github.com/example/new".into(), web_url: Some("https://github.com/example/new".into()),
            }),
        }], vec![]).unwrap();
        assert!(core.observation_head(&thread, summary.revision, Some((&project_id, project.revision))).unwrap().is_none());
        assert_eq!(core.thread(&thread).unwrap().revision, summary.revision, "project change alone invalidates the observation");
    }
    #[test]
    fn canonical_link_url_survives_restart_and_rebuild_without_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("links.db");
        let core = Core::open(&path).unwrap();
        let thread = seed(&core);
        let url = "http://git.internal:8080/group/repo/-/merge_requests/123";
        decide(&core, &thread, vec![DecidedEvent::ChangeLinked {
            forge: ForgeKind::Gitlab, host: "git.internal:8080".into(), repository: "group/repo".into(),
            number: 123, link: ChangeLinkSource::Manual, url: Some(url.into()),
        }]).unwrap();
        drop(core);
        let core = Core::open(&path).unwrap();
        assert_eq!(core.thread(&thread).unwrap().changes[0].url, url);
        assert_eq!(core.thread(&thread).unwrap().changes[0].synced_ms, 0);
        core.rebuild_projections().unwrap();
        let unknown = &core.thread(&thread).unwrap().changes[0];
        assert_eq!(unknown.url, url);
        assert_eq!(unknown.state, ChangeRequestState::Open);
        assert_eq!(unknown.synced_ms, 0);
    }
    #[test]
    fn feature_to_default_or_detached_retires_only_automatic_links() {
        for observed in [Some("main".to_owned()), None] {
            let (core, thread) = setup();
            decide(&core, &thread, vec![link(ChangeLinkSource::Branch)]).unwrap();
            let mut manual = link(ChangeLinkSource::Manual);
            if let DecidedEvent::ChangeLinked { number, .. } = &mut manual { *number = 2; }
            let mut dismissed = link(ChangeLinkSource::Branch);
            if let DecidedEvent::ChangeLinked { number, .. } = &mut dismissed { *number = 3; }
            decide(&core, &thread, vec![manual, dismissed, DecidedEvent::ChangeUnlinked {
                forge: ForgeKind::Github, host: "github.com".into(), repository: "Owner/Repo".into(), number: 3,
            }]).unwrap();
            decide(&core, &thread, vec![DecidedEvent::ThreadCheckoutObserved { branch: observed.clone() }]).unwrap();
            let current = core.thread(&thread).unwrap();
            assert_eq!(current.workspace.branch, observed);
            assert_eq!(current.changes.iter().map(|c| c.number).collect::<Vec<_>>(), vec![2]);
            assert_eq!(core.change_links(&thread).unwrap().len(), 2);
            core.rebuild_projections().unwrap();
            assert_eq!(core.thread(&thread).unwrap().changes.iter().map(|c| c.number).collect::<Vec<_>>(), vec![2]);
            assert_eq!(core.change_links(&thread).unwrap().len(), 2);
        }
    }

    #[test]
    fn non_git_observation_preserves_durable_automatic_links() {
        let (core, thread) = setup();
        decide(&core, &thread, vec![link(ChangeLinkSource::Branch)]).unwrap();
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectGitReconciled {
            project_id: ProjectId::new("p1"), is_git: false, default_branch: None,
        }], Vec::new()).unwrap();
        decide(&core, &thread, vec![DecidedEvent::ThreadCheckoutObserved { branch: None }]).unwrap();
        assert_eq!(core.thread(&thread).unwrap().changes.len(), 1);
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap().changes.len(), 1);
    }
    #[test]
    fn stale_terminal_multilink_blocks_until_reread_then_settles() {
        let (core, thread) = merged_idle();
        let mut second = link(ChangeLinkSource::Manual);
        if let DecidedEvent::ChangeLinked { number, .. } = &mut second { *number = 2; }
        decide(&core, &thread, vec![second]).unwrap();
        let mut old = snapshot(ChangeRequestState::Merged, "old manual review", 1);
        old.number = 2;
        old.merged_ms = Some(core.latest_user_activity_ms(&thread).unwrap());
        core.record_change_snapshot(&thread, &old).unwrap();
        assert!(decide(&core, &thread, vec![DecidedEvent::ThreadSettled { reason: SettleReason::ChangeMerged }]).is_err());
        assert!(!core.thread(&thread).unwrap().settlement.settled);
        old.synced_ms = now_ms();
        core.record_change_snapshot(&thread, &old).unwrap();
        decide(&core, &thread, vec![DecidedEvent::ThreadSettled { reason: SettleReason::ChangeMerged }]).unwrap();
        assert!(core.thread(&thread).unwrap().settlement.settled);
    }
    #[test]
    fn discovery_token_before_context_rejects_branch_switch_association() {
        let (core, thread) = setup();
        decide(&core, &thread, vec![link(ChangeLinkSource::Branch)]).unwrap();
        let old_context_head = core.head().unwrap();
        let old_context = core.thread(&thread).unwrap();
        assert_eq!(old_context.workspace.branch.as_deref(), Some("feature"));
        decide(&core, &thread, vec![DecidedEvent::ThreadCheckoutObserved { branch: Some("other".into()) }]).unwrap();
        let stale_discovery = core.apply_at_head(Some(&thread), &CommandId::generate(),
            vec![link(ChangeLinkSource::Branch)], Vec::new(), Some(old_context_head));
        assert!(matches!(stale_discovery, Err(CoreError::Conflict { code: "observation_changed", .. })));
        let current = core.thread(&thread).unwrap();
        assert_eq!(current.workspace.branch.as_deref(), Some("other"));
        assert!(current.changes.is_empty());
    }
    #[test]
    fn historical_settlement_replays_with_later_pending_operation() {
        let (core, thread) = merged_idle();
        decide(&core, &thread, vec![DecidedEvent::ThreadSettled { reason: SettleReason::ChangeMerged }]).unwrap();
        decide(&core, &thread, vec![DecidedEvent::ThreadUnsettled { by_user: true }]).unwrap();
        let operation = crate::NewOperation::new(crate::BindingId::new("b"), noli_protocol::Operation::Stop);
        let operation_id = operation.id.clone();
        core.apply(Some(&thread), &CommandId::generate(), Vec::new(), vec![operation]).unwrap();
        let before = core.thread(&thread).unwrap();
        assert!(!before.settlement.settled && before.settlement.kept_active);
        core.rebuild_projections().unwrap();
        let after = core.thread(&thread).unwrap();
        assert_eq!(after.settlement, before.settlement);
        assert!(core.pending_operations(&thread).unwrap().contains(&operation_id));
    }
    #[test]
    fn exact_head_context_switch_retires_automatic_not_manual_links() {
        let (core, thread) = setup();
        let observe = |head: &str| DecidedEvent::ThreadReviewContextObserved {
            target_key: "git.internal/upstream/repo".into(), head_key: head.into(), branch: "feature".into(),
        };
        decide(&core, &thread, vec![observe("git.internal/fork-a/repo"), link(ChangeLinkSource::Branch)]).unwrap();
        let mut manual = link(ChangeLinkSource::Manual);
        if let DecidedEvent::ChangeLinked { number, .. } = &mut manual { *number = 2; }
        decide(&core, &thread, vec![manual]).unwrap();
        decide(&core, &thread, vec![observe("git.internal/fork-a/repo")]).unwrap();
        assert_eq!(core.thread(&thread).unwrap().changes.len(), 2);
        decide(&core, &thread, vec![observe("git.internal/fork-b/repo")]).unwrap();
        let current = core.thread(&thread).unwrap();
        assert_eq!(current.workspace.branch.as_deref(), Some("feature"));
        assert_eq!(current.changes.iter().map(|change| change.number).collect::<Vec<_>>(), vec![2]);
        core.rebuild_projections().unwrap();
        assert!(core.review_context_matches(&thread, "git.internal/upstream/repo", "git.internal/fork-b/repo", "feature").unwrap());
        assert_eq!(core.thread(&thread).unwrap().changes.iter().map(|change| change.number).collect::<Vec<_>>(), vec![2]);
    }
    #[test]
    fn durable_merged_manual_link_settles_after_remote_identity_removed() {
        let (core, thread) = merged_idle();
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRepositorySet {
            project_id: ProjectId::new("p1"), repository: None,
        }], Vec::new()).unwrap();
        assert!(core.project(&ProjectId::new("p1")).unwrap().repository.is_none());
        assert_eq!(core.thread(&thread).unwrap().changes.len(), 1);
        decide(&core, &thread, vec![DecidedEvent::ThreadSettled { reason: SettleReason::ChangeMerged }]).unwrap();
        assert!(core.thread(&thread).unwrap().settlement.settled);
        core.rebuild_projections().unwrap();
        assert!(core.thread(&thread).unwrap().settlement.settled);
        assert_eq!(core.thread(&thread).unwrap().changes.len(), 1);
    }
}
