//! Opt-in benchmark instrumentation; no SQL text, bindings or transcript content is recorded.
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use serde::Serialize;
use std::{cell::Cell, sync::Mutex, time::Instant};

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Snapshot,
    History,
    /// Committing writes: apply/decide/record_observed transactions.
    Write,
    #[default]
    Other,
}
#[derive(Debug, Default, Serialize)]
pub struct Measurements {
    pub locks: Vec<LockSample>,
    pub queries: Vec<QuerySample>,
    pub bodies: Vec<BodySample>,
}
#[derive(Debug, Serialize)]
pub struct LockSample {
    pub operation: Operation,
    pub wait_us: f64,
    pub hold_us: f64,
}
#[derive(Debug, Serialize)]
pub struct QuerySample {
    pub operation: Operation,
    pub elapsed_us: f64,
}
#[derive(Debug, Serialize)]
pub struct BodySample {
    pub operation: Operation,
    pub elapsed_us: f64,
    pub connection_held: bool,
}
static METRICS: Mutex<Measurements> = Mutex::new(Measurements {
    locks: Vec::new(),
    queries: Vec::new(),
    bodies: Vec::new(),
});
thread_local! {
    static OPERATION: Cell<Operation> = const { Cell::new(Operation::Other) };
    static QUERY_START: Cell<Option<Instant>> = const { Cell::new(None) };
    static LOCK_DEPTH: Cell<usize> = const { Cell::new(0) };
}
#[derive(Debug)]
pub(crate) struct Scope(Operation);
pub(crate) fn scope(operation: Operation) -> Scope {
    Scope(OPERATION.replace(operation))
}
impl Drop for Scope {
    fn drop(&mut self) {
        OPERATION.set(self.0);
    }
}
pub(crate) fn operation() -> Operation {
    OPERATION.get()
}
pub(crate) fn elapsed(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1e6
}
pub(crate) fn acquired() {
    LOCK_DEPTH.set(LOCK_DEPTH.get() + 1);
}
pub(crate) fn lock(operation: Operation, wait_us: f64, start: Instant) {
    METRICS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .locks
        .push(LockSample {
            operation,
            wait_us,
            hold_us: elapsed(start),
        });
    LOCK_DEPTH.set(LOCK_DEPTH.get() - 1);
}
pub(crate) fn body<T>(f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = f();
    METRICS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .bodies
        .push(BodySample {
            operation: operation(),
            elapsed_us: elapsed(start),
            connection_held: LOCK_DEPTH.get() != 0,
        });
    result
}
pub(crate) fn install(conn: &rusqlite::Connection) {
    conn.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT | TraceEventCodes::SQLITE_TRACE_PROFILE,
        Some(|event| match event {
            TraceEvent::Stmt(_, _) => QUERY_START.set(Some(Instant::now())),
            TraceEvent::Profile(_, _) => {
                if let Some(start) = QUERY_START.take() {
                    METRICS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .queries
                        .push(QuerySample {
                            operation: operation(),
                            elapsed_us: elapsed(start),
                        });
                }
            }
            _ => {}
        }),
    );
}
/// Removes all collected samples. Call only at benchmark phase boundaries.
pub fn drain() -> Measurements {
    std::mem::take(&mut *METRICS.lock().unwrap_or_else(|e| e.into_inner()))
}
