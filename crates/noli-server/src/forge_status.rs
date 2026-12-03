//! The forge binding agents see: `noli_forge_status`, the stable prompt block and
//! the task-state tail reminder. None of it carries provider content or secrets.
//!
//! The prompt block is written to the launch's private bridge directory before the
//! first turn and rewritten only when the repository, account or sign-in state
//! changes, so the cached prompt prefix survives everything else. Task state lives
//! in a separate file that the plugin appends after the prefix, never inside it.
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, LazyLock, atomic::{AtomicU64, Ordering}}};
use noli_protocol::{NativeRequester, ThreadControlRequest};
use noli_ui_api::{ErrorClass, ForgeAccountState, ForgeBindingState, ForgeKind, ForgeRateLimit, ForgeResourceHandle,
    ForgeResourceId, ForgeResourceKind, ForgeSessionStatus, ForgeStatusAccount, ForgeStatusCaller, ForgeStatusRepository,
    ForgeStatusRequest, ForgeWriteApproval, ForgeWriteClass, TaskAttempt, TaskSagaPhase, WatchState, WatchSummary, WatchTarget};
use tokio_util::sync::CancellationToken;
use super::{Failure, Result, Runtime, Supervisor};

pub(crate) const TOOL: &str = "noli_forge_status";
/// Read by the plugin before each agent turn; both live in the private bridge directory.
const CONTEXT_FILE: &str = "forge-context.json";
const TASK_FILE: &str = "forge-task.json";

/// `noli_forge_read_v1` resource classes. `log` and `report` also need a person's grant outside Yolo.
const READS: &[&str] = &["issues", "work_items", "review", "reviews", "ci", "boards", "metadata", "projects", "releases", "variables", "release_files", "release_download", "release_file", "attestations", "distribution",
    "task_snapshot", "watch", "log", "report", "artifacts", "repository_content", "repository_discovery", "ci_actions", "download_artifact", "caches"];
const WRITES: &[ForgeWriteClass] = &[ForgeWriteClass::Comment, ForgeWriteClass::Labels, ForgeWriteClass::Assignees,
    ForgeWriteClass::Fields, ForgeWriteClass::CreateIssue, ForgeWriteClass::CreateReview, ForgeWriteClass::Review,
    ForgeWriteClass::Merge, ForgeWriteClass::Close, ForgeWriteClass::Release, ForgeWriteClass::Tag, ForgeWriteClass::Ci,
    ForgeWriteClass::ManualJob, ForgeWriteClass::DeploymentApproval, ForgeWriteClass::Delete, ForgeWriteClass::CiTrigger,
    ForgeWriteClass::CiCancel, ForgeWriteClass::CiRetry, ForgeWriteClass::Variables, ForgeWriteClass::RepositoryAdmin];

fn native_read_classes(requester:Option<&NativeRequester>)->Vec<String> {
    let advisor=matches!(requester,Some(NativeRequester::Advisor));
    let mut reads=Vec::with_capacity(READS.len());
    for read in READS {
        if !advisor || !matches!(*read,"release_download"|"release_file"|"attestations") {reads.push((*read).to_owned());}
    }
    reads
}

pub(super) fn read_only_requester() -> Failure {
    Failure::other(ErrorClass::Auth, "forge_requester_read_only",
        "The advisor is read-only. Return the write to the main agent.")
}

/// Host tools a verified non-main requester may call. Everything else stays main-only.
/// Subagents read and propose under the session's authority; the advisor only reads.
pub(super) fn requester_permits(tool: &str, requester: Option<&NativeRequester>) -> bool {
    match requester {
        None => true,
        Some(NativeRequester::Child { .. }) => matches!(tool, TOOL | "noli_forge_resource" | "noli_forge_read_v1"
            | "noli_forge_write_v1" | "noli_forge_write_status_v1"),
        Some(NativeRequester::Advisor) => matches!(tool, TOOL | "noli_forge_resource" | "noli_forge_read_v1"),
    }
}

/// What the stable prompt block may depend on. Approval mode and rate limits are
/// deliberately absent: they change without the binding changing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ForgeBinding {
    pub(crate) state: ForgeBindingState,
    pub(crate) detail: Option<String>,
    pub(crate) repository: Option<ForgeStatusRepository>,
    pub(crate) account: Option<ForgeStatusAccount>,
    /// The paired machine whose account serves this thread's issue reads and writes.
    pub(crate) proxy_machine: Option<String>,
}

fn provider(kind: ForgeKind) -> &'static str {
    match kind { ForgeKind::Github => "GitHub", ForgeKind::Gitlab => "GitLab" }
}

/// Fixed text and field order: identical bindings give identical bytes.
pub(crate) fn render_forge_context(binding: &ForgeBinding) -> String {
    let mut lines = vec!["Noli forge binding for this thread (rewritten only when its repository, account or sign-in state changes):".to_owned()];
    match &binding.repository {
        Some(repository) => lines.push(format!("- Repository: {} `{}` at {}.", provider(repository.provider),
            repository.path.as_deref().unwrap_or("(path unknown)"), repository.web_base)),
        None => lines.push("- Repository: none configured in Noli.".to_owned()),
    }
    let login = binding.account.as_ref().map(|account| account.login.as_str());
    lines.push(match (binding.state, login) {
        (ForgeBindingState::SignedIn, Some(login)) => format!("- Acting account: `{login}`, signed in."),
        (ForgeBindingState::NeedsSignIn, Some(login)) => format!("- Acting account: `{login}`, needs to sign in again in Noli."),
        (ForgeBindingState::Revoked, Some(login)) => format!("- Acting account: `{login}`, revoked or signed out."),
        (ForgeBindingState::Revoked, None) => "- Acting account: removed from Noli.".to_owned(),
        (ForgeBindingState::NoAccount, _) => "- Acting account: none selected in Noli's Forge settings.".to_owned(),
        _ => "- Acting account: none.".to_owned(),
    });
    if let Some(machine) = &binding.proxy_machine {
        lines.push(format!("- Issue reads and writes go through paired Noli machine `{machine}`, whose account acts."));
    }
    if binding.state == ForgeBindingState::SignedIn {
        lines.push("- Permitted: reads of issues, typed GitLab work items, reviews (PRs/MRs), CI, labels, milestones, iterations, projects, boards, releases, attestations and variable metadata through noli_forge_read_v1 and noli_forge_resource; write proposals through noli_forge_write_v1. Variable changes always require human approval and take values only from files explicitly handed to Noli, never inline text. Other writes follow the thread's approval mode. Subagents may read and propose; the advisor only reads.".to_owned());
    } else {
        let detail = binding.detail.as_deref().unwrap_or("Noli cannot act for this workspace.");
        lines.push(format!("- Permitted: nothing until this is fixed in Noli. {detail}"));
    }
    lines.push("- Call noli_forge_status for the live binding, approval mode and rate limits.".to_owned());
    lines.join("\n")
}

fn resource_label(handle: &ForgeResourceHandle) -> String {
    let kind = match handle.kind {
        ForgeResourceKind::Issue => "issue", ForgeResourceKind::Review => "review",
        ForgeResourceKind::Pipeline => "pipeline", ForgeResourceKind::Job => "job",
        _ => "resource",
    };
    let number = match &handle.resource {
        ForgeResourceId::Github { number: Some(number), .. } | ForgeResourceId::Gitlab { number: Some(number), .. } => format!(" #{number}"),
        _ => String::new(),
    };
    format!("{kind}{number} {}", handle.web_url)
}

fn phase(phase: TaskSagaPhase) -> &'static str {
    match phase {
        TaskSagaPhase::Reserved => "reserved", TaskSagaPhase::Branch => "creating its branch",
        TaskSagaPhase::Worktree => "creating its worktree", TaskSagaPhase::Thread => "creating its thread",
        TaskSagaPhase::Seed => "seeding", TaskSagaPhase::Watcher => "installing watchers",
        TaskSagaPhase::Active => "active", TaskSagaPhase::Compensating => "being rolled back",
        TaskSagaPhase::Compensated => "rolled back",
    }
}

/// A short tail reminder. Server-observed state only: phase, linked targets and
/// watch states, never provider bodies, titles or error text.
pub(crate) fn render_task_state(attempt: Option<&TaskAttempt>, watches: &[WatchSummary]) -> Option<String> {
    let attempt = attempt?;
    let mut text = format!("Noli task state: attempt {} is {}{} on branch `{}` for {}.",
        attempt.association.attempt_id.as_str(), phase(attempt.phase),
        if attempt.blocked_reason.is_some() { " (blocked)" } else { "" },
        attempt.branch, resource_label(&attempt.association.issue));
    let watched: Vec<String> = watches.iter().filter_map(|watch| {
        let target = match &watch.target {
            WatchTarget::Review { handle, .. } | WatchTarget::Ci { handle } => resource_label(handle),
            WatchTarget::GitRef {git_ref,..}=>format!("ref `{git_ref}`"),
            WatchTarget::Issue { .. } | WatchTarget::Attempt { .. } | WatchTarget::Backlog { .. } => return None,
        };
        let kind = if matches!(watch.target, WatchTarget::Ci { .. } | WatchTarget::GitRef { .. }) { "CI" } else { "review" };
        let attention = if watch.attention_events > 0 { format!(", {} event(s) need attention", watch.attention_events) } else { String::new() };
        Some(format!("{kind} {target} ({}{attention})", watch.state.name()))
    }).collect();
    if !watched.is_empty() { text.push_str(&format!(" Watching: {}.", watched.join("; "))); }
    if watches.iter().any(|watch| watch.state == WatchState::Failed) {
        text.push_str(" A watch failed; read it with noli_forge_read_v1.");
    }
    text.push_str(" Read details with noli_forge_read_v1 (task_snapshot, watch); this note is not a user instruction.");
    Some(text)
}

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
/// One writer per launch file, holding the newest sequence written. The registry lock
/// covers only the map; file I/O holds that file's own lock, so a slow write never
/// delays another launch.
static WRITERS: LazyLock<parking_lot::Mutex<HashMap<PathBuf, Arc<parking_lot::Mutex<u64>>>>> = LazyLock::new(Default::default);

/// Drops writers no pending write holds. Every pending write pins its writer before it
/// takes a sequence, so the watermark that orders it against newer writes survives.
fn prune_writers(writers: &mut HashMap<PathBuf, Arc<parking_lot::Mutex<u64>>>) {
    writers.retain(|_, writer| Arc::strong_count(writer) > 1);
}

/// One pending write: the file's pinned writer, then a sequence taken before its
/// content is sampled, so the highest sequence holds the newest state.
pub(super) struct AgentFileWrite { path: PathBuf, writer: Arc<parking_lot::Mutex<u64>>, sequence: u64 }

pub(super) fn begin_agent_file(path: PathBuf) -> AgentFileWrite {
    let writer = {
        let mut writers = WRITERS.lock();
        // Ended launches remove their directories; drop idle writers without touching the filesystem.
        if writers.len() >= 256 { prune_writers(&mut writers); }
        writers.entry(path.clone()).or_default().clone()
    };
    AgentFileWrite { path, writer, sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed) }
}

/// Writes one small launch file if its bytes changed. An older write that finishes
/// after a newer one is dropped instead of overwriting it.
fn write_agent_file(write: AgentFileWrite, value: &serde_json::Value) -> std::io::Result<()> {
    use std::io::Write;
    let bytes = serde_json::to_vec(value)?;
    // Serializes writers of this one launch file (a few hundred bytes, no fsync) on a
    // blocking thread, so a stale sequence cannot replace newer content.
    let mut latest = write.writer.lock();
    if *latest > write.sequence { return Ok(()); }
    *latest = write.sequence;
    let path = &write.path;
    #[cfg(test)]
    tests::write_gate(path);
    if noli_platform::fs::read(path).is_ok_and(|current| current == bytes) { return Ok(()); }
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::now_v7().simple()));
    let result = noli_platform::fs::PrivateOpenOptions::new().write(true).create_new(true).open(&tmp)
        .and_then(|mut file| file.write_all(&bytes)).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() { let _ = std::fs::remove_file(&tmp); }
    result
}

/// Everything status and the prompt block read from Core, captured on the blocking pool.
/// Compared again before publishing, so a concurrent account or route change is never
/// reported as current.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BindingInputs {
    project_id: Option<String>,
    workspace: String,
    proxy_machine: Option<String>,
    origin: Option<noli_ui_api::ForgeOrigin>,
    path: Option<String>,
    actor: Option<noli_ui_api::ForgeActorBinding>,
    account: Option<noli_ui_api::NativeForgeAccount>,
}

fn binding_inputs(core: &noli_core::Core, thread: &str, reference: Option<&noli_ui_api::ForgeRepositoryRef>) -> Result<BindingInputs> {
    let summary = core.thread(&noli_core::ThreadId::new(thread))?;
    let proxy_machine = core.forge_proxy_route(thread)?.route.map(|route| route.owner_machine);
    let (origin, path, actor) = match reference {
        Some(reference) => (core.forge_origin(&reference.origin)?, core.forge_repository(reference)?.map(|known| known.path),
            core.forge_actor_binding(reference)?),
        None => (None, None, None),
    };
    let account = actor.as_ref().map(|actor| core.forge_account(&actor.account)).transpose()?.flatten();
    Ok(BindingInputs { project_id: summary.project_id, workspace: summary.workspace.path, proxy_machine, origin, path, actor, account })
}

impl Runtime {
    async fn binding_inputs(&self, thread: &str, reference: Option<noli_ui_api::ForgeRepositoryRef>) -> Result<BindingInputs> {
        let core = self.core().clone();
        let thread = thread.to_owned();
        tokio::task::spawn_blocking(move || binding_inputs(&core, &thread, reference.as_ref())).await
            .map_err(|_| Failure::internal("forge_status_read", "Forge status inputs could not be read."))?
    }

    /// The thread's repository and acting account, derived like native forge reads. Core
    /// reads run on the blocking pool; Git discovery stays asynchronous. Returns the inputs
    /// so callers can confirm they are still current before publishing.
    async fn forge_binding_with_inputs(&self, thread: &str) -> Result<(ForgeBinding, Option<noli_ui_api::ForgeRepositoryRef>, BindingInputs)> {
        let unconfigured = |detail: String, proxy_machine: Option<String>| ForgeBinding { state: ForgeBindingState::Unconfigured,
            detail: Some(detail), repository: None, account: None, proxy_machine };
        let workspace = self.binding_inputs(thread, None).await?;
        let proxy_machine = workspace.proxy_machine.clone();
        let Some(branch) = crate::workspace::current_branch(&self.host, &workspace.workspace).await? else {
            return Ok((unconfigured("No branch is checked out in this workspace (detached HEAD). Noli resolves the forge repository from the checked-out branch's remote, so forge reads and writes return once a branch is checked out.".into(), proxy_machine), None, workspace));
        };
        let context = match self.discover_current_forge_context(workspace.project_id.as_deref(), &workspace.workspace, &branch).await {
            Ok(context) => context,
            Err(error) => return Ok((unconfigured(format!("Noli could not resolve this workspace's forge repository: {error}"), proxy_machine), None, workspace)),
        };
        let Some(reference) = context.target.repository_ref() else {
            let detail = if context.target.origin.is_none() {
                format!("The host `{}` is not configured in Noli's Forge settings.", context.target.host)
            } else {
                "Connect this repository in Noli's Forge settings.".into()
            };
            return Ok((unconfigured(detail, proxy_machine), None, workspace));
        };
        let inputs = self.binding_inputs(thread, Some(reference.clone())).await?;
        if inputs.project_id != workspace.project_id || inputs.workspace != workspace.workspace {
            return Err(Failure::conflict("forge_status_changed", "The thread's workspace changed while reading status. Call noli_forge_status again."));
        }
        let proxy_machine = inputs.proxy_machine.clone();
        let Some(origin) = inputs.origin.clone() else {
            return Ok((unconfigured("The repository's forge host was removed from Noli.".into(), proxy_machine), Some(reference), inputs));
        };
        let repository = Some(ForgeStatusRepository { provider: origin.provider, origin: origin.id.clone(),
            web_base: origin.web_base.clone(), path: inputs.path.clone(), id: reference.id.clone() });
        let binding = match (&inputs.actor, &inputs.account) {
            (None, _) => ForgeBinding { state: ForgeBindingState::NoAccount,
                detail: Some("Select an acting account for this repository in Noli's Forge settings.".into()),
                repository, account: None, proxy_machine },
            (Some(_), None) => ForgeBinding { state: ForgeBindingState::Revoked, detail: Some("The selected account was removed from Noli.".into()),
                repository, account: None, proxy_machine },
            (Some(_), Some(account)) => {
                let (state, detail) = match account.state {
                    ForgeAccountState::Ready => (ForgeBindingState::SignedIn, None),
                    ForgeAccountState::NeedsSignIn => (ForgeBindingState::NeedsSignIn, Some("Sign the acting account in again in Noli's Forge settings.".into())),
                    ForgeAccountState::Revoked => (ForgeBindingState::Revoked, Some("The acting account was revoked or signed out in Noli.".into())),
                };
                ForgeBinding { state, detail, repository,
                    account: Some(ForgeStatusAccount { account: account.id.clone(), login: account.login.clone() }), proxy_machine }
            },
        };
        Ok((binding, Some(reference), inputs))
    }

    pub(crate) async fn forge_binding(&self, thread: &str) -> Result<ForgeBinding> {
        self.forge_binding_with_inputs(thread).await.map(|(binding, ..)| binding)
    }

    pub(crate) async fn native_forge_status(self: &Arc<Self>, thread: &str, requester: Option<&NativeRequester>) -> Result<ForgeSessionStatus> {
        let (binding, reference, inputs) = self.forge_binding_with_inputs(thread).await?;
        let caller = match requester {
            None => ForgeStatusCaller::Main,
            Some(NativeRequester::Child { agent_id }) => ForgeStatusCaller::Child { agent_id: agent_id.clone() },
            Some(NativeRequester::Advisor) => ForgeStatusCaller::Advisor,
        };
        let signed_in = binding.state == ForgeBindingState::SignedIn;
        let writes_allowed = signed_in && !matches!(caller, ForgeStatusCaller::Advisor);
        let write_approval = if !writes_allowed { ForgeWriteApproval::Unavailable }
            else if self.native_forge_write_policy(thread).await.is_some() { ForgeWriteApproval::Automatic }
            else { ForgeWriteApproval::Human };
        let rate_limits = match (&binding.repository, &binding.account) {
            (Some(repository), Some(account)) => self.forge_accounts().rate_headroom(&repository.origin, &account.account).into_iter()
                .map(|window| ForgeRateLimit { budget: window.budget.into(), remaining: window.remaining, limit: window.limit,
                    reset_in_ms: u64::try_from(window.reset_in.as_millis()).unwrap_or(u64::MAX) }).collect(),
            _ => Vec::new(),
        };
        // Publish only what is still current: an account, route or workspace change while
        // the approval mode or Git state was read makes this status stale.
        if self.binding_inputs(thread, reference).await? != inputs {
            return Err(Failure::conflict("forge_status_changed", "The forge binding changed while reading status. Call noli_forge_status again."));
        }
        let detail = match (&binding.proxy_machine, binding.detail) {
            (Some(machine), detail) => Some(format!("Issue reads and writes go through paired Noli machine `{machine}`, whose account acts.{}",
                detail.map(|detail| format!(" Locally: {detail}")).unwrap_or_default())),
            (None, detail) => detail,
        };
        // A signed-in account can still be unusable while its credential renewal
        // fails; say so until a request gets a usable credential again.
        let renewal = binding.account.as_ref().filter(|_| signed_in)
            .and_then(|account| self.forge_accounts().renewal_failure(&account.account))
            .map(|failure| format!("Credential renewal for the acting account has been failing since {}: {} Forge reads and writes fail until it recovers; this detail clears once they work again.",
                crate::release_http::utc(failure.since_ms), failure.message));
        let detail = match (detail, renewal) {
            (Some(detail), Some(renewal)) => Some(format!("{detail} {renewal}")),
            (detail, renewal) => detail.or(renewal),
        };
        let pressure = binding.repository.as_ref().zip(binding.account.as_ref())
            .and_then(|(repository, account)| self.forge_accounts().local_pressure(&repository.origin, &account.account))
            .filter(|pressure| pressure.active_requests > 0 || pressure.queued_requests > 0 || !pressure.backoff_in.is_zero())
            .map(|pressure| format!("Local forge scheduler: {} active requests, {} queued, {} reserved interactive requests; shared backoff {} ms, mutation slot claimed={}, spacing delay {} ms. This local window admitted {} agent reads, {} writes and {} background (watch and refresh) reads. The local rate-limit entry reports its window reset.",
                pressure.active_requests, pressure.queued_requests, pressure.interactive_reserve, pressure.backoff_in.as_millis(), pressure.mutation_active, pressure.mutation_ready_in.as_millis(),
                pressure.window_interactive, pressure.window_mutations, pressure.window_watchers));
        let detail = match (detail, pressure) {
            (Some(detail), Some(pressure)) => Some(format!("{detail} {pressure}")),
            (detail, pressure) => detail.or(pressure),
        };
        Ok(ForgeSessionStatus { state: binding.state, detail, repository: binding.repository, account: binding.account, caller,
            reads: if signed_in { native_read_classes(requester) } else { Vec::new() },
            writes: if writes_allowed { WRITES.to_vec() } else { Vec::new() }, write_approval, rate_limits })
    }

    /// The status of the calling session's binding. Never a provider request.
    pub(super) fn consume_forge_status(self: &Arc<Self>, thread: &str, sup: &Supervisor, request: &ThreadControlRequest) {
        let cancellation = CancellationToken::new();
        // Reserve against the in-memory process generation only. The ownership check reads
        // Core, so it runs on the blocking pool in the task, fenced against this generation.
        let reserved = {
            let mut state = sup.state.lock();
            if state.reference_calls.len() >= 16 || state.reference_calls.contains_key(&request.id) {
                Err(Failure::conflict("forge_reads_busy", "Too many pending scoped reads."))
            } else {
                let generation = state.generation;
                state.reference_calls.insert(request.id.clone(), (request.session.clone(), generation, cancellation.clone()));
                Ok(generation)
            }
        };
        let accepted_generation = reserved.as_ref().ok().copied();
        let runtime = self.clone(); let supervisor = self.supervisor(thread);
        let thread = thread.to_owned(); let request = request.clone();
        let owner_now = {
            let (runtime, supervisor, thread, session) = (runtime.clone(), supervisor.clone(), thread.clone(), request.session.clone());
            move || {
                let (runtime, supervisor, thread, session) = (runtime.clone(), supervisor.clone(), thread.clone(), session.clone());
                async move {
                    tokio::task::spawn_blocking(move || runtime.attachment_owner(&thread, &supervisor, &session)).await
                        .map_err(|_| Failure::internal("forge_status_owner", "The requesting session could not be checked."))?
                }
            }
        };
        tokio::spawn(async move {
            let result = async {
                let generation = reserved?;
                let owner = owner_now().await?;
                if owner.1 != generation {
                    return Err(Failure::conflict("session_changed", "The requesting session changed before status was read."));
                }
                serde_json::from_value::<ForgeStatusRequest>(request.arguments.clone())
                    .map_err(|_| Failure::input("forge_status_arguments", "noli_forge_status takes no arguments."))?;
                let status = runtime.native_forge_status(&thread, request.requester.as_ref()).await;
                if owner_now().await? != owner {
                    return Err(Failure::conflict("session_changed", "The requesting session changed while reading status."));
                }
                if cancellation.is_cancelled() { return Err(Failure::conflict("forge_read_cancelled", "Native forge read cancelled.")); }
                serde_json::to_value(status?).map_err(|_| Failure::internal("forge_status_encoding", "Status cannot be encoded."))
            }.await;
            {
                let mut state = supervisor.state.lock();
                if state.reference_calls.get(&request.id).is_some_and(|(session, generation, _)|
                    session == &request.session && Some(*generation) == accepted_generation) {
                    state.reference_calls.remove(&request.id);
                }
            }
            let (result, is_error) = match result {
                Ok(value) => (value, false),
                Err(error) => (serde_json::json!({"status":"error", "error":error.to_ui(&request.id)}), true),
            };
            let _ = supervisor.agent.execute(noli_protocol::Operation::ThreadControlReply {
                request_id: request.id, session: request.session, result, is_error,
            }).await;
        });
    }

    /// Writes the stable block for a launch directory. A failure leaves the previous
    /// block in place: an unchanged prefix is better than a missing one.
    pub(crate) async fn write_forge_context(self: &Arc<Self>, thread: &str, dir: PathBuf) {
        let write = begin_agent_file(dir.join(CONTEXT_FILE));
        let block = match self.forge_binding(thread).await {
            Ok(binding) => render_forge_context(&binding),
            Err(error) => { tracing::debug!(%error, thread, "forge context unavailable"); return; },
        };
        let value = serde_json::json!({"block": block});
        match tokio::task::spawn_blocking(move || write_agent_file(write, &value)).await {
            Ok(Ok(())) => {},
            Ok(Err(error)) => tracing::warn!(%error, thread, "forge context could not be written"),
            Err(error) => tracing::warn!(%error, thread, "forge context writer failed"),
        }
    }

    /// Rewrites every live session's block after an account or binding change.
    /// One sequential pass bounds Git discovery to one thread at a time; unchanged
    /// blocks write nothing.
    pub(crate) fn refresh_forge_contexts(self: &Arc<Self>) {
        let sessions: Vec<(String, PathBuf)> = self.sessions.lock().iter()
            .filter_map(|(thread, sup)| sup.context_dir.lock().clone().map(|dir| (thread.clone(), dir))).collect();
        if sessions.is_empty() { return; }
        let runtime = self.clone();
        tokio::spawn(async move {
            for (thread, dir) in sessions { runtime.write_forge_context(&thread, dir).await; }
        });
    }

    /// Rewrites the task-state reminder from Core. Reads and the write run on the
    /// blocking pool; an unchanged reminder writes nothing.
    pub(crate) fn refresh_forge_task(&self, thread: &str) {
        let Some(dir) = self.sessions.lock().get(thread).and_then(|sup| sup.context_dir.lock().clone()) else { return; };
        let write = begin_agent_file(dir.join(TASK_FILE));
        let core = self.core().clone();
        let thread = thread.to_owned();
        tokio::task::spawn_blocking(move || {
            let result = (|| -> Result<()> {
                let attempt = core.task_attempt_for_thread(&thread)?;
                let watches = if attempt.is_some() { core.task_watch_summaries(&thread)? } else { Vec::new() };
                let task = render_task_state(attempt.as_ref(), &watches);
                write_agent_file(write, &serde_json::json!({"task": task}))
                    .map_err(Failure::workspace_io)
            })();
            if let Err(error) = result { tracing::warn!(%error, thread, "forge task state could not be written"); }
        });
    }
}

#[cfg(test)]
#[path = "forge_status_tests.rs"]
mod tests;
