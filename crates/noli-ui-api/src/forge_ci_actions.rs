//! CI writes retain the selected attempt and never infer targets from provider text.
use std::collections::BTreeMap;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCiJob, ForgeCiRun, ForgeResourceHandle};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiAction {
    PlaySchedule { schedule: ForgeCiSchedule },
    TriggerWorkflow { workflow_id: String, git_ref: String, sha: String, declaration_sha: String, inputs: BTreeMap<String, String> },
    TriggerPipeline { git_ref: String, sha: String, variables: BTreeMap<String, String>, #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] inputs: BTreeMap<String, ForgeCiInputValue>, #[serde(default, skip_serializing_if = "ForgeCiPipelineTrigger::is_api")] trigger: ForgeCiPipelineTrigger },
    SetWorkflowEnabled { workflow: ForgeCiWorkflowChoice, enabled: bool },
    DeleteRun { run: ForgeCiRun },
    ForceCancelRun { run: ForgeCiRun },
    ForceCancelJob { run: ForgeCiRun, job: ForgeCiJob },
    RetryRunDebug { run: ForgeCiRun, failed_only: bool },
    RetryJobDebug { run: ForgeCiRun, job: ForgeCiJob },
    CancelRun { run: ForgeCiRun },
    CancelJob { run: ForgeCiRun, job: ForgeCiJob },
    RetryRun { run: ForgeCiRun, failed_only: bool },
    RetryJob { run: ForgeCiRun, job: ForgeCiJob },
    PlayJob { run: ForgeCiRun, job: ForgeCiJob },
    ApproveEnvironment { run: ForgeCiRun, environment_id: String, deployment_id: Option<String> },
    DeleteCache { cache: crate::ForgeCiCache },
}
impl ForgeCiAction {
    pub fn run(&self) -> Option<&ForgeCiRun> {
        match self {
            Self::PlaySchedule { .. } | Self::TriggerWorkflow { .. } | Self::TriggerPipeline { .. } | Self::SetWorkflowEnabled { .. } | Self::DeleteCache { .. } => None,
            Self::DeleteRun { run } | Self::ForceCancelRun { run } | Self::ForceCancelJob { run, .. }
            | Self::RetryRunDebug { run, .. } | Self::RetryJobDebug { run, .. }
            | Self::CancelRun { run } | Self::CancelJob { run, .. } | Self::RetryRun { run, .. }
            | Self::RetryJob { run, .. } | Self::PlayJob { run, .. } | Self::ApproveEnvironment { run, .. } => Some(run),
        }
    }
    pub fn job(&self) -> Option<&ForgeCiJob> {
        match self { Self::CancelJob { job, .. } | Self::ForceCancelJob { job, .. } | Self::RetryJobDebug { job, .. } | Self::RetryJob { job, .. } | Self::PlayJob { job, .. } => Some(job), _ => None }
    }
}

/// Native JSON input types. Array items retain their native JSON structure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ForgeCiInputValue { String(String), Boolean(bool), Number(serde_json::Number), Array(Vec<serde_json::Value>) }

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiPipelineTrigger {
    #[default]
    Api,
    /// Opaque human-created selection. This never contains token material.
    PrivateToken { selection_id: String },
}
impl ForgeCiPipelineTrigger {
    pub fn is_api(&self) -> bool { matches!(self,Self::Api) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiConfigMode { Config, Compile, Lint }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiConfig {
    pub git_ref: String,
    pub sha: String,
    pub path: String,
    pub mode: ForgeCiConfigMode,
    pub valid: Option<bool>,
    pub content: Option<String>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub jobs: Vec<String>,
}

/// Nonsecret choices saved through typed preferences, never an agent write proposal.
/// Empty maps permit no caller-supplied input, including an explicit local override.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiInputPolicy {
    pub workflow_inputs: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    pub pipeline_variables: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiInputType { String, Boolean, Number, Array, Choice { options: Vec<String> }, Environment }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiDeclaredInput {
    pub name: String,
    pub input_type: ForgeCiInputType,
    pub required: bool,
    /// Only human-allowlisted nonsecret values are offered. Provider descriptions are not prompts.
    pub permitted_values: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiWorkflow {
    pub id: String,
    pub path: String,
    pub git_ref: String,
    pub sha: String,
    pub declaration_sha: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub dispatchable: bool,
    pub inputs: Vec<ForgeCiDeclaredInput>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiEnvironmentApproval {
    pub environment_id: String,
    pub deployment_id: Option<String>,
    pub name: String,
    /// None means the provider exposes no read-only eligibility decision.
    pub can_approve: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiActionEvidence {
    SchedulePlayAccepted { repository: ForgeResourceHandle, schedule_id: String },
    WorkflowEnabled { workflow: ForgeCiWorkflowChoice, enabled: bool },
    Deleted { run: ForgeResourceHandle, attempt: Option<u32> },
    ForceCancelled { run: ForgeResourceHandle, attempt: Option<u32>, job: Option<ForgeResourceHandle> },
    Cancelled { run: ForgeResourceHandle, attempt: Option<u32>, job: Option<ForgeResourceHandle> },
    Retried { run: ForgeResourceHandle, original_attempt: Option<u32>, new_attempt: Option<u32>, original_job: Option<ForgeResourceHandle>, new_job: Option<ForgeResourceHandle> },
    Triggered { run: ForgeResourceHandle, sha: String },
    Played { run: ForgeResourceHandle, job: ForgeResourceHandle },
    EnvironmentApproved { run: ForgeResourceHandle, attempt: Option<u32>, environment_id: String, deployment_id: Option<String> },
    CacheDeleted { cache: crate::ForgeCiCache },
}

impl ForgeCiActionEvidence {
    /// Storage validates receipts independently of the provider decoder.
    pub fn matches(&self, action: &ForgeCiAction, context: &crate::ForgeCacheContext) -> bool {
        let valid = |handle: &ForgeResourceHandle, kind| {
            handle.kind == kind && handle.validate_for(context).is_ok() && match &handle.resource {
                crate::ForgeResourceId::Github { id, .. } | crate::ForgeResourceId::Gitlab { id, .. } => id.parse::<u64>().is_ok_and(|id| id > 0),
                _ => false,
            }
        };
        let same_run = |run: &ForgeCiRun, actual: &ForgeResourceHandle| valid(actual,crate::ForgeResourceKind::Pipeline) && run.handle.same_resource(actual);
        match (action,self) {
            (ForgeCiAction::PlaySchedule { schedule }, Self::SchedulePlayAccepted { repository, schedule_id }) => context.repository.id.provider() == crate::ForgeKind::Gitlab && valid(repository, crate::ForgeResourceKind::Repository) && schedule.repository == *repository && schedule.id == *schedule_id && schedule.id.parse::<u64>().is_ok_and(|id| id > 0),
            (ForgeCiAction::DeleteCache { cache }, Self::CacheDeleted { cache: actual }) => cache == actual
                && cache.repository.repository.provider() == crate::ForgeKind::Github
                && valid(&cache.repository, crate::ForgeResourceKind::Repository)
                && !cache.id.starts_with('0') && cache.id.bytes().all(|byte| byte.is_ascii_digit()) && cache.id.parse::<u64>().is_ok_and(|id| id > 0)
                && matches!((&cache.repository.repository, &cache.repository.resource),
                    (crate::StableRepositoryId::Github { repository_id, node_id }, crate::ForgeResourceId::Github { id, node_id:Some(actual), number:None })
                        if repository_id == id && node_id == actual),
            (ForgeCiAction::TriggerWorkflow { sha,.. } | ForgeCiAction::TriggerPipeline { sha,.. }, Self::Triggered { run,sha:actual }) => valid(run,crate::ForgeResourceKind::Pipeline) && sha == actual,
            (ForgeCiAction::SetWorkflowEnabled { workflow, enabled }, Self::WorkflowEnabled { workflow:actual, enabled:actual_enabled }) => context.repository.id.provider() == crate::ForgeKind::Github && workflow.id.parse::<u64>().is_ok_and(|id| id > 0) && workflow == actual && enabled == actual_enabled,
            (ForgeCiAction::DeleteRun { run }, Self::Deleted { run:actual, attempt }) => same_run(run,actual) && run.attempt == *attempt,
            (ForgeCiAction::ForceCancelRun { run }, Self::ForceCancelled { run:actual,attempt,job:None }) => same_run(run,actual) && run.attempt == *attempt,
            (ForgeCiAction::ForceCancelJob { run,job }, Self::ForceCancelled { run:actual,attempt,job:Some(actual_job) }) => same_run(run,actual) && run.attempt == *attempt && valid(actual_job,crate::ForgeResourceKind::Job) && job.handle.same_resource(actual_job),
            (ForgeCiAction::CancelRun { run }, Self::Cancelled { run:actual,attempt,job:None }) => same_run(run,actual) && run.attempt == *attempt,
            (ForgeCiAction::CancelJob { run,job }, Self::Cancelled { run:actual,attempt,job:Some(actual_job) }) => same_run(run,actual) && run.attempt == *attempt && valid(actual_job,crate::ForgeResourceKind::Job) && job.handle.same_resource(actual_job),
            (ForgeCiAction::RetryRun { run,failed_only }, Self::Retried { run:actual,original_attempt,new_attempt,original_job:None,new_job:None }) => same_run(run,actual) && *original_attempt == run.attempt
                && match run.handle.repository.provider() {
                    crate::ForgeKind::Github => original_attempt.and_then(|attempt| attempt.checked_add(1)) == *new_attempt && new_attempt.is_some(),
                    // GitLab retries failed/canceled jobs inside the same pipeline; it has no attempts.
                    crate::ForgeKind::Gitlab => *failed_only && original_attempt.is_none() && new_attempt.is_none(),
                },
            (ForgeCiAction::RetryJob { run,job }, Self::Retried { run:actual,original_attempt,new_attempt,original_job:Some(original),new_job }) => {
                same_run(run,actual) && job.handle.same_resource(original) && valid(original,crate::ForgeResourceKind::Job) && *original_attempt == run.attempt
                    && match run.handle.repository.provider() {
                        crate::ForgeKind::Github => new_job.is_none() && original_attempt.and_then(|attempt| attempt.checked_add(1)) == *new_attempt && new_attempt.is_some(),
                        crate::ForgeKind::Gitlab => original_attempt.is_none() && new_attempt.is_none() && new_job.as_ref().is_some_and(|new| valid(new,crate::ForgeResourceKind::Job) && !new.same_resource(original)),
                    }
            },
            (ForgeCiAction::PlayJob { run,job }, Self::Played { run:actual,job:actual_job }) => same_run(run,actual) && valid(actual_job,crate::ForgeResourceKind::Job) && job.handle.same_resource(actual_job),
            (ForgeCiAction::ApproveEnvironment { run,environment_id,deployment_id }, Self::EnvironmentApproved { run:actual,attempt,environment_id:environment,deployment_id:deployment }) => same_run(run,actual) && run.attempt == *attempt && environment_id == environment && deployment_id == deployment,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiPolicyBinding {
    pub repository: crate::ForgeRepositoryRef,
    pub account: crate::ForgeAccountId,
    pub policy: ForgeCiInputPolicy,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiWorkflowChoice { pub id: String, pub name: String, pub path: String, #[serde(default)] pub state: String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiActionsRequest {
    Schedules { repository: ForgeResourceHandle, page: Option<u32> },
    Schedule { repository: ForgeResourceHandle, schedule_id: String },
    SchedulePipelines { repository: ForgeResourceHandle, schedule_id: String, page: Option<u32> },
    Inspect { selection: crate::ForgeCiSelection, workflow_id: Option<String> },
    Config { git_ref: String, sha: String, mode: ForgeCiConfigMode },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiActionsResponse {
    /// Exact inspected policy authority: use repository_ref() and account as the
    /// CiInputPolicy preference key, never a display name or separately selected account.
    pub target: ForgeResourceHandle,
    /// Effective fleet/local preference used for this inspection and rechecked before reply.
    pub policy: ForgeCiInputPolicy,
    pub workflows: Vec<ForgeCiWorkflowChoice>,
    pub workflow: Option<ForgeCiWorkflow>,
    pub environments: Vec<ForgeCiEnvironmentApproval>,
    pub limitations: Vec<String>,
    #[serde(default)]
    pub config: Option<ForgeCiConfig>,
    #[serde(default)]
    pub pipeline_inputs: Vec<ForgeCiDeclaredInput>,
    #[serde(default)]
    pub schedules: Vec<ForgeCiSchedule>,
    #[serde(default)]
    pub schedule: Option<ForgeCiSchedule>,
    /// Observed association only, never causal evidence of a play request.
    #[serde(default)]
    pub schedule_pipelines: Vec<ForgeResourceHandle>,
    #[serde(default)]
    pub next_page: Option<u32>,
}

/// Redacted native configuration. The opaque keyed revision includes secret values
/// but cannot be used to test guesses. Process restart invalidates the revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiSchedule {
    pub repository: ForgeResourceHandle,
    pub id: String,
    pub description: String,
    pub git_ref: String,
    pub sha: String,
    pub active: bool,
    pub cron: String,
    pub cron_timezone: String,
    // Empty for a deleted owner; these incomplete snapshots cannot authorize play.
    pub owner_id: String,
    pub variables: Vec<ForgeCiScheduleField>,
    pub owner_login: Option<String>,
    pub owner_name: Option<String>,
    pub inputs: Vec<ForgeCiScheduleField>,
    pub last_pipeline: Option<ForgeResourceHandle>,
    /// False for list-only or permission-limited responses. Play requires true.
    pub configuration_complete: bool,
    pub configuration_revision: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiScheduleField { pub name: String, pub field_type: String }
