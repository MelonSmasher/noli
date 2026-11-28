//! Optional automatic admission. Manual Start does not depend on this policy.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use crate::{ForgeResourceHandle, TaskAttemptId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskDispatcherPolicy {
    pub enabled: bool,
    pub required_labels: Vec<String>,
    pub excluded_labels: Vec<String>,
    /// Provider ID, not a mutable milestone title.
    pub milestone_id: Option<String>,
    pub assignment: TaskDispatchAssignment,
    pub model: Option<String>,
    pub max_concurrent: u32,
    pub max_workspaces: u32,
    pub max_starts_per_day: u32,
    pub daily_usd_micros: u64,
    pub attempt_usd_micros: u64,
    pub model_daily_usd_micros: BTreeMap<String, u64>,
}

impl Default for TaskDispatcherPolicy {
    fn default() -> Self {
        Self {
            enabled: false, required_labels: Vec::new(), excluded_labels: Vec::new(),
            milestone_id: None, assignment: TaskDispatchAssignment::Unassigned, model: None,
            max_concurrent: 1, max_workspaces: 1, max_starts_per_day: 10,
            daily_usd_micros: 10_000_000, attempt_usd_micros: 1_000_000,
            model_daily_usd_micros: BTreeMap::new(),
        }
    }
}

impl TaskDispatcherPolicy {
    pub fn validate(&self) -> Result<(), &'static str> {
        let name = |value: &str| !value.is_empty() && value.len() <= 512
            && value.trim() == value && !value.chars().any(char::is_control);
        let labels = |values: &[String]| values.len() <= 100
            && values.iter().all(|value| name(value))
            && values.iter().enumerate().all(|(i, value)| !values[..i].contains(value));
        if !labels(&self.required_labels) || !labels(&self.excluded_labels)
            || self.required_labels.iter().any(|label| self.excluded_labels.contains(label))
            || self.milestone_id.as_deref().is_some_and(|id| !name(id))
            || matches!(&self.assignment, TaskDispatchAssignment::User { id } if !name(id))
            || self.model.as_deref().is_some_and(|model| !name(model))
            || (self.enabled && self.model.is_none())
            || !(1..=64).contains(&self.max_concurrent)
            || !(1..=64).contains(&self.max_workspaces)
            || !(1..=10_000).contains(&self.max_starts_per_day)
            || self.attempt_usd_micros == 0 || self.daily_usd_micros < self.attempt_usd_micros
            || self.daily_usd_micros > i64::MAX as u64
            || self.model_daily_usd_micros.len() > 100
            || self.model_daily_usd_micros.iter().any(|(model, limit)| !name(model) || *limit > i64::MAX as u64)
            || self.model.as_ref().is_some_and(|model| self.model_daily_usd_micros.get(model)
                .is_some_and(|limit| *limit < self.attempt_usd_micros)) {
            return Err("Choose valid dispatcher filters, an explicit model and bounded admission budgets.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskDispatchAssignment { Any, Unassigned, User { id: String } }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskDispatchState {
    Ineligible, Eligible, WaitingForDependency, WaitingForCapacity, WaitingForBudget,
    Admitting, Running, WaitingForReview, WaitingForCi, WaitingForInput,
    ReadyToMerge, RetryableError, ReconciliationRequired, Stopped, Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskDispatchItem {
    pub issue: ForgeResourceHandle,
    pub state: TaskDispatchState,
    pub attempt_id: Option<TaskAttemptId>,
    pub revision: u64,
    pub updated_ms: i64,
    /// Local bounded status, never provider body text or a model instruction.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskDispatcherSnapshot {
    pub project_id: String,
    pub policy: TaskDispatcherPolicy,
    pub enabled: bool,
    pub stopped: bool,
    pub epoch: u64,
    pub error: Option<String>,
    pub items: Vec<TaskDispatchItem>,
    pub truncated: bool,
}
