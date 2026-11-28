//! Durable temporal triggers, not an OMP executor. Only the owning server admits work.
use jiff::{Timestamp, ToSpan, tz::{TimeZone, AmbiguousOffset}};
use noli_ui_api::task_schedules::*;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use crate::{Core, CoreError, Result};

const ACTIVE: &str = "'pending','admitting','admitted','waiting_for_input','goal_paused','unknown'";
const COST_CAVEAT: &str = "Observed Gateway charges only; missing usage is unknown, not zero. Provider adjustments and non-Gateway work may be absent.";
/// Acknowledged due events are kept this long, then retired.
pub(crate) const DUE_RETENTION_MS: i64 = 7 * 86_400_000;
/// Due events one tick returns. A full page may leave more behind.
pub const DUE_PAGE: u32 = 128;
fn invalid(message: impl Into<String>) -> CoreError { CoreError::InvalidInput(message.into()) }
fn uid() -> String { uuid::Uuid::now_v7().to_string() }
fn state_name(state: ScheduleRunState) -> Result<String> {
    Ok(serde_json::to_value(state)?.as_str().ok_or_else(|| invalid("invalid schedule state"))?.to_owned())
}

/// The first occurrence strictly after `after_ms`. A fold produces one occurrence.
pub fn next_occurrence(timing: &ScheduleTiming, after_ms: i64) -> Result<Option<i64>> {
    match timing {
        ScheduleTiming::Once { at_ms } => {
            Timestamp::from_millisecond(*at_ms).map_err(|e| invalid(e.to_string()))?;
            Ok((*at_ms > after_ms).then_some(*at_ms))
        }
        ScheduleTiming::Interval { anchor_ms, every_ms } => {
            if *every_ms < 60_000 { return Err(invalid("Intervals must be at least one minute.")); }
            let next = if after_ms < *anchor_ms { *anchor_ms } else {
                let count = after_ms.checked_sub(*anchor_ms).and_then(|v| v.checked_div(*every_ms))
                    .and_then(|v| v.checked_add(1)).ok_or_else(|| invalid("Interval exceeds timestamp range."))?;
                anchor_ms.checked_add(count.checked_mul(*every_ms).ok_or_else(|| invalid("Interval exceeds timestamp range."))?)
                    .ok_or_else(|| invalid("Interval exceeds timestamp range."))?
            };
            Timestamp::from_millisecond(next).map_err(|e| invalid(e.to_string()))?;
            Ok(Some(next))
        }
        ScheduleTiming::Daily { timezone, hour, minute, fold, gap } => {
            if *hour > 23 || *minute > 59 { return Err(invalid("Invalid local time.")); }
            let zone = TimeZone::get(timezone).map_err(|_| invalid("Unknown IANA time zone."))?;
            let mut date = Timestamp::from_millisecond(after_ms).map_err(|e| invalid(e.to_string()))?.to_zoned(zone.clone()).date();
            for _ in 0..370 {
                let local = date.at(*hour as i8, *minute as i8, 0, 0);
                let ambiguous = zone.to_ambiguous_timestamp(local);
                let instant = match ambiguous.offset() {
                    AmbiguousOffset::Gap { .. } if matches!(gap, GapPolicy::Skip) => None,
                    AmbiguousOffset::Gap { .. } => Some(ambiguous.later()),
                    AmbiguousOffset::Fold { .. } if matches!(fold, FoldPolicy::Later) => Some(ambiguous.later()),
                    _ => Some(ambiguous.earlier()),
                };
                if let Some(instant) = instant {
                    let ms = instant.map_err(|e| invalid(e.to_string()))?.as_millisecond();
                    if ms > after_ms { return Ok(Some(ms)); }
                }
                date = date.checked_add(1.days()).map_err(|e| invalid(e.to_string()))?;
            }
            Err(invalid("No daily occurrence within a year."))
        }
    }
}

pub fn validate_spec(spec: &ScheduleSpec, machine: &str, now_ms: i64) -> Result<()> {
    if spec.machine_id != machine || machine.is_empty() { return Err(invalid("Schedules execute only on their owning machine.")); }
    if spec.name.trim().is_empty() || spec.name.len() > 200 { return Err(invalid("Enter a schedule name of at most 200 bytes.")); }
    noli_protocol::validate_prompt(&spec.prompt, &[]).map_err(invalid)?;
    if spec.project_id.is_none() && (spec.worktree || spec.base.is_some()) { return Err(invalid("Temporary workspaces cannot select Git worktrees or a base.")); }
    if !(1..=1000).contains(&spec.max_runs_per_day) || !(1000..=86_400_000).contains(&spec.max_runtime_ms)
        || !(1000..=86_400_000).contains(&spec.lateness_ms) { return Err(invalid("Invalid run, runtime or lateness budget.")); }
    if spec.goal_token_budget.is_some_and(|budget|budget==0||budget>9_007_199_254_740_991) { return Err(invalid("Native goal budget must be a positive safe integer.")); }
    next_occurrence(&spec.timing, now_ms)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DueTarget {
    Schedule { schedule_id: String, run_id: String },
    Dispatcher { project_id: String, trigger_key: String },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DueEvent { pub id: String, pub target: DueTarget, pub scheduled_ms: i64, pub observed_ms: i64 }

fn schedule(conn: &Connection, id: &str) -> Result<TaskSchedule> {
    let row = conn.query_row("SELECT revision,spec_json,paused,deleted,next_ms,created_ms FROM task_schedules WHERE id=?1", [id], |r| {
        Ok((r.get::<_,u64>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?,r.get::<_,bool>(3)?,r.get::<_,Option<i64>>(4)?,r.get::<_,i64>(5)?))
    }).optional()?.ok_or_else(|| invalid("Schedule not found."))?;
    Ok(TaskSchedule { id:id.into(),revision:row.0,spec:serde_json::from_str(&row.1)?,paused:row.2,deleted:row.3,next_ms:row.4,created_ms:row.5 })
}
fn fence(record: &TaskSchedule, machine: &str, revision: u64) -> Result<()> {
    if record.spec.machine_id != machine || record.revision != revision || record.deleted {
        return Err(invalid("Schedule changed, was deleted, or belongs to another machine. Refresh before editing."));
    }
    Ok(())
}
fn insert_run(conn: &Connection, record: &TaskSchedule, manual: bool, due: i64, now: i64, forced: Option<ScheduleRunState>) -> Result<ScheduleRun> {
    let busy: bool = conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM task_schedule_runs WHERE schedule_id=?1 AND state IN ({ACTIVE}))"), [&record.id], |r| r.get(0))?;
    let day = now.div_euclid(86_400_000) * 86_400_000;
    let count: u32 = conn.query_row("SELECT count(*) FROM task_schedule_runs WHERE schedule_id=?1 AND recorded_ms>=?2 AND recorded_ms<?3 AND state NOT IN ('skipped_overlap','skipped_budget','skipped_missed')", params![record.id,day,day+86_400_000], |r| r.get(0))?;
    let state = forced.unwrap_or(if busy { ScheduleRunState::SkippedOverlap } else if count >= record.spec.max_runs_per_day { ScheduleRunState::SkippedBudget } else { ScheduleRunState::Pending });
    let ended = (state != ScheduleRunState::Pending).then_some(now);
    let run = ScheduleRun { id:uid(),schedule_id:record.id.clone(),schedule_revision:record.revision,manual,scheduled_ms:due,recorded_ms:now,started_ms:None,ended_ms:ended,state,thread_id:uid(),command_id:uid(),turn_id:uid(),native_binding_id:None,native_goal_id:None,detail:None,observed_cost_usd:None,cost_caveat:COST_CAVEAT.into() };
    conn.execute("INSERT INTO task_schedule_runs(id,schedule_id,schedule_revision,manual,scheduled_ms,recorded_ms,ended_ms,state,thread_id,command_id,turn_id,spec_json,creator_scope) SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,spec_json,creator_scope FROM task_schedules WHERE id=?2 AND revision=?3",params![run.id,run.schedule_id,run.schedule_revision,manual,due,now,ended,state_name(state)?,run.thread_id,run.command_id,run.turn_id])?;
    if state == ScheduleRunState::Pending {
        insert_due(conn,&record.spec.machine_id,&run.id,&DueTarget::Schedule {schedule_id:record.id.clone(),run_id:run.id.clone()},due,now)?;
    }
    Ok(run)
}
fn insert_due(conn: &Connection, machine: &str, id: &str, target: &DueTarget, due: i64, now: i64) -> Result<()> {
    // The id deduplicates: a dispatcher id is its target plus due time, and
    // dispatcher rows are retained, so a delivered wake is never re-issued.
    conn.execute("INSERT OR IGNORE INTO task_schedule_due(id,machine_id,target_json,scheduled_ms,observed_ms) VALUES(?1,?2,?3,?4,?5)",params![id,machine,serde_json::to_string(target)?,due,now])?;
    Ok(())
}
fn run_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScheduleRun> {
    let state: String = r.get(8)?;
    let state = serde_json::from_value(serde_json::Value::String(state)).map_err(|e| rusqlite::Error::FromSqlConversionFailure(8,rusqlite::types::Type::Text,Box::new(e)))?;
    Ok(ScheduleRun {id:r.get(0)?,schedule_id:r.get(1)?,schedule_revision:r.get(2)?,manual:r.get(3)?,scheduled_ms:r.get(4)?,recorded_ms:r.get(5)?,started_ms:r.get(6)?,ended_ms:r.get(7)?,state,thread_id:r.get(9)?,command_id:r.get(10)?,turn_id:r.get(11)?,detail:r.get(12)?,observed_cost_usd:r.get(13)?,native_binding_id:r.get(14)?,native_goal_id:r.get(15)?,cost_caveat:COST_CAVEAT.into()})
}
const RUN_COLUMNS: &str = "id,schedule_id,schedule_revision,manual,scheduled_ms,recorded_ms,started_ms,ended_ms,state,thread_id,command_id,turn_id,detail,observed_cost_usd,native_binding_id,native_goal_id";

impl Core {
    pub fn task_schedule(&self, id: &str) -> Result<TaskSchedule> { schedule(&*self.read()?,id) }
    pub fn task_schedules(&self, machine: &str) -> Result<Vec<TaskSchedule>> {
        let conn=self.read()?;
        let ids=conn.prepare_cached("SELECT id FROM task_schedules WHERE machine_id=?1 AND deleted=0 ORDER BY created_ms,id")?.query_map([machine],|r|r.get::<_,String>(0))?.collect::<std::result::Result<Vec<_>,_>>()?;
        ids.iter().map(|id|schedule(&conn,id)).collect()
    }
    /// `creator_scope` is derived by authenticated RPC dispatch, never supplied by a request body.
    pub fn save_task_schedule(&self, machine: &str, creator_scope: &str, id: Option<&str>, expected: Option<u64>, spec: &ScheduleSpec, now: i64) -> Result<TaskSchedule> {
        validate_spec(spec,machine,now)?;
        if creator_scope.is_empty() { return Err(invalid("Authenticated schedule creator is required.")); }
        let mut conn=self.conn(); let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id=match id {
            Some(id)=>{ let record=schedule(&tx,id)?; fence(&record,machine,expected.ok_or_else(||invalid("Schedule revision is required."))?)?;
                tx.execute("UPDATE task_schedules SET revision=revision+1,spec_json=?2,next_ms=?3,creator_scope=?4 WHERE id=?1",params![id,serde_json::to_string(spec)?,next_occurrence(&spec.timing,now)?,creator_scope])?;
                tx.execute("UPDATE task_schedule_runs SET state='cancelled',ended_ms=?2,detail='Schedule edited before admission' WHERE schedule_id=?1 AND state='pending'",params![id,now])?;
                id.to_owned() },
            None=>{if expected.is_some(){return Err(invalid("New schedules have no expected revision."));} let id=uid();
                tx.execute("INSERT INTO task_schedules(id,machine_id,revision,creator_scope,spec_json,paused,next_ms,created_ms) VALUES(?1,?2,1,?3,?4,0,?5,?6)",params![id,machine,creator_scope,serde_json::to_string(spec)?,next_occurrence(&spec.timing,now)?,now])?; id }
        };
        let result=schedule(&tx,&id)?; tx.commit()?; Ok(result)
    }
    pub fn set_task_schedule_state(&self,machine:&str,id:&str,expected:u64,paused:bool,deleted:bool,now:i64)->Result<TaskSchedule>{
        let mut conn=self.conn();let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record=schedule(&tx,id)?;fence(&record,machine,expected)?;
        let next=if paused||deleted{record.next_ms}else{next_occurrence(&record.spec.timing,now)?};
        tx.execute("UPDATE task_schedules SET revision=revision+1,paused=?2,deleted=?3,next_ms=?4 WHERE id=?1",params![id,paused,deleted,next])?;
        tx.execute("UPDATE task_schedule_runs SET state='cancelled',ended_ms=?2,detail='Schedule paused, resumed or deleted before admission' WHERE schedule_id=?1 AND state='pending'",params![id,now])?;
        let result=schedule(&tx,id)?;tx.commit()?;Ok(result)
    }
    pub fn run_task_schedule_now(&self,machine:&str,id:&str,expected:u64,now:i64)->Result<ScheduleRun>{
        let mut conn=self.conn();let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record=schedule(&tx,id)?;fence(&record,machine,expected)?;
        // Explicit manual intent is allowed while paused, without resuming the timer.
        let run=insert_run(&tx,&record,true,now,now,None)?;tx.commit()?;Ok(run)
    }
    pub fn schedule_tick(&self,machine:&str,now:i64)->Result<Vec<DueEvent>>{
        let mut conn=self.conn();let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids=tx.prepare_cached("SELECT id FROM task_schedules WHERE machine_id=?1 AND paused=0 AND deleted=0 AND next_ms<=?2 ORDER BY next_ms,id LIMIT 128")?.query_map(params![machine,now],|r|r.get::<_,String>(0))?.collect::<std::result::Result<Vec<_>,_>>()?;
        for id in ids {let record=schedule(&tx,&id)?;let due=record.next_ms.ok_or_else(||invalid("Due schedule has no occurrence."))?;
            let missed=now.saturating_sub(due)>record.spec.lateness_ms;
            let forced=(missed&&matches!(record.spec.missed,MissedRunPolicy::Skip)).then_some(ScheduleRunState::SkippedMissed);
            insert_run(&tx,&record,false,due,now,forced)?;
            tx.execute("UPDATE task_schedules SET next_ms=?2 WHERE id=?1",params![id,next_occurrence(&record.spec.timing,now)?])?;
        }
        let wakes=tx.prepare_cached("SELECT project_id,trigger_key,due_ms FROM task_schedule_wakes WHERE machine_id=?1 AND due_ms<=?2 ORDER BY due_ms LIMIT 128")?.query_map(params![machine,now],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
        for (project,key,due) in wakes {
            let id=serde_json::to_string(&("dispatcher",machine,&project,&key,due))?;
            insert_due(&tx,machine,&id,&DueTarget::Dispatcher{project_id:project.clone(),trigger_key:key.clone()},due,now)?;
            tx.execute("DELETE FROM task_schedule_wakes WHERE machine_id=?1 AND project_id=?2 AND trigger_key=?3",params![machine,project,key])?;
        }
        tx.commit()?;drop(conn);self.pending_schedule_due(machine,DUE_PAGE)
    }
    /// The earliest durable occurrence or dispatcher wake this machine owns.
    /// Read once per worker pass so it can sleep until then. Each `min()` is
    /// one seek: `task_schedules_due` and `task_schedule_wakes_due`.
    pub fn next_schedule_due(&self, machine: &str) -> Result<Option<i64>> {
        let conn = self.read()?;
        let schedule:Option<i64>=conn.prepare_cached("SELECT min(next_ms) FROM task_schedules WHERE machine_id=?1 AND paused=0 AND deleted=0")?.query_row([machine],|r|r.get(0))?;
        let wake:Option<i64>=conn.prepare_cached("SELECT min(due_ms) FROM task_schedule_wakes WHERE machine_id=?1")?.query_row([machine],|r|r.get(0))?;
        Ok(match (schedule,wake) {(Some(schedule),Some(wake))=>Some(schedule.min(wake)),(schedule,wake)=>schedule.or(wake)})
    }
    pub fn upsert_dispatcher_wake(&self,machine_id:&str,project_id:&str,trigger_key:&str,due_ms:i64)->Result<()>{
        if [machine_id,project_id,trigger_key].iter().any(|s|s.is_empty()||s.len()>256){return Err(invalid("Invalid dispatcher wake identity."));}
        Timestamp::from_millisecond(due_ms).map_err(|e|invalid(e.to_string()))?;
        let mut conn=self.conn();let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let target=serde_json::to_string(&DueTarget::Dispatcher{project_id:project_id.into(),trigger_key:trigger_key.into()})?;
        tx.execute("UPDATE task_schedule_due SET acknowledged=1 WHERE machine_id=?1 AND acknowledged=0 AND kind='dispatcher' AND target_json=?2 AND scheduled_ms<>?3",params![machine_id,target,due_ms])?;
        tx.execute("INSERT INTO task_schedule_wakes(machine_id,project_id,trigger_key,due_ms) VALUES(?1,?2,?3,?4) ON CONFLICT(machine_id,project_id,trigger_key) DO UPDATE SET due_ms=excluded.due_ms",params![machine_id,project_id,trigger_key,due_ms])?;
        tx.commit()?;Ok(())
    }
    pub fn cancel_dispatcher_wake(&self,machine_id:&str,project_id:&str,trigger_key:&str)->Result<()>{
        let mut conn=self.conn();let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM task_schedule_wakes WHERE machine_id=?1 AND project_id=?2 AND trigger_key=?3",params![machine_id,project_id,trigger_key])?;
        let target=serde_json::to_string(&DueTarget::Dispatcher{project_id:project_id.into(),trigger_key:trigger_key.into()})?;
        tx.execute("UPDATE task_schedule_due SET acknowledged=1 WHERE machine_id=?1 AND acknowledged=0 AND kind='dispatcher' AND target_json=?2",params![machine_id,target])?;tx.commit()?;Ok(())
    }
    pub fn pending_schedule_due(&self,machine_id:&str,limit:u32)->Result<Vec<DueEvent>>{
        let conn=self.read()?;let mut stmt=conn.prepare_cached("SELECT id,target_json,scheduled_ms,observed_ms FROM task_schedule_due WHERE machine_id=?1 AND acknowledged=0 ORDER BY kind DESC,observed_ms,id LIMIT ?2")?;
        let rows=stmt.query_map(params![machine_id,limit.clamp(1,256)],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?)))?;
        rows.map(|r|{let(id,target,scheduled_ms,observed_ms)=r?;Ok(DueEvent{id,target:serde_json::from_str(&target)?,scheduled_ms,observed_ms})}).collect()
    }
    /// Dispatcher consumers drain independently of held native schedule admissions.
    pub fn pending_dispatcher_schedule_due(&self,machine_id:&str,limit:u32)->Result<Vec<DueEvent>>{
        let conn=self.read()?;let mut stmt=conn.prepare_cached("SELECT id,target_json,scheduled_ms,observed_ms FROM task_schedule_due WHERE machine_id=?1 AND acknowledged=0 AND kind='dispatcher' ORDER BY observed_ms,id LIMIT ?2")?;
        let rows=stmt.query_map(params![machine_id,limit.clamp(1,256)],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?)))?;
        rows.map(|r|{let(id,target,scheduled_ms,observed_ms)=r?;Ok(DueEvent{id,target:serde_json::from_str(&target)?,scheduled_ms,observed_ms})}).collect()
    }
    /// Acknowledging also retires this machine's acknowledged schedule-run
    /// events observed [`DUE_RETENTION_MS`] before the one acknowledged now (the
    /// observation clock, not the wall clock). Their ids are run ids, which are
    /// never re-issued. Dispatcher events are kept: their id (target plus due
    /// time) is the exact record that a wake was delivered, and a repeated
    /// wake must stay deduplicated however old it is. One indexed delete of
    /// only the expired rows; a repeated acknowledgement writes nothing.
    pub fn ack_schedule_due(&self,event_id:&str)->Result<()>{
        let mut conn=self.conn();let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let acked:Option<(String,i64)>=tx.prepare_cached("UPDATE task_schedule_due SET acknowledged=1 WHERE id=?1 AND acknowledged=0 RETURNING machine_id,observed_ms")?
            .query_row([event_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if let Some((machine,observed))=acked {
            let horizon=observed.saturating_sub(DUE_RETENTION_MS);
            tx.prepare_cached("DELETE FROM task_schedule_due WHERE acknowledged=1 AND kind='schedule' AND observed_ms<?1 AND scheduled_ms<?1 AND machine_id=?2")?
                .execute(params![horizon,machine])?;
        }
        tx.commit()?;Ok(())
    }
    pub fn task_schedule_run(&self,id:&str)->Result<ScheduleRun>{
        self.read()?.query_row(&format!("SELECT {RUN_COLUMNS} FROM task_schedule_runs WHERE id=?1"),[id],run_row).map_err(Into::into)
    }
    pub fn bind_schedule_goal(&self,run:&ScheduleRun,binding:&str,goal:Option<&str>)->Result<bool>{
        Ok(self.conn().execute("UPDATE task_schedule_runs SET native_binding_id=?2,native_goal_id=COALESCE(?3,native_goal_id) WHERE id=?1 AND state='admitting' AND (native_binding_id IS NULL OR native_binding_id=?2) AND (native_goal_id IS NULL OR native_goal_id=?3)",params![run.id,binding,goal])?==1)
    }
    pub fn schedule_goal_owns_binding(&self,run:&ScheduleRun)->Result<bool>{
        Ok(self.read()?.query_row("SELECT EXISTS(SELECT 1 FROM bindings WHERE id=?1 AND thread_id=?2 AND state='active') AND NOT EXISTS(SELECT 1 FROM turns WHERE thread_id=?2)",params![run.native_binding_id,run.thread_id],|r|r.get(0))?)
    }
    pub fn schedule_waiting_for_input(&self,thread:&str)->Result<bool>{
        Ok(self.read()?.query_row("SELECT EXISTS(SELECT 1 FROM input_requests WHERE thread_id=?1 AND state='live')",[thread],|r|r.get(0))?)
    }
    pub fn schedule_native_admission_failed(&self,run:&ScheduleRun)->Result<bool>{
        Ok(self.read()?.query_row("SELECT EXISTS(SELECT 1 FROM operations WHERE command_id=?1 AND thread_id=?2 AND state IN ('failed','abandoned'))",params![run.command_id,run.thread_id],|r|r.get(0))?)
    }
    /// A budget must never stop a later human turn or a replaced native binding.
    pub fn schedule_run_owns_current_turn(&self,run:&ScheduleRun)->Result<bool>{
        Ok(self.read()?.query_row("SELECT EXISTS(SELECT 1 FROM turns t JOIN bindings b ON b.id=t.binding_id WHERE t.id=?1 AND t.thread_id=?2 AND b.state='active' AND t.id=(SELECT id FROM turns WHERE thread_id=?2 ORDER BY created_ms DESC,rowid DESC LIMIT 1))",params![run.turn_id,run.thread_id],|r|r.get(0))?)
    }
    pub fn task_schedule_run_spec(&self,id:&str)->Result<ScheduleSpec>{
        let json:String=self.read()?.query_row("SELECT spec_json FROM task_schedule_runs WHERE id=?1",[id],|r|r.get(0))?;
        Ok(serde_json::from_str(&json)?)
    }
    pub fn task_schedule_history(&self,id:&str,before:Option<&ScheduleHistoryCursor>,limit:u32)->Result<ScheduleHistoryPage>{
        let limit=limit.clamp(1,100) as usize;
        let conn=self.read()?;
        let mut runs:Vec<ScheduleRun>=if let Some(before)=before {
            if before.run_id.is_empty() || before.run_id.len()>128 {return Err(invalid("Invalid schedule history cursor."));}
            conn.prepare_cached(&format!("SELECT {RUN_COLUMNS} FROM task_schedule_runs WHERE schedule_id=?1 AND (recorded_ms,id)<(?2,?3) ORDER BY recorded_ms DESC,id DESC LIMIT ?4"))?
                .query_map(params![id,before.recorded_ms,before.run_id,limit as u32+1],run_row)?.collect::<std::result::Result<Vec<_>,_>>()?
        } else {
            conn.prepare_cached(&format!("SELECT {RUN_COLUMNS} FROM task_schedule_runs WHERE schedule_id=?1 ORDER BY recorded_ms DESC,id DESC LIMIT ?2"))?
                .query_map(params![id,limit as u32+1],run_row)?.collect::<std::result::Result<Vec<_>,_>>()?
        };
        let next_cursor=if runs.len()>limit {
            runs.truncate(limit);
            runs.last().map(|run|ScheduleHistoryCursor {recorded_ms:run.recorded_ms,run_id:run.id.clone()})
        } else {None};
        Ok(ScheduleHistoryPage {runs,next_cursor})
    }
    /// Claim is durable before workspace creation. Interrupted claims remain unknown, never replayed.
    pub fn claim_schedule_run(&self,machine:&str,id:&str,now:i64)->Result<bool>{
        let conn=self.conn();
        Ok(conn.execute("UPDATE task_schedule_runs SET state='admitting',started_ms=?3 WHERE id=?1 AND state='pending' AND (SELECT count(*) FROM task_schedule_runs r JOIN task_schedules s ON s.id=r.schedule_id WHERE s.machine_id=?2 AND r.state IN ('admitting','admitted','waiting_for_input','goal_paused','unknown'))<64 AND EXISTS(SELECT 1 FROM task_schedules s WHERE s.id=task_schedule_runs.schedule_id AND s.machine_id=?2 AND s.deleted=0 AND s.revision=task_schedule_runs.schedule_revision AND (s.paused=0 OR task_schedule_runs.manual=1))",params![id,machine,now])?==1)
    }
    pub fn update_schedule_run(&self,id:&str,expected:ScheduleRunState,next:ScheduleRunState,ended:Option<i64>,detail:Option<&str>,cost:Option<f64>)->Result<bool>{
        if cost.is_some_and(|v|!v.is_finite()||v<0.0){return Err(invalid("Invalid observed schedule cost."));}
        Ok(self.conn().execute("UPDATE task_schedule_runs SET state=?3,ended_ms=?4,detail=?5,observed_cost_usd=?6 WHERE id=?1 AND state=?2",params![id,state_name(expected)?,state_name(next)?,ended,detail,cost])?==1)
    }
    pub fn active_schedule_runs(&self,machine:&str)->Result<Vec<ScheduleRun>>{
        let conn=self.read()?;let sql=format!("SELECT {RUN_COLUMNS} FROM task_schedule_runs WHERE schedule_id IN(SELECT id FROM task_schedules WHERE machine_id=?1) AND state IN ({ACTIVE}) ORDER BY state='pending',recorded_ms,id LIMIT 256");
        Ok(conn.prepare(&sql)?.query_map([machine],run_row)?.collect::<std::result::Result<Vec<_>,_>>()?)
    }
    pub fn recover_schedule_runs(&self,machine:&str)->Result<usize>{
        Ok(self.conn().execute("UPDATE task_schedule_runs SET state='unknown',detail='Server restarted during admission or execution; native correlation must be reconciled. No automatic replay.' WHERE schedule_id IN(SELECT id FROM task_schedules WHERE machine_id=?1) AND state IN ('admitting','admitted','waiting_for_input')",[machine])?)
    }
    /// Reads the exact ordinary turn projection, not prompt text or renderer state.
    pub fn schedule_native_state(&self, run: &ScheduleRun) -> Result<Option<(ScheduleRunState, Option<String>)>> {
        let conn = self.read()?;
        let turn: Option<(String, Option<String>)> = conn.query_row(
            "SELECT state,error FROM turns WHERE id=?1 AND thread_id=?2",
            params![run.turn_id,run.thread_id], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((state, detail)) = turn else { return Ok(None); };
        let waiting: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM input_requests WHERE thread_id=?1 AND state='live')", [&run.thread_id], |r|r.get(0))?;
        let state = match state.as_str() {
            "completed" => ScheduleRunState::Completed,
            "failed" => ScheduleRunState::Failed,
            "interrupted" => ScheduleRunState::Cancelled,
            "sent" if waiting => ScheduleRunState::WaitingForInput,
            "sent" => ScheduleRunState::Admitted,
            _ => ScheduleRunState::Unknown,
        };
        Ok(Some((state,detail)))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used,clippy::expect_used)]
mod tests {
    use super::*;
    fn ms(value:&str)->i64 { value.parse::<Timestamp>().unwrap().as_millisecond() }
    fn spec()->ScheduleSpec { ScheduleSpec {
        name:"Daily review".into(),machine_id:"owner".into(),project_id:None,worktree:false,base:None,
        settings:noli_ui_api::ThreadSettings { prewalk:None, auto_compaction: None, extended_context: None, approval:noli_ui_api::ApprovalMode::AlwaysAsk,model:None,thinking:None,profile:None },
        prompt:"Review the current task.".into(),timing:ScheduleTiming::Interval{anchor_ms:60_000,every_ms:60_000},missed:MissedRunPolicy::Coalesce,
        lateness_ms:1000,max_runs_per_day:2,max_runtime_ms:60_000,goal_token_budget:None,
    } }
    fn save(core:&Core)->TaskSchedule {core.save_task_schedule("owner","authenticated-test-controller",None,None,&spec(),0).unwrap()}
    #[test]
    fn history_compound_cursor_preserves_every_equal_timestamp_run() {
        let core=Core::open_in_memory().unwrap(); let schedule=save(&core);
        let mut expected=Vec::new();
        for recorded_ms in std::iter::once(999).chain(std::iter::repeat_n(1000,205)).chain(std::iter::once(1001)) {
            let run=core.run_task_schedule_now("owner",&schedule.id,schedule.revision,recorded_ms).unwrap();
            expected.push((run.recorded_ms,run.id));
        }
        expected.sort_unstable_by(|left,right|right.cmp(left));
        let mut before=None; let mut observed=Vec::new(); let mut page_sizes=Vec::new();
        loop {
            let page=core.task_schedule_history(&schedule.id,before.as_ref(),100).unwrap();
            page_sizes.push(page.runs.len());
            observed.extend(page.runs.into_iter().map(|run|(run.recorded_ms,run.id)));
            before=page.next_cursor;
            if before.is_none() {break;}
            assert!(page_sizes.len()<4,"The cursor must make forward progress");
        }
        assert_eq!(page_sizes,vec![100,100,7]); assert_eq!(observed,expected);
        let last=ScheduleHistoryCursor {recorded_ms:observed.last().unwrap().0,run_id:observed.last().unwrap().1.clone()};
        let exhausted=core.task_schedule_history(&schedule.id,Some(&last),100).unwrap();
        assert!(exhausted.runs.is_empty()); assert!(exhausted.next_cursor.is_none());
        let other=save(&core);
        assert!(core.task_schedule_history(&other.id,None,100).unwrap().runs.is_empty());
    }
    #[test]
    fn dst_fold_fires_once_and_gap_policy_is_explicit() {
        let daily=|hour,fold,gap|ScheduleTiming::Daily{timezone:"America/New_York".into(),hour,minute:30,fold,gap};
        let before=ms("2026-11-01T00:00:00Z");
        let early=next_occurrence(&daily(1,FoldPolicy::Earlier,GapPolicy::Skip),before).unwrap().unwrap();
        let late=next_occurrence(&daily(1,FoldPolicy::Later,GapPolicy::Skip),before).unwrap().unwrap();
        assert_eq!(early,ms("2026-11-01T05:30:00Z"));assert_eq!(late,early+3_600_000);
        assert_eq!(next_occurrence(&daily(1,FoldPolicy::Earlier,GapPolicy::Skip),early).unwrap(),Some(ms("2026-11-02T06:30:00Z")));
        let spring=ms("2026-03-08T00:00:00Z");
        assert_eq!(next_occurrence(&daily(2,FoldPolicy::Earlier,GapPolicy::Skip),spring).unwrap(),Some(ms("2026-03-09T06:30:00Z")));
        assert_eq!(next_occurrence(&daily(2,FoldPolicy::Earlier,GapPolicy::ShiftForward),spring).unwrap(),Some(ms("2026-03-08T07:30:00Z")));
    }
    #[test]
    fn downtime_coalesces_and_duplicate_ticks_do_not_create_work() {
        let core=Core::open_in_memory().unwrap();let s=save(&core);
        for _ in 0..10 {core.schedule_tick("owner",86_400_000).unwrap();}
        let runs=core.task_schedule_history(&s.id,None,100).unwrap().runs;assert_eq!(runs.len(),1);
        assert_eq!(runs[0].scheduled_ms,60_000);assert_eq!(runs[0].state,ScheduleRunState::Pending);
        assert_eq!(core.task_schedule(&s.id).unwrap().next_ms,Some(86_460_000));
        let mut skip=spec();skip.missed=MissedRunPolicy::Skip;
        let other=core.save_task_schedule("owner","controller",None,None,&skip,0).unwrap();
        core.schedule_tick("owner",86_400_000).unwrap();
        assert_eq!(core.task_schedule_history(&other.id,None,10).unwrap().runs[0].state,ScheduleRunState::SkippedMissed);
    }
    #[test]
    fn pause_delete_restart_and_manual_intent_remain_distinct() {
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("schedules.sqlite");
        let core=Core::open(&path).unwrap();let s=save(&core);
        let paused=core.set_task_schedule_state("owner",&s.id,s.revision,true,false,1).unwrap();drop(core);
        let core=Core::open(&path).unwrap();assert!(core.schedule_tick("owner",60_000).unwrap().is_empty());
        let run=core.run_task_schedule_now("owner",&s.id,paused.revision,60_000).unwrap();assert!(run.manual);
        assert!(core.task_schedule(&s.id).unwrap().paused);
        let deleted=core.set_task_schedule_state("owner",&s.id,paused.revision,true,true,60_001).unwrap();
        assert!(!core.claim_schedule_run("owner",&run.id,60_002).unwrap());assert!(deleted.deleted);drop(core);
        let core=Core::open(&path).unwrap();assert!(core.task_schedules("owner").unwrap().is_empty());
        assert!(core.run_task_schedule_now("owner",&s.id,deleted.revision,70_000).is_err());
    }
    #[test]
    fn stale_edit_foreign_machine_and_claim_races_fail_closed() {
        let core=std::sync::Arc::new(Core::open_in_memory().unwrap());let s=save(&core);
        assert!(core.run_task_schedule_now("other",&s.id,s.revision,0).is_err());
        assert!(core.save_task_schedule("owner","controller",Some(&s.id),Some(999),&spec(),0).is_err());
        assert!(core.schedule_tick("other",60_000).unwrap().is_empty());
        core.schedule_tick("owner",60_000).unwrap();let run=core.task_schedule_history(&s.id,None,1).unwrap().runs.remove(0);
        let workers:Vec<_>=(0..8).map(|_|{let core=core.clone();let id=run.id.clone();std::thread::spawn(move||core.claim_schedule_run("owner",&id,60_001).unwrap())}).collect();
        assert_eq!(workers.into_iter().map(|w|usize::from(w.join().unwrap())).sum::<usize>(),1);
        assert_eq!(core.recover_schedule_runs("owner").unwrap(),1);
        assert_eq!(core.task_schedule_run(&run.id).unwrap().state,ScheduleRunState::Unknown);
        assert!(!core.claim_schedule_run("owner",&run.id,60_002).unwrap());
    }
    #[test]
    fn unknown_and_pending_approval_hold_overlap_and_manual_uses_daily_budget() {
        let core=Core::open_in_memory().unwrap();let s=save(&core);
        let first=core.run_task_schedule_now("owner",&s.id,1,1).unwrap();
        assert!(core.update_schedule_run(&first.id,ScheduleRunState::Pending,ScheduleRunState::WaitingForInput,None,None,None).unwrap());
        assert_eq!(core.run_task_schedule_now("owner",&s.id,1,2).unwrap().state,ScheduleRunState::SkippedOverlap);
        core.update_schedule_run(&first.id,ScheduleRunState::WaitingForInput,ScheduleRunState::Unknown,None,None,None).unwrap();
        assert_eq!(core.run_task_schedule_now("owner",&s.id,1,3).unwrap().state,ScheduleRunState::SkippedOverlap);
        core.update_schedule_run(&first.id,ScheduleRunState::Unknown,ScheduleRunState::Cancelled,Some(4),None,None).unwrap();
        let second=core.run_task_schedule_now("owner",&s.id,1,5).unwrap();
        core.update_schedule_run(&second.id,ScheduleRunState::Pending,ScheduleRunState::Completed,Some(6),None,None).unwrap();
        assert_eq!(core.run_task_schedule_now("owner",&s.id,1,7).unwrap().state,ScheduleRunState::SkippedBudget);
        assert_eq!(core.run_task_schedule_now("owner",&s.id,1,86_400_000).unwrap().state,ScheduleRunState::Pending);
    }
    #[test]
    fn edit_preserves_run_policy_and_cancels_unadmitted_revision() {
        let core=Core::open_in_memory().unwrap();let s=save(&core);
        let run=core.run_task_schedule_now("owner",&s.id,1,1).unwrap();
        let mut replacement=spec();replacement.prompt="Different intent".into();replacement.max_runtime_ms=120_000;
        core.save_task_schedule("owner","controller",Some(&s.id),Some(1),&replacement,2).unwrap();
        assert_eq!(core.task_schedule_run_spec(&run.id).unwrap().prompt,s.spec.prompt);
        assert_eq!(core.task_schedule_run(&run.id).unwrap().state,ScheduleRunState::Cancelled);
        assert!(!core.claim_schedule_run("owner",&run.id,3).unwrap());
    }
    #[test]
    fn dispatcher_wakes_survive_restart_dedupe_and_cancel() {
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("due.sqlite");
        let core=Core::open(&path).unwrap();core.upsert_dispatcher_wake("owner","project","retry",100).unwrap();drop(core);
        let core=Core::open(&path).unwrap();assert!(core.schedule_tick("other",100).unwrap().is_empty());
        let event=core.schedule_tick("owner",100).unwrap().remove(0);
        core.upsert_dispatcher_wake("owner","project","retry",100).unwrap();
        assert_eq!(core.schedule_tick("owner",101).unwrap().len(),1);
        core.ack_schedule_due(&event.id).unwrap();
        core.upsert_dispatcher_wake("owner","project","retry",100).unwrap();
        assert!(core.schedule_tick("owner",102).unwrap().is_empty());
        core.upsert_dispatcher_wake("owner","project","retry",200).unwrap();core.cancel_dispatcher_wake("owner","project","retry").unwrap();
        assert!(core.schedule_tick("owner",300).unwrap().is_empty());
    }
    #[test]
    fn next_due_is_the_earliest_enabled_occurrence_or_wake_of_this_machine() {
        let core=Core::open_in_memory().unwrap();
        assert_eq!(core.next_schedule_due("owner").unwrap(),None);
        let s=save(&core);
        assert_eq!(core.next_schedule_due("owner").unwrap(),Some(60_000));
        assert_eq!(core.next_schedule_due("other").unwrap(),None);
        core.upsert_dispatcher_wake("owner","project","retry",30_000).unwrap();
        assert_eq!(core.next_schedule_due("owner").unwrap(),Some(30_000));
        core.cancel_dispatcher_wake("owner","project","retry").unwrap();
        core.set_task_schedule_state("owner",&s.id,s.revision,true,false,1).unwrap();
        assert_eq!(core.next_schedule_due("owner").unwrap(),None,"a paused schedule has no deadline");
    }
    #[test]
    fn invalid_goal_budgets_timezones_and_small_intervals_are_rejected() {
        let core=Core::open_in_memory().unwrap();let mut value=spec();value.goal_token_budget=Some(1000);
        assert!(core.save_task_schedule("owner","controller",None,None,&value,0).is_ok());
        for budget in [0,9_007_199_254_740_992] {value.goal_token_budget=Some(budget);assert!(core.save_task_schedule("owner","controller",None,None,&value,0).is_err());}
        assert!(next_occurrence(&ScheduleTiming::Interval{anchor_ms:0,every_ms:1},0).is_err());
        assert!(next_occurrence(&ScheduleTiming::Daily{timezone:"Unknown/Zone".into(),hour:9,minute:0,fold:FoldPolicy::Earlier,gap:GapPolicy::Skip},0).is_err());
        assert_eq!(next_occurrence(&ScheduleTiming::Once{at_ms:1},1).unwrap(),None);
    }
    #[test]
    fn native_goal_identity_and_pause_survive_restart_without_replay(){
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("goal.sqlite");
        let core=Core::open(&path).unwrap();let mut value=spec();value.goal_token_budget=Some(1000);
        let schedule=core.save_task_schedule("owner","controller",None,None,&value,0).unwrap();
        let run=core.run_task_schedule_now("owner",&schedule.id,1,1).unwrap();
        assert!(core.claim_schedule_run("owner",&run.id,2).unwrap());
        assert!(core.bind_schedule_goal(&run,"native-binding",None).unwrap());
        assert!(core.bind_schedule_goal(&run,"native-binding",Some("native-goal")).unwrap());
        assert!(!core.bind_schedule_goal(&run,"other-binding",Some("native-goal")).unwrap());
        assert!(!core.bind_schedule_goal(&run,"native-binding",Some("other-goal")).unwrap());
        core.update_schedule_run(&run.id,ScheduleRunState::Admitting,ScheduleRunState::GoalPaused,None,None,None).unwrap();drop(core);
        let core=Core::open(&path).unwrap();assert_eq!(core.recover_schedule_runs("owner").unwrap(),0);
        let restored=core.task_schedule_run(&run.id).unwrap();assert_eq!(restored.native_goal_id.as_deref(),Some("native-goal"));
        assert_eq!(restored.native_binding_id.as_deref(),Some("native-binding"));assert_eq!(restored.state,ScheduleRunState::GoalPaused);
        assert!(!core.claim_schedule_run("owner",&run.id,3).unwrap());
        assert_eq!(core.run_task_schedule_now("owner",&schedule.id,1,4).unwrap().state,ScheduleRunState::SkippedOverlap);
    }
    #[test]
    fn acknowledging_retires_only_expired_acknowledged_schedule_events() {
        let core=Core::open_in_memory().unwrap();
        let now=40*86_400_000_i64;let old=now-DUE_RETENTION_MS-1;let recent=now-DUE_RETENTION_MS+1;
        let schedule=|key:&str|serde_json::to_string(&DueTarget::Schedule{schedule_id:"s".into(),run_id:key.into()}).unwrap();
        let dispatcher=|key:&str|serde_json::to_string(&DueTarget::Dispatcher{project_id:"p".into(),trigger_key:key.into()}).unwrap();
        {
            let conn=core.conn();
            for (id,machine,ms,acknowledged,target) in [("old-acked","owner",old,1,schedule("old-acked")),("recent-acked","owner",recent,1,schedule("recent-acked")),
                ("old-pending","owner",old,0,schedule("old-pending")),("other-machine","other",old,1,schedule("other-machine")),
                ("old-dispatcher","owner",old,1,dispatcher("old")),("to-ack","owner",now,0,schedule("to-ack"))] {
                conn.execute("INSERT INTO task_schedule_due(id,machine_id,target_json,scheduled_ms,observed_ms,acknowledged) VALUES(?1,?2,?3,?4,?4,?5)",params![id,machine,target,ms,acknowledged]).unwrap();
            }
        }
        core.ack_schedule_due("to-ack").unwrap();
        let ids=|core:&Core|core.conn().prepare("SELECT id FROM task_schedule_due ORDER BY id").unwrap().query_map([],|r|r.get::<_,String>(0)).unwrap().collect::<std::result::Result<Vec<_>,_>>().unwrap();
        assert_eq!(ids(&core),["old-dispatcher","old-pending","other-machine","recent-acked","to-ack"],
            "pending events and dispatcher delivery records are never retired, however old");
        assert_eq!(core.pending_schedule_due("owner",10).unwrap().iter().map(|e|e.id.as_str()).collect::<Vec<_>>(),["old-pending"]);
        // A repeated acknowledgement writes nothing.
        let changes=core.conn().total_changes();
        core.ack_schedule_due("to-ack").unwrap();
        assert_eq!(core.conn().total_changes(),changes);
    }
    #[test]
    fn dispatcher_dedup_is_exact_per_delivered_wake_across_retention() {
        let core=Core::open_in_memory().unwrap();
        core.upsert_dispatcher_wake("owner","project","retry",500).unwrap();
        let first=core.schedule_tick("owner",500).unwrap().remove(0);
        core.ack_schedule_due(&first.id).unwrap();
        // A later acknowledgement, over a week on, runs the retention pass.
        let later=500+DUE_RETENTION_MS+86_400_000;
        core.upsert_dispatcher_wake("owner","project","budget",later).unwrap();
        let second=core.schedule_tick("owner",later).unwrap().remove(0);
        core.ack_schedule_due(&second.id).unwrap();
        // The delivered wake again: deduplicated by its retained record.
        core.upsert_dispatcher_wake("owner","project","retry",500).unwrap();
        assert!(core.schedule_tick("owner",later+1).unwrap().is_empty());
        assert!(core.pending_dispatcher_schedule_due("owner",256).unwrap().is_empty());
        // The same target at an unseen due time, even an earlier one, fires;
        // so do other targets on this machine and the same target elsewhere.
        for (machine,project,key,due) in [("owner","project","retry",100),("owner","project","recovery",100),("owner","elsewhere","retry",500),("other","project","retry",500)] {
            core.upsert_dispatcher_wake(machine,project,key,due).unwrap();
            let fired=core.schedule_tick(machine,later+2).unwrap();
            assert_eq!(fired.len(),1,"{machine}/{project}/{key}@{due} was never delivered and must fire");
            core.ack_schedule_due(&fired[0].id).unwrap();
        }
        core.upsert_dispatcher_wake("owner","project","retry",later+5).unwrap();
        assert_eq!(core.schedule_tick("owner",later+5).unwrap().len(),1);
    }
}

#[cfg(test)]
#[test]
#[allow(clippy::unwrap_used)]
fn schedule_budget_cannot_stop_a_later_turn_or_replaced_binding() {
    let core=Core::open_in_memory().unwrap();
    let run=ScheduleRun{id:"run".into(),schedule_id:"schedule".into(),schedule_revision:1,manual:false,scheduled_ms:0,recorded_ms:0,started_ms:Some(0),ended_ms:None,state:ScheduleRunState::Admitted,thread_id:"thread".into(),command_id:"command".into(),turn_id:"scheduled-turn".into(),native_binding_id:None,native_goal_id:None,detail:None,observed_cost_usd:None,cost_caveat:COST_CAVEAT.into()};
    {
        let conn=core.conn();
        conn.execute("INSERT INTO bindings(id,thread_id,native_session_id,resume_handle,state,created_ms) VALUES('binding','thread','native','{}','active',0)",[]).unwrap();
        conn.execute("INSERT INTO turns(id,thread_id,binding_id,text,delivery,state,created_ms) VALUES('scheduled-turn','thread','binding','scheduled','prompt','sent',1)",[]).unwrap();
    }
    assert!(core.schedule_run_owns_current_turn(&run).unwrap());
    core.conn().execute("UPDATE bindings SET state='superseded' WHERE id='binding'",[]).unwrap();
    assert!(!core.schedule_run_owns_current_turn(&run).unwrap());
    {
        let conn=core.conn();conn.execute("UPDATE bindings SET state='active' WHERE id='binding'",[]).unwrap();
        conn.execute("INSERT INTO turns(id,thread_id,binding_id,text,delivery,state,created_ms) VALUES('human-turn','thread','binding','human','prompt','sent',1)",[]).unwrap();
    }
    assert!(!core.schedule_run_owns_current_turn(&run).unwrap());
}
