//! Machine-owned temporal intent. These records are never fleet preferences.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::ThreadSettings;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleTiming {
    Once { at_ms: i64 },
    Interval { anchor_ms: i64, every_ms: i64 },
    Daily { timezone: String, hour: u8, minute: u8, fold: FoldPolicy, gap: GapPolicy },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FoldPolicy { Earlier, Later }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GapPolicy { Skip, ShiftForward }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MissedRunPolicy { Skip, Coalesce }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleSpec {
    pub name: String,
    pub machine_id: String,
    pub project_id: Option<String>,
    pub worktree: bool,
    pub base: Option<String>,
    pub settings: ThreadSettings,
    pub prompt: String,
    pub timing: ScheduleTiming,
    pub missed: MissedRunPolicy,
    /// A due time older than this is downtime, not an on-time tick.
    pub lateness_ms: i64,
    /// Runs admitted per UTC day, including manual runs. Unknown runs consume a slot.
    pub max_runs_per_day: u32,
    /// Stop uses ordinary native Stop, never a fabricated completion.
    pub max_runtime_ms: i64,
    /// Uses native GoalCreate instead of an ordinary prompt. Checked by native admission.
    pub goal_token_budget: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskSchedule {
    pub id: String,
    pub revision: u64,
    pub spec: ScheduleSpec,
    pub paused: bool,
    pub deleted: bool,
    pub next_ms: Option<i64>,
    pub created_ms: i64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunState {
    Pending, Admitting, Admitted, WaitingForInput, GoalPaused, Unknown,
    Completed, Failed, Cancelled, BudgetStopped, SkippedOverlap, SkippedBudget, SkippedMissed,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleRun {
    pub id: String,
    pub schedule_id: String,
    pub schedule_revision: u64,
    pub manual: bool,
    pub scheduled_ms: i64,
    pub recorded_ms: i64,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    pub state: ScheduleRunState,
    pub thread_id: String,
    pub command_id: String,
    /// Reserved ordinary-prompt turn identity. Goal runs instead correlate native_goal_id.
    pub turn_id: String,
    pub native_binding_id: Option<String>,
    pub native_goal_id: Option<String>,
    pub detail: Option<String>,
    pub observed_cost_usd: Option<f64>,
    pub cost_caveat: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleHistoryCursor {
    pub recorded_ms: i64,
    pub run_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleHistoryPage {
    pub runs: Vec<ScheduleRun>,
    pub next_cursor: Option<ScheduleHistoryCursor>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleRequest {
    List,
    Preview { timing: ScheduleTiming, after_ms: i64 },
    History { schedule_id: String, before: Option<ScheduleHistoryCursor>, limit: u32 },
    Save { id: Option<String>, expected_revision: Option<u64>, spec: ScheduleSpec },
    Pause { id: String, expected_revision: u64 },
    Resume { id: String, expected_revision: u64 },
    Delete { id: String, expected_revision: u64 },
    RunNow { id: String, expected_revision: u64 },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleResponse {
    List { schedules: Vec<TaskSchedule>, machine_id: String, goal_budget_support: String },
    Preview { next_ms: Vec<i64> },
    History { runs: Vec<ScheduleRun>, next_cursor: Option<ScheduleHistoryCursor> },
    Schedule { schedule: TaskSchedule },
    Run { run: ScheduleRun },
}
