//! One machine-owned temporal worker. Native OMP remains the only executor.
//!
//! Idle means idle: the worker sleeps until the earliest durable occurrence,
//! dispatcher wake or runtime budget. A schedule RPC, dispatcher wake, finished
//! admission or an observed run's live change re-arms it. A timer wake only
//! compares the wall clock with that cached deadline; it reads no database.
use std::{collections::{HashMap, HashSet}, sync::Arc, time::Duration};
use noli_core::{ThreadId, task_schedules::{DueTarget, next_occurrence}};
use noli_ui_api::{self as ui, ScheduleRequest as Q, ScheduleResponse as R, ScheduleRunState as State};
use parking_lot::Mutex;
use tokio::sync::{Mutex as AsyncMutex, Notify, watch};
use tokio_util::sync::CancellationToken;
use crate::{runtime::{Runtime, Result, Failure}, rpc::Caller};

/// Native admissions in flight at once.
const MAX_ADMISSIONS: usize = 16;
/// Longest single timer sleep. Monotonic timers stop while a machine is
/// suspended; this bounds how late a wall-clock deadline is noticed after one.
const CLOCK_CHECK: Duration = Duration::from_secs(60);
/// Bounded exponential backoff for a failed pass and for due events that stay
/// unacknowledged (admission caps, or a dispatcher that has not drained them).
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(300);

/// What a run observation reads from its thread's live state, as last announced.
#[derive(Default)]
struct Observed {
    settled: Option<Option<bool>>,
    process: Option<ui::ProcessState>,
    goal: Option<Option<(String, String)>>,
}

pub(crate) struct ScheduleWorker {
    /// Orders the Core compare-and-set sections of schedule RPCs and passes.
    /// Never held across native, provider or Gateway work.
    gate: AsyncMutex<()>,
    revision: watch::Sender<u64>,
    /// Re-arms the worker. A permit stored while a pass runs is not lost.
    kick: Arc<Notify>,
    /// Threads of non-terminal runs. Only their observation inputs kick the worker.
    observed: Mutex<HashMap<String, Observed>>,
    cancel: CancellationToken,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    admissions: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Database passes, for idle-at-rest assertions.
    #[cfg(test)]
    passes: std::sync::atomic::AtomicU64,
}
impl Default for ScheduleWorker {
    fn default() -> Self {
        Self { gate: AsyncMutex::new(()), revision: watch::channel(0).0, kick: Arc::new(Notify::new()), observed: Mutex::new(HashMap::new()),
            cancel: CancellationToken::new(), task: Mutex::new(None), admissions: Mutex::new(Vec::new()), #[cfg(test)] passes: std::sync::atomic::AtomicU64::new(0) }
    }
}
impl std::fmt::Debug for ScheduleWorker {
    fn fmt(&self, f:&mut std::fmt::Formatter<'_>)->std::fmt::Result { f.debug_struct("ScheduleWorker").finish_non_exhaustive() }
}

/// One pass's decisions, taken under the gate.
#[derive(Default)]
struct Pass {
    claimed: Vec<ui::ScheduleRun>,
    /// Live runs past their runtime budget. Stopped after the gate is released.
    budget: Vec<ui::ScheduleRun>,
    /// Earliest durable occurrence, dispatcher wake or live runtime budget.
    next_ms: Option<i64>,
    /// Due events left unacknowledged for a later pass or their dispatcher.
    pending: bool,
    /// A full page was read and progress was made: more due events may remain.
    more: bool,
    due_events: bool,
}

fn earliest(left: Option<i64>, right: Option<i64>) -> Option<i64> {
    match (left, right) { (Some(left), Some(right)) => Some(left.min(right)), (left, right) => left.or(right) }
}
fn backoff(previous: Option<Duration>) -> Duration { previous.map_or(RETRY_MIN, |delay| (delay * 2).min(RETRY_MAX)) }
fn changed<T: PartialEq>(slot: &mut Option<T>, value: T) -> bool {
    if slot.as_ref() == Some(&value) { return false; }
    *slot = Some(value);
    true
}

impl Runtime {
    pub fn schedule_revision(&self) -> watch::Receiver<u64> { self.schedules.revision.subscribe() }
    pub(crate) fn notify_schedules(&self) { self.schedules.revision.send_modify(|v| *v=v.wrapping_add(1)); }
    /// A durable schedule or dispatcher wake changed: re-read the next deadline.
    pub(crate) fn wake_schedules(&self) { self.schedules.kick.notify_one(); }

    /// Called for every live event. Kicks the worker only when an observed run's
    /// settlement, process or native goal status changes, not for progress or output.
    pub(crate) fn schedule_thread_event(&self, thread:&str, event:&ui::LiveEvent) {
        if !matches!(event, ui::LiveEvent::Work{..}|ui::LiveEvent::Process{..}|ui::LiveEvent::Session{..}) {return;}
        let mut observed=self.schedules.observed.lock();
        let Some(facts)=observed.get_mut(thread) else {return};
        let kick=match event {
            ui::LiveEvent::Work{work,..}=>changed(&mut facts.settled,work.as_ref().map(|work|work.settled)),
            ui::LiveEvent::Process{state,..}=>changed(&mut facts.process,*state),
            ui::LiveEvent::Session{session}=>{
                let goal=session.goal.as_ref().map(|state|(state.goal.id.as_str(),state.goal.status.as_str()));
                let known=facts.goal.as_ref().map(|known|known.as_ref().map(|(id,status)|(id.as_str(),status.as_str())));
                if known==Some(goal) {false} else {facts.goal=Some(goal.map(|(id,status)|(id.to_owned(),status.to_owned())));true}
            },
            _=>false,
        };
        drop(observed);
        if kick {self.wake_schedules();}
    }

    pub(crate) async fn schedule_request(self:&Arc<Self>, caller:&Caller, request:Q)->Result<R> {
        let read=matches!(&request,Q::List|Q::Preview{..}|Q::History{..});
        if !caller.scopes.contains(&if read {ui::Scope::Read}else{ui::Scope::Admin}) {
            return Err(Failure::other(ui::ErrorClass::Auth,"schedule.scope","Schedule management requires the authenticated controller's scope."));
        }
        // Only the compare-and-set commits are ordered with a pass's tick and claims.
        // Reads and the Gateway usage aggregation never wait behind a pass.
        let _guard=if read {None} else {Some(self.schedules.gate.lock().await)};
        let now=crate::reactor::now_ms(); let machine=&self.identity().server_id;
        let response=match request {
            Q::List=>R::List{schedules:self.core().task_schedules(machine)?,machine_id:machine.clone(),goal_budget_support:"Native RPC; selected profile capability and continuation policy are checked at execution.".into()},
            Q::Preview{timing,after_ms}=>{let mut next_ms=Vec::with_capacity(5);let mut cursor=after_ms;for _ in 0..5 {let Some(next)=next_occurrence(&timing,cursor)? else {break};next_ms.push(next);cursor=next;}R::Preview{next_ms}},
            Q::History{schedule_id,before,limit}=>{
                if self.core().task_schedule(&schedule_id)?.spec.machine_id!=*machine{return Err(Failure::input("schedule.machine","Schedule belongs to another machine."));}
                let ui::ScheduleHistoryPage {mut runs,next_cursor}=self.core().task_schedule_history(&schedule_id,before.as_ref(),limit)?;
                // One aggregate read, not a query per run. Missing/estimated entries remain explicit.
                if let Ok(reader)=self.gateway.usage() {
                    if let Ok(Ok(totals))=tokio::task::spawn_blocking(move||reader.threads()).await {
                        for run in &mut runs {if let Some(total)=totals.get(&run.thread_id) {
                            run.observed_cost_usd=(total.api.known>0).then_some(total.api.value as f64/1_000_000.0);
                            run.cost_caveat=format!("Gateway API estimates only: {} known, {} unknown, {} estimated, {} partial observations. Subscription equivalents are not billed API cost. Later thread work may add charges.",total.api.known,total.api.unknown,total.api.estimated,total.api.partial);
                        }}
                    }
                }
                R::History{runs,next_cursor}
            },
            Q::Save{id,expected_revision,spec}=>{
                if let Some(project)=&spec.project_id {self.project(project)?;}
                // This is a durable grant from a real authenticated human connection, not an RPC Caller invented by the timer.
                let creator=serde_json::to_string(&(machine,&caller.session_id,&caller.mesh_peer,"admin")).map_err(|e|Failure::internal("schedule.creator",e.to_string()))?;
                R::Schedule{schedule:self.core().save_task_schedule(machine,&creator,id.as_deref(),expected_revision,&spec,now)?}
            },
            Q::Pause{id,expected_revision}=>R::Schedule{schedule:self.core().set_task_schedule_state(machine,&id,expected_revision,true,false,now)?},
            Q::Resume{id,expected_revision}=>R::Schedule{schedule:self.core().set_task_schedule_state(machine,&id,expected_revision,false,false,now)?},
            Q::Delete{id,expected_revision}=>R::Schedule{schedule:self.core().set_task_schedule_state(machine,&id,expected_revision,true,true,now)?},
            Q::RunNow{id,expected_revision}=>R::Run{run:self.core().run_task_schedule_now(machine,&id,expected_revision,now)?},
        };
        if !read {self.notify_schedules();self.wake_schedules();}
        Ok(response)
    }
    pub(crate) fn start_schedules(self:&Arc<Self>) {
        let mut slot=self.schedules.task.lock();if slot.is_some(){return;}
        let runtime=Arc::downgrade(self);let cancel=self.schedules.cancel.clone();let kick=self.schedules.kick.clone();
        *slot=Some(tokio::spawn(async move {
            let Some(initial)=runtime.upgrade() else{return};
            let recovery=initial.clone();
            match tokio::task::spawn_blocking(move||recovery.core().recover_schedule_runs(&recovery.identity().server_id)).await {
                Ok(Ok(_))=>{},
                Ok(Err(error))=>{tracing::error!(%error,"schedule recovery failed; temporal admission stopped");return;},
                Err(_)=>return,
            }
            drop(initial);
            // `retry_at` is the earliest moment of a retry or a further page;
            // `not_before` holds every pass, including deadline and kick wakes,
            // while a failing pass backs off.
            let (mut failed,mut held,mut next_ms)=(None::<Duration>,None::<Duration>,None::<i64>);
            let (mut retry_at,mut not_before)=(None::<tokio::time::Instant>,None::<tokio::time::Instant>);
            let mut sweep=true;
            loop {
                if sweep {
                    let Some(runtime)=runtime.upgrade() else{break};
                    match runtime.sweep_schedules().await {
                        Ok(pass)=>{
                            if failed.take().is_some() {runtime.warnings.clear("schedule.sweep");}
                            (next_ms,not_before)=(pass.next_ms,None);
                            held=pass.pending.then(||backoff(held));
                            let now=tokio::time::Instant::now();
                            retry_at=if pass.more {Some(now)} else {held.map(|delay|now+delay)};
                        },
                        Err(error)=>{
                            let delay=backoff(failed);failed=Some(delay);
                            not_before=Some(tokio::time::Instant::now()+delay);
                            let text=error.to_string();
                            if runtime.warnings.allow("schedule.sweep",&text) {tracing::warn!(error=%text,retry_s=delay.as_secs(),"schedule sweep failed");}
                        },
                    }
                }
                if let Some(not_before)=not_before {
                    // A failed pass retries once its backoff ends. Kicks and the
                    // cached deadline meanwhile are covered by that retry.
                    tokio::select!{
                        biased;
                        ()=cancel.cancelled()=>break,
                        ()=tokio::time::sleep_until(not_before)=>sweep=true,
                    }
                    continue;
                }
                let due=next_ms.map(|due|tokio::time::Instant::now()+Duration::from_millis(u64::try_from(due.saturating_sub(crate::reactor::now_ms())).unwrap_or(0)).min(CLOCK_CHECK));
                let wake=retry_at.into_iter().chain(due).min();
                tokio::select!{
                    biased;
                    ()=cancel.cancelled()=>break,
                    ()=kick.notified()=>sweep=true,
                    ()=async {match wake {Some(wake)=>tokio::time::sleep_until(wake).await,None=>std::future::pending().await}}=>{
                        sweep=retry_at.is_some_and(|at|at<=tokio::time::Instant::now())||next_ms.is_some_and(|due|due<=crate::reactor::now_ms());
                    },
                }
            }
        }));
    }
    pub(crate) async fn stop_schedules(&self) {
        self.schedules.cancel.cancel();let task=self.schedules.task.lock().take();
        if let Some(task)=task {let _=task.await;}
        let admissions=std::mem::take(&mut *self.schedules.admissions.lock());
        for admission in admissions {let _=admission.await;}
    }
    async fn sweep_schedules(self:&Arc<Self>)->Result<Pass> {
        #[cfg(test)]
        self.schedules.passes.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
        let capacity={let mut admissions=self.schedules.admissions.lock();admissions.retain(|task|!task.is_finished());MAX_ADMISSIONS.saturating_sub(admissions.len())};
        let pass={
            let _guard=self.schedules.gate.lock().await;
            let runtime=self.clone();
            tokio::task::spawn_blocking(move||runtime.schedule_pass(capacity)).await
                .map_err(|_|Failure::internal("schedule.pass","The schedule pass stopped unexpectedly."))??
        };
        if pass.due_events {self.notify_schedules();}
        for run in &pass.claimed {
            let runtime=self.clone();let run=run.clone();
            let task=tokio::spawn(async move {
                if let Err(error)=runtime.admit_schedule_run(run).await {tracing::warn!(%error,"scheduled native admission requires reconciliation");}
            });
            self.schedules.admissions.lock().push(task);
        }
        // A budget stop waits for the run thread's action lock and for OMP, so it
        // runs without the gate. The state compare-and-set re-verifies the run.
        for run in &pass.budget {
            let stopped=self.stop_schedule_run(run).await?;
            let _guard=self.schedules.gate.lock().await;
            let runtime=self.clone();let run=run.clone();
            tokio::task::spawn_blocking(move||if stopped {
                runtime.core().update_schedule_run(&run.id,run.state,State::BudgetStopped,Some(crate::reactor::now_ms()),Some("Runtime budget reached; ordinary native Stop completed. This is not task completion."),None)
            } else {
                runtime.core().update_schedule_run(&run.id,run.state,State::Unknown,None,Some("A later turn or session replaced this run; its budget cannot stop the new work."),None)
            }).await.map_err(|_|Failure::internal("schedule.pass","The schedule pass stopped unexpectedly."))??;
        }
        Ok(pass)
    }
    /// Blocking: the gated Core section of one pass. Admission and stops run afterwards.
    fn schedule_pass(&self,mut capacity:usize)->Result<Pass> {
        let machine=&self.identity().server_id;let now=crate::reactor::now_ms();let core=self.core();
        let mut pass=Pass::default();
        let events=core.schedule_tick(machine,now)?;
        pass.due_events = !events.is_empty();
        let full=events.len()>=noli_core::task_schedules::DUE_PAGE as usize;
        for event in events {
            // Dispatcher events stay pending until their consumer acknowledges them.
            let DueTarget::Schedule{run_id,..}=event.target else{pass.pending=true;continue};
            if capacity>0 && core.claim_schedule_run(machine,&run_id,now)? {
                let run=core.task_schedule_run(&run_id)?;
                // Observed from before admission, so no live change of its thread is missed.
                self.schedules.observed.lock().entry(run.thread_id.clone()).or_default();
                pass.claimed.push(run);capacity-=1;
            }
            if core.task_schedule_run(&run_id)?.state!=State::Pending {
                core.ack_schedule_due(&event.id)?;
                pass.more=full;
            } else {pass.pending=true;}
        }
        let mut active=HashSet::new();
        for run in core.active_schedule_runs(machine)? {
            if run.state==State::Pending {continue;}
            active.insert(run.thread_id.clone());
            if run.state==State::Admitting {continue;}
            self.schedules.observed.lock().entry(run.thread_id.clone()).or_default();
            let spec=core.task_schedule_run_spec(&run.id)?;
            let live=self.live(&run.thread_id);
            let native=if spec.goal_token_budget.is_some(){Some(self.schedule_goal_observation(&run,&live)?)}else{core.schedule_native_state(&run)?};
            let mut observed=native.as_ref().map(|(state,_)|*state);
            // Root-turn completion does not settle live child/advisor work.
            if observed==Some(State::Completed) && live.work.as_ref().is_none_or(|work|!work.settled){observed=Some(State::Unknown);}
            let terminal=matches!(observed,Some(State::Completed|State::Failed|State::Cancelled|State::BudgetStopped));
            if terminal {active.remove(&run.thread_id);}
            let budget_ms=run.started_ms.filter(|_|!terminal && live.process==ui::ProcessState::Live).map(|start|start.saturating_add(spec.max_runtime_ms));
            if budget_ms.is_some_and(|deadline|now>=deadline) {
                pass.budget.push(run);
                continue;
            }
            pass.next_ms=earliest(pass.next_ms,budget_ms);
            if let Some(state)=observed {
                if state!=run.state || native.as_ref().and_then(|(_,detail)|detail.as_ref())!=run.detail.as_ref() {
                    core.update_schedule_run(&run.id,run.state,state,terminal.then_some(now),native.as_ref().and_then(|(_,detail)|detail.as_deref()),None)?;
                }
            }
        }
        self.schedules.observed.lock().retain(|thread,_|active.contains(thread));
        pass.next_ms=earliest(pass.next_ms,core.next_schedule_due(machine)?);
        Ok(pass)
    }
    async fn admit_schedule_run(self:&Arc<Self>,run:ui::ScheduleRun)->Result<()> {
        let spec=self.core().task_schedule_run_spec(&run.id)?;
        let admission=async {
            self.create_thread_identified(ThreadId::new(&run.thread_id),spec.project_id.as_deref(),Some(spec.name.clone()),spec.worktree,spec.base.clone(),spec.settings.clone()).await?;
            if let Some(budget)=spec.goal_token_budget {
                self.create_schedule_goal(&run,spec.prompt.clone(),budget).await
            } else {
                self.send_schedule(&run,spec.prompt.clone()).await.map(|_|())
            }
        };
        let result=tokio::select! {
            biased;
            _=self.schedules.cancel.cancelled()=>Err(Failure::other(ui::ErrorClass::Unavailable,"schedule.shutdown","Server shutdown interrupted schedule admission; native correlation is retained.")),
            result=tokio::time::timeout(Duration::from_millis(spec.max_runtime_ms as u64),admission)=>match result {
                Ok(result)=>result,
                Err(_)=>Err(Failure::other(ui::ErrorClass::Unavailable,"schedule.admission_timeout","Schedule admission exceeded its runtime budget; native correlation is retained.")),
            }
        };
        match result {
            Ok(_)=>{self.core().update_schedule_run(&run.id,State::Admitting,State::Admitted,None,Some("Native admission acknowledged; completion is not yet observed."),None)?;},
            Err(error)=>{
                // A failed await may follow committed TurnSubmitted or native consumption.
                let refused=spec.goal_token_budget.is_some()&&self.core().schedule_native_admission_failed(&run)?;
                self.core().update_schedule_run(&run.id,State::Admitting,if refused{State::Failed}else{State::Unknown},refused.then_some(crate::reactor::now_ms()),Some(&error.to_string()),None)?;
            }
        }
        self.notify_schedules();
        self.wake_schedules();
        Ok(())
    }
    fn schedule_goal_observation(&self,run:&ui::ScheduleRun,live:&ui::LiveState)->Result<(State,Option<String>)>{
        let unknown=|detail:&str|(State::Unknown,Some(detail.to_owned()));
        let Some(goal_id)=run.native_goal_id.as_deref() else{return Ok(unknown("Native goal creation has no confirmed identity; it will not be replayed."));};
        if !self.core().schedule_goal_owns_binding(run)? {return Ok(unknown("Native goal binding changed or this thread received later user work."));}
        let Some(state)=live.session.as_ref().and_then(|session|session.goal.as_ref()) else {
            return Ok(unknown("Native goal status is unavailable. Absence and root-turn completion do not prove goal completion."));
        };
        if state.goal.id!=goal_id{return Ok(unknown("The observed native goal is not this run's goal."));}
        let settled=live.work.as_ref().is_some_and(|work|work.settled);
        let detail=Some(format!("Native goal {}: status={}, enabled={}, mode={}, tokens={}/{}, reason={}. Continuation follows the native profile; this server never supplies extra goal turns.",goal_id,state.goal.status,state.enabled,state.mode,state.goal.tokens_used,state.goal.token_budget.map_or_else(||"unbounded".into(),|value|value.to_string()),state.reason.as_deref().unwrap_or("not reported")));
        let outcome=match state.goal.status.as_str(){
            "complete" if settled=>State::Completed,
            "budget-limited" if settled=>State::BudgetStopped,
            "paused"=>State::GoalPaused,
            "dropped" if settled=>State::Cancelled,
            "active"|"budget-limited"|"complete" if self.core().schedule_waiting_for_input(&run.thread_id)?=>State::WaitingForInput,
            "active"|"budget-limited"|"complete"=>State::Admitted,
            _=>State::Unknown,
        };
        Ok((outcome,detail))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used,clippy::expect_used,clippy::panic)]
mod real_qualification {
    use super::*;
    use noli_client::{ClientInfo,ConnectOptions,LocalSocket,Machine,ServerConnection};
    use crate::{Config,Running,paths::ServerPaths};

    fn connection(paths:&ServerPaths)->ServerConnection {
        ServerConnection::start(Machine::this_device(),Arc::new(LocalSocket::connect_only(paths.socket())),ConnectOptions::new(ClientInfo { name: "Schedule qualification".into(), version: "13".into(), device: "isolated headless qualification".into(), kind: None }))
    }
    async fn call(client:&ServerConnection,request:Q)->R {
        match client.call(ui::UiCommand::TaskSchedules{request},None).await.expect("authenticated schedule request") {
            ui::UiCommandResult::TaskSchedules(result)=>result, other=>panic!("unexpected schedule result: {other:?}"),
        }
    }
    async fn launch(paths:&ServerPaths)->Running {
        crate::start(Config{paths:paths.clone(),secret_store:ui::SecretStoreKind::File,limits:noli_wire::Limits::DEFAULT,agent:None}).await.expect("real native execution server")
    }
    async fn outcome(client:&ServerConnection,id:&str,manual:bool,wanted:State)->ui::ScheduleRun {
        tokio::time::timeout(Duration::from_secs(240),async {
            loop {
                let R::History{runs,..}=call(client,Q::History{schedule_id:id.into(),before:None,limit:100}).await else{panic!("history");};
                if let Some(run)=runs.into_iter().find(|run|run.manual==manual&&run.state==wanted){return run;}
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }).await.expect("authoritative native schedule outcome, not admission acknowledgement")
    }
    /// The operator provisions a fresh isolated directory using normal Noli managed setup
    /// and explicit Gateway account onboarding. Never copy system OMP or user credentials.
    #[tokio::test]
    #[ignore="requires scheduled exclusive runtime grant and dedicated provisioned OMP/Gateway credentials"]
    async fn real_omp_schedule_ui_closed_restart_manual_approval_budget() {
        let root=std::path::PathBuf::from(std::env::var("NOLI_SCHEDULE_SMOKE_ROOT").expect("dedicated provisioned temporary root"));
        let root=root.canonicalize().unwrap();
        assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()),"qualification must never open a live application directory");
        assert_eq!(std::fs::read_to_string(root.join("schedule-qualification-only")).unwrap().trim(),"I provisioned this isolated server for Tasks13 qualification");
        let model=std::env::var("NOLI_SCHEDULE_SMOKE_MODEL").expect("explicit real Gateway model");
        let profile=std::env::var("NOLI_SCHEDULE_SMOKE_PROFILE").expect("explicit managed native profile");
        let paths=ServerPaths::new(root.join("server"),root.join("data"));
        let selected:serde_json::Value=serde_json::from_slice(&std::fs::read(paths.data.join("managed-omp/active.json")).expect("provisioned exact managed artifact selection")).unwrap();
        assert_eq!(selected["binary"]["version"].as_str(),Some(std::env::var("NOLI_SCHEDULE_SMOKE_OMP_VERSION").expect("pin final certified OMP version").as_str()));
        assert_eq!(selected["bridge_commit"].as_str(),Some(std::env::var("NOLI_SCHEDULE_SMOKE_BRIDGE_COMMIT").expect("pin final certified bridge commit").as_str()));
        println!("SCHEDULE13_ARTIFACTS: binary={} sha256={} bridge={} commit={}",selected["binary"]["version"],selected["binary"]["sha256"],selected["bridge_version"],selected["bridge_commit"]);
        let running=launch(&paths).await;
        let client=connection(&paths);
        let R::List{machine_id,..}=call(&client,Q::List).await else{panic!("machine identity");};
        let due=crate::reactor::now_ms()+10_000;
        let mut spec=ui::ScheduleSpec{name:"Real headless schedule".into(),machine_id:machine_id.clone(),project_id:None,worktree:false,base:None,
            settings:ui::ThreadSettings { prewalk:None, auto_compaction: None, extended_context: None, approval:ui::ApprovalMode::AlwaysAsk,model:Some(model),thinking:None,profile:Some(profile) },
            prompt:"Reply with exactly SCHEDULE_NATIVE_COMPLETE. Do not use tools.".into(),timing:ui::ScheduleTiming::Once{at_ms:due},missed:ui::MissedRunPolicy::Coalesce,lateness_ms:60_000,max_runs_per_day:2,max_runtime_ms:180_000,goal_token_budget:None};
        let mut foreign=spec.clone();foreign.machine_id="not-this-execution-server".into();
        assert!(client.call(ui::UiCommand::TaskSchedules{request:Q::Save{id:None,expected_revision:None,spec:foreign}},None).await.is_err());
        let R::Schedule{schedule}=call(&client,Q::Save{id:None,expected_revision:None,spec:spec.clone()}).await else{panic!("create");};
        drop(client); // No UI and no connected client when the due time arrives.
        tokio::time::sleep(Duration::from_secs(15)).await;
        let client=connection(&paths);
        let completed=outcome(&client,&schedule.id,false,State::Completed).await;
        assert_eq!(completed.scheduled_ms,due);assert!(completed.started_ms.is_some());assert!(completed.ended_ms.is_some());
        let core=noli_core::Core::open(&paths.database()).unwrap();
        assert!(core.latest_binding(&ThreadId::new(&completed.thread_id)).unwrap().is_some());
        assert!(core.thread_events(&ThreadId::new(&completed.thread_id)).unwrap().iter().any(|event|matches!(&event.body,noli_core::EventBody::Decided(noli_core::DecidedEvent::TurnSubmitted{turn_id,..}) if turn_id.as_str()==completed.turn_id)));
        let R::Schedule{schedule:paused}=call(&client,Q::Pause{id:schedule.id.clone(),expected_revision:schedule.revision}).await else{panic!("pause");};
        drop(core);drop(client);running.shutdown();running.wait().await.unwrap();
        let running=launch(&paths).await;let client=connection(&paths);
        let R::List{schedules,..}=call(&client,Q::List).await else{panic!("restored list");};
        assert!(schedules.iter().any(|s|s.id==paused.id&&s.paused));
        let R::Run{run:manual}=call(&client,Q::RunNow{id:paused.id.clone(),expected_revision:paused.revision}).await else{panic!("manual intent");};
        assert!(manual.manual);assert_ne!(manual.id,completed.id);
        outcome(&client,&paused.id,true,State::Completed).await;
        let R::Run{run:limited}=call(&client,Q::RunNow{id:paused.id.clone(),expected_revision:paused.revision}).await else{panic!("daily budget");};
        assert_eq!(limited.state,State::SkippedBudget);
        spec.name="Pending approval control".into();spec.prompt="Use bash to write the word approved to schedule-approval.txt. Do not claim to have written it without running the tool.".into();spec.timing=ui::ScheduleTiming::Once{at_ms:crate::reactor::now_ms()+2000};
        let R::Schedule{schedule:approval}=call(&client,Q::Save{id:None,expected_revision:None,spec:spec.clone()}).await else{panic!("approval schedule");};
        let waiting=outcome(&client,&approval.id,false,State::WaitingForInput).await;
        let core=noli_core::Core::open(&paths.database()).unwrap();let thread=core.thread(&ThreadId::new(&waiting.thread_id)).unwrap();
        assert!(!std::path::Path::new(&thread.workspace.path).join("schedule-approval.txt").exists(),"unapproved tool must not execute");drop(core);
        let R::Run{run:overlap}=call(&client,Q::RunNow{id:approval.id.clone(),expected_revision:approval.revision}).await else{panic!("overlap");};assert_eq!(overlap.state,State::SkippedOverlap);
        client.call(ui::UiCommand::SessionStop{thread_id:waiting.thread_id},None).await.unwrap();
        outcome(&client,&approval.id,false,State::Cancelled).await;
        spec.name="Runtime budget control".into();spec.settings.approval=ui::ApprovalMode::Never;spec.prompt="Use bash to run sleep 60. Wait for it. Do not run any other tool.".into();spec.max_runtime_ms=15_000;spec.timing=ui::ScheduleTiming::Once{at_ms:crate::reactor::now_ms()+2000};
        let R::Schedule{schedule:budget}=call(&client,Q::Save{id:None,expected_revision:None,spec:spec.clone()}).await else{panic!("runtime budget schedule");};
        outcome(&client,&budget.id,false,State::BudgetStopped).await;
        spec.name="Native goal correlation control".into();spec.goal_token_budget=Some(3000);spec.max_runtime_ms=180_000;
        spec.prompt="Wait for explicit further instructions. Do not complete or drop this goal.".into();spec.timing=ui::ScheduleTiming::Once{at_ms:crate::reactor::now_ms()+2000};
        let R::Schedule{schedule:goal_schedule}=call(&client,Q::Save{id:None,expected_revision:None,spec:spec.clone()}).await else{panic!("native goal schedule");};
        let goal_run=tokio::time::timeout(Duration::from_secs(120),async {
            loop {
                let R::History{runs,..}=call(&client,Q::History{schedule_id:goal_schedule.id.clone(),before:None,limit:10}).await else{panic!("goal history");};
                if let Some(run)=runs.into_iter().find(|run|run.native_goal_id.is_some()){break run;}
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }).await.expect("real native goal identity and budget admission");
        let ui::UiCommandResult::SessionNative(goal)=client.call(ui::UiCommand::SessionNative{thread_id:goal_run.thread_id.clone(),action:noli_protocol::NativeSessionAction::GoalGet},None).await.unwrap() else{panic!("native goal get");};
        assert_eq!(goal["state"]["goal"]["id"].as_str(),goal_run.native_goal_id.as_deref());assert_eq!(goal["state"]["goal"]["tokenBudget"],3000);
        client.call(ui::UiCommand::SessionNative{thread_id:goal_run.thread_id.clone(),action:noli_protocol::NativeSessionAction::GoalPause},None).await.unwrap();
        outcome(&client,&goal_schedule.id,false,State::GoalPaused).await;
        drop(client);running.shutdown();running.wait().await.unwrap();
        let running=launch(&paths).await;let client=connection(&paths);
        let ui::UiCommandResult::SessionNative(restored)=client.call(ui::UiCommand::SessionNative{thread_id:goal_run.thread_id.clone(),action:noli_protocol::NativeSessionAction::GoalGet},None).await.unwrap() else{panic!("restored native goal get");};
        assert_eq!(restored["state"]["goal"]["id"].as_str(),goal_run.native_goal_id.as_deref());assert_eq!(restored["state"]["goal"]["status"],"paused");assert_eq!(restored["state"]["enabled"],false);
        let R::History{runs,..}=call(&client,Q::History{schedule_id:goal_schedule.id,before:None,limit:10}).await else{panic!("restored goal history");};assert_eq!(runs.len(),1);
        spec.goal_token_budget=Some(0);
        assert!(client.call(ui::UiCommand::TaskSchedules{request:Q::Save{id:None,expected_revision:None,spec}},None).await.is_err());
        call(&client,Q::Delete{id:paused.id.clone(),expected_revision:paused.revision}).await;
        drop(client);running.shutdown();running.wait().await.unwrap();
        let core=noli_core::Core::open(&paths.database()).unwrap();assert!(core.task_schedule(&paused.id).unwrap().deleted);
        println!("SCHEDULE13_REAL: authenticated local RPC; real managed OMP; UI/client closed at due time; exact persisted turn; pause/restart/manual; foreign-machine and invalid-goal-budget negatives; approval/overlap/Stop; daily/runtime budgets; native goal ID/budget/pause/restart; delete persisted");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used,clippy::expect_used,clippy::panic)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use futures::FutureExt;
    use noli_core::{CommandId,Core,DecidedEvent,ProjectId};
    use crate::runtime::{RuntimeConfig,ServerIdentity};

    const MACHINE:&str="schedule-worker-tests";
    fn runtime(root:&std::path::Path)->Arc<Runtime> {
        Runtime::with_factory(Arc::new(Core::open(&root.join("state.sqlite")).unwrap()),RuntimeConfig {
            identity:ServerIdentity {server_id:MACHINE.into(),server_version:"test".into(),started_ms:0},
            data_dir:root.into(),host:noli_host::Host::local(),launcher:Arc::new(noli_adapter_omp::LocalLauncher::default()),omp_path:None,
            secrets:Arc::new(crate::secrets::FileStore::new(root.join("secrets.json"))),live:Arc::new(|_,_|{}),
        },Arc::new(|_|Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap()
    }
    fn caller()->Caller {
        Caller {session_id:"schedule-tests".into(),scopes:vec![ui::Scope::Read,ui::Scope::Admin],mesh_peer:None,lifetime:None,forge_controller:None}
    }
    fn spec(at_ms:i64)->ui::ScheduleSpec {
        ui::ScheduleSpec {name:"Worker test".into(),machine_id:MACHINE.into(),project_id:None,worktree:false,base:None,
            settings:ui::ThreadSettings {prewalk:None,auto_compaction:None,extended_context:None,approval:ui::ApprovalMode::Never,model:None,thinking:None,profile:None},
            prompt:"Scheduled test prompt.".into(),timing:ui::ScheduleTiming::Once {at_ms},missed:ui::MissedRunPolicy::Coalesce,
            lateness_ms:60_000,max_runs_per_day:2,max_runtime_ms:60_000,goal_token_budget:None}
    }
    async fn save(runtime:&Arc<Runtime>,at_ms:i64)->ui::TaskSchedule {
        let R::Schedule{schedule}=runtime.schedule_request(&caller(),Q::Save{id:None,expected_revision:None,spec:spec(at_ms)}).await.unwrap() else {panic!("saved schedule")};
        schedule
    }
    fn passes(runtime:&Runtime)->u64 {runtime.schedules.passes.load(Ordering::SeqCst)}
    async fn next_pass(runtime:&Runtime,after:u64) {
        tokio::time::timeout(Duration::from_secs(5),async {while passes(runtime)<=after {tokio::task::yield_now().await;}}).await.expect("the worker must run a pass");
    }

    #[tokio::test(start_paused=true)]
    async fn idle_schedule_worker_runs_no_database_pass_until_a_change_or_deadline() {
        let directory=tempfile::tempdir().unwrap();let runtime=runtime(directory.path());
        runtime.start_schedules();
        next_pass(&runtime,0).await;
        assert_eq!(passes(&runtime),1,"startup runs one pass");
        // An hour with nothing scheduled: no timer, so no transaction or statement.
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(passes(&runtime),1,"idle means idle");
        // A saved schedule re-arms the worker once. Its occurrence is a day away;
        // the bounded timer wakes in between only compare the wall clock.
        save(&runtime,crate::reactor::now_ms()+86_400_000).await;
        next_pass(&runtime,1).await;
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(passes(&runtime),2,"waiting for a future occurrence reads no database");
        runtime.stop_schedules().await;
    }

    #[tokio::test]
    async fn a_full_page_of_acknowledged_events_keeps_the_worker_awake() {
        let directory=tempfile::tempdir().unwrap();let runtime=runtime(directory.path());let core=runtime.core().clone();
        let mut value=spec(crate::reactor::now_ms()+86_400_000);value.max_runs_per_day=1000;
        let mut schedule=core.save_task_schedule(MACHINE,"schedule-tests",None,None,&value,0).unwrap();
        // A full page of runs cancelled before admission: their due events stay
        // unacknowledged ahead of a later pending manual run.
        for n in 1..=i64::from(noli_core::task_schedules::DUE_PAGE) {
            core.run_task_schedule_now(MACHINE,&schedule.id,schedule.revision,n).unwrap();
            schedule=core.set_task_schedule_state(MACHINE,&schedule.id,schedule.revision,true,false,n).unwrap();
            schedule=core.set_task_schedule_state(MACHINE,&schedule.id,schedule.revision,false,false,n).unwrap();
        }
        let run=core.run_task_schedule_now(MACHINE,&schedule.id,schedule.revision,10_000).unwrap();
        assert_eq!(run.state,State::Pending);
        runtime.start_schedules();
        tokio::time::timeout(Duration::from_secs(10),async {
            while core.task_schedule_run(&run.id).unwrap().state==State::Pending {tokio::time::sleep(Duration::from_millis(10)).await;}
        }).await.expect("the run behind a full acknowledged page must be claimed without waiting for another trigger");
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_failing_pass_backs_off_after_its_cached_deadline_passed() {
        let directory=tempfile::tempdir().unwrap();let runtime=runtime(directory.path());
        runtime.start_schedules();
        next_pass(&runtime,0).await;
        // The next pass caches a deadline one second away.
        runtime.core().upsert_dispatcher_wake(MACHINE,"project","retry",crate::reactor::now_ms()+1_000).unwrap();
        runtime.wake_schedules();
        next_pass(&runtime,1).await;
        // Every later pass fails, starting with the one at that deadline.
        rusqlite::Connection::open(directory.path().join("state.sqlite")).unwrap()
            .execute_batch("ALTER TABLE task_schedules RENAME TO task_schedules_unavailable").unwrap();
        let before=passes(&runtime);
        tokio::time::sleep(Duration::from_millis(3_500)).await;
        let failed=passes(&runtime)-before;
        assert!((1..=3).contains(&failed),"a failing pass backs off exponentially, never at the expired deadline: {failed} passes");
        runtime.stop_schedules().await;
    }

    #[test]
    fn only_observation_inputs_of_observed_threads_kick_the_worker() {
        let directory=tempfile::tempdir().unwrap();
        let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {runtime(directory.path())});
        let kicked=||runtime.schedules.kick.notified().now_or_never().is_some();
        let process=|state|ui::LiveEvent::Process {state,detail:None};
        runtime.schedule_thread_event("unobserved",&process(ui::ProcessState::Live));
        assert!(!kicked());
        runtime.schedules.observed.lock().entry("observed".into()).or_default();
        runtime.schedule_thread_event("observed",&process(ui::ProcessState::Live));
        assert!(kicked(),"a process change is an observation input");
        runtime.schedule_thread_event("observed",&process(ui::ProcessState::Live));
        assert!(!kicked(),"an unchanged process is not");
        runtime.schedule_thread_event("observed",&ui::LiveEvent::CommandsChanged);
        assert!(!kicked(),"output and progress are not");
        runtime.schedule_thread_event("observed",&process(ui::ProcessState::Exited));
        assert!(kicked());
    }

    #[tokio::test]
    async fn schedule_rpcs_do_not_wait_behind_a_budget_stop() {
        let directory=tempfile::tempdir().unwrap();let root=directory.path();let runtime=runtime(root);
        let (project,thread)=(ProjectId::generate(),ThreadId::generate());
        runtime.core().apply(Some(&thread),&CommandId::generate(),vec![
            DecidedEvent::ProjectAdded {project_id:project.clone(),name:"Schedules".into(),path:root.display().to_string(),is_git:false,default_branch:None},
            DecidedEvent::ThreadCreated {project_id:Some(project),title:"Scheduled".into(),
                workspace:ui::Workspace {kind:ui::WorkspaceKind::Checkout,path:root.display().to_string(),branch:None,base:None},settings:spec(0).settings},
        ],vec![]).unwrap();
        // Launches the fake native process; the fake has no slash commands to list.
        assert!(runtime.commands(thread.as_str()).await.is_err());
        assert_eq!(runtime.live(thread.as_str()).process,ui::ProcessState::Live);
        // A run admitted on that live thread long ago, so its runtime budget is spent.
        let schedule=save(&runtime,crate::reactor::now_ms()+86_400_000).await;
        let R::Run{run}=runtime.schedule_request(&caller(),Q::RunNow{id:schedule.id.clone(),expected_revision:schedule.revision}).await.unwrap() else {panic!("manual run")};
        rusqlite::Connection::open(root.join("state.sqlite")).unwrap()
            .execute("UPDATE task_schedule_runs SET state='admitted',started_ms=0,thread_id=?2 WHERE id=?1",[run.id.as_str(),thread.as_str()]).unwrap();
        // Another action owns the thread, as a native send or synchronize would.
        let held=runtime.supervisor(thread.as_str()).action.clone().lock_owned().await;
        let sweeping={let runtime=runtime.clone();tokio::spawn(async move {runtime.sweep_schedules().await.map(|_|())})};
        tokio::time::timeout(Duration::from_secs(5),async {
            while !runtime.core().pending_schedule_due(MACHINE,256).unwrap().is_empty() {tokio::time::sleep(Duration::from_millis(5)).await;}
        }).await.expect("the pass must reach observation");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!sweeping.is_finished(),"the budget stop waits for the thread's action lock");
        tokio::time::timeout(Duration::from_secs(2),async {
            let R::List{schedules,..}=runtime.schedule_request(&caller(),Q::List).await.unwrap() else {panic!("list")};
            assert_eq!(schedules.len(),1);
            save(&runtime,crate::reactor::now_ms()+86_400_000).await;
        }).await.expect("schedule List and Save must not wait behind a budget stop");
        assert!(!sweeping.is_finished());
        drop(held);
        sweeping.await.unwrap().unwrap();
        let R::History{runs,..}=runtime.schedule_request(&caller(),Q::History{schedule_id:schedule.id.clone(),before:None,limit:10}).await.unwrap() else {panic!("history")};
        assert_eq!(runs[0].state,State::Unknown,"no scheduled turn exists, so the budget cannot stop the thread's work");
        runtime.shutdown().await;
    }
}
