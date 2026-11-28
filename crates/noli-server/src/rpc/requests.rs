//! Running one `request`: envelope and scope checks, receipts, revision
//! checks, timeouts and cancellation.
//!
//! A mutation runs at most once per command id, ever. Its receipt (id and
//! fingerprint) is recorded before it runs and kept forever; its outcome is
//! stored when it finishes and kept for `RECEIPT_RESULT_RETENTION_HOURS`.
//! An accepted mutation runs in its own task, so cancelling the request, a
//! timeout or a dropped connection never interrupts it.
//!
//! A mutation that carries an `expected` revision holds its aggregate
//! exclusively from the check until it has finished; other mutations hold it
//! shared. Emergency kill, job cancellation, interrupt and stop bypass this gate so they can
//! preempt an admitted long-running mutation. Their optional expected revision
//! is still checked at dispatch, but is not an exclusive compare-and-swap lease.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use noli_core::{ProjectId, ReceiptBegin, ThreadId};
use noli_ui_api::{
    self as ui, Aggregate, CommandId, CommandMeta, CommandRequest, CommandStatus, Cursor, Effect,
    ErrorClass, Retry, Scope, UiCommand, UiCommandResult, UiError,
};
use noli_wire::Outcome;
use parking_lot::Mutex;
use tokio::sync::{RwLock, watch};
use tokio_util::sync::CancellationToken;

use super::Shared;
use super::sessions::RevokeError;

/// Mutations running now, by command id, so a retry that arrives while the
/// first attempt runs waits for its outcome instead of running again.
#[derive(Debug, Default)]
pub(crate) struct Inflight {
    running: Mutex<HashMap<String, watch::Receiver<Option<Outcome>>>>,
    aggregates: Mutex<HashMap<String, Arc<RwLock<()>>>>,
}

impl Inflight {
    fn aggregate(&self, key: String) -> Arc<RwLock<()>> {
        let mut map = self.aggregates.lock();
        // Drop locks nobody holds, so the map stays small.
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
        map.entry(key).or_default().clone()
    }
}

/// The caller of one request.
#[derive(Debug, Clone)]
pub(crate) struct Caller {
    pub session_id: String,
    pub scopes: Vec<Scope>,
    pub mesh_peer: Option<String>,
    /// Observation only. The authenticated connection task owns cancellation.
    pub lifetime: Option<CancellationToken>,
    pub forge_controller: Option<crate::forge_login::ForgeLoginController>,
}

impl Caller {
    pub(crate) fn connection_lifetime(&self) -> Option<&CancellationToken> {
        self.lifetime.as_ref().filter(|lifetime| !lifetime.is_cancelled())
    }
}

pub(crate) fn error(
    class: ErrorClass,
    code: &str,
    message: impl Into<String>,
    correlation_id: &str,
    retry: Retry,
) -> UiError {
    UiError {
        class,
        code: code.into(),
        message: message.into(),
        correlation_id: correlation_id.into(),
        retry,
    }
}

fn err(error: UiError) -> Outcome {
    Outcome::Err { error }
}



/// Runs `request` and returns its outcome. `cancel` fires when the client
/// cancels the request or the connection closes.
pub(crate) async fn run(
    shared: &Arc<Shared>, caller: &Caller, trace_id: Option<String>, timeout_ms: Option<u64>,
    request: CommandRequest, cancel: CancellationToken,
) -> Outcome {
    let correlation = trace_id.unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    let diagnostics_command = matches!(&request.command, UiCommand::DiagnosticsGet { .. } | UiCommand::DiagnosticsExport { .. } | UiCommand::DiagnosticsCapture { .. });
    let input_activity = matches!(&request.command, UiCommand::InputsActivity { .. });
    let mut event = shared.runtime.diagnostics.command_event(ui::DiagnosticsLayer::Dispatch, &request.command, ui::DiagnosticsOutcome::Started);
    if matches!(&request.command, UiCommand::GatewaySync { payload } if payload.0.get("gateway_watch").is_some() || payload.0.get("native_watch").is_some()) {
        // Keep elapsed time and failures, but never mix idle long-poll waits
        // with active gateway.sync work in latency summaries.
        event.command_name = Some(ui::DiagnosticsCommandName::GatewaySyncWatch);
    }
    event.correlation_id = Some(shared.runtime.diagnostics.token(&correlation));
    if !diagnostics_command && !input_activity && shared.runtime.diagnostics.verbose() {
        shared.runtime.record_diagnostic(event.clone());
    }
    let started = std::time::Instant::now();
    let outcome = run_inner(shared, caller, Some(correlation), timeout_ms, request, cancel).await;
    event.duration_ms = Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
    match &outcome {
        Outcome::Ok { .. } => event.outcome = ui::DiagnosticsOutcome::Succeeded,
        Outcome::Err { error } => {
            event.outcome = if error.class == ErrorClass::Cancelled { ui::DiagnosticsOutcome::Cancelled } else { ui::DiagnosticsOutcome::Failed };
            event.error_class = Some(error.class);
        }
    }
    if (!diagnostics_command && !input_activity) || matches!(&outcome, Outcome::Err { .. }) {
        shared.runtime.record_diagnostic(event);
    }
    outcome
}

async fn run_inner(
    shared: &Arc<Shared>,
    caller: &Caller,
    trace_id: Option<String>,
    timeout_ms: Option<u64>,
    request: CommandRequest,
    cancel: CancellationToken,
) -> Outcome {
    let correlation = trace_id.unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    let meta = match request.validate() {
        Ok(meta) => meta,
        Err(e) => {
            return err(error(
                ErrorClass::Input,
                e.code(),
                "The request envelope doesn't match the command.",
                &correlation,
                Retry::Never,
            ));
        }
    };
    if !caller.scopes.contains(&meta.scope) {
        return err(error(
            ErrorClass::Auth,
            "auth.scope",
            format!("This session can't run {} here.", meta.name),
            &correlation,
            Retry::Never,
        ));
    }
    // Which controllers replicate fleet credentials and settings is the host's
    // decision alone. A paired controller holds every scope, so it would
    // otherwise be able to admit itself (noli#205).
    if caller.mesh_peer.is_some()
        && matches!(&request.command, UiCommand::Gateway { request: noli_ui_api::gateway::GatewayRequest::FleetReplica { .. } })
    {
        return err(error(
            ErrorClass::Auth,
            "gateway.host_local",
            "Only this machine's owner can choose which devices sync fleet credentials and settings.",
            &correlation,
            Retry::Never,
        ));
    }
    // The devices that control this machine are listed for its owner only,
    // not for one of those devices (noli#325).
    if caller.mesh_peer.is_some() && matches!(&request.command, UiCommand::MeshControllers) {
        return err(error(
            ErrorClass::Auth,
            "mesh.host_local",
            "Only this machine's owner can list the devices that control it.",
            &correlation,
            Retry::Never,
        ));
    }

    let deadline = timeout_ms.map(Duration::from_millis);
    if let UiCommand::TaskCoordination { request: coordination } = request.command {
        let work = async {
            match shared.runtime.task_coordination_request(caller, coordination, &cancel).await {
                Ok(response) => Outcome::Ok { result: UiCommandResult::TaskCoordination(response) },
                Err(failure) => err(failure.to_ui(&correlation)),
            }
        };
        return wait(work, deadline, &cancel, &correlation).await;
    }
    if let UiCommand::ForgeLogin { request: login } = request.command {
        let work = async {
            match shared.runtime.forge_login_request(caller, login).await {
                Ok(response) => Outcome::Ok { result: UiCommandResult::ForgeLogin(response) },
                Err(failure) => err(failure.to_ui(&correlation)),
            }
        };
        return wait(work, deadline, &cancel, &correlation).await;
    }
    if let UiCommand::OmpSyncExchange { payload } = &request.command {
        let Some(peer) = caller.mesh_peer.as_deref() else {
            return err(error(ErrorClass::Auth, "sync.mesh_required", "Settings exchange requires an authenticated mesh peer.", &correlation, Retry::Never));
        };
        return match shared.runtime.native_sync_exchange(peer, payload.clone()).await {
            Ok(payload) => Outcome::Ok { result: noli_ui_api::UiCommandResult::OmpSyncExchange(payload) },
            Err(failure) => err(failure.to_ui(&correlation)),
        };
    }
    if let UiCommand::GatewaySync { payload } = &request.command {
        let Some(peer) = caller.mesh_peer.as_deref() else {
            return err(error(ErrorClass::Auth, "gateway.mesh_required", "Gateway exchange requires an authenticated Mesh peer.", &correlation, Retry::Never));
        };
        let work = async {
            let result = crate::gateway::rpc::handle_sync(&shared.runtime.gateway, peer, payload.clone()).await.map(UiCommandResult::GatewaySync);
            match result {
                Ok(result) => Outcome::Ok { result },
                Err(failure) => err(failure.to_ui(&correlation)),
            }
        };
        return wait(work, deadline, &cancel, &correlation).await;
    }
    let span = tracing::info_span!("request", command = meta.name, correlation_id = %correlation);
    let _span = span.enter();
    match meta.effect {
        Effect::Read => {
            let work = read(shared, caller, request.command, &cancel, &correlation);
            wait_pinned(work, deadline, &cancel, &correlation).await
        }
        Effect::Refresh => {
            // Refreshes finish even if the caller stops waiting.
            let (tx, rx) = tokio::sync::oneshot::channel();
            let task_shared = shared.clone();
            let task_correlation = correlation.clone();
            tokio::spawn(async move {
                let outcome = execute(&task_shared, request.command, &task_correlation).await;
                let _ = tx.send(outcome);
            });
            wait(
                async { rx.await.unwrap_or_else(|_| internal(&correlation)) },
                deadline,
                &cancel,
                &correlation,
            )
            .await
        }
        Effect::Ephemeral => {
            // Input admission is short and runtime-sequenced. Never create a
            // durable receipt or an RPC-owned detached mutation task.
            let work = execute(shared, request.command, &correlation);
            wait(work, deadline, &cancel, &correlation).await
        }
        Effect::Mutate => {
            mutate(
                shared,
                caller,
                request,
                meta,
                deadline,
                &cancel,
                &correlation,
            )
            .await
        }
    }
}

fn internal(correlation: &str) -> Outcome {
    err(error(
        ErrorClass::Internal,
        "internal",
        "The server failed while running this command. See its log.",
        correlation,
        Retry::Never,
    ))
}

/// Waits for `work`, unless cancelled or past the deadline.
fn wait<'a>(
    work: impl Future<Output = Outcome> + 'a,
    deadline: Option<Duration>,
    cancel: &'a CancellationToken,
    correlation: &'a str,
) -> impl Future<Output = Outcome> + 'a {
    wait_pinned(Box::pin(work), deadline, cancel, correlation)
}

fn wait_pinned<'a>(
    work: impl Future<Output = Outcome> + Unpin + 'a,
    deadline: Option<Duration>,
    cancel: &'a CancellationToken,
    correlation: &'a str,
) -> impl Future<Output = Outcome> + 'a {
    async move {
        let timeout = async {
            match deadline {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            outcome = work => outcome,
            () = cancel.cancelled() => err(error(
                ErrorClass::Cancelled,
                "request.cancelled",
                "The request was cancelled.",
                correlation,
                Retry::Never,
            )),
            () = timeout => err(error(
                ErrorClass::Unavailable,
                "request.timeout",
                "The server didn't finish this request in time.",
                correlation,
                Retry::After { ms: 1_000 },
            )),
        }
    }
}

async fn execute(shared: &Shared, command: UiCommand, correlation: &str) -> Outcome {
    match shared.runtime.execute_observed(command, Some(correlation)).await {
        Ok(result) => Outcome::Ok { result },
        Err(failure) => {
            // Each failure is kept as a dispatch diagnostics event; repeating
            // the identical log line is suppressed (PERFORMANCE.md §10).
            if shared.runtime.warnings.allow("rpc.command_failed", &failure.to_string()) {
                tracing::warn!(error = %failure, "command failed");
            }
            err(failure.to_ui(correlation))
        }
    }
}

/// Reads, plus the commands the RPC layer answers itself.
fn read<'a>(shared: &'a Arc<Shared>, caller: &'a Caller, command: UiCommand, cancel: &'a CancellationToken, correlation: &'a str) -> std::pin::Pin<Box<dyn Future<Output = Outcome> + Send + 'a>> {
    // Select before pinning: one allocation, without a poll frame containing
    // every native command family's future and its provider state.
    match command {
        UiCommand::Forge { request: request @ (noli_ui_api::ForgeAccountsRequest::SelectCiTrigger { .. } | noli_ui_api::ForgeAccountsRequest::RevokeCiTrigger { .. }) } => Box::pin(async move {
            match shared.runtime.forge_ci_trigger_request(caller,request,cancel).await {
                Ok(result) => Outcome::Ok {result:UiCommandResult::Forge(result)},
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::Forge { request } => Box::pin(async move {
            match shared.runtime.forge_accounts_request(request).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::Forge(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeResources { thread_id, request } => Box::pin(async move {
            match shared.runtime.forge_resources_request(&thread_id, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeResources(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeCi { owner, request } => Box::pin(async move {
            match shared.runtime.forge_ci_request(&owner, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeCi(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeCiData { owner, request } => Box::pin(async move {
            let cancel=cancel.child_token();
            let _cancel_on_drop=cancel.clone().drop_guard();
            match shared.runtime.forge_ci_data_request(&owner, request, &cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeCiData(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeMergePreview { owner, request } => Box::pin(async move {
            match shared.runtime.forge_merge_preview(&owner, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeMergePreview(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::TaskWatches { thread_id } => Box::pin(async move {
            match shared.runtime.summary(&thread_id).and_then(|_| shared.core.task_watch_summaries(&thread_id).map_err(Into::into)) {
                Ok(result) => Outcome::Ok { result: UiCommandResult::TaskWatches(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeProxy { request } => Box::pin(async move {
            match shared.runtime.forge_proxy_request(caller, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeProxy(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::TaskProgress { thread_id, request } => Box::pin(async move {
            match shared.runtime.task_progress_request(&thread_id, caller, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::TaskProgress(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::TaskSchedules { request } => Box::pin(async move {
            match shared.runtime.schedule_request(caller, request).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::TaskSchedules(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeReleaseAssets { owner, request } => Box::pin(async move {
            match shared.runtime.forge_release_assets_request(&owner, caller, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeReleaseAssets(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeReleases { owner, request } => Box::pin(async move {
            match shared.runtime.forge_releases_request(&owner, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeReleases(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeBoards { owner, request } => Box::pin(async move {
            match shared.runtime.forge_boards_request(&owner, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeBoards(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeCiActions { owner, request } => Box::pin(async move {
            match shared.runtime.forge_ci_actions_request(&owner, caller, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeCiActions(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeIssueDrafts { owner, request } => Box::pin(async move {
            match shared.runtime.forge_issue_drafts_request(&owner, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeIssueDrafts(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeIssueWriteRead { owner, target, comments } => Box::pin(async move {
            match shared.runtime.forge_issue_write_read(&owner, target, comments, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeIssueWriteRead(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeIssues { owner, request } => Box::pin(async move {
            match shared.runtime.forge_issues_request(&owner, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeIssues(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeReviews { owner, request } => Box::pin(async move {
            match shared.runtime.forge_reviews_request(&owner, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeReviews(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::CommandsStatus { command_id } => Box::pin(async move { match status(shared, &command_id) {
            Ok(status) => Outcome::Ok {
                result: UiCommandResult::CommandsStatus(Box::new(status)),
            },
            Err(e) => err(e.to_ui(correlation)),
        }}),
        UiCommand::ForgeApprovals { subject, request } => Box::pin(async move {
            match shared.runtime.forge_approvals_request(subject, caller, None, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeApprovals(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeMutations { thread_id, request } => Box::pin(async move {
            match shared.runtime.forge_mutations_request(&thread_id, caller, None, request, cancel).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeMutations(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        command => Box::pin(execute(shared, command, correlation)),
    }
}

fn status(shared: &Shared, id: &CommandId) -> Result<CommandStatus, noli_core::CoreError> {
    let Some(receipt) = shared.core.receipt(&id.0)? else {
        return Ok(CommandStatus::NotReceived);
    };
    if !receipt.finished {
        return Ok(CommandStatus::Running);
    }
    Ok(
        match receipt
            .outcome
            .as_deref()
            .map(serde_json::from_str::<Outcome>)
        {
            Some(Ok(Outcome::Ok { result })) => CommandStatus::Succeeded { result },
            Some(Ok(Outcome::Err { error })) => CommandStatus::Failed { error },
            // Expired, or unreadable (written by another version): the
            // outcome is gone either way.
            None | Some(Err(_)) => CommandStatus::Finished {
                succeeded: receipt.succeeded,
            },
        },
    )
}

async fn mutate(
    shared: &Arc<Shared>,
    caller: &Caller,
    request: CommandRequest,
    meta: CommandMeta,
    deadline: Option<Duration>,
    cancel: &CancellationToken,
    correlation: &str,
) -> Outcome {
    let Some(command_id) = request.command_id.clone() else {
        return internal(correlation);
    };
    let fingerprint = request.fingerprint();
    // Recording the receipt and registering the running attempt happen
    // under one lock, so a concurrent retry either sees it running here or
    // finished in the database.
    let begun = {
        let mut running = shared.inflight.running.lock();
        match shared
            .core
            .receipt_begin(&command_id.0, &fingerprint, super::now_ms())
        {
            Ok(ReceiptBegin::Started) => {
                let (tx, rx) = watch::channel(None);
                running.insert(command_id.0.clone(), rx.clone());
                Ok((Some(tx), rx))
            }
            Ok(ReceiptBegin::Running) => match running.get(&command_id.0) {
                Some(rx) => Ok((None, rx.clone())),
                None => Err(internal(correlation)),
            },
            Ok(ReceiptBegin::Finished {
                outcome: Some(text),
                ..
            }) => Err(serde_json::from_str(&text).unwrap_or_else(|_| internal(correlation))),
            Ok(ReceiptBegin::Finished { outcome: None, .. }) => Err(err(error(
                ErrorClass::Conflict,
                "command.result_expired",
                "This command already ran; its result is no longer kept.",
                correlation,
                Retry::Never,
            ))),
            Ok(ReceiptBegin::Mismatch) => Err(err(error(
                ErrorClass::Conflict,
                "command.id_reused",
                "This command id was already used for a different command.",
                correlation,
                Retry::Never,
            ))),
            Err(e) => Err(err(e.to_ui(correlation))),
        }
    };
    let (sender, mut receiver) = match begun {
        Ok(pair) => pair,
        Err(outcome) => return outcome,
    };
    if let Some(sender) = sender {
        let shared = shared.clone();
        let correlation = correlation.to_owned();
        let id = noli_core::CommandId::new(command_id.0);
        let expected = request.expected;
        let command = request.command;
        let caller = caller.clone();
        tokio::spawn(async move {
            let outcome = checked(&shared, &caller, &id, &meta, expected, command, &correlation).await;
            let succeeded = matches!(outcome, Outcome::Ok { .. });
            match noli_wire::encode(&outcome) {
                Ok(text) => {
                    if let Err(e) =
                        shared
                            .core
                            .receipt_finish(id.as_str(), succeeded, &text, super::now_ms())
                    {
                        tracing::error!(error = %e, "receipt could not be finished");
                    }
                }
                Err(e) => tracing::error!(error = %e, "outcome could not be encoded"),
            }
            shared.inflight.running.lock().remove(id.as_str());
            sender.send_replace(Some(outcome));
        });
    }
    let result = async {
        match receiver.wait_for(Option::is_some).await {
            Ok(outcome) => outcome.clone().unwrap_or_else(|| internal(correlation)),
            Err(_) => internal(correlation),
        }
    };
    wait(result, deadline, cancel, correlation).await
}

/// Checks the expected revision and runs the mutation, holding its
/// aggregate as the module docs describe.
async fn checked(
    shared: &Arc<Shared>,
    caller: &Caller,
    command_id: &noli_core::CommandId,
    meta: &CommandMeta,
    expected: Option<Cursor>,
    command: UiCommand,
    correlation: &str,
) -> Outcome {
    let key = meta.target.aggregate().map(|a| match a {
        Aggregate::Settings => "settings".to_owned(),
        Aggregate::Project(id) => format!("project:{id}"),
        Aggregate::Thread(id) => format!("thread:{id}"),
    });
    let emergency_control = matches!(
        command,
        UiCommand::AgentsKill { .. }
            | UiCommand::JobsCancel { .. }
            | UiCommand::TurnsInterrupt { .. }
            | UiCommand::SessionStop { .. }
    );
    let lock = key
        .filter(|_| !emergency_control)
        .map(|key| shared.inflight.aggregate(key));
    let _shared_guard;
    let _exclusive_guard;
    if let Some(lock) = &lock {
        if expected.is_some() {
            _exclusive_guard = Some(lock.write().await);
        } else {
            _shared_guard = Some(lock.read().await);
        }
    }
    if let (Some(expected), Some(aggregate)) = (expected, meta.target.aggregate()) {
        match revision(shared, aggregate) {
            Ok(current) if current == expected => {}
            Ok(current) => {
                return err(error(
                    ErrorClass::Conflict,
                    "revision.stale",
                    format!(
                        "This changed since you loaded it (revision {} is now {}). Reload and try again.",
                        expected.0, current.0
                    ),
                    correlation,
                    Retry::Never,
                ));
            }
            Err(e) => return err(e.to_ui(correlation)),
        }
    }
    if matches!(&command,
        UiCommand::TaskProgress { .. } | UiCommand::TaskSchedules { .. }
        | UiCommand::WorkspaceGitAction { .. } | UiCommand::ForgeIssueDrafts { .. }
        | UiCommand::AccessRevoke { .. } | UiCommand::ContextReferenceDelegate { .. }
        | UiCommand::InputsAnswer { answer: noli_ui_api::InputAnswer::ForgeApproval { .. }, .. }
        | UiCommand::ForgeApprovals { .. } | UiCommand::ForgeMutations { .. }
    ) || matches!(&command, UiCommand::InputsAnswer { request_id, .. } if request_id.starts_with("forge-read:")) {
        // Select the authenticated family before pinning; revision guards
        // remain held for the selected future's full lifetime.
        execute_authenticated(shared, caller, command_id, command, correlation).await
    } else {
        execute(shared, command, correlation).await
    }
}

fn execute_authenticated<'a>(
    shared: &'a Arc<Shared>,
    caller: &'a Caller,
    command_id: &'a noli_core::CommandId,
    command: UiCommand,
    correlation: &'a str,
) -> std::pin::Pin<Box<dyn Future<Output = Outcome> + Send + 'a>> {
    match command {
        UiCommand::TaskProgress { thread_id, request } => Box::pin(async move {
            match shared.runtime.task_progress_request(&thread_id, caller, request, &shared.shutdown).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::TaskProgress(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::TaskSchedules { request } => Box::pin(async move {
            match shared.runtime.schedule_request(caller, request).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::TaskSchedules(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::WorkspaceGitAction { thread_id, request } => Box::pin(async move {
            match Box::pin(shared.runtime.git_action(&thread_id, request, Some((caller, command_id)))).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::WorkspaceGitAction(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeIssueDrafts { owner, request } => Box::pin(async move {
            match shared.runtime.forge_issue_drafts_request(&owner, request, &shared.shutdown).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeIssueDrafts(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::AccessRevoke { session_id } => Box::pin(async move { revoke(shared, caller, &session_id, correlation) }),
        UiCommand::ContextReferenceDelegate { thread_id, destination } => Box::pin(async move {
            match shared.runtime.reference_delegate(&thread_id, destination, caller.mesh_peer.as_deref().unwrap_or("local")).await {
                Ok(grant) => Outcome::Ok { result: UiCommandResult::ContextReferenceDelegate(grant) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::InputsAnswer { thread_id, request_id, answer } if request_id.starts_with("forge-read:") => Box::pin(async move {
            match shared.runtime.answer_forge_read_consent(&thread_id, caller, &request_id, answer).await {
                Ok(()) => Outcome::Ok { result: UiCommandResult::InputsAnswer },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::InputsAnswer { thread_id, request_id, answer: noli_ui_api::InputAnswer::ForgeApproval { answer } } => Box::pin(async move {
            match shared.runtime.answer_forge_approval(&thread_id, &request_id, answer, caller, &shared.shutdown).await {
                Ok(()) => Outcome::Ok { result: UiCommandResult::InputsAnswer },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeApprovals { subject, request } => Box::pin(async move {
            match shared.runtime.forge_approvals_request(subject, caller, Some(command_id), request, &shared.shutdown).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeApprovals(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        UiCommand::ForgeMutations { thread_id, request } => Box::pin(async move {
            match shared.runtime.forge_mutations_request(&thread_id, caller, Some(command_id), request, &shared.shutdown).await {
                Ok(result) => Outcome::Ok { result: UiCommandResult::ForgeMutations(result) },
                Err(failure) => err(failure.to_ui(correlation)),
            }
        }),
        _ => Box::pin(async move { err(crate::runtime::Failure::internal("command_family", "Command was routed to the wrong dispatcher.").to_ui(correlation)) }),
    }
}

fn revision(shared: &Shared, aggregate: Aggregate<'_>) -> Result<Cursor, noli_core::CoreError> {
    Ok(match aggregate {
        Aggregate::Settings => shared.core.settings()?.1,
        Aggregate::Project(id) => shared.core.project(&ProjectId::new(id))?.revision,
        Aggregate::Thread(id) => shared.core.thread(&ThreadId::new(id))?.revision,
    })
}

/// `access.revoke` needs the caller's session, so it runs here instead of
/// in the runtime.
fn revoke(shared: &Shared, caller: &Caller, target: &str, correlation: &str) -> Outcome {
    match shared.sessions.revoke(&caller.session_id, target) {
        Ok(()) => Outcome::Ok {
            result: UiCommandResult::AccessRevoke,
        },
        Err(RevokeError::Unknown) => err(error(
            ErrorClass::Input,
            "session.unknown",
            "No such session is connected.",
            correlation,
            Retry::Never,
        )),
        Err(RevokeError::Own) => err(error(
            ErrorClass::Input,
            "session.own",
            "A session can't revoke itself.",
            correlation,
            Retry::Never,
        )),
    }
}

/// Startup: mutations a previous process accepted but never finished end
/// as failed, so `commands.status` never reports them running forever.
pub(crate) fn finish_interrupted(core: &noli_core::Core) {
    let outcome = Outcome::Err {
        error: error(
            ErrorClass::Unavailable,
            "server.restarted",
            "The server stopped before this command finished. Check the current state before trying again.",
            "",
            Retry::Never,
        ),
    };
    match noli_wire::encode(&outcome) {
        Ok(text) => match core.finish_running_receipts(&text, super::now_ms()) {
            Ok(0) => {}
            Ok(n) => tracing::warn!(count = n, "commands interrupted by the last stop"),
            Err(e) => tracing::error!(error = %e, "interrupted commands could not be closed"),
        },
        Err(e) => tracing::error!(error = %e, "outcome could not be encoded"),
    }
}

/// How long journal entries are kept. The newest
/// `Limits::max_replay_items` positions are always kept, so a client that
/// was away briefly from a quiet server still resumes by replay.
pub const JOURNAL_RETENTION_DAYS: u64 = 30;

/// One maintenance pass: drops command results older than their retention
/// (receipts stay) and journal entries older than theirs. Projections and
/// receipts are never pruned.
fn sweep(core: &noli_core::Core, keep_positions: u64, now_ms: i64) {
    let hours = |h: u64| i64::try_from(h * 3_600_000).unwrap_or(i64::MAX);
    match core
        .expire_receipt_results(now_ms.saturating_sub(hours(ui::RECEIPT_RESULT_RETENTION_HOURS)))
    {
        Ok(0) => {}
        Ok(n) => tracing::info!(count = n, "expired command results"),
        Err(e) => tracing::warn!(error = %e, "command results could not be expired"),
    }
    match core.prune_journal_older_than(
        now_ms.saturating_sub(hours(JOURNAL_RETENTION_DAYS * 24)),
        keep_positions,
    ) {
        Ok(floor) => tracing::debug!(floor = floor.0, "journal pruned"),
        Err(e) => tracing::warn!(error = %e, "journal could not be pruned"),
    }
}

/// Runs [`sweep`] at startup and then hourly.
pub(crate) async fn maintain(core: Arc<noli_core::Core>, keep_positions: u64) {
    let mut tick = tokio::time::interval(Duration::from_secs(3_600));
    loop {
        tick.tick().await;
        sweep(&core, keep_positions, super::now_ms());
    }
}


#[cfg(test)]
#[path = "gateway_tests.rs"]
mod gateway_tests;

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod diagnostics_tests;

#[cfg(test)]
#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn gateway_watch_diagnostics_keep_duration_and_failures_separate() {
    let (_dir, shared) = gateway_tests::fixture();
    for payload in [serde_json::json!({"gateway_watch": 1}), serde_json::json!({"native_watch": 1}), serde_json::json!({"protocol": 3})] {
        let outcome = Box::pin(run(&shared, &Caller {
            session_id: "watch-diagnostics".into(), scopes: vec![ui::Scope::Admin], mesh_peer: None,
            lifetime: None, forge_controller: None,
        }, None, None, CommandRequest { command_id: None, expected: None, command: UiCommand::GatewaySync { payload: ui::GatewaySyncPayload(payload) } }, CancellationToken::new())).await;
        assert!(matches!(outcome, Outcome::Err { .. }));
    }
    let report = shared.runtime.diagnostics_report(ui::DiagnosticsFilter::default()).await.unwrap();
    let watches: Vec<_> = report.events.iter().filter(|event| event.command_name == Some(ui::DiagnosticsCommandName::GatewaySyncWatch)).collect();
    assert_eq!(watches.len(), 2);
    assert!(watches.iter().all(|event| event.duration_ms.is_some() && event.error_class.is_some() && event.outcome == ui::DiagnosticsOutcome::Failed));
    assert!(report.events.iter().any(|event| event.command_name == Some(ui::DiagnosticsCommandName::GatewaySync)));
}

#[cfg(test)]
#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn accept_then_execute_duplicate_receipt_returns_same_turn_once() {
    let (_dir, shared) = gateway_tests::fixture();
    let thread = shared.runtime.create_thread(None, Some("Receipt test".into()), false, None, ui::ThreadSettings { model: None, thinking: None, approval: ui::ApprovalMode::Never, profile: None, prewalk: None, auto_compaction: None, extended_context: None }).await.unwrap();
    let caller = Caller { session_id: "receipt-test".into(), scopes: vec![Scope::Read, Scope::Operate, Scope::Admin], mesh_peer: None, lifetime: None, forge_controller: None };
    let turn_id = uuid::Uuid::now_v7().to_string();
    let request = || CommandRequest { command_id: Some(CommandId("accept-once".into())), expected: None,
        command: UiCommand::TurnsSend { thread_id: thread.id.clone(), turn_id: turn_id.clone(), text: "one durable submission".into(), images: vec![], delivery: ui::PromptDelivery::Prompt, context_source: None } };
    let first = run(&shared, &caller, Some("same-correlation".into()), Some(5000), request(), CancellationToken::new()).await;
    let second = run(&shared, &caller, Some("same-correlation".into()), Some(5000), request(), CancellationToken::new()).await;
    assert!(matches!(&first, Outcome::Ok { .. }), "{first:?}");
    assert_eq!(first, second);
    shared.runtime.wait_accepted_effects(&thread.id).await.unwrap();
    let events = shared.core.thread_events(&ThreadId::new(&thread.id)).unwrap();
    assert_eq!(events.iter().filter(|event| matches!(&event.body, noli_core::EventBody::Decided(noli_core::DecidedEvent::EffectAccepted { prompt: Some(_), .. }))).count(), 1);
    assert_eq!(events.iter().filter(|event| matches!(&event.body, noli_core::EventBody::Decided(noli_core::DecidedEvent::TurnSubmitted { .. }))).count(), 1);
    shared.shutdown.cancel();
}

#[cfg(test)]
#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn remote_skill_workflows_require_controller_admin_scope() {
    let (_dir, shared) = gateway_tests::fixture();
    for admin in [false, true] {
        let caller = Caller { session_id: "skills-remote".into(), scopes: if admin { vec![Scope::Read, Scope::Operate, Scope::Admin] } else { vec![Scope::Read, Scope::Operate] }, mesh_peer: Some("a".repeat(64)), lifetime: None, forge_controller: None };
        let request = CommandRequest { command_id: None, expected: None, command: UiCommand::OmpControl {
            profile: "default".into(), request: ui::NativeControlRequest::Workflow { workflow: "skills.list".into(), parameters: Default::default(), confirmed: false }
        }};
        let outcome = run(&shared, &caller, None, Some(5000), request, CancellationToken::new()).await;
        match outcome {
            Outcome::Err { error } if !admin => assert_eq!(error.code, "auth.scope"),
            Outcome::Err { error } => assert_ne!(error.class, ErrorClass::Auth, "authenticated controller must reach the native boundary: {error:?}"),
            Outcome::Ok { .. } => assert!(admin),
        }
    }
    shared.shutdown.cancel();
}

#[cfg(test)]
#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn input_activity_requires_operate_and_never_creates_a_receipt() {
    let (_dir, shared) = gateway_tests::fixture();
    let command = || UiCommand::InputsActivity { thread_id:"forged-thread".into(), request_id:"foreign-request".into(), answers:vec![] };
    for operate in [false, true] {
        let caller = Caller { session_id:"activity-test".into(), scopes:if operate { vec![Scope::Operate] } else { vec![Scope::Read] }, mesh_peer:None, lifetime:None, forge_controller:None };
        let outcome = run(&shared, &caller, None, Some(2000), CommandRequest { command_id:None, expected:None, command:command() }, CancellationToken::new()).await;
        let Outcome::Err { error } = outcome else { panic!("foreign activity must be rejected") };
        if operate { assert_ne!(error.class, ErrorClass::Auth); } else { assert_eq!(error.code, "auth.scope"); }
    }
    let caller = Caller { session_id:"activity-test".into(), scopes:vec![Scope::Operate], mesh_peer:None, lifetime:None, forge_controller:None };
    let outcome = run(&shared, &caller, None, Some(2000), CommandRequest { command_id:Some(CommandId("forged-activity".into())), expected:None, command:command() }, CancellationToken::new()).await;
    assert!(matches!(outcome, Outcome::Err { error } if error.code == ui::EnvelopeError::UnexpectedCommandId.code()));
    assert!(shared.core.receipt("forged-activity").unwrap().is_none());
    shared.shutdown.cancel();
}

#[cfg(test)]
#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn input_activity_rpc_ack_is_transient_and_retains_literal_partial_draft() {
    let agent = Arc::new(noli_adapter_fake::FakeAgent::new());
    agent.queue_result(noli_adapter_fake::OpKind::ListCommands, Ok(noli_protocol::OperationResult::Commands { commands:vec![] }));
    let factory_agent = agent.clone();
    let (_dir, shared) = gateway_tests::fixture_with_factory(Arc::new(move |_| factory_agent.clone()));
    let thread = shared.runtime.create_thread(None, Some("Activity test".into()), false, None,
        ui::ThreadSettings { model:None, thinking:None, approval:ui::ApprovalMode::Never, profile:None, prewalk:None, auto_compaction:None, extended_context:None }).await.unwrap();
    shared.runtime.commands(&thread.id).await.unwrap();
    let id = ThreadId::new(&thread.id);
    let request = noli_protocol::NativeRequestId::new("activity-rpc-form");
    let mut changes = shared.hub.subscribe_thread(&thread.id);
    agent.push_event(noli_protocol::AgentEvent::InputRequested {
        request:request.clone(), title:"Form".into(), timeout_ms:None,
        input:serde_json::from_value(serde_json::json!({"kind":"ask","questions":[{
            "id":"body", "question":"Describe", "options":[],
            "form":{"required":true,"custom":false,"initial":[],"inactivity_timeout_ms":5000}
        }]})).unwrap(),
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while shared.core.live_input(&id, &request).unwrap().is_none() {
            changes.recv().await.unwrap();
        }
    }).await.expect("runtime records the native form with its live generation");
    let before = shared.core.live_input(&id, &request).unwrap().unwrap();
    let events = shared.core.thread_events(&id).unwrap().len();
    let caller = Caller { session_id:"activity-rpc".into(), scopes:vec![Scope::Operate], mesh_peer:None, lifetime:None, forge_controller:None };
    shared.runtime.diagnostics.capture(1).unwrap();
    let outcome = run(&shared, &caller, None, Some(2000), CommandRequest { command_id:None, expected:None,
        command:UiCommand::InputsActivity { thread_id:thread.id.clone(), request_id:request.to_string(),
            answers:vec![ui::AskAnswer { id:"body".into(), selected_options:vec![], custom_input:Some(" \n\t ".into()) }] }
    }, CancellationToken::new()).await;
    assert!(matches!(outcome, Outcome::Ok { result:UiCommandResult::InputsActivity }), "{outcome:?}");
    assert!(matches!(agent.received().last(), Some(noli_protocol::Operation::InputActivity { answers, .. }) if answers[0].custom_input.as_deref() == Some(" \n\t ")));
    assert_eq!(shared.core.live_input(&id, &request).unwrap().unwrap(), before);
    assert_eq!(shared.core.thread_events(&id).unwrap().len(), events);
    assert!(shared.core.accepted_effects(&id).unwrap().is_empty());
    assert!(shared.core.pending_operations(&id).unwrap().is_empty());
    let report = shared.runtime.diagnostics_report(ui::DiagnosticsFilter::default()).await.unwrap();
    assert!(!report.events.iter().any(|event| event.command_name == Some(ui::DiagnosticsCommandName::InputsActivity)), "successful per-key activity must not write a diagnostic record");
    shared.shutdown.cancel();
}
