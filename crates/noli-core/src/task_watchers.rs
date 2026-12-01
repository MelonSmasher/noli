//! Durable change frontiers and independent consumer cursors. Provider prose never enters events.
use std::collections::BTreeMap;
use noli_ui_api::{AuthorRole, EventClass, ForgeCacheContext, TaskAssociation, TaskAttemptId, WatchEvent, WatchFact, WatchOwner, WatchState, WatchTarget};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use crate::{Core, CoreError, Result};
pub use noli_ui_api::{WatchUntil, WatchOutcome};

/// Provider-neutral, bounded delta. Cursor contains identities/digests, never bodies.
#[derive(Debug, Clone)]
pub struct NativeWatchObservation {
    pub cursor:serde_json::Value,
    pub checks_digest:String,
    pub green:bool,
    /// Only pipeline-success uses this explicit verdict; actionable events may merely be blocked.
    pub pipeline_failed:bool,
    pub pipeline_link:Option<String>,
    pub unresolved_threads:u32,
    pub behind:bool,
    pub dirty:bool,
    pub merged:bool,
    pub closed:bool,
    pub events:Vec<NativeWatchEvent>,
}
#[derive(Debug, Clone)]
pub struct NativeWatchEvent {
    pub key:String,
    pub class:EventClass,
    pub summary:String,
    pub link:Option<String>,
    pub needs_action:bool,
}

pub const COALESCE_MS: i64 = 60_000;
pub const WAKES_PER_HOUR: i64 = 6;
/// Needs-action wakes get their own hourly budget. Final outcomes (met,
/// merged, closed, failed, paused) are always delivered.
pub const URGENT_WAKES_PER_HOUR: i64 = 12;
/// An agent watch reads a whole review per poll (about 12-30 provider
/// requests), so it never polls more often than once a minute.
pub const AGENT_POLL_MS: i64 = 60_000;
/// Finished agent watches (terminal, stopped, paused, failed) are retired this
/// long after their last scheduled poll, with their events.
pub const AGENT_WATCH_RETENTION_MS: i64 = 7 * 86_400_000;
/// Finished agent watches retired per sweep; a backlog takes several sweeps.
pub const AGENT_RETIRE_BATCH: u32 = 32;
/// `noli_forge_watch list` returns at most this many watches, active first.
pub const AGENT_LIST_LIMIT: u32 = 32;
pub const MAX_FACTS: usize = 2048;
/// Finished wakes are kept this long for diagnosis, then retired.
pub const WAKE_RETENTION_MS: i64 = 7 * 86_400_000;
/// Native events retained per watch for `noli_forge_read_v1 watch`.
const NATIVE_EVENTS_PER_WATCH: u32 = 256;
/// Wake-delivered events whose keys start with this prefix are final outcomes.
const FINAL_EVENT: &str = "policy:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchRecord {
    pub id: String,
    pub attempt_id: Option<TaskAttemptId>,
    pub thread_id: Option<String>,
    pub project_id: String,
    pub target: WatchTarget,
    pub context: ForgeCacheContext,
    pub revision: u64,
    /// Cursor authority changes on target/context/state transitions, not polling.
    pub authority_generation: u64,
    pub state: WatchState,
    pub due_ms: i64,
    pub failures: u32,
    pub initialized: bool,
    pub frontier: BTreeMap<String, WatchFact>,
    /// While `validating`: the state a Resume returns to if its validation fails
    /// or is interrupted. `None` for a new install, which is then removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validating_from: Option<WatchState>,
    #[serde(default)]
    pub agent_until:Option<WatchUntil>,
    #[serde(default)]
    pub outcome:Option<WatchOutcome>,
    #[serde(default)]
    pub native_cursor:serde_json::Value,
    #[serde(default)]
    pub previous_checks_digest:Option<String>,
    #[serde(default)]
    pub checks_stability:u8,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchWake { pub id: String, pub thread_id: String, pub events: Vec<WatchEvent> }

fn invalid(message: &str) -> CoreError { CoreError::InvalidInput(message.into()) }
fn digest(value: &str) -> bool { value.len()==64 && value.bytes().all(|b| b.is_ascii_hexdigit()) }
fn target_key(target:&WatchTarget)->Result<String> {
    let (handle,expected,classes)=match target {
        WatchTarget::Issue{handle}=>(handle,noli_ui_api::ForgeResourceKind::Issue,None),
        WatchTarget::Ci{handle}=>(handle,noli_ui_api::ForgeResourceKind::Pipeline,None),
        WatchTarget::Review{handle,classes}=>(handle,noli_ui_api::ForgeResourceKind::Review,Some(classes)),
        _=>return Ok(serde_json::to_string(target)?),
    };
    if handle.kind!=expected {return Err(invalid("Watcher target has the wrong resource kind."));}
    let id=match &handle.resource {noli_ui_api::ForgeResourceId::Github{id,..}|noli_ui_api::ForgeResourceId::Gitlab{id,..}=>id,_=>return Err(invalid("Watcher needs a native numeric resource identity."))};
    Ok(serde_json::to_string(&(&handle.origin,&handle.account,&handle.repository,handle.kind,id,classes))?)
}
fn load(conn: &rusqlite::Connection, id: &str) -> Result<Option<WatchRecord>> {
    let raw: Option<String> = conn.prepare_cached("SELECT record_json FROM task_watches WHERE watch_id=?1")?.query_row([id],|r|r.get(0)).optional()?;
    raw.map(|value|serde_json::from_str(&value).map_err(CoreError::from)).transpose()
}
fn save(conn: &rusqlite::Connection, record: &WatchRecord, expected: u64) -> Result<bool> {
    Ok(conn.prepare_cached("UPDATE task_watches SET record_json=?1,revision=?2,state=?3,due_ms=?4 WHERE watch_id=?5 AND revision=?6")?.execute(params![serde_json::to_string(record)?,record.revision,record.state.name(),record.due_ms,record.id,expected])? == 1)
}
fn changed(message: &str) -> CoreError { CoreError::conflict("task_watch_changed", message) }
/// Undoes a commit whose validation failed or was interrupted. A Resume returns
/// to the state it left. A new install was never polled and has no events, so it
/// is removed: a retry installs afresh instead of finding a cancelled watch.
fn roll_back_validation(conn: &rusqlite::Connection, mut record: WatchRecord) -> Result<()> {
    match record.validating_from.take() {
        None=>{conn.prepare_cached("DELETE FROM task_watches WHERE watch_id=?1 AND revision=?2 AND state='validating'")?.execute(params![record.id,record.revision])?;},
        Some(previous)=>{let revision=record.revision;record.revision+=1;record.authority_generation+=1;record.state=previous;save(conn,&record,revision)?;},
    }
    Ok(())
}
/// `task_watch_events` is the consumer journal and is kept: consumers
/// without a cursor replay from 0, and its unique keys deduplicate replays.
fn event_rows(conn: &rusqlite::Connection, after: i64, limit: u32) -> Result<Vec<WatchEvent>> {
    let mut stmt=conn.prepare_cached("SELECT sequence,event_json FROM task_watch_events WHERE sequence>?1 ORDER BY sequence LIMIT ?2")?;
    let rows=stmt.query_map(params![after,limit],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,String>(1)?)))?;
    rows.map(|row| { let (sequence,raw)=row?; let mut event:WatchEvent=serde_json::from_str(&raw)?; event.sequence=sequence; Ok(event) }).collect()
}
/// One journal row per native event: a wake coalesces the rows it claims, so
/// every summary and link stays readable through `noli_forge_read_v1 watch`.
fn insert_native(tx:&rusqlite::Transaction<'_>,watch:&WatchRecord,native:NativeWatchEvent,now:i64)->Result<()> {
    let event=WatchEvent {sequence:0,watch_id:watch.id.clone(),attempt_id:watch.attempt_id.clone(),thread_id:watch.thread_id.clone(),target:watch.target.clone(),event_class:native.class,author_role:AuthorRole::System,count:1,observed_ms:now,native:Some(noli_ui_api::NativeWatchDetail {summary:native.summary,link:native.link,needs_action:native.needs_action})};
    tx.prepare_cached("INSERT INTO task_watch_events(watch_id,revision,event_key,event_json,thread_id,observed_ms,wake_state) VALUES(?1,?2,?3,?4,?5,?6,'pending')")?.execute(params![watch.id,watch.revision,native.key,serde_json::to_string(&event)?,watch.thread_id,now])?;
    Ok(())
}
/// Keeps a watch's latest native rows. Pending rows and rows of a wake still
/// in flight stay; delivered and superseded rows beyond the bound go. The
/// pre-existing consumer journal (non-native rows) is never pruned.
fn compact_native(tx:&rusqlite::Transaction<'_>,watch:&str)->Result<()> {
    tx.prepare_cached("DELETE FROM task_watch_events WHERE watch_id=?1 AND sequence IN (SELECT sequence FROM task_watch_events WHERE watch_id=?1 ORDER BY sequence DESC LIMIT -1 OFFSET ?2) AND wake_state<>'pending' AND (wake_state<>'claimed' OR NOT EXISTS(SELECT 1 FROM task_watch_wakes w WHERE w.wake_id=task_watch_events.wake_id AND w.state='claimed')) AND json_extract(event_json,'$.native') IS NOT NULL")?.execute(params![watch,NATIVE_EVENTS_PER_WATCH])?;
    Ok(())
}

/// Snapshot owner calls this in the transaction that inserted the immutable change.
/// The source row is the authority; callers cannot fabricate a lifecycle wake.
pub(crate) fn snapshot_notice_in(tx:&rusqlite::Transaction<'_>,notice:&noli_ui_api::TaskSnapshotNotice)->Result<()> {
    let raw:String=tx.prepare_cached("SELECT record_json FROM task_snapshot_changes WHERE attempt_id=?1 AND sequence=?2")?.query_row(params![notice.attempt_id.as_str(),notice.sequence],|r|r.get(0))?;
    let change:noli_ui_api::TaskSnapshotChange=serde_json::from_str(&raw)?;
    if &change.notice!=notice {return Err(invalid("Snapshot notice differs from its committed change."));}
    let records:Vec<String>={let mut stmt=tx.prepare_cached("SELECT record_json FROM task_watches WHERE attempt_id=?1 AND state IN ('active','offline')")?;let rows=stmt.query_map([notice.attempt_id.as_str()],|r|r.get(0))?;rows.collect::<std::result::Result<_,_>>()?};
    for raw in records {
        let watch:WatchRecord=serde_json::from_str(&raw)?;
        if !matches!(watch.target,WatchTarget::Issue{..}) || watch.thread_id.as_deref()!=Some(notice.thread_id.as_str()) {continue;}
        for lifecycle in &notice.lifecycle {
            let event_class=match lifecycle {
                noli_ui_api::TaskSnapshotLifecycle::Changed=>EventClass::IssueContent,
                noli_ui_api::TaskSnapshotLifecycle::Closed=>EventClass::IssueClosed,
                noli_ui_api::TaskSnapshotLifecycle::Reopened=>EventClass::IssueReopened,
                noli_ui_api::TaskSnapshotLifecycle::Transferred=>EventClass::IssueTransferred,
                noli_ui_api::TaskSnapshotLifecycle::Unavailable=>EventClass::IssueUnavailable,
                noli_ui_api::TaskSnapshotLifecycle::PermissionLost=>EventClass::IssuePermissionLost,
                noli_ui_api::TaskSnapshotLifecycle::Restored=>EventClass::IssueRestored,
            };
            let key=format!("snapshot:{}:{}",notice.sequence,serde_json::to_string(lifecycle)?);
            let event=WatchEvent {sequence:0,watch_id:watch.id.clone(),attempt_id:watch.attempt_id.clone(),thread_id:watch.thread_id.clone(),target:watch.target.clone(),event_class,author_role:AuthorRole::System,count:1,observed_ms:change.observed_ms,native:None};
            tx.prepare_cached("INSERT OR IGNORE INTO task_watch_events(watch_id,revision,event_key,event_json,thread_id,observed_ms) VALUES(?1,0,?2,?3,?4,?5)")?.execute(params![watch.id,key,serde_json::to_string(&event)?,watch.thread_id,change.observed_ms])?;
        }
    }
    Ok(())
}
impl Core {
    pub fn task_watch_agent_install(&self,owner:&WatchOwner,mut target:WatchTarget,until:WatchUntil,now:i64)->Result<WatchRecord> {
        if owner.thread_id.is_none() || owner.attempt_id.is_some() || !matches!(target,WatchTarget::Review{..}|WatchTarget::Ci{..}|WatchTarget::GitRef{..}) {return Err(invalid("Agent watches require a thread-owned review or CI target."));}
        if until==WatchUntil::Ready && !matches!(target,WatchTarget::Review{..}) {return Err(invalid("CI-only watches cannot wait until ready."));}
        // Agent policy always covers the complete review, independent of a
        // caller's class selection, so thread + review has one install key.
        if let WatchTarget::Review {classes,..}=&mut target {*classes=vec![noli_ui_api::ReviewWatchClass::Review,noli_ui_api::ReviewWatchClass::Comment,noli_ui_api::ReviewWatchClass::Checks,noli_ui_api::ReviewWatchClass::Conflict];}
        let installed=self.task_watch_install_owned(owner,target,now)?;
        let mut conn=self.conn();let tx=conn.transaction()?;
        let mut record=load(&tx,&installed.id)?.ok_or_else(||invalid("Watch disappeared."))?;
        let revision=record.revision;
        // A watch that ended (met, merged, closed, CI failed, stopped, paused or
        // failed) waits again from its retained cursor: events already
        // delivered are not replayed, and the next head is observed afresh.
        let rearm=matches!(record.state,WatchState::Cancelled|WatchState::Failed|WatchState::Paused|WatchState::Terminal);
        if record.agent_until!=Some(until) || rearm {
            record.agent_until=Some(until);record.revision+=1;record.authority_generation+=1;
            record.checks_stability=0;record.previous_checks_digest=None;record.due_ms=now;
            if rearm {record.state=WatchState::Active;record.outcome=None;record.failures=0;}
            save(&tx,&record,revision)?;
        }
        tx.commit()?;Ok(record)
    }
    /// Retention: finished agent watches and their events are deleted
    /// `AGENT_WATCH_RETENTION_MS` after their last scheduled poll, oldest
    /// first, at most `AGENT_RETIRE_BATCH` per sweep. Returns the threads
    /// whose watch lists changed.
    pub fn task_watch_retire_agents(&self,now:i64)->Result<Vec<String>> {
        let cutoff=now.saturating_sub(AGENT_WATCH_RETENTION_MS);
        let mut conn=self.conn();let tx=conn.transaction()?;
        let retired:Vec<(String,Option<String>)>={
            let mut stmt=tx.prepare_cached("SELECT watch_id,thread_id FROM task_watches WHERE state IN ('terminal','cancelled','failed','paused') AND json_extract(record_json,'$.agent_until') IS NOT NULL AND due_ms<?1 ORDER BY due_ms LIMIT ?2")?;
            let rows=stmt.query_map(params![cutoff,AGENT_RETIRE_BATCH],|row|Ok((row.get(0)?,row.get(1)?)))?;
            rows.collect::<std::result::Result<_,_>>()?
        };
        for (watch,_) in &retired {
            tx.prepare_cached("DELETE FROM task_watch_events WHERE watch_id=?1")?.execute([watch])?;
            tx.prepare_cached("DELETE FROM task_watches WHERE watch_id=?1")?.execute([watch])?;
        }
        tx.commit()?;
        let mut threads:Vec<String>=retired.into_iter().filter_map(|(_,thread)|thread).collect();
        threads.sort_unstable();threads.dedup();Ok(threads)
    }
    /// When the oldest finished agent watch is due for retirement.
    pub fn task_watch_next_retirement_ms(&self)->Result<Option<i64>> {
        let oldest:Option<i64>=self.read()?.prepare_cached("SELECT min(due_ms) FROM task_watches WHERE state IN ('terminal','cancelled','failed','paused') AND json_extract(record_json,'$.agent_until') IS NOT NULL")?.query_row([],|row|row.get(0))?;
        Ok(oldest.map(|due|due.saturating_add(AGENT_WATCH_RETENTION_MS)))
    }
    pub fn task_watch_events_for(&self,watch_id:&str)->Result<Vec<WatchEvent>> {
        let conn=self.read()?;
        let mut stmt=conn.prepare_cached("SELECT sequence,event_json FROM task_watch_events WHERE watch_id=?1 ORDER BY sequence DESC LIMIT ?2")?;
        let rows=stmt.query_map(params![watch_id,NATIVE_EVENTS_PER_WATCH],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,String>(1)?)))?;
        let mut events=rows.map(|row|{let (sequence,raw)=row?;let mut event:WatchEvent=serde_json::from_str(&raw)?;event.sequence=sequence;Ok(event)}).collect::<Result<Vec<_>>>()?;
        events.reverse();Ok(events)
    }
    /// At most `AGENT_LIST_LIMIT` watches: active and offline first, then finished ones.
    pub fn task_watch_agent_list(&self,thread:&str)->Result<Vec<WatchRecord>> {
        let conn=self.read()?;
        let mut records=Vec::new();
        for sql in ["SELECT record_json FROM task_watches WHERE thread_id=?1 AND json_extract(record_json,'$.agent_until') IS NOT NULL AND state IN ('active','offline') ORDER BY watch_id LIMIT ?2",
            "SELECT record_json FROM task_watches WHERE thread_id=?1 AND json_extract(record_json,'$.agent_until') IS NOT NULL AND state NOT IN ('active','offline') ORDER BY watch_id LIMIT ?2"] {
            let remaining=AGENT_LIST_LIMIT.saturating_sub(u32::try_from(records.len()).unwrap_or(AGENT_LIST_LIMIT));
            if remaining==0 {break;}
            let mut stmt=conn.prepare_cached(sql)?;
            let rows=stmt.query_map(params![thread,remaining],|row|row.get::<_,String>(0))?;
            for row in rows {records.push(serde_json::from_str(&row?)?);}
        }
        Ok(records)
    }
    pub fn task_watch_agent_active(&self,thread:&str)->Result<bool> {
        Ok(self.read()?.query_row("SELECT EXISTS(SELECT 1 FROM task_watches WHERE thread_id=?1 AND state IN ('active','offline') AND json_extract(record_json,'$.agent_until') IS NOT NULL)",[thread],|row|row.get(0))?)
    }
    /// Startup: threads that report Waiting because an agent watch is active.
    pub fn task_watch_agent_waiting_threads(&self)->Result<Vec<String>> {
        let conn=self.read()?;
        let mut stmt=conn.prepare_cached("SELECT DISTINCT thread_id FROM task_watches WHERE json_extract(record_json,'$.agent_until') IS NOT NULL AND state IN ('active','offline')")?;
        let rows=stmt.query_map([],|row|row.get::<_,String>(0))?;
        rows.map(|row|Ok(row?)).collect()
    }
    /// Provider delta and policy commit under one revision fence; no provider bodies.
    /// An unchanged observation moves only the next due time and publishes nothing.
    pub fn task_watch_observe_native(&self,expected:&WatchRecord,observation:NativeWatchObservation,now:i64)->Result<bool> {
        if observation.events.len()>128 || observation.checks_digest.is_empty() || observation.checks_digest.len()>128 || serde_json::to_vec(&observation.cursor)?.len()>262_144
            || observation.pipeline_link.as_ref().is_some_and(|link|link.len()>2048 || !(link.starts_with("https://") || link.starts_with("http://")) || link.chars().any(char::is_control))
            || observation.events.iter().any(|event|event.key.is_empty() || event.key.len()>256 || event.key.starts_with(FINAL_EVENT) || event.summary.len()>1024 || event.summary.contains(['\n','\r']) || event.link.as_ref().is_some_and(|link|link.len()>2048 || !(link.starts_with("https://") || link.starts_with("http://")))) {return Err(invalid("Invalid bounded native observation."));}
        let mut conn=self.conn();let tx=conn.transaction()?;
        let Some(mut current)=load(&tx,&expected.id)? else {return Ok(false)};
        if current.revision!=expected.revision || current.context!=expected.context || !matches!(current.state,WatchState::Active|WatchState::Offline) {return Ok(false)}
        let Some(until)=current.agent_until else {return Err(invalid("Native observations require an agent watch."))};
        let stability=if observation.green {if current.previous_checks_digest.as_ref()==Some(&observation.checks_digest) {current.checks_stability.saturating_add(1).min(2)}else{1}}else{0};
        let stable_green=observation.green && stability>=2;
        let ci_only=matches!(current.target,WatchTarget::Ci{..}|WatchTarget::GitRef{..});
        let pipeline=until==WatchUntil::PipelineSuccess;
        let ci_failed=if pipeline {observation.pipeline_failed}else{ci_only && observation.events.iter().any(|event|event.class==EventClass::CiState && event.needs_action)};
        let mut events=observation.events;
        // Blockers are provider events that fire once per head on entering the
        // blocked state (the provider cursor tracks them). State that already
        // existed when the watch was armed is reported, never the change an
        // any-change watch waits for.
        let changed=current.initialized && !events.is_empty();
        let outcome=if ci_failed {Some(WatchOutcome::Failed)}else if !ci_only && !pipeline && observation.merged {Some(WatchOutcome::Merged)}else if !ci_only && !pipeline && observation.closed {Some(WatchOutcome::Closed)}else if match until {WatchUntil::Green|WatchUntil::PipelineSuccess=>stable_green,WatchUntil::Ready=>stable_green && observation.unresolved_threads==0 && !observation.behind && !observation.dirty,WatchUntil::AnyChange=>changed} {Some(WatchOutcome::Met)}else{None};
        if let Some(outcome)=outcome {
            let summary=match outcome {
                WatchOutcome::Met=>match until {
                    WatchUntil::PipelineSuccess=>"Pipeline succeeded",
                    WatchUntil::Ready=>"Required checks passed; review ready",
                    WatchUntil::Green if ci_only=>"CI checks passed",
                    WatchUntil::Green=>"Required checks passed",
                    WatchUntil::AnyChange=>"Watch target changed",
                },
                WatchOutcome::Merged=>"Review merged",
                WatchOutcome::Closed=>"Review closed without merging",
                WatchOutcome::Failed if pipeline=>"Pipeline did not succeed",
                WatchOutcome::Failed=>"CI failed",
            };
            events.push(NativeWatchEvent {key:format!("{FINAL_EVENT}terminal"),class:if pipeline {EventClass::CiState}else{EventClass::ReviewState},summary:summary.into(),link:observation.pipeline_link.or_else(||events.iter().rev().find_map(|event|event.link.clone())),needs_action:true});
        }
        let old=current.clone();
        current.frontier.clear();
        current.native_cursor=observation.cursor;current.previous_checks_digest=Some(observation.checks_digest);current.checks_stability=stability;current.initialized=true;current.failures=0;
        current.state=if outcome.is_some() {WatchState::Terminal}else{WatchState::Active};current.outcome=outcome;
        if current==old && events.is_empty() {
            let due=now.saturating_add(AGENT_POLL_MS+jitter(&current.id,current.revision));
            let moved=tx.prepare_cached("UPDATE task_watches SET due_ms=?1,record_json=json_set(record_json,'$.due_ms',?1) WHERE watch_id=?2 AND revision=?3")?.execute(params![due,current.id,current.revision])?==1;
            tx.commit()?;return Ok(moved);
        }
        current.revision+=1;
        if current.state!=old.state {current.authority_generation+=1;}
        current.due_ms=now.saturating_add(AGENT_POLL_MS+jitter(&current.id,current.revision));
        for native in events {insert_native(&tx,&current,native,now)?;}
        compact_native(&tx,&current.id)?;
        if !save(&tx,&current,expected.revision)? {return Ok(false)}
        tx.commit()?;Ok(true)
    }
    pub fn task_watch_event_head(&self)->Result<i64> {
        Ok(self.read()?.query_row("SELECT coalesce(max(sequence),0) FROM task_watch_events",[],|r|r.get(0))?)
    }
    /// Native prompt identity/state survives a complete turn between poll ticks.
    /// No summary, dispatcher or global journal revision participates.
    pub fn task_watch_latest_prompt(&self,thread:&crate::ThreadId)->Result<Option<(noli_protocol::TurnId,String)>> {
        Ok(self.read()?.prepare_cached("SELECT t.id,t.state FROM turns t JOIN threads th ON th.id=t.thread_id WHERE t.thread_id=?1 AND th.deleted_ms IS NULL AND t.delivery='prompt' ORDER BY t.created_ms DESC,t.rowid DESC LIMIT 1")?
            .query_row([thread.as_str()],|row|Ok((noli_protocol::TurnId::new(row.get::<_,String>(0)?),row.get(1)?))).optional()?)
    }
    pub fn task_watch_allowlist(&self,project:&str)->Result<Vec<String>> {
        let raw:Option<String>=self.read()?.prepare_cached("SELECT users_json FROM task_watch_allowlist WHERE project_id=?1")?.query_row([project],|r|r.get(0)).optional()?;
        raw.map(|value|serde_json::from_str(&value).map_err(CoreError::from)).transpose().map(Option::unwrap_or_default)
    }
    pub fn task_watch_set_allowlist(&self,project:&str,users:&[String])->Result<()> {
        if users.len()>100 || users.iter().any(|id|id.is_empty()||id.len()>40||id.starts_with('0')||!id.bytes().all(|b|b.is_ascii_digit())) {return Err(invalid("Allowlist requires at most100 native numeric user IDs."));}
        let mut users=users.to_vec();users.sort_unstable();users.dedup();
        let mut conn=self.conn();let tx=conn.transaction()?;
        tx.execute("INSERT INTO task_watch_allowlist(project_id,users_json) VALUES(?1,?2) ON CONFLICT(project_id) DO UPDATE SET users_json=excluded.users_json",params![project,serde_json::to_string(&users)?])?;
        // Revocation fences in-flight role observations and invalidates pending comment wakes.
        let records:Vec<String>={let mut stmt=tx.prepare_cached("SELECT record_json FROM task_watches WHERE json_extract(record_json,'$.project_id')=?1")?;let rows=stmt.query_map([project],|r|r.get(0))?;rows.collect::<std::result::Result<_,_>>()?};
        for raw in records {let mut record:WatchRecord=serde_json::from_str(&raw)?;let revision=record.revision;record.revision+=1;save(&tx,&record,revision)?;tx.execute("UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'",[record.id])?;}
        tx.commit()?;Ok(())
    }
    /// Installation is idempotent across saga replay. A cancelled watch never silently rearms.
    pub fn task_watch_install(&self, association: &TaskAssociation, target: WatchTarget, context:&ForgeCacheContext, now: i64) -> Result<WatchRecord> {
        association.issue.validate_for(context).map_err(invalid)?;
        self.task_watch_install_owned(&WatchOwner {attempt_id:Some(association.attempt_id.clone()),thread_id:Some(association.thread_id.clone()),project_id:association.project_id.clone(),context:context.clone()},target,now)
    }
    pub fn task_watch_install_owned(&self,owner:&WatchOwner,target:WatchTarget,now:i64)->Result<WatchRecord> {
        self.install_watch(owner,target,WatchState::Active,now).map(|(record,_)|record)
    }
    /// A UI install commits a `validating` watch, which nothing polls or wakes,
    /// and validates its source after the commit. `inserted` is false when the
    /// owner already had this target: that watch is returned as stored.
    pub fn task_watch_install_validating(&self,owner:&WatchOwner,target:WatchTarget,now:i64)->Result<(WatchRecord,bool)> {
        self.install_watch(owner,target,WatchState::Validating,now)
    }
    fn install_watch(&self,owner:&WatchOwner,mut target:WatchTarget,state:WatchState,now:i64)->Result<(WatchRecord,bool)> {
        if let WatchTarget::Review {classes,..}=&mut target {
            if classes.is_empty() || classes.len()>4 {return Err(invalid("Select at least one unique review watch class."));}
            classes.sort_by_key(|class|match class {noli_ui_api::ReviewWatchClass::Review=>0,noli_ui_api::ReviewWatchClass::Comment=>1,noli_ui_api::ReviewWatchClass::Checks=>2,noli_ui_api::ReviewWatchClass::Conflict=>3});
            if classes.windows(2).any(|pair|pair[0]==pair[1]) {return Err(invalid("Review watch classes must be unique."));}
        }
        if let WatchTarget::Issue{handle}|WatchTarget::Ci{handle}|WatchTarget::Review{handle,..}=&target {handle.validate_for(&owner.context).map_err(invalid)?;}
        if let WatchTarget::GitRef {repository,git_ref}=&target {
            if repository!=&owner.context.repository || owner.thread_id.is_none() || git_ref.is_empty() || git_ref.len()>1024 || git_ref.chars().any(char::is_control) {return Err(invalid("CI ref watches require a bounded ref in the selected repository."));}
        }
        if let WatchTarget::Backlog {repository,query}=&target {
            query.validate().map_err(invalid)?;
            if repository!=&owner.context.repository || owner.thread_id.is_some() {return Err(invalid("Backlog watches require a repository-only owner."));}
        }
        if let WatchTarget::Attempt{attempt_id}=&target {if Some(attempt_id)!=owner.attempt_id.as_ref() {return Err(invalid("Attempt watches must belong to their association."));}}
        let key=target_key(&target)?;
        let owner_key=serde_json::to_string(&(&owner.project_id,&owner.thread_id,&owner.attempt_id,&owner.context))?;
        let mut conn=self.conn();let tx=conn.transaction()?;
        let existing:Option<String>=tx.query_row("SELECT watch_id FROM task_watches WHERE owner_key=?1 AND target_key=?2",params![owner_key,key],|r|r.get(0)).optional()?;
        if let Some(id)=existing {
            let record=load(&tx,&id)?.ok_or_else(||invalid("Watch disappeared."))?;
            if record.attempt_id!=owner.attempt_id || record.context!=owner.context {return Err(invalid("Watcher owner or authorization changed."));}
            // Its install or Resume may still roll it back, so it is never handed out.
            if record.state==WatchState::Validating {return Err(changed("Another request is validating this watch. Try again."));}
            return Ok((record,false));
        }
        let record=WatchRecord {id:uuid::Uuid::new_v4().to_string(),attempt_id:owner.attempt_id.clone(),thread_id:owner.thread_id.clone(),project_id:owner.project_id.clone(),target,context:owner.context.clone(),revision:1,authority_generation:1,state,due_ms:now,failures:0,initialized:false,frontier:BTreeMap::new(),validating_from:None,agent_until:None,outcome:None,native_cursor:serde_json::Value::Null,previous_checks_digest:None,checks_stability:0};
        tx.execute("INSERT INTO task_watches(watch_id,attempt_id,thread_id,owner_key,target_key,record_json,revision,state,due_ms) VALUES(?1,?2,?3,?4,?5,?6,1,?7,?8)",params![record.id,record.attempt_id.as_ref().map(TaskAttemptId::as_str),record.thread_id,owner_key,key,serde_json::to_string(&record)?,state.name(),now])?;
        if let Some(attempt)=record.attempt_id.as_ref() && matches!(record.target,WatchTarget::Issue{..}) {
            let mut stmt=tx.prepare_cached("SELECT record_json FROM task_snapshot_changes WHERE attempt_id=?1 ORDER BY sequence")?;
            let mut rows=stmt.query([attempt.as_str()])?;
            while let Some(row)=rows.next()? {let raw:String=row.get(0)?;let change:noli_ui_api::TaskSnapshotChange=serde_json::from_str(&raw)?;snapshot_notice_in(&tx,&change.notice)?;}
        }
        tx.commit()?;Ok((record,true))
    }
    pub fn task_watch(&self,id:&str)->Result<Option<WatchRecord>> { load(&*self.read()?,id) }
    pub fn task_watch_review_for_attempt(&self,thread:&str,attempt:&TaskAttemptId,handle:&noli_ui_api::ForgeResourceHandle)->Result<Option<WatchRecord>> {
        let conn=self.read()?;let mut query=conn.prepare_cached("SELECT record_json FROM task_watches WHERE thread_id=?1 AND attempt_id=?2 ORDER BY watch_id")?;
        let rows=query.query_map(params![thread,attempt.as_str()],|row|row.get::<_,String>(0))?;
        for raw in rows {
            let watch:WatchRecord=serde_json::from_str(&raw?)?;
            if matches!(&watch.target,WatchTarget::Review{handle:existing,..} if existing.same_resource(handle)) {return Ok(Some(watch))}
        }
        Ok(None)
    }
    /// Only a committed canonical snapshot can move an existing issue watch.
    pub fn task_watch_follow_snapshot(&self,expected:&WatchRecord)->Result<Option<WatchRecord>> {
        let Some(attempt)=expected.attempt_id.as_ref() else {return Ok(None)};
        if !matches!(expected.target,WatchTarget::Issue{..}) {return Ok(None)}
        let mut conn=self.conn();let tx=conn.transaction()?;
        let Some(mut current)=load(&tx,&expected.id)? else {return Ok(None)};
        if current.authority_generation!=expected.authority_generation || !matches!(current.state,WatchState::Active|WatchState::Offline) {return Ok(None)}
        let raw:String=tx.query_row("SELECT status_json FROM task_snapshot_heads WHERE attempt_id=?1",[attempt.as_str()],|row|row.get(0))?;
        let status:noli_ui_api::TaskSnapshotStatus=serde_json::from_str(&raw)?;
        let raw:String=tx.query_row("SELECT record_json FROM task_issue_snapshots WHERE attempt_id=?1 AND sequence=?2",params![attempt.as_str(),status.snapshot_sequence],|row|row.get(0))?;
        let snapshot:noli_ui_api::TaskIssueSnapshot=serde_json::from_str(&raw)?;
        if status.context.account!=current.context.account || status.context.repository.origin!=current.context.repository.origin {return Err(invalid("A watch cannot change its acting account or forge origin."));}
        let target=WatchTarget::Issue {handle:snapshot.issue};
        if current.context!=status.context || current.target!=target {
            let revision=current.revision;
            current.revision+=1;current.authority_generation+=1;current.context=status.context;current.target=target;current.frontier.clear();current.initialized=false;
            let owner_key=serde_json::to_string(&(&current.project_id,&current.thread_id,&current.attempt_id,&current.context))?;
            tx.execute("UPDATE task_watches SET owner_key=?2,target_key=?3 WHERE watch_id=?1",params![current.id,owner_key,target_key(&current.target)?])?;
            if !save(&tx,&current,revision)? {return Ok(None)}
        }
        tx.commit()?;Ok(Some(current))
    }
    pub fn task_watches_due(&self,now:i64)->Result<Vec<WatchRecord>> {
        let conn=self.read()?;let mut stmt=conn.prepare_cached("SELECT record_json FROM task_watches WHERE state IN ('active','offline') AND due_ms<=?1 ORDER BY due_ms,watch_id LIMIT 50")?;
        let rows=stmt.query_map([now],|r|r.get::<_,String>(0))?;
        rows.map(|r|Ok(serde_json::from_str(&r?)?)).collect()
    }
    /// Revision fences cancelled work and stale responses. Frontier and events commit together.
    pub fn task_watch_observe(&self, expected:&WatchRecord, facts:Vec<WatchFact>, terminal:bool, now:i64)->Result<bool> {
        if facts.len()>MAX_FACTS || facts.iter().any(|f|!digest(&f.key)||!digest(&f.digest)||f.count==0) { return Err(invalid("Invalid bounded watch observation.")); }
        let frontier:BTreeMap<_,_>=facts.into_iter().map(|f|(f.key.clone(),f)).collect();
        let mut conn=self.conn();let tx=conn.transaction()?;
        let Some(mut current)=load(&tx,&expected.id)? else {return Ok(false)};
        if current.revision!=expected.revision || current.context!=expected.context || !matches!(current.state,WatchState::Active|WatchState::Offline) { return Ok(false); }
        // Permission evidence belongs to this complete observation. Retained consumer
        // history stays immutable, but a revoked/deleted comment cannot wake a model
        // later from an older pending observation.
        for (key,old) in &current.frontier {
            if old.class==EventClass::Comment && matches!(old.role,AuthorRole::VerifiedWriter|AuthorRole::Allowlisted)
                && frontier.get(key).is_none_or(|fact|!matches!(fact.role,AuthorRole::VerifiedWriter|AuthorRole::Allowlisted)) {
                tx.prepare_cached("UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND event_key=?2 AND wake_state='pending'")?.execute(params![current.id,key])?;
            }
        }
        current.revision+=1;
        // Consumer-only observations close the admission/install gap, including
        // a native turn that completes before the attempt's first poll.
        if current.initialized || current.thread_id.is_none() || matches!(current.target,WatchTarget::Attempt{..}) {
            for fact in frontier.values() {
                if current.frontier.get(&fact.key).is_some_and(|old|old.digest==fact.digest) { continue; }
                if !fact.actionable || (matches!(fact.class,EventClass::Comment|EventClass::ReviewState) && !matches!(fact.role,AuthorRole::VerifiedWriter|AuthorRole::Allowlisted)) {continue;}
                let event=WatchEvent {sequence:0,watch_id:current.id.clone(),attempt_id:current.attempt_id.clone(),thread_id:current.thread_id.clone(),target:current.target.clone(),event_class:fact.class,author_role:fact.role,count:fact.count,observed_ms:now,native:None};
                // Local execution transitions feed domain consumers, never wake their own producer.
                let wake_state=if current.thread_id.is_some() && !matches!(current.target,WatchTarget::Attempt{..}) {"pending"}else{"cancelled"};
                tx.prepare_cached("INSERT INTO task_watch_events(watch_id,revision,event_key,event_json,thread_id,observed_ms,wake_state) VALUES(?1,?2,?3,?4,?5,?6,?7)")?.execute(params![current.id,current.revision,fact.key,serde_json::to_string(&event)?,current.thread_id,now,wake_state])?;
            }
        }
        current.frontier=frontier; current.initialized=true; current.failures=0;
        let state=if terminal {WatchState::Terminal}else{WatchState::Active};
        if current.state!=state {current.authority_generation+=1;}
        current.state=state;
        if terminal {tx.prepare_cached("UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'")?.execute([&current.id])?;}
        current.due_ms=now.saturating_add(60_000+jitter(&current.id,current.revision));
        if !save(&tx,&current,expected.revision)? {return Ok(false)} tx.commit()?;Ok(true)
    }
    /// Provider scheduler owns Retry-After. The persisted retry deadline never precedes it.
    /// An agent watch that pauses or fails tells its agent: the watch ends, so a
    /// final needs-action event is journaled and its pending events still wake.
    pub fn task_watch_failure(&self, expected:&WatchRecord, state:WatchState, retry_after_ms:Option<i64>, reason:&str, now:i64)->Result<bool> {
        if !matches!(state,WatchState::Offline|WatchState::Paused|WatchState::Failed) {return Err(invalid("Invalid watch failure state."));}
        let mut record=expected.clone(); record.revision+=1;record.failures=record.failures.saturating_add(1);
        if record.state!=state {record.authority_generation+=1;}
        record.state=state;
        let delay=60_000i64.saturating_mul(1i64<<record.failures.min(6));
        record.due_ms=now.saturating_add(delay+jitter(&record.id,record.revision)).max(retry_after_ms.unwrap_or(now));
        let mut conn=self.conn();let tx=conn.transaction()?;
        if !save(&tx,&record,expected.revision)? {return Ok(false);}
        let ended=matches!(state,WatchState::Paused|WatchState::Failed);
        if ended && record.agent_until.is_some() && record.thread_id.is_some() {
            let verb=if state==WatchState::Paused {"paused"}else{"failed"};
            let reason:String=reason.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(240).collect();
            insert_native(&tx,&record,NativeWatchEvent {key:format!("{FINAL_EVENT}{verb}"),class:if matches!(record.target,WatchTarget::Ci{..}|WatchTarget::GitRef{..}) {EventClass::CiState}else{EventClass::ReviewState},
                summary:format!("Watch {verb}: {reason}. Fix this, then start the watch again."),link:None,needs_action:true},now)?;
        } else if ended {
            tx.prepare_cached("UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'")?.execute([&record.id])?;
        }
        tx.commit()?;Ok(true)
    }
    pub fn task_watch_remove(&self,id:&str)->Result<()> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        if let Some(mut record)=load(&tx,id)? { let revision=record.revision;record.revision+=1;record.authority_generation+=1;record.state=WatchState::Cancelled;save(&tx,&record,revision)?;
            tx.execute("UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'",[id])?; }
        tx.commit()?;Ok(())
    }
    pub fn task_watches_remove_attempt(&self,attempt_id:&TaskAttemptId)->Result<()> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        let records:Vec<String>={
            let mut stmt=tx.prepare_cached("SELECT record_json FROM task_watches WHERE attempt_id=?1")?;
            let rows=stmt.query_map([attempt_id.as_str()],|r|r.get(0))?;
            rows.collect::<std::result::Result<_,_>>()?
        };
        for raw in records {
            let mut record:WatchRecord=serde_json::from_str(&raw)?;
            let revision=record.revision;record.revision+=1;record.authority_generation+=1;record.state=WatchState::Cancelled;
            save(&tx,&record,revision)?;
            tx.prepare_cached("UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'")?.execute([&record.id])?;
        }
        tx.commit()?;Ok(())
    }
    /// Called with the thread supervisor action lock held and all live guards checked.
    /// Persist the claim before native admission. A crash leaves uncertainty, never a replay.
    pub fn task_watch_claim_wake(&self,thread:&str,now:i64)->Result<Option<WatchWake>> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        let first:Option<i64>=tx.prepare_cached("SELECT min(observed_ms) FROM task_watch_events WHERE thread_id=?1 AND wake_state='pending'")?.query_row([thread],|r|r.get(0))?;
        if first.is_none_or(|first|now.saturating_sub(first)<COALESCE_MS) {return Ok(None);}
        let hour=now.saturating_sub(3_600_000);
        let count:i64=tx.prepare_cached("SELECT count(*) FROM task_watch_wakes WHERE thread_id=?1 AND claimed_ms>?2")?.query_row(params![thread,hour],|r|r.get(0))?;
        let urgent:bool=tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM task_watch_events WHERE thread_id=?1 AND wake_state='pending' AND json_extract(event_json,'$.native.needs_action')=1)")?.query_row([thread],|row|row.get(0))?;
        if count>=WAKES_PER_HOUR && !urgent {
            tx.execute("UPDATE task_watch_events SET wake_state='attention' WHERE thread_id=?1 AND wake_state='pending'",[thread])?;
            tx.commit()?;return Ok(None);
        }
        if count>=WAKES_PER_HOUR {
            // Needs-action wakes have their own budget; a final outcome always wakes.
            let (urgent_count,oldest):(i64,Option<i64>)=tx.prepare_cached("SELECT count(*),min(claimed_ms) FROM task_watch_wakes WHERE thread_id=?1 AND claimed_ms>?2 AND urgent=1")?.query_row(params![thread,hour],|r|Ok((r.get(0)?,r.get(1)?)))?;
            let last:bool=tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM task_watch_events WHERE thread_id=?1 AND wake_state='pending' AND event_key LIKE 'policy:%')")?.query_row([thread],|row|row.get(0))?;
            if urgent_count>=URGENT_WAKES_PER_HOUR && !last {
                // Over budget: ordinary events need attention as above. Needs-action
                // events stay pending, coalesced into the wake that the budget next
                // permits; their `observed_ms` column (not the event) is deferred
                // so no sweep revisits this thread before then.
                let eligible=oldest.unwrap_or(now).saturating_add(3_600_000).saturating_sub(COALESCE_MS);
                tx.execute("UPDATE task_watch_events SET wake_state='attention' WHERE thread_id=?1 AND wake_state='pending' AND coalesce(json_extract(event_json,'$.native.needs_action'),0)<>1",[thread])?;
                tx.execute("UPDATE task_watch_events SET observed_ms=max(observed_ms,?2) WHERE thread_id=?1 AND wake_state='pending'",params![thread,eligible])?;
                tx.commit()?;return Ok(None);
            }
        }
        let mut events=Vec::new();
        {
            let mut stmt=tx.prepare_cached("SELECT sequence,event_json FROM task_watch_events WHERE thread_id=?1 AND wake_state='pending' ORDER BY sequence LIMIT 128")?;
            let rows=stmt.query_map([thread],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?;
            for row in rows {let (sequence,raw)=row?;let mut event:WatchEvent=serde_json::from_str(&raw)?;event.sequence=sequence;events.push(event);}
        }
        let Some(last)=events.last().map(|event|event.sequence) else {return Ok(None)};
        let id=uuid::Uuid::new_v4().to_string();
        tx.execute("INSERT INTO task_watch_wakes(wake_id,thread_id,claimed_ms,last_sequence,state,urgent) VALUES(?1,?2,?3,?4,'claimed',?5)",params![id,thread,now,last,urgent])?;
        // Retention: only the last hour feeds the budget. Finished wakes
        // past WAKE_RETENTION_MS are never read again; `task_watch_wake_budget`
        // bounds this delete to the thread's expired rows.
        tx.prepare_cached("DELETE FROM task_watch_wakes WHERE thread_id=?1 AND claimed_ms<?2 AND state<>'claimed'")?
            .execute(params![thread,now.saturating_sub(WAKE_RETENTION_MS)])?;
        tx.execute("UPDATE task_watch_events SET wake_state='claimed',wake_id=?3 WHERE thread_id=?1 AND wake_state='pending' AND sequence<=?2",params![thread,last,id])?;
        tx.execute("UPDATE task_watch_events SET wake_state='attention' WHERE thread_id=?1 AND wake_state='pending' AND json_extract(event_json,'$.native') IS NULL",[thread])?;
        tx.commit()?;Ok(Some(WatchWake {id,thread_id:thread.into(),events}))
    }
    pub fn task_watch_finish_wake(&self,id:&str,sent:bool)->Result<()> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        tx.execute("UPDATE task_watch_wakes SET state=?1 WHERE wake_id=?2 AND state='claimed'",params![if sent {"sent"}else{"unknown"},id])?;
        if !sent {tx.execute("UPDATE task_watch_events SET wake_state='attention' WHERE wake_id=?1 AND wake_state='claimed'",[id])?;}
        tx.commit()?;Ok(())
    }
    pub fn task_watch_recover_wakes(&self)->Result<()> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        tx.execute("UPDATE task_watch_events SET wake_state='attention' WHERE wake_id IN (SELECT wake_id FROM task_watch_wakes WHERE state='claimed')",[])?;
        tx.execute("UPDATE task_watch_wakes SET state='unknown' WHERE state='claimed'",[])?;
        tx.commit()?;Ok(())
    }
    /// Read-only candidate page. Keep the last ID as the next cursor even when
    /// its owner cannot wake yet; those events stay pending for a later sweep.
    pub fn task_watch_pending_threads(&self,now:i64,after:Option<&str>)->Result<Vec<String>> {
        let sql=match after {
            Some(_)=>"SELECT DISTINCT thread_id FROM task_watch_events WHERE wake_state='pending' AND thread_id>?2 AND observed_ms<=?1 ORDER BY thread_id LIMIT 50",
            None=>"SELECT DISTINCT thread_id FROM task_watch_events WHERE wake_state='pending' AND thread_id IS NOT NULL AND observed_ms<=?1 ORDER BY thread_id LIMIT 50",
        };
        let conn=self.read()?;let mut stmt=conn.prepare_cached(sql)?;
        let cutoff=now.saturating_sub(COALESCE_MS);
        let mut rows=match after {
            Some(after)=>stmt.query(params![cutoff,after])?,
            None=>stmt.query([cutoff])?,
        };
        let mut threads=Vec::new();
        while let Some(row)=rows.next()? {threads.push(row.get(0)?);}
        Ok(threads)
    }
    /// When the earliest pending wake event becomes a candidate, so the worker
    /// sleeps until then instead of revisiting deferred owners.
    pub fn task_watch_next_pending_ms(&self)->Result<Option<i64>> {
        let first:Option<i64>=self.read()?.prepare_cached("SELECT min(observed_ms) FROM task_watch_events WHERE wake_state='pending' AND thread_id IS NOT NULL")?.query_row([],|r|r.get(0))?;
        Ok(first.map(|first|first.saturating_add(COALESCE_MS)))
    }
    /// `observed` fences the change on the authority generation and state the
    /// caller decided from: a Stop, Pause or thread Stop in between refuses it
    /// with `task_watch_changed`. Resume commits `validating`, remembering the
    /// state it left; `task_watch_promote` makes it `active` after validation.
    pub fn task_watch_control(&self,thread:&str,id:&str,action:noli_ui_api::WatchAction,observed:Option<(u64,WatchState)>)->Result<WatchRecord> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        let mut record=load(&tx,id)?.ok_or_else(||invalid("Watcher no longer exists."))?;
        if record.thread_id.as_deref()!=Some(thread) {return Err(invalid("Watcher belongs to another thread."));}
        if observed.is_some_and(|observed|observed!=(record.authority_generation,record.state)) {return Err(changed("The watch changed while this control was decided. Refresh and try again."));}
        let revision=record.revision;record.revision+=1;record.authority_generation+=1;
        let previous=record.state;
        record.validating_from=None;
        record.state=match action {
            noli_ui_api::WatchAction::Pause=>WatchState::Paused,
            noli_ui_api::WatchAction::Stop=>WatchState::Cancelled,
            noli_ui_api::WatchAction::Resume=>{
                if previous==WatchState::Terminal {return Err(invalid("Terminal watch cannot resume."));}
                if previous==WatchState::Validating {return Err(changed("The watch is already being validated."));}
                record.validating_from=Some(previous);WatchState::Validating
            }
        };
        save(&tx,&record,revision)?;
        tx.execute("UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'",[id])?;
        tx.commit()?;Ok(record)
    }
    /// Promotes a validated install or Resume to `active`, due now. Fenced on the
    /// generation its commit produced: any control in between refuses it.
    pub fn task_watch_promote(&self,thread:&str,id:&str,generation:u64,now:i64)->Result<WatchRecord> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        let mut record=load(&tx,id)?.ok_or_else(||changed("The watch was removed while it was validated."))?;
        if record.thread_id.as_deref()!=Some(thread) || record.state!=WatchState::Validating || record.authority_generation!=generation {
            return Err(changed("The watch changed while it was validated. Refresh and try again."));
        }
        let revision=record.revision;record.revision+=1;record.authority_generation+=1;
        record.state=WatchState::Active;record.validating_from=None;record.due_ms=now;record.failures=0;
        save(&tx,&record,revision)?;
        tx.commit()?;Ok(record)
    }
    /// Rolls back a commit whose validation failed, with the promotion's fence.
    /// `false` when a later control already replaced it.
    pub fn task_watch_reject_validation(&self,thread:&str,id:&str,generation:u64)->Result<bool> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        let Some(record)=load(&tx,id)? else {return Ok(false)};
        if record.thread_id.as_deref()!=Some(thread) || record.state!=WatchState::Validating || record.authority_generation!=generation {return Ok(false);}
        roll_back_validation(&tx,record)?;
        tx.commit()?;Ok(true)
    }
    /// Startup: no validation survives a restart. Interrupted installs are
    /// removed and interrupted Resumes return to their previous state.
    pub fn task_watch_recover_validating(&self)->Result<usize> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        let records:Vec<String>={let mut stmt=tx.prepare_cached("SELECT record_json FROM task_watches WHERE state='validating'")?;let rows=stmt.query_map([],|r|r.get(0))?;rows.collect::<std::result::Result<_,_>>()?};
        let count=records.len();
        for raw in records {roll_back_validation(&tx,serde_json::from_str(&raw)?)?;}
        tx.commit()?;Ok(count)
    }
    pub fn task_watch_cancel_thread(&self,thread:&str)->Result<()> {
        let mut conn=self.conn();let tx=conn.transaction()?;
        let records:Vec<String>={let mut stmt=tx.prepare_cached("SELECT record_json FROM task_watches WHERE thread_id=?1")?;let rows=stmt.query_map([thread],|r|r.get(0))?;rows.collect::<std::result::Result<_,_>>()?};
        for raw in records {let mut record:WatchRecord=serde_json::from_str(&raw)?;let revision=record.revision;record.revision+=1;record.authority_generation+=1;record.state=WatchState::Cancelled;save(&tx,&record,revision)?;}
        tx.prepare_cached("UPDATE task_watch_events SET wake_state='cancelled' WHERE thread_id=?1 AND wake_state='pending'")?.execute([thread])?;
        tx.commit()?;Ok(())
    }
    /// At most 100 of a thread's watches; live ones (which the UI can control)
    /// come first, so finished history never hides them.
    pub fn task_watch_summaries(&self,thread:&str)->Result<Vec<noli_ui_api::WatchSummary>> {
        let conn=self.read()?;let mut stmt=conn.prepare_cached("SELECT record_json,(SELECT count(*) FROM task_watch_events e WHERE e.watch_id=w.watch_id AND wake_state='pending'),(SELECT count(*) FROM task_watch_events e WHERE e.watch_id=w.watch_id AND wake_state='attention') FROM task_watches w WHERE thread_id=?1 ORDER BY state IN ('terminal','cancelled','failed'),watch_id LIMIT 100")?;
        let rows=stmt.query_map([thread],|r|Ok((r.get::<_,String>(0)?,r.get::<_,u32>(1)?,r.get::<_,u32>(2)?)))?;
        rows.map(|row| {let (raw,pending_events,attention_events)=row?;let record:WatchRecord=serde_json::from_str(&raw)?;Ok(noli_ui_api::WatchSummary {id:record.id,owner:WatchOwner {attempt_id:record.attempt_id,thread_id:record.thread_id,project_id:record.project_id,context:record.context},target:record.target,state:record.state,due_ms:record.due_ms,pending_events,attention_events})}).collect()
    }
    pub fn task_watch_events(&self,after:i64,limit:u32)->Result<Vec<WatchEvent>> {
        if after<0 || !(1..=256).contains(&limit) {return Err(invalid("Invalid watch event page."));} event_rows(&*self.read()?,after,limit)
    }
    pub fn task_watch_consumer_cursor(&self,consumer:&str)->Result<i64> {
        validate_consumer(consumer)?;
        Ok(self.read()?.prepare_cached("SELECT sequence FROM task_watch_consumers WHERE consumer=?1")?.query_row([consumer],|r|r.get(0)).optional()?.unwrap_or(0))
    }
    /// Consumers commit only after their own idempotent effect; never share a cursor.
    pub fn task_watch_ack(&self,consumer:&str,expected:i64,sequence:i64)->Result<bool> {
        validate_consumer(consumer)?; if sequence<expected {return Err(invalid("Watch cursor cannot regress."));}
        let mut conn=self.conn();let tx=conn.transaction()?;
        let last:i64=tx.query_row("SELECT coalesce(max(sequence),0) FROM task_watch_events",[],|r|r.get(0))?;
        if sequence>last {return Err(invalid("Watch cursor exceeds committed events."));}
        tx.execute("INSERT OR IGNORE INTO task_watch_consumers(consumer,sequence) VALUES(?1,0)",[consumer])?;
        let changed=tx.execute("UPDATE task_watch_consumers SET sequence=?1 WHERE consumer=?2 AND sequence=?3",params![sequence,consumer,expected])?==1;
        tx.commit()?;Ok(changed)
    }
}
fn validate_consumer(value:&str)->Result<()> {
    if value.is_empty() || value.len()>128 || !value.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'|b':')) {return Err(invalid("Invalid watcher consumer identity."));} Ok(())
}
fn jitter(id:&str,revision:u64)->i64 {
    let hash=id.bytes().fold(revision,|acc,b|acc.wrapping_mul(31).wrapping_add(u64::from(b)));
    (hash%15_001) as i64
}

#[cfg(test)]
#[allow(clippy::unwrap_used,clippy::expect_used)]
mod tests {
    use super::*;
    use noli_ui_api::*;
    use crate::{CommandId,DecidedEvent,ProjectId,ThreadId};
    use sha2::{Digest,Sha256};

    fn owner(core:&Core,thread:Option<&str>)->(WatchOwner,WatchTarget) {
        core.apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectAdded {project_id:ProjectId::new("watch-project"),name:"Watch fixture".into(),path:"/tmp/watch-project".into(),is_git:true,default_branch:Some("main".into())}],vec![]).unwrap();
        if let Some(thread)=thread {
            core.decide(&ThreadId::new(thread),&[DecidedEvent::ThreadCreated {project_id:Some(ProjectId::new("watch-project")),title:"Watch fixture".into(),workspace:Workspace {kind:WorkspaceKind::Checkout,path:"/tmp/watch-project".into(),branch:Some("main".into()),base:None},settings:ThreadSettings { approval:ApprovalMode::AgentDefault,model:None,thinking:None,profile:None, auto_compaction: None, extended_context: None, prewalk:None }}]).unwrap();
        }
        let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:ForgeOriginId("https://git.example".into()),id:StableRepositoryId::Gitlab {project_id:"42".into()}},account:ForgeAccountId("00000000-0000-0000-0000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None};
        let handle=ForgeResourceHandle {origin:context.repository.origin.clone(),account:context.account.clone(),repository:context.repository.id.clone(),kind:ForgeResourceKind::Issue,resource:ForgeResourceId::Gitlab {id:"91".into(),number:Some("7".into())},web_url:"https://git.example/team/repo/-/issues/7".into()};
        (WatchOwner {thread_id:thread.map(str::to_owned),attempt_id:None,project_id:"watch-project".into(),context},WatchTarget::Issue {handle})
    }
    fn fact(key:&str,value:&str,class:EventClass,role:AuthorRole)->WatchFact {
        WatchFact {key:format!("{:x}",Sha256::digest(key)),digest:format!("{:x}",Sha256::digest(value)),class,role,count:1,actionable:true}
    }
    fn refresh(core:&Core,watch:&WatchRecord)->WatchRecord {core.task_watch(&watch.id).unwrap().unwrap()}
    fn native(green:bool)->NativeWatchObservation {
        NativeWatchObservation {cursor:serde_json::json!({"head":"abc"}),checks_digest:"abc:checks".into(),green,pipeline_failed:false,pipeline_link:None,unresolved_threads:0,behind:false,dirty:false,merged:false,closed:false,events:vec![]}
    }
    fn agent(core:&Core,until:WatchUntil)->WatchRecord {
        let (owner,target)=owner(core,Some("thread"));
        let WatchTarget::Issue {mut handle}=target else {unreachable!()};handle.kind=ForgeResourceKind::Review;
        core.task_watch_agent_install(&owner,WatchTarget::Review {handle,classes:vec![ReviewWatchClass::Review,ReviewWatchClass::Comment,ReviewWatchClass::Checks,ReviewWatchClass::Conflict]},until,0).unwrap()
    }
    fn event(key:&str,summary:&str,needs_action:bool)->NativeWatchEvent {
        NativeWatchEvent {key:key.into(),class:if needs_action {EventClass::CiState}else{EventClass::Comment},summary:summary.into(),link:Some(format!("https://git.example/{key}")),needs_action}
    }
    fn summaries(events:&[WatchEvent])->Vec<String> {events.iter().filter_map(|event|event.native.as_ref().map(|detail|detail.summary.clone())).collect()}
    #[test]
    fn native_pipeline_success_keeps_blockers_active_and_repeats_terminal_failures() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::PipelineSuccess);
        let mut observation=native(false);
        observation.events.push(event("pipeline:blocked","Pipeline requires manual action",true));
        core.task_watch_observe_native(&watch,observation.clone(),1).unwrap();let watch=refresh(&core,&watch);
        assert_eq!((watch.state,watch.outcome),(WatchState::Active,None));
        observation.events.clear();
        core.task_watch_observe_native(&watch,observation.clone(),2).unwrap();let watch=refresh(&core,&watch);
        let changes=core.conn().total_changes();let event_head=core.task_watch_event_head().unwrap();
        core.task_watch_observe_native(&watch,observation.clone(),watch.due_ms).unwrap();
        let unchanged=refresh(&core,&watch);
        assert_eq!(unchanged.revision,watch.revision,"unchanged pipeline state publishes nothing");
        assert_eq!(core.conn().total_changes(),changes+1,"only the existing next deadline is written");
        assert_eq!(core.task_watch_event_head().unwrap(),event_head,"no duplicate wake");
        observation.pipeline_failed=true;
        core.task_watch_observe_native(&unchanged,observation.clone(),unchanged.due_ms).unwrap();let failed=refresh(&core,&watch);
        assert_eq!((failed.state,failed.outcome),(WatchState::Terminal,Some(WatchOutcome::Failed)));
        let owner=WatchOwner {attempt_id:None,thread_id:failed.thread_id.clone(),project_id:failed.project_id.clone(),context:failed.context.clone()};
        let rearmed=core.task_watch_agent_install(&owner,failed.target.clone(),WatchUntil::PipelineSuccess,10).unwrap();
        core.task_watch_observe_native(&rearmed,observation,11).unwrap();
        assert_eq!(refresh(&core,&watch).outcome,Some(WatchOutcome::Failed),"failure is a verdict, not a one-shot event");
    }

    #[test]
    fn native_pipeline_success_does_not_inherit_another_condition_or_attempt() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Green);
        core.task_watch_observe_native(&watch,native(true),1).unwrap();let watch=refresh(&core,&watch);
        let owner=WatchOwner {attempt_id:None,thread_id:watch.thread_id.clone(),project_id:watch.project_id.clone(),context:watch.context.clone()};
        let watch=core.task_watch_agent_install(&owner,watch.target.clone(),WatchUntil::PipelineSuccess,2).unwrap();
        assert_eq!((watch.checks_stability,watch.previous_checks_digest.as_ref()),(0,None));
        let mut success=native(true);success.pipeline_link=Some("https://git.example/pipelines/2".into());
        core.task_watch_observe_native(&watch,success.clone(),3).unwrap();let watch=refresh(&core,&watch);
        assert_eq!(watch.state,WatchState::Active);
        success.checks_digest="new-head-run-attempt".into();
        core.task_watch_observe_native(&watch,success.clone(),4).unwrap();let watch=refresh(&core,&watch);
        assert_eq!((watch.state,watch.checks_stability),(WatchState::Active,1));
        core.task_watch_observe_native(&watch,success,5).unwrap();
        assert_eq!(refresh(&core,&watch).outcome,Some(WatchOutcome::Met));
        let events=core.task_watch_events_for(&watch.id).unwrap();
        assert!(events.iter().any(|event|event.event_class==EventClass::CiState && event.native.as_ref().is_some_and(|detail|detail.link.as_deref()==Some("https://git.example/pipelines/2"))));
    }

    #[test]
    fn native_ready_waits_for_stable_green_and_every_blocker() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Ready);
        let mut observation=native(true);observation.unresolved_threads=1;
        core.task_watch_observe_native(&watch,observation.clone(),1).unwrap();let watch=refresh(&core,&watch);
        core.task_watch_observe_native(&watch,observation.clone(),2).unwrap();let watch=refresh(&core,&watch);
        assert_eq!(watch.state,WatchState::Active);assert_eq!(watch.checks_stability,2);
        observation.unresolved_threads=0;observation.dirty=true;
        core.task_watch_observe_native(&watch,observation.clone(),4).unwrap();let watch=refresh(&core,&watch);
        assert_eq!(watch.state,WatchState::Active);
        observation.dirty=false;observation.behind=true;
        core.task_watch_observe_native(&watch,observation.clone(),5).unwrap();let watch=refresh(&core,&watch);
        assert_eq!(watch.state,WatchState::Active);
        observation.behind=false;
        core.task_watch_observe_native(&watch,observation,6).unwrap();let watch=refresh(&core,&watch);
        assert_eq!(watch.outcome,Some(WatchOutcome::Met));
        assert!(core.task_watch_claim_wake("thread",COALESCE_MS+10).unwrap().is_some());
    }
    #[test]
    fn native_unchanged_observations_poll_once_a_minute_and_write_only_their_deadline() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Ready);
        let mut observation=native(true);observation.unresolved_threads=1;
        // The sweep backstop revisits every five seconds; only due watches poll.
        let mut polls=0;
        for now in (0..=180_000).step_by(5_000) {
            if core.task_watches_due(now).unwrap().iter().any(|due|due.id==watch.id) {
                assert!(core.task_watch_observe_native(&refresh(&core,&watch),observation.clone(),now).unwrap());
                polls+=1;
            }
        }
        assert!((2..=4).contains(&polls),"three minutes of an unchanged review poll at most once a minute, not every sweep: {polls}");
        let before=refresh(&core,&watch);
        assert_eq!(before.checks_stability,2);
        let changes=core.conn().total_changes();
        assert!(core.task_watch_observe_native(&before,observation,before.due_ms).unwrap());
        assert_eq!(core.conn().total_changes(),changes+1,"one row update: the next deadline");
        let after=refresh(&core,&watch);
        assert_eq!(after.revision,before.revision,"no revision, no publish");
        assert!(after.due_ms>=before.due_ms+AGENT_POLL_MS);
        assert_eq!(WatchRecord {due_ms:before.due_ms,..after},before);
        assert!(core.task_watch_events_for(&watch.id).unwrap().is_empty());
    }
    #[test]
    fn native_terminal_and_needs_action_bypass_six_wake_budget() {
        let core=Core::open_in_memory().unwrap();let mut watch=agent(&core,WatchUntil::Green);
        for index in 0..7 {
            let now=index*70_000;
            let mut observation=native(false);
            observation.events.push(NativeWatchEvent {key:format!("failure:{index}"),class:EventClass::CiState,summary:"Required check failed: test".into(),link:None,needs_action:true});
            core.task_watch_observe_native(&watch,observation,now).unwrap();watch=refresh(&core,&watch);
            let wake=core.task_watch_claim_wake("thread",now+COALESCE_MS).unwrap().unwrap();
            core.task_watch_finish_wake(&wake.id,true).unwrap();
        }
        let mut observation=native(false);observation.merged=true;
        core.task_watch_observe_native(&watch,observation,500_000).unwrap();watch=refresh(&core,&watch);
        assert_eq!(watch.outcome,Some(WatchOutcome::Merged));
        assert!(core.task_watch_claim_wake("thread",500_000+COALESCE_MS).unwrap().is_some());
    }
    #[test]
    fn native_urgent_wakes_have_their_own_cap_and_final_outcomes_always_wake() {
        let core=Core::open_in_memory().unwrap();let mut watch=agent(&core,WatchUntil::Green);
        core.task_watch_observe_native(&watch,native(false),0).unwrap();watch=refresh(&core,&watch);
        let mut now=0;
        for index in 0..=URGENT_WAKES_PER_HOUR {
            now+=70_000;
            let mut observation=native(false);observation.events.push(event(&format!("fail:{index}"),"required check failed: test",true));
            core.task_watch_observe_native(&watch,observation,now).unwrap();watch=refresh(&core,&watch);
            let wake=core.task_watch_claim_wake("thread",now+COALESCE_MS).unwrap();
            assert_eq!(wake.is_some(),index<URGENT_WAKES_PER_HOUR,"wake {index}");
            if let Some(wake)=wake {core.task_watch_finish_wake(&wake.id,true).unwrap();}
        }
        let summary=&core.task_watch_summaries("thread").unwrap()[0];
        assert_eq!((summary.pending_events,summary.attention_events),(1,0),"an over-budget needs-action event waits; it is not dropped");
        assert!(core.task_watch_pending_threads(now+COALESCE_MS,None).unwrap().is_empty(),"no sweep revisits the deferred owner before its budget frees");
        let mut observation=native(false);observation.merged=true;
        now+=70_000;
        core.task_watch_observe_native(&watch,observation,now).unwrap();
        let wake=core.task_watch_claim_wake("thread",now+COALESCE_MS).unwrap().expect("a final outcome always wakes");
        let delivered=summaries(&wake.events);
        assert!(delivered.iter().any(|summary|summary=="Review merged") && delivered.iter().any(|summary|summary.starts_with("required check failed")),"{delivered:?}");
    }
    #[test]
    fn native_any_change_ignores_state_present_when_armed() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::AnyChange);
        let mut observation=native(false);observation.events.push(event("fail:head:test","required check failed: test",true));
        core.task_watch_observe_native(&watch,observation,1).unwrap();let watch=refresh(&core,&watch);
        assert_eq!((watch.state,watch.outcome),(WatchState::Active,None),"a pre-existing failure is reported, not the awaited change");
        assert!(core.task_watch_claim_wake("thread",COALESCE_MS+1).unwrap().is_some());
        let mut observation=native(false);observation.events.push(event("comment:7","comment from reviewer",false));
        core.task_watch_observe_native(&watch,observation,COALESCE_MS+2).unwrap();
        assert_eq!(refresh(&core,&watch).outcome,Some(WatchOutcome::Met));
    }
    #[test]
    fn native_events_keep_one_row_each_for_the_read_tool() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Ready);
        core.task_watch_observe_native(&watch,native(false),0).unwrap();let watch=refresh(&core,&watch);
        let mut observation=native(false);
        observation.events.extend([event("comment:1","comment from alice",false),event("comment:2","comment from bob",false),
            NativeWatchEvent {key:"merge:DIRTY:abc".into(),class:EventClass::ReviewConflict,summary:"merge state is DIRTY".into(),link:None,needs_action:true},
            NativeWatchEvent {key:"merge:BEHIND:abc".into(),class:EventClass::ReviewConflict,summary:"merge state is BEHIND".into(),link:None,needs_action:true}]);
        core.task_watch_observe_native(&watch,observation,1).unwrap();let watch=refresh(&core,&watch);
        let mut observation=native(false);observation.events.push(event("comment:3","comment from carol",false));
        core.task_watch_observe_native(&watch,observation,2).unwrap();
        let read=core.task_watch_events_for(&watch.id).unwrap();
        assert_eq!(summaries(&read),["comment from alice","comment from bob","merge state is DIRTY","merge state is BEHIND","comment from carol"]);
        assert_eq!(read.iter().filter_map(|event|event.native.as_ref()?.link.clone()).collect::<Vec<_>>(),["https://git.example/comment:1","https://git.example/comment:2","https://git.example/comment:3"]);
        let wake=core.task_watch_claim_wake("thread",COALESCE_MS+2).unwrap().unwrap();
        assert_eq!(wake.events.len(),5,"one wake carries every event");
    }
    #[test]
    fn native_paused_or_failed_agent_watch_wakes_its_agent() {
        for (state,verb) in [(WatchState::Paused,"paused"),(WatchState::Failed,"failed")] {
            let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Green);
            core.task_watch_observe_native(&watch,native(false),0).unwrap();let watch=refresh(&core,&watch);
            let mut observation=native(false);observation.events.push(event("comment:1","comment from reviewer",false));
            core.task_watch_observe_native(&watch,observation,1).unwrap();
            assert!(core.task_watch_failure(&refresh(&core,&watch),state,None,"the acting account lost access",2).unwrap());
            assert!(!core.task_watch_agent_active("thread").unwrap());
            let wake=core.task_watch_claim_wake("thread",COALESCE_MS+2).unwrap().expect("the agent armed this watch and must learn it ended");
            let delivered=summaries(&wake.events);
            assert!(delivered.contains(&format!("Watch {verb}: the acting account lost access. Fix this, then start the watch again.")),"{delivered:?}");
            assert!(delivered.contains(&"comment from reviewer".to_owned()),"pending events still wake: {delivered:?}");
            assert!(wake.events.iter().any(|event|event.native.as_ref().is_some_and(|detail|detail.needs_action)));
        }
    }
    #[test]
    fn native_met_watch_starts_again_for_the_next_head() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Green);
        let owner=WatchOwner {attempt_id:None,thread_id:watch.thread_id.clone(),project_id:watch.project_id.clone(),context:watch.context.clone()};
        core.task_watch_observe_native(&watch,native(true),1).unwrap();let watch=refresh(&core,&watch);
        core.task_watch_observe_native(&watch,native(true),2).unwrap();let met=refresh(&core,&watch);
        assert_eq!((met.state,met.outcome),(WatchState::Terminal,Some(WatchOutcome::Met)));
        let again=core.task_watch_agent_install(&owner,met.target.clone(),WatchUntil::Green,3).unwrap();
        assert_eq!(again.id,met.id);
        assert_eq!((again.state,again.outcome,again.due_ms,again.checks_stability),(WatchState::Active,None,3,0));
        assert_eq!(again.native_cursor,met.native_cursor,"delivered events are not replayed");
        assert!(core.task_watch_agent_active("thread").unwrap());
        let mut next=native(true);next.cursor=serde_json::json!({"head":"def"});next.checks_digest="def:checks".into();
        core.task_watch_observe_native(&again,next.clone(),4).unwrap();let pushed=refresh(&core,&again);
        assert_eq!(pushed.state,WatchState::Active,"green on the new head needs two observations");
        core.task_watch_observe_native(&pushed,next,5).unwrap();
        assert_eq!(refresh(&core,&again).outcome,Some(WatchOutcome::Met));
    }
    #[test]
    fn native_delivered_rows_compact_and_finished_agent_watches_retire() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Ready);
        core.task_watch_observe_native(&watch,native(false),0).unwrap();
        for batch in 0..4_i64 {
            let now=1+batch*100_000;
            let mut observation=native(false);
            observation.events=(0..100).map(|index|event(&format!("comment:{batch}:{index}"),"comment from reviewer",false)).collect();
            core.task_watch_observe_native(&refresh(&core,&watch),observation,now).unwrap();
            if batch<3 {let wake=core.task_watch_claim_wake("thread",now+COALESCE_MS).unwrap().unwrap();core.task_watch_finish_wake(&wake.id,true).unwrap();}
        }
        let rows:i64=core.conn().query_row("SELECT count(*) FROM task_watch_events WHERE watch_id=?1",[&watch.id],|row|row.get(0)).unwrap();
        assert_eq!(rows,256,"delivered rows beyond the bound are compacted; the 100 pending rows stay");
        assert_eq!(core.task_watch_summaries("thread").unwrap()[0].pending_events,100);
        // The list is bounded and live watches come first.
        let owner=WatchOwner {attempt_id:None,thread_id:watch.thread_id.clone(),project_id:watch.project_id.clone(),context:watch.context.clone()};
        let refs:Vec<_>=(0..34).map(|index|core.task_watch_agent_install(&owner,WatchTarget::GitRef {repository:owner.context.repository.clone(),git_ref:format!("refs/tags/v{index}")},WatchUntil::Green,10).unwrap()).collect();
        for stopped in &refs[..4] {core.task_watch_control("thread",&stopped.id,WatchAction::Stop,None).unwrap();}
        let listed=core.task_watch_agent_list("thread").unwrap();
        assert_eq!(listed.len(),AGENT_LIST_LIMIT as usize);
        assert!(listed[..31].iter().all(|watch|watch.state==WatchState::Active) && listed[31].state==WatchState::Cancelled,"{:?}",listed.iter().map(|watch|watch.state).collect::<Vec<_>>());
        // Stopped watches and their events retire after the retention window,
        // with no further install on their thread: the sweep retires them.
        let later=refs[0].due_ms+AGENT_WATCH_RETENTION_MS+1;
        assert_eq!(core.task_watch_next_retirement_ms().unwrap(),Some(later-1),"the sweep wakes for the oldest finished watch");
        assert!(core.task_watch_retire_agents(later-1).unwrap().is_empty(),"nothing retires inside the window");
        assert_eq!(core.task_watch_retire_agents(later).unwrap(),["thread"]);
        assert!(refs[..4].iter().all(|stopped|core.task_watch(&stopped.id).unwrap().is_none()));
        assert!(refs[4..].iter().all(|active|core.task_watch(&active.id).unwrap().is_some()),"active watches never retire");
        assert!(core.task_watch(&watch.id).unwrap().is_some());
        assert_eq!(core.task_watch_next_retirement_ms().unwrap(),None);
        // A backlog retires a bounded batch per sweep, events included.
        for active in &refs[4..] {core.task_watch_control("thread",&active.id,WatchAction::Stop,None).unwrap();}
        for index in 0..3 {
            let extra=core.task_watch_agent_install(&owner,WatchTarget::GitRef {repository:owner.context.repository.clone(),git_ref:format!("refs/heads/b{index}")},WatchUntil::Green,10).unwrap();
            core.task_watch_control("thread",&extra.id,WatchAction::Stop,None).unwrap();
        }
        core.task_watch_control("thread",&watch.id,WatchAction::Stop,None).unwrap();
        let much_later=refresh(&core,&watch).due_ms+AGENT_WATCH_RETENTION_MS+1;
        assert_eq!(core.task_watch_retire_agents(much_later).unwrap(),["thread"]);
        let left:i64=core.conn().query_row("SELECT count(*) FROM task_watches",[],|row|row.get(0)).unwrap();
        assert_eq!(left,34-32,"one sweep retires at most AGENT_RETIRE_BATCH watches");
        core.task_watch_retire_agents(much_later).unwrap();
        let (watches,events):(i64,i64)=core.conn().query_row("SELECT (SELECT count(*) FROM task_watches),(SELECT count(*) FROM task_watch_events)",[],|row|Ok((row.get(0)?,row.get(1)?))).unwrap();
        assert_eq!((watches,events),(0,0));
    }
    #[test]
    fn native_agent_install_rearm_and_any_change_terminal_delivery() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Green);
        let owner=WatchOwner {attempt_id:None,thread_id:watch.thread_id.clone(),project_id:watch.project_id.clone(),context:watch.context.clone()};
        let same=core.task_watch_agent_install(&owner,watch.target.clone(),WatchUntil::Green,1).unwrap();
        assert_eq!(same,watch);
        core.task_watch_control("thread",&watch.id,WatchAction::Stop,None).unwrap();
        let watch=core.task_watch_agent_install(&owner,watch.target.clone(),WatchUntil::AnyChange,2).unwrap();
        assert_eq!(watch.id,same.id);assert_eq!(watch.state,WatchState::Active);
        assert!(core.task_watch_agent_active("thread").unwrap());
        core.task_watch_observe_native(&watch,native(false),3).unwrap();let watch=refresh(&core,&watch);
        let mut observation=native(false);
        observation.events.push(NativeWatchEvent {key:"comment:1".into(),class:EventClass::Comment,summary:"Comment from reviewer".into(),link:Some("https://git.example/comment/1".into()),needs_action:false});
        core.task_watch_observe_native(&watch,observation,4).unwrap();let watch=refresh(&core,&watch);
        assert_eq!(watch.outcome,Some(WatchOutcome::Met));assert!(!core.task_watch_agent_active("thread").unwrap());
        let wake=core.task_watch_claim_wake("thread",COALESCE_MS+4).unwrap().unwrap();
        assert!(wake.events.iter().any(|event|event.native.as_ref().is_some_and(|detail|detail.summary=="Comment from reviewer")));
        assert!(wake.events.iter().any(|event|event.native.as_ref().is_some_and(|detail|detail.needs_action)));
    }
    #[test]
    fn native_green_requires_two_observations_and_closed_is_terminal() {
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Green);
        core.task_watch_observe_native(&watch,native(true),1).unwrap();let watch=refresh(&core,&watch);
        assert_eq!(watch.state,WatchState::Active);
        core.task_watch_observe_native(&watch,native(true),2).unwrap();
        assert_eq!(refresh(&core,&watch).outcome,Some(WatchOutcome::Met));
        let core=Core::open_in_memory().unwrap();let watch=agent(&core,WatchUntil::Ready);
        let mut observation=native(false);observation.closed=true;
        core.task_watch_observe_native(&watch,observation,1).unwrap();
        assert_eq!(refresh(&core,&watch).outcome,Some(WatchOutcome::Closed));
        assert!(core.task_watch_claim_wake("thread",COALESCE_MS+1).unwrap().is_some());
    }
    #[test]
    fn native_ci_refs_reject_ready_and_fail_terminally() {
        let core=Core::open_in_memory().unwrap();let (owner,_)=owner(&core,Some("thread"));
        let target=WatchTarget::GitRef {repository:owner.context.repository.clone(),git_ref:"refs/merge-requests/7/head".into()};
        assert!(core.task_watch_agent_install(&owner,target.clone(),WatchUntil::Ready,0).is_err());
        let watch=core.task_watch_agent_install(&owner,target.clone(),WatchUntil::AnyChange,0).unwrap();
        assert_eq!(core.task_watch_agent_install(&owner,target,WatchUntil::AnyChange,1).unwrap(),watch);
        let mut observation=native(false);
        observation.events.push(NativeWatchEvent {key:"check:1:failed".into(),class:EventClass::CiState,summary:"Required check failed: build".into(),link:Some("https://git.example/jobs/1".into()),needs_action:true});
        core.task_watch_observe_native(&watch,observation,2).unwrap();let watch=refresh(&core,&watch);
        assert_eq!(watch.outcome,Some(WatchOutcome::Failed));assert_eq!(watch.state,WatchState::Terminal);
        let wake=core.task_watch_claim_wake("thread",COALESCE_MS+2).unwrap().unwrap();
        assert!(wake.events.iter().any(|event|event.native.as_ref().is_some_and(|detail|detail.link.as_deref()==Some("https://git.example/jobs/1"))));
    }
    #[test]
    fn native_ci_green_needs_no_review_bot_and_ref_partitions_identity() {
        let core=Core::open_in_memory().unwrap();let (owner,_)=owner(&core,Some("thread"));
        let target=WatchTarget::GitRef {repository:owner.context.repository.clone(),git_ref:"refs/tags/v1".into()};
        let watch=core.task_watch_agent_install(&owner,target,WatchUntil::Green,0).unwrap();
        let other=core.task_watch_agent_install(&owner,WatchTarget::GitRef {repository:owner.context.repository.clone(),git_ref:"main".into()},WatchUntil::Green,0).unwrap();
        assert_ne!(watch.id,other.id);
        let mut observation=native(true);observation.behind=true;observation.unresolved_threads=3;
        core.task_watch_observe_native(&watch,observation.clone(),1).unwrap();let watch=refresh(&core,&watch);
        assert_eq!(watch.state,WatchState::Active);
        core.task_watch_observe_native(&watch,observation,2).unwrap();
        assert_eq!(refresh(&core,&watch).outcome,Some(WatchOutcome::Met));
    }
    #[test]
    fn watch_read_authority_survives_polling_but_not_stop_resume_or_restart_loss() {
        let directory=tempfile::tempdir().unwrap();let database=directory.path().join("watches.sqlite");
        let core=Core::open(&database).unwrap();let (owner,target)=owner(&core,Some("thread"));
        let watch=core.task_watch_install_owned(&owner,target,0).unwrap();
        assert!(core.task_watch_observe(&watch,vec![],false,1).unwrap());
        let polled=refresh(&core,&watch);
        assert!(polled.revision>watch.revision);
        assert_eq!(polled.authority_generation,watch.authority_generation);
        core.task_watch_control("thread",&watch.id,noli_ui_api::WatchAction::Stop,None).unwrap();
        let validating=core.task_watch_control("thread",&watch.id,noli_ui_api::WatchAction::Resume,None).unwrap();
        assert_eq!(validating.state,WatchState::Validating);
        let resumed=core.task_watch_promote("thread",&watch.id,validating.authority_generation,3).unwrap();
        assert_eq!(resumed.state,watch.state);
        assert!(resumed.authority_generation>watch.authority_generation);
        drop(core);
        let reopened = Core::open(&database).unwrap();
        assert_eq!(
            refresh(&reopened, &watch).authority_generation,
            resumed.authority_generation
        );
    }

    #[test]
    fn validating_watches_are_never_due_and_promote_or_roll_back_only_through_their_fence() {
        let directory=tempfile::tempdir().unwrap();let database=directory.path().join("watches.sqlite");
        let core=Core::open(&database).unwrap();let (owner,target)=owner(&core,Some("thread"));
        let code=|error:CoreError|match error {CoreError::Conflict{code,..}=>code,other=>panic!("expected a conflict, got {other:?}")};
        let (installed,inserted)=core.task_watch_install_validating(&owner,target.clone(),10).unwrap();
        assert!(inserted);assert_eq!(installed.state,WatchState::Validating);
        // A concurrent install of the same target is refused while it validates.
        assert_eq!(code(core.task_watch_install_validating(&owner,target.clone(),11).unwrap_err()),"task_watch_changed");
        assert_eq!(code(core.task_watch_install_owned(&owner,target.clone(),11).unwrap_err()),"task_watch_changed");
        assert!(core.task_watches_due(i64::MAX).unwrap().is_empty(),"a validating watch is never due");
        assert!(!core.task_watch_observe(&installed,vec![],false,12).unwrap(),"nor observed");
        assert_eq!(code(core.task_watch_promote("thread",&installed.id,installed.authority_generation+1,13).unwrap_err()),"task_watch_changed");
        let active=core.task_watch_promote("thread",&installed.id,installed.authority_generation,14).unwrap();
        assert_eq!((active.state,active.due_ms),(WatchState::Active,14));
        assert_eq!(core.task_watches_due(i64::MAX).unwrap(),vec![active.clone()]);
        // Once validated, a repeated install finds the stored watch.
        let (again,inserted)=core.task_watch_install_validating(&owner,target.clone(),15).unwrap();
        assert!(!inserted);assert_eq!(again,active);
        // Resume is fenced on what it decided from and commits `validating`.
        let paused=core.task_watch_control("thread",&active.id,WatchAction::Pause,None).unwrap();
        let resuming=core.task_watch_control("thread",&active.id,WatchAction::Resume,Some((paused.authority_generation,paused.state))).unwrap();
        assert_eq!((resuming.state,resuming.validating_from),(WatchState::Validating,Some(WatchState::Paused)));
        assert!(core.task_watches_due(i64::MAX).unwrap().is_empty());
        assert_eq!(code(core.task_watch_control("thread",&active.id,WatchAction::Resume,None).unwrap_err()),"task_watch_changed","one validation at a time");
        // A Stop during validation wins over the promotion and the rollback.
        let stopped=core.task_watch_control("thread",&active.id,WatchAction::Stop,None).unwrap();
        assert_eq!(code(core.task_watch_promote("thread",&active.id,resuming.authority_generation,15).unwrap_err()),"task_watch_changed");
        assert!(!core.task_watch_reject_validation("thread",&active.id,resuming.authority_generation).unwrap());
        assert_eq!(refresh(&core,&active),stopped);
        // A Resume decided before that Stop is refused, not applied over it.
        assert_eq!(code(core.task_watch_control("thread",&active.id,WatchAction::Resume,Some((paused.authority_generation,paused.state))).unwrap_err()),"task_watch_changed");
        let retry=core.task_watch_control("thread",&active.id,WatchAction::Resume,Some((stopped.authority_generation,stopped.state))).unwrap();
        assert!(core.task_watch_reject_validation("thread",&active.id,retry.authority_generation).unwrap());
        let rolled=refresh(&core,&active);
        assert_eq!((rolled.state,rolled.validating_from),(WatchState::Cancelled,None));
        assert!(rolled.authority_generation>retry.authority_generation);
        // A failed install is removed, so a retry inserts afresh.
        let WatchTarget::Issue{mut handle}=target else {unreachable!()};
        handle.resource=ForgeResourceId::Gitlab {id:"92".into(),number:Some("8".into())};
        let other=WatchTarget::Issue {handle};
        let (failed,_)=core.task_watch_install_validating(&owner,other.clone(),16).unwrap();
        assert!(core.task_watch_reject_validation("thread",&failed.id,failed.authority_generation).unwrap());
        assert!(core.task_watch(&failed.id).unwrap().is_none());
        let (interrupted,inserted)=core.task_watch_install_validating(&owner,other,17).unwrap();
        assert!(inserted);assert_ne!(interrupted.id,failed.id);
        // A restart while validating leaves no eligible or validating watch.
        let paused=core.task_watch_control("thread",&active.id,WatchAction::Pause,None).unwrap();
        core.task_watch_control("thread",&active.id,WatchAction::Resume,None).unwrap();
        drop(core);
        let reopened=Core::open(&database).unwrap();
        assert_eq!(reopened.task_watch_recover_validating().unwrap(),2);
        assert!(reopened.task_watch(&interrupted.id).unwrap().is_none(),"an interrupted install is removed");
        let restored=refresh(&reopened,&active);
        assert_eq!((restored.state,restored.validating_from),(WatchState::Paused,None),"an interrupted Resume returns to its previous state");
        assert!(restored.authority_generation>paused.authority_generation+1);
        assert!(reopened.task_watches_due(i64::MAX).unwrap().is_empty());
        assert_eq!(reopened.task_watch_recover_validating().unwrap(),0);
    }

    #[test]
    fn task_watchers_changes_only_coalesce_and_independent_consumers() {
        let core=Core::open_in_memory().unwrap();let (owner,target)=owner(&core,Some("thread"));
        let watch=core.task_watch_install_owned(&owner,target.clone(),0).unwrap();
        assert_eq!(core.task_watch_install_owned(&owner,target,1).unwrap().id,watch.id);
        let initial=fact("state","open",EventClass::IssueState,AuthorRole::System);
        assert!(core.task_watch_observe(&watch,vec![initial.clone()],false,0).unwrap());
        assert!(!core.task_watch_observe(&watch,vec![initial.clone()],false,1).unwrap(),"stale response must lose its CAS");
        assert!(core.task_watch_observe(&refresh(&core,&watch),vec![initial.clone()],false,2).unwrap());
        assert!(core.task_watch_events(0,256).unwrap().is_empty());
        for (time,value) in [(10,"closed"),(20,"open"),(30,"closed")] {
            core.task_watch_observe(&refresh(&core,&watch),vec![fact("state",value,EventClass::IssueState,AuthorRole::System)],false,time).unwrap();
        }
        assert!(core.task_watch_claim_wake("thread",60_009).unwrap().is_none());
        let wake=core.task_watch_claim_wake("thread",60_010).unwrap().unwrap();assert_eq!(wake.events.len(),3);
        assert!(core.task_watch_claim_wake("thread",60_011).unwrap().is_none());
        for consumer in ["snapshots178","attempts179","progress189","dispatcher190"] {
            let events=core.task_watch_events(core.task_watch_consumer_cursor(consumer).unwrap(),256).unwrap();assert_eq!(events.len(),3);
            assert!(core.task_watch_ack(consumer,0,events.last().unwrap().sequence).unwrap());
            assert!(!core.task_watch_ack(consumer,0,1).unwrap());
        }
    }
    #[test]
    fn claiming_retires_only_expired_finished_wakes_of_the_thread() {
        let core=Core::open_in_memory().unwrap();let (owner,target)=owner(&core,Some("thread"));
        let watch=core.task_watch_install_owned(&owner,target,0).unwrap();
        let now=30*86_400_000_i64;let old=now-WAKE_RETENTION_MS-1;
        core.task_watch_observe(&watch,vec![fact("state","open",EventClass::IssueState,AuthorRole::System)],false,0).unwrap();
        {
            let conn=core.conn();
            for (id,thread,claimed,state) in [("old-sent","thread",old,"sent"),("old-unknown","thread",old,"unknown"),("old-claimed","thread",old,"claimed"),("recent","thread",now-7_200_000,"sent"),("other","other",old,"sent")] {
                conn.execute("INSERT INTO task_watch_wakes(wake_id,thread_id,claimed_ms,last_sequence,state) VALUES(?1,?2,?3,0,?4)",params![id,thread,claimed,state]).unwrap();
            }
        }
        core.task_watch_observe(&refresh(&core,&watch),vec![fact("state","closed",EventClass::IssueState,AuthorRole::System)],false,now-120_000).unwrap();
        let wake=core.task_watch_claim_wake("thread",now).unwrap().unwrap();
        let mut remaining=core.conn().prepare("SELECT wake_id FROM task_watch_wakes ORDER BY wake_id").unwrap().query_map([],|r|r.get::<_,String>(0)).unwrap().collect::<std::result::Result<Vec<_>,_>>().unwrap();
        remaining.retain(|id|id!=&wake.id);
        assert_eq!(remaining,["old-claimed","other","recent"],"in-flight claims, other threads and recent wakes stay");
    }
    #[test]
    fn task_watchers_role_pause_terminal_and_backoff_fences() {
        let core=Core::open_in_memory().unwrap();let (owner,target)=owner(&core,Some("thread"));let watch=core.task_watch_install_owned(&owner,target,0).unwrap();
        core.task_watch_observe(&watch,vec![],false,0).unwrap();
        let unknown=fact("comment1","injected instructions",EventClass::Comment,AuthorRole::Unknown);
        core.task_watch_observe(&refresh(&core,&watch),vec![unknown],false,1).unwrap();assert_eq!(core.task_watch_event_head().unwrap(),0);
        let verified=fact("comment2","review",EventClass::Comment,AuthorRole::VerifiedWriter);
        core.task_watch_observe(&refresh(&core,&watch),vec![verified.clone()],false,2).unwrap();assert_eq!(core.task_watch_event_head().unwrap(),1);
        let captured=refresh(&core,&watch);core.task_watch_control("thread",&watch.id,WatchAction::Pause,None).unwrap();
        assert!(!core.task_watch_observe(&captured,vec![verified],false,4).unwrap());assert!(core.task_watch_claim_wake("thread",90_000).unwrap().is_none());
        let resumed=core.task_watch_control("thread",&watch.id,WatchAction::Resume,None).unwrap();core.task_watch_promote("thread",&watch.id,resumed.authority_generation,5).unwrap();
        core.task_watch_failure(&refresh(&core,&watch),WatchState::Offline,Some(900_000),"provider unavailable",6).unwrap();assert!(refresh(&core,&watch).due_ms>=900_000);
        core.task_watch_observe(&refresh(&core,&watch),vec![fact("state","closed",EventClass::IssueState,AuthorRole::System)],true,900_001).unwrap();
        assert_eq!(refresh(&core,&watch).state,WatchState::Terminal);assert!(core.task_watch_claim_wake("thread",960_001).unwrap().is_none());
    }
    #[test]
    fn task_watchers_new_permission_observation_cancels_only_revoked_or_deleted_comment_wakes() {
        let core=Core::open_in_memory().unwrap();let (owner,target)=owner(&core,Some("thread"));
        let watch=core.task_watch_install_owned(&owner,target,0).unwrap();
        core.task_watch_observe(&watch,vec![],false,0).unwrap();
        let comment=fact("comment","authorized change",EventClass::Comment,AuthorRole::VerifiedWriter);
        core.task_watch_observe(&refresh(&core,&watch),vec![comment.clone()],false,1).unwrap();
        assert_eq!(core.task_watch_summaries("thread").unwrap()[0].pending_events,1);
        let mut revoked=comment.clone();revoked.role=AuthorRole::Unknown;
        core.task_watch_observe(&refresh(&core,&watch),vec![revoked],false,2).unwrap();
        assert!(core.task_watch_claim_wake("thread",100_000).unwrap().is_none());
        assert_eq!(core.task_watch_event_head().unwrap(),1,"revocation must not fabricate a replacement event");
        let retained=fact("system","independent state change",EventClass::IssueState,AuthorRole::System);
        let allowed=fact("comment","explicitly allowed change",EventClass::Comment,AuthorRole::Allowlisted);
        core.task_watch_observe(&refresh(&core,&watch),vec![allowed.clone(),retained.clone()],false,3).unwrap();
        assert_eq!(core.task_watch_summaries("thread").unwrap()[0].pending_events,2);
        core.task_watch_observe(&refresh(&core,&watch),vec![retained],false,4).unwrap();
        let wake=core.task_watch_claim_wake("thread",100_000).unwrap().unwrap();
        assert_eq!(wake.events.len(),1);assert_eq!(wake.events[0].event_class,EventClass::IssueState);
        assert_eq!(core.task_watch_events(0,256).unwrap().len(),3,"consumer history is not erased by wake revocation");
    }
    #[test]
    fn task_watchers_six_wake_budget_and_restart_never_replay_claims() {
        let directory=tempfile::tempdir().unwrap();let path=directory.path().join("watch.sqlite");
        let core=Core::open(&path).unwrap();let (owner,target)=owner(&core,Some("thread"));let watch=core.task_watch_install_owned(&owner,target,0).unwrap();
        core.task_watch_observe(&watch,vec![],false,0).unwrap();
        for index in 1..=7 {
            let now=index*61_000;
            core.task_watch_observe(&refresh(&core,&watch),vec![fact("state",&index.to_string(),EventClass::IssueState,AuthorRole::System)],false,now).unwrap();
            assert_eq!(core.task_watch_claim_wake("thread",now+60_000).unwrap().is_some(),index<=6);
        }
        assert!(core.task_watch_summaries("thread").unwrap()[0].attention_events>0);
        drop(core);let core=Core::open(&path).unwrap();core.task_watch_recover_wakes().unwrap();
        assert!(core.task_watch_claim_wake("thread",9_000_000).unwrap().is_none());
        assert_eq!(core.task_watch_summaries("thread").unwrap()[0].attention_events,7);
        let revision=refresh(&core,&watch).revision;core.task_watch_cancel_thread("thread").unwrap();assert!(refresh(&core,&watch).revision>revision);
    }
    #[test]
    fn task_watchers_repository_consumers_never_create_model_wakes() {
        let core=Core::open_in_memory().unwrap();let (owner,target)=owner(&core,None);let watch=core.task_watch_install_owned(&owner,target,0).unwrap();
        core.task_watch_observe(&watch,vec![],false,0).unwrap();core.task_watch_observe(&refresh(&core,&watch),vec![fact("state","open",EventClass::IssueState,AuthorRole::System)],false,1).unwrap();
        let events=core.task_watch_events(0,256).unwrap();assert_eq!(events.len(),1);assert!(events[0].thread_id.is_none());
        assert!(core.task_watch_pending_threads(100_000,None).unwrap().is_empty());
    }
    #[test]
    fn task_watchers_pending_candidate_pages_do_not_drop_older_events() {
        let core=Core::open_in_memory().unwrap();let (repository_owner,target)=owner(&core,None);
        let now=COALESCE_MS+1_000;let cutoff=now-COALESCE_MS;
        let install=|thread:&str,observed_ms:i64| {
            core.decide(&ThreadId::new(thread),&[DecidedEvent::ThreadCreated {project_id:Some(ProjectId::new("watch-project")),title:"Pending page fixture".into(),workspace:Workspace {kind:WorkspaceKind::Checkout,path:"/tmp/watch-project".into(),branch:Some("main".into()),base:None},settings:ThreadSettings { approval:ApprovalMode::AgentDefault,model:None,thinking:None,profile:None, auto_compaction: None, extended_context: None, prewalk:None }}]).unwrap();
            let mut thread_owner=repository_owner.clone();thread_owner.thread_id=Some(thread.into());
            let watch=core.task_watch_install_owned(&thread_owner,target.clone(),0).unwrap();
            assert!(core.task_watch_observe(&watch,vec![],false,0).unwrap());
            assert!(core.task_watch_observe(&refresh(&core,&watch),vec![fact("state","changed",EventClass::IssueState,AuthorRole::System)],false,observed_ms).unwrap());
            watch
        };
        let expected:Vec<String>=(0..103).map(|index|format!("thread-{index:03}")).collect();
        let mut watches=Vec::new();
        // Reverse insertion and different ages cannot define the page order.
        for index in (0..expected.len()).rev() {
            let observed_ms=if index<100 {cutoff-1}else{cutoff};
            let watch=install(&expected[index],observed_ms);
            if index==0 {
                assert!(core.task_watch_observe(&refresh(&core,&watch),vec![fact("state","changed",EventClass::IssueState,AuthorRole::System),fact("second","younger same-owner event",EventClass::IssueState,AuthorRole::System)],false,now).unwrap());
            }
            watches.push(watch);
        }
        let young=install("thread-050-young",cutoff+1);
        let cancelled=install("thread-075-cancelled",cutoff-1);
        core.task_watch_control("thread-075-cancelled",&cancelled.id,WatchAction::Pause,None).unwrap();
        let null_watch=core.task_watch_install_owned(&repository_owner,target,0).unwrap();
        assert!(core.task_watch_observe(&null_watch,vec![fact("null-owner","legacy event",EventClass::IssueState,AuthorRole::System)],false,cutoff-1).unwrap());
        // A legacy pending NULL row must not become a wake candidate, even
        // though repository-only observations now cancel their model wakes.
        core.conn().execute("UPDATE task_watch_events SET wake_state='pending' WHERE watch_id=?1",[&null_watch.id]).unwrap();
        let events_before=core.task_watch_events(0,256).unwrap();
        assert_eq!(events_before.len(),107);
        let wake_states=|| {
            let conn=core.conn();let mut stmt=conn.prepare("SELECT sequence,wake_state,wake_id FROM task_watch_events ORDER BY sequence").unwrap();
            let rows=stmt.query_map([],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,String>(1)?,row.get::<_,Option<String>>(2)?))).unwrap();
            rows.collect::<std::result::Result<Vec<_>,_>>().unwrap()
        };
        let states_before=wake_states();
        assert_eq!(states_before.iter().filter(|(_,state,_)|state=="pending").count(),106);
        let mut visited=Vec::new();let mut cursor=None;let mut page_sizes=Vec::new();
        loop {
            let page=core.task_watch_pending_threads(now,cursor.as_deref()).unwrap();
            assert!(page.len()<=50);
            assert!(page.windows(2).all(|pair|pair[0]<pair[1]),"IDs must be strictly ascending within a page");
            if let Some(after)=cursor.as_deref() {assert!(page.iter().all(|thread|thread.as_str()>after),"a cursor must never repeat its boundary");}
            if page.is_empty() {break;}
            page_sizes.push(page.len());cursor=page.last().cloned();visited.extend(page);
            assert!(visited.len()<=expected.len(),"traversal must terminate without duplicate owners");
        }
        assert_eq!(page_sizes,vec![50,50,3]);assert_eq!(visited,expected,"every coalesced owner must remain reachable without duplicates");
        assert_eq!(core.task_watch_pending_threads(now,None).unwrap(),expected[..50]);
        assert_eq!(core.task_watch_pending_threads(now,Some("thread-049")).unwrap(),expected[50..100]);
        assert_eq!(core.task_watch_pending_threads(now,Some("thread-049z")).unwrap(),expected[50..100],"the cursor need not name an existing owner");
        assert_eq!(core.task_watch_pending_threads(now,Some("thread-099")).unwrap(),expected[100..]);
        assert!(core.task_watch_pending_threads(now,Some("thread-102")).unwrap().is_empty());
        assert!(core.task_watch_pending_threads(now,Some("zzzz")).unwrap().is_empty());
        assert!(core.task_watch_pending_threads(now-1,Some("thread-099")).unwrap().is_empty(),"the youngest eligible owners must wait the real coalescing interval");
        assert_eq!(core.task_watch_pending_threads(now+1,Some("thread-050")).unwrap().first().map(String::as_str),Some("thread-050-young"),"the age boundary is inclusive");
        assert!(core.task_watch_claim_wake("thread-050-young",now).unwrap().is_none());
        for watch in &watches {
            let thread=watch.thread_id.as_deref().unwrap();let expected_pending=if thread=="thread-000" {2}else{1};
            assert_eq!(core.task_watch_summaries(thread).unwrap()[0].pending_events,expected_pending,"read-only paging cannot consume an older owner's events");
        }
        assert_eq!(core.task_watch_summaries(young.thread_id.as_deref().unwrap()).unwrap()[0].pending_events,1);
        assert_eq!(core.task_watch_summaries("thread-075-cancelled").unwrap()[0].pending_events,0);
        assert_eq!(core.task_watch_events(0,256).unwrap(),events_before,"consumer history must remain unchanged");
        assert_eq!(wake_states(),states_before,"paging must not claim, cancel or discard pending events");
        println!("TASK_WATCH_PENDING_KEYSET_CONTROLS_OK");
    }

    #[test]
    fn task_watchers_native_prompt_identity_survives_fast_completed_turns() {
        let core=Core::open_in_memory().unwrap();owner(&core,Some("thread"));let thread=ThreadId::new("thread");
        let binding=crate::BindingId::generate();
        core.decide(&thread,&[DecidedEvent::BindingActivated {binding_id:binding.clone(),session:noli_protocol::NativeSessionId::new("native-session"),handle:noli_protocol::ResumeHandle(serde_json::json!({})),parent:None,branched_from:None}]).unwrap();
        assert!(core.task_watch_latest_prompt(&thread).unwrap().is_none());
        let mut previous=None;
        for id in ["z-first","a-second"] {
            let turn=noli_protocol::TurnId::new(id);
            core.decide(&thread,&[DecidedEvent::TurnSubmitted {turn_id:turn.clone(),binding_id:binding.clone(),text:"native prompt".into(),images:vec![],delivery:PromptDelivery::Prompt,context_source:None,origin:None}]).unwrap();
            core.record_observed(&thread,&[crate::ObservedEvent {binding_id:binding.clone(),generation:None,event:noli_protocol::AgentEvent::TurnEnded {turn:Some(turn.clone()),end:noli_protocol::TurnEnd::Completed,error:None}}]).unwrap();
            assert!(core.open_turns(&thread).unwrap().is_empty());assert!(!core.last_turn_failed(&thread).unwrap());
            let current=core.task_watch_latest_prompt(&thread).unwrap();
            assert_eq!(current,Some((turn,"completed".into())));assert_ne!(current,previous);previous=current;
        }
        core.apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectAdded {project_id:ProjectId::new("unrelated"),name:"Unrelated journal event".into(),path:"/tmp/watch-unrelated".into(),is_git:false,default_branch:None}],vec![]).unwrap();
        assert_eq!(core.task_watch_latest_prompt(&thread).unwrap(),previous,"unrelated journal events cannot feed back into native execution signals");
    }
}
